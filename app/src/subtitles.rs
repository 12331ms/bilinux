//! CC / AI subtitles of the detail page: matching the remembered choice
//! against a part's tracks, SRT files under `$XDG_RUNTIME_DIR/bilinux`, and
//! mpv's secondary subtitle track.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use bili_api::{Client, SubtitleTrack};
use gtk4::glib;
use player::Player;

use crate::playback_mode::{self, PlaybackSettings, SubtitlePref};
use crate::quality_menu::{MenuOption, QualityMenu};

/// The track `pref` selects (R2): same language and same manual / AI kind;
/// an exact code match first, otherwise the first in response order.
pub fn pick(tracks: &[SubtitleTrack], pref: &SubtitlePref) -> Option<usize> {
    let SubtitlePref::Lang { lan, ai } = pref else {
        return None;
    };
    let lang = bili_api::lang_key(lan).0;
    let candidates: Vec<usize> = tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.key() == (lang.clone(), *ai))
        .map(|(i, _)| i)
        .collect();
    candidates
        .iter()
        .copied()
        .find(|&i| tracks[i].lan.eq_ignore_ascii_case(lan))
        .or_else(|| candidates.first().copied())
}

/// What the `C` key turns on (R5): from on → off; from off → the track
/// last shown on this part (`last_shown`), else the remembered match, else
/// the first track. `None` = off.
pub fn toggle_target(
    tracks: &[SubtitleTrack],
    pref: &SubtitlePref,
    current: Option<usize>,
    last_shown: Option<usize>,
) -> Option<usize> {
    if current.is_some() || tracks.is_empty() {
        return None;
    }
    last_shown
        .filter(|&i| i < tracks.len())
        .or_else(|| pick(tracks, pref))
        .or(Some(0))
}

/// The track last shown on the current part: `shown` is `(generation,
/// index)`, and a memory from an earlier part (older generation) is gone.
pub fn shown_on_part(shown: Option<(u64, usize)>, generation: u64) -> Option<usize> {
    shown.filter(|(g, _)| *g == generation).map(|(_, i)| i)
}

/// The choice to remember after picking `track` (`None` = off).
pub fn pref_for(track: Option<&SubtitleTrack>) -> SubtitlePref {
    match track {
        None => SubtitlePref::Off,
        Some(t) => SubtitlePref::Lang {
            lan: t.lan.clone(),
            ai: t.key().1,
        },
    }
}

/// Menu label: `lan_doc`, with 「（AI）」 for AI tracks (their own
/// 「（自动生成）」 suffix dropped).
pub fn track_label(track: &SubtitleTrack) -> String {
    let doc = track.lan_doc.trim();
    if !track.key().1 {
        return doc.to_owned();
    }
    let base = ["（自动生成）", "(自动生成)", "（自动翻译）", "(自动翻译)"]
        .iter()
        .find_map(|s| doc.strip_suffix(s))
        .unwrap_or(doc)
        .trim();
    format!("{base}（AI）")
}

/// Display name of a bare language code for the settings page.
pub fn language_title(lang: &str) -> String {
    SubtitlePref::LANGUAGES
        .iter()
        .find(|(code, _)| *code == lang)
        .map_or_else(|| lang.to_owned(), |(_, title)| (*title).to_owned())
}

/// One settings-page choice: `(language, ai)` (`None` = off) and its title.
pub type SubtitleChoice = (Option<(String, bool)>, String);

/// Settings-page choices: 「关闭」, then each of
/// [`SubtitlePref::LANGUAGES`] manual and AI, plus the remembered language
/// when it is another one.
pub fn settings_choices(pref: &SubtitlePref) -> Vec<SubtitleChoice> {
    let mut out: Vec<SubtitleChoice> = vec![(None, "关闭".to_owned())];
    let mut langs: Vec<String> = SubtitlePref::LANGUAGES
        .iter()
        .map(|(c, _)| (*c).to_owned())
        .collect();
    if let Some((lang, _)) = pref.key()
        && !langs.contains(&lang)
    {
        langs.push(lang);
    }
    for lang in langs {
        let title = language_title(&lang);
        out.push((Some((lang.clone(), false)), title.clone()));
        out.push((Some((lang, true)), format!("{title}（AI）")));
    }
    out
}

static FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn sub_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("bilinux")
}

/// A fresh SRT path for `cid` / `lan`, unique within the process.
pub fn srt_path(cid: u64, lan: &str) -> PathBuf {
    let lan: String = lan
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(32)
        .collect();
    let n = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    sub_dir().join(format!("sub-{}-{n}-{cid}-{lan}.srt", std::process::id()))
}

/// Atomic write: directory 0700, temp file `create_new` 0600, rename.
pub fn write_srt(path: &Path, body: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let tmp = path.with_extension("srt.tmp");
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        // The unique temp path belongs to this write; reclaim failed IO.
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// mpv track id of the external subtitle file at `path`.
pub fn track_id(player: &Player, path: &Path) -> Option<i64> {
    crate::danmaku_layer::sid_for_path(player, path.to_str()?)
}

/// Adds `path` without touching the primary `sid` (the libass danmaku
/// fallback owns it) and shows it as the secondary track. Reuses the track
/// when the file is already loaded.
pub fn show(player: &Player, path: &Path) -> anyhow::Result<i64> {
    let id = match track_id(player, path) {
        Some(id) => id,
        None => {
            let path_str = path.to_str().context("subtitle path is not UTF-8")?;
            player.command("sub-add", &[path_str, "auto"])?;
            track_id(player, path).context("subtitle track missing after sub-add")?
        }
    };
    player.set("secondary-sid", id)?;
    Ok(id)
}

/// Hides the secondary track (it stays loaded for a quick switch back).
pub fn hide(player: &Player) {
    if let Err(e) = player.set("secondary-sid", "no") {
        tracing::debug!(error = %e, "cannot clear secondary-sid");
    }
}

/// Menu value of 「关闭」; track `i` is `i + 1`.
const MENU_OFF: u32 = 0;

struct PendingDownload {
    generation: u64,
    /// Removed before starting a blocking write. That stage must always
    /// be awaited and its path reclaimed, never aborted with the HTTP job.
    network: Option<tokio::task::AbortHandle>,
}

#[cfg(test)]
type WriteGate = Arc<dyn Fn(&Path, bool) + Send + Sync>;

/// The detail page's subtitle state for the current part: its tracks, the
/// shown one, downloaded SRT files, and the control-bar menu. Main thread
/// only; owned by `PlayerPage`, created only for in-app detail opens
/// (`progress`). Nothing here runs per frame: mpv draws the secondary
/// track into the video frame it renders anyway.
pub struct Subtitles {
    /// For async results (a weak handle never keeps the page state alive).
    me: Weak<Self>,
    player: Arc<Player>,
    client: Client,
    cid: Cell<u64>,
    tracks: RefCell<Vec<SubtitleTrack>>,
    /// Shown track (`None` = off).
    selected: Cell<Option<usize>>,
    /// `(generation, index)` of the track mpv last showed: `C` turns it
    /// back on (R5); only counts for the part of that generation.
    last_shown: Cell<Option<(u64, usize)>>,
    /// SRT file per track index of the current cid.
    files: RefCell<HashMap<usize, PathBuf>>,
    /// Track indices being downloaded for the current cid.
    pending: RefCell<HashMap<usize, PendingDownload>>,
    /// The current file reached `FileLoaded` (mpv takes `sub-add`).
    loaded: Cell<bool>,
    media_failed: Cell<bool>,
    /// Bumped by `reset` and `teardown`: late downloads are dropped.
    generation: Cell<u64>,
    menu: RefCell<Option<Rc<QualityMenu>>>,
    toast: Rc<dyn Fn(&str)>,
    /// mpv shows a track (`secondary-sid` set by us): the danmaku keep the
    /// bottom band clear (R11). Reported to `on_band` on change only.
    band: Cell<bool>,
    on_band: Rc<dyn Fn(bool)>,
    /// The saved choice this state last acted on; settings changes that
    /// leave it alone (speed, quality …) are ignored.
    last_pref: RefCell<SubtitlePref>,
    listener: RefCell<Option<playback_mode::Listener>>,
    torn_down: Cell<bool>,
    #[cfg(test)]
    write_gate: RefCell<Option<WriteGate>>,
}

impl Subtitles {
    #[cfg(test)]
    pub(crate) fn test_ready(&self) -> bool {
        self.loaded.get()
    }
    /// `loaded`: the current file already reached `FileLoaded`. The
    /// remembered choice (R1) picks the initial track; call [`Self::set_menu`]
    /// next. `on_band` hears whether a track is shown (the danmaku
    /// subtitle band, R11), on change only.
    pub fn new(
        player: Arc<Player>,
        client: Client,
        cid: u64,
        tracks: Vec<SubtitleTrack>,
        loaded: bool,
        toast: Rc<dyn Fn(&str)>,
        on_band: Rc<dyn Fn(bool)>,
    ) -> Rc<Self> {
        let pref = playback_mode::settings().subtitle;
        let this = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            player,
            client,
            cid: Cell::new(cid),
            selected: Cell::new(pick(&tracks, &pref)),
            last_shown: Cell::new(None),
            tracks: RefCell::new(tracks),
            files: RefCell::new(HashMap::new()),
            pending: RefCell::new(HashMap::new()),
            loaded: Cell::new(loaded),
            media_failed: Cell::new(false),
            generation: Cell::new(0),
            menu: RefCell::new(None),
            toast,
            band: Cell::new(false),
            on_band,
            last_pref: RefCell::new(pref),
            listener: RefCell::new(None),
            torn_down: Cell::new(false),
            #[cfg(test)]
            write_gate: RefCell::new(None),
        });
        let weak = Rc::downgrade(&this);
        let listener: playback_mode::Listener = Rc::new(move |s: &PlaybackSettings| {
            if let Some(this) = weak.upgrade() {
                this.on_settings(s);
            }
        });
        playback_mode::subscribe(&listener);
        *this.listener.borrow_mut() = Some(listener);
        this.log_tracks();
        this.apply();
        this
    }

    /// Menu choices: none without tracks (the button hides), else 「关闭」
    /// and every track.
    pub fn menu_options(&self) -> Vec<MenuOption> {
        let tracks = self.tracks.borrow();
        if tracks.is_empty() {
            return Vec::new();
        }
        let mut out = vec![MenuOption::enabled(MENU_OFF, "关闭")];
        out.extend(
            tracks
                .iter()
                .enumerate()
                .map(|(i, t)| MenuOption::enabled(i as u32 + 1, track_label(t))),
        );
        out
    }

    fn menu_value(&self) -> u32 {
        self.selected.get().map_or(MENU_OFF, |i| i as u32 + 1)
    }

    pub fn menu_selected(&self) -> Option<u32> {
        Some(self.menu_value())
    }

    pub fn set_menu(&self, menu: Rc<QualityMenu>) {
        menu.set_button_text(|value, label| {
            if value == MENU_OFF {
                "字幕".to_owned()
            } else {
                label.to_owned()
            }
        });
        *self.menu.borrow_mut() = Some(menu);
    }

    /// Menu pick (R4): show it and remember it.
    pub fn on_menu(&self, value: u32) {
        let index = value.checked_sub(1).map(|i| i as usize);
        if index.is_some_and(|i| i >= self.tracks.borrow().len()) {
            return;
        }
        self.choose(index);
    }

    /// `C` (R5): off ↔ on (the track last shown on this part, else the
    /// remembered match, else the first track).
    /// `false` (let the key through) without tracks.
    pub fn toggle(&self) -> bool {
        if self.torn_down.get() || self.tracks.borrow().is_empty() {
            return false;
        }
        let target = toggle_target(
            &self.tracks.borrow(),
            &playback_mode::settings().subtitle,
            self.selected.get(),
            shown_on_part(self.last_shown.get(), self.generation.get()),
        );
        self.choose(target);
        true
    }

    /// A user choice: shown now and saved as the remembered choice.
    fn choose(&self, index: Option<usize>) {
        if self.torn_down.get() {
            return;
        }
        let pref = pref_for(
            index
                .and_then(|i| self.tracks.borrow().get(i).cloned())
                .as_ref(),
        );
        self.selected.set(index);
        self.sync_menu();
        self.apply();
        // Set first: our own listener then sees no change.
        *self.last_pref.borrow_mut() = pref.clone();
        // A failed save is logged by `update`; the choice still applies.
        let _ = playback_mode::update(|s| s.subtitle = pref);
    }

    /// The settings page (or another page) changed the remembered choice:
    /// follow it on this part (R6).
    fn on_settings(&self, s: &PlaybackSettings) {
        if self.torn_down.get() || *self.last_pref.borrow() == s.subtitle {
            return;
        }
        *self.last_pref.borrow_mut() = s.subtitle.clone();
        let index = pick(&self.tracks.borrow(), &s.subtitle);
        if index == self.selected.get() {
            return;
        }
        self.selected.set(index);
        self.sync_menu();
        self.apply();
    }

    /// A new part (`restream`): new tracks, the remembered choice picks
    /// again (R4). The old files go; mpv drops their tracks on `loadfile`.
    pub fn reset(&self, cid: u64, tracks: Vec<SubtitleTrack>) {
        self.media_failed.set(false);
        self.replace_tracks(cid, tracks, false);
    }

    /// Metadata for the *current* file arrived late. Do not erase its
    /// accepted FileLoaded readiness as a part reset would.
    pub fn install_tracks(&self, tracks: Vec<SubtitleTrack>) {
        if self.media_failed.get() {
            return;
        }
        self.replace_tracks(self.cid.get(), tracks, self.loaded.get());
    }

    fn replace_tracks(&self, cid: u64, tracks: Vec<SubtitleTrack>, loaded: bool) {
        if self.torn_down.get() {
            return;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        self.remove_files();
        self.cancel_downloads();
        self.loaded.set(loaded);
        self.cid.set(cid);
        self.last_shown.set(None);
        let pref = playback_mode::settings().subtitle;
        self.selected.set(pick(&tracks, &pref));
        *self.last_pref.borrow_mut() = pref;
        *self.tracks.borrow_mut() = tracks;
        self.log_tracks();
        let options = self.menu_options();
        if let Some(menu) = self.menu.borrow().as_ref() {
            menu.set_options(options, Some(self.menu_value()));
        }
        self.apply();
    }

    /// A real load command, including quality/CDN reloads of the same cid.
    pub fn on_load_sent(&self) {
        self.loaded.set(false);
        self.media_failed.set(false);
        self.set_band(false);
    }

    pub fn on_media_failed(&self) {
        self.loaded.set(false);
        self.media_failed.set(true);
        self.generation.set(self.generation.get().wrapping_add(1));
        self.cancel_downloads();
        self.remove_files();
        self.set_band(false);
    }

    /// The current file's `FileLoaded` (every `loadfile`, including a
    /// same-cid quality switch or CDN fallback): mpv dropped the external
    /// track, so the shown one is added again (R7). With subtitles off
    /// nothing is sent: mpv already reset `secondary-sid` to `no`.
    pub fn on_file_loaded(&self) {
        if self.torn_down.get() || self.media_failed.get() {
            return;
        }
        self.loaded.set(true);
        if self.selected.get().is_some() {
            self.apply();
        }
    }

    pub fn teardown(&self) {
        if self.torn_down.replace(true) {
            return;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        self.cancel_downloads();
        *self.listener.borrow_mut() = None;
        *self.menu.borrow_mut() = None;
        self.remove_files();
    }

    fn set_band(&self, shown: bool) {
        if self.band.replace(shown) != shown {
            (self.on_band)(shown);
        }
    }

    fn sync_menu(&self) {
        if let Some(menu) = self.menu.borrow().as_ref() {
            menu.set_selected(Some(self.menu_value()));
        }
    }

    /// Bring mpv in line with `selected`: hide, show a downloaded file
    /// (once the file is loaded), or start the download.
    fn apply(&self) {
        if self.torn_down.get() || self.media_failed.get() {
            return;
        }
        let Some(index) = self.selected.get() else {
            if self.loaded.get() {
                hide(&self.player);
            }
            self.set_band(false);
            return;
        };
        let file = self.files.borrow().get(&index).cloned();
        match file {
            Some(path) => {
                if self.loaded.get() {
                    self.show_file(index, &path);
                }
            }
            None => self.download(index),
        }
    }

    fn show_file(&self, index: usize, path: &Path) {
        // A failure while a same-cid reload replaces the file is redone on
        // its `FileLoaded`; only logged.
        match show(&self.player, path) {
            Ok(id) => {
                self.last_shown.set(Some((self.generation.get(), index)));
                self.set_band(true);
                let lan = self
                    .tracks
                    .borrow()
                    .get(index)
                    .map(|t| t.lan.clone())
                    .unwrap_or_default();
                tracing::debug!(cid = self.cid.get(), lan, track = id, "subtitle shown");
            }
            Err(e) => tracing::warn!(error = %e, "cannot show subtitle track"),
        }
    }

    /// Downloads one track (R7: only the chosen one, once per part), writes
    /// its SRT on the blocking pool and applies it if still wanted.
    fn download(&self, index: usize) {
        if self.media_failed.get() || self.pending.borrow().contains_key(&index) {
            return;
        }
        let Some(track) = self.tracks.borrow().get(index).cloned() else {
            return;
        };
        let generation = self.generation.get();
        let cid = self.cid.get();
        let client = self.client.clone();
        let lan = track.lan.clone();
        let task = crate::runtime::spawn(async move {
            let lines = client.subtitle_body(&track).await?;
            let n = lines.len();
            let body = bili_api::to_srt(&lines);
            anyhow::Ok((body, n))
        });
        self.pending.borrow_mut().insert(
            index,
            PendingDownload {
                generation,
                network: Some(task.abort_handle()),
            },
        );
        // The state is owned by the page; a weak handle keeps a late result
        // from holding it.
        let weak = self.me.clone();
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.download_current(generation, index) {
                return;
            }
            let (body, n) = match result {
                Ok(Ok(body)) => body,
                Ok(Err(e)) => {
                    this.pending.borrow_mut().remove(&index);
                    tracing::warn!(error = %e, lan, "subtitle download failed");
                    this.failed(false, index);
                    return;
                }
                Err(e) => {
                    this.pending.borrow_mut().remove(&index);
                    if !e.is_cancelled() {
                        tracing::warn!(error = %e, lan, "subtitle download join failed");
                        this.failed(false, index);
                    }
                    return;
                }
            };
            // HTTP is over. Reset may invalidate this write, but cannot
            // cancel its parent: the weak continuation owns final cleanup.
            if let Some(pending) = this.pending.borrow_mut().get_mut(&index) {
                pending.network = None;
            }
            let path = srt_path(cid, &lan);
            let written = path.clone();
            let write_guard = CLEANUP.track_write(&path);
            #[cfg(test)]
            let gate = this.write_gate.borrow().clone();
            let task = crate::runtime::spawn_blocking(move || {
                let _write_guard = write_guard;
                #[cfg(test)]
                if let Some(gate) = &gate {
                    gate(&written, false);
                }
                let result = write_srt(&written, &body);
                #[cfg(test)]
                if let Some(gate) = &gate {
                    gate(&written, true);
                }
                result
            });
            drop(this);
            let result = task.await;
            let Some(this) = weak.upgrade() else {
                remove_later(vec![path]);
                return;
            };
            let result = result.map(|result| {
                result
                    .map(|()| (path.clone(), n))
                    .map_err(anyhow::Error::from)
            });
            if !matches!(result, Ok(Ok(_))) {
                remove_later(vec![path]);
            }
            this.downloaded(generation, index, &lan, result);
        });
    }

    fn download_current(&self, generation: u64, index: usize) -> bool {
        !self.torn_down.get()
            && !self.media_failed.get()
            && self.generation.get() == generation
            && self
                .pending
                .borrow()
                .get(&index)
                .is_some_and(|p| p.generation == generation)
    }

    fn cancel_downloads(&self) {
        for (_, pending) in self.pending.borrow_mut().drain() {
            if let Some(network) = pending.network {
                network.abort();
            }
        }
    }

    fn downloaded(
        &self,
        generation: u64,
        index: usize,
        lan: &str,
        result: Result<anyhow::Result<(PathBuf, usize)>, tokio::task::JoinError>,
    ) {
        let stale = !self.download_current(generation, index);
        if !stale {
            self.pending.borrow_mut().remove(&index);
        }
        match result {
            Ok(Ok((path, lines))) => {
                if stale {
                    remove_later(vec![path]);
                    return;
                }
                tracing::debug!(cid = self.cid.get(), lan, lines, "subtitle downloaded");
                self.files.borrow_mut().insert(index, path.clone());
                if self.selected.get() == Some(index) && self.loaded.get() {
                    self.show_file(index, &path);
                }
            }
            Ok(Err(e)) => {
                if stale {
                    return;
                }
                tracing::warn!(error = %e, lan, "subtitle download failed");
                self.failed(stale, index);
            }
            Err(e) => {
                if stale || e.is_cancelled() {
                    return;
                }
                tracing::warn!(error = %e, lan, "subtitle download join failed");
                self.failed(stale, index);
            }
        }
    }

    /// R7: 「字幕加载失败」, this part shows none; the saved choice stays.
    fn failed(&self, stale: bool, index: usize) {
        if stale || self.selected.get() != Some(index) {
            return;
        }
        self.selected.set(None);
        self.sync_menu();
        self.apply();
        (self.toast)("字幕加载失败");
    }

    fn remove_files(&self) {
        let paths: Vec<PathBuf> = self.files.borrow_mut().drain().map(|(_, p)| p).collect();
        if !paths.is_empty() {
            remove_later(paths);
        }
    }

    fn log_tracks(&self) {
        let tracks = self.tracks.borrow();
        let lans: Vec<&str> = tracks.iter().map(|t| t.lan.as_str()).collect();
        tracing::debug!(
            cid = self.cid.get(),
            tracks = ?lans,
            selected = ?self.selected.get().and_then(|i| tracks.get(i)).map(|t| t.lan.as_str()),
            "subtitles for part"
        );
    }
}

/// Tracks subtitle SRT files created or queued for deletion by this process so
/// exit cleanup can wait for in-flight writes/removals and sweep leftovers
/// without touching files owned by other processes.
struct CleanupTracker {
    tracked: Mutex<HashSet<PathBuf>>,
    pending_removals: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    in_flight_writes: Mutex<usize>,
    writes_done: Condvar,
}

struct WriteGuard {
    tracker: Arc<CleanupTracker>,
}

/// Recover the guard if a worker panicked while holding a cleanup lock:
/// exit cleanup must still run without aborting on poison.
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        let mut writes = lock_unpoisoned(&self.tracker.in_flight_writes);
        *writes = writes.saturating_sub(1);
        if *writes == 0 {
            self.tracker.writes_done.notify_all();
        }
    }
}

impl CleanupTracker {
    fn new() -> Self {
        Self {
            tracked: Mutex::new(HashSet::new()),
            pending_removals: Mutex::new(Vec::new()),
            in_flight_writes: Mutex::new(0),
            writes_done: Condvar::new(),
        }
    }

    fn track_write(self: &Arc<Self>, path: &Path) -> WriteGuard {
        lock_unpoisoned(&self.tracked).insert(path.to_path_buf());
        let mut writes = lock_unpoisoned(&self.in_flight_writes);
        *writes += 1;
        WriteGuard {
            tracker: Arc::clone(self),
        }
    }

    fn remove_later(self: &Arc<Self>, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        {
            let mut tracked = lock_unpoisoned(&self.tracked);
            tracked.extend(paths.iter().cloned());
        }
        let tracker = Arc::clone(self);
        let handle = crate::runtime::spawn_blocking(move || {
            for path in paths {
                if remove_srt_pair(&path) {
                    lock_unpoisoned(&tracker.tracked).remove(&path);
                }
            }
        });
        let mut pending = lock_unpoisoned(&self.pending_removals);
        pending.retain(|h| !h.is_finished());
        pending.push(handle);
    }

    fn drain_pending(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;

        let mut writes_done = true;
        {
            let mut writes = lock_unpoisoned(&self.in_flight_writes);
            while *writes > 0 {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    writes_done = false;
                    break;
                };
                if rem.is_zero() {
                    writes_done = false;
                    break;
                }
                // Recover from poison so exit cleanup never panics waiting for writes.
                let (guard, res) = self
                    .writes_done
                    .wait_timeout(writes, rem)
                    .unwrap_or_else(|p| p.into_inner());
                writes = guard;
                if res.timed_out() && *writes > 0 {
                    writes_done = false;
                    break;
                }
            }
        }

        let handles: Vec<_> = std::mem::take(&mut *lock_unpoisoned(&self.pending_removals))
            .into_iter()
            .filter(|h| !h.is_finished())
            .collect();
        let waited_removals = handles.len();
        let mut removals_done = true;
        if !handles.is_empty() {
            let rem = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            if rem.is_zero() {
                removals_done = false;
            } else {
                removals_done = crate::runtime::handle().block_on(async move {
                    tokio::time::timeout(rem, async move {
                        for h in handles {
                            // Best effort: any unremoved path stays in `tracked` and is swept below.
                            let _ = h.await;
                        }
                    })
                    .await
                    .is_ok()
                });
            }
        }

        let remaining_paths: Vec<PathBuf> = lock_unpoisoned(&self.tracked).drain().collect();
        let remaining = remaining_paths.len();
        for path in &remaining_paths {
            // Best effort during process exit; errors are already logged at debug level.
            let _ = remove_srt_pair(path);
        }

        if waited_removals > 0 || remaining > 0 || !writes_done {
            tracing::debug!(
                waited_removals,
                remaining,
                done = writes_done && removals_done,
                "drained subtitle file cleanup"
            );
        }
    }
}

static CLEANUP: LazyLock<Arc<CleanupTracker>> = LazyLock::new(|| Arc::new(CleanupTracker::new()));

fn remove_one(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            tracing::debug!(error = %e, "cannot remove subtitle file");
            false
        }
    }
}

fn remove_srt_pair(path: &Path) -> bool {
    let main_ok = remove_one(path);
    let tmp_ok = remove_one(&path.with_extension("srt.tmp"));
    main_ok && tmp_ok
}

/// Deletes SRT files on the blocking pool (no file IO on the main thread).
fn remove_later(paths: Vec<PathBuf>) {
    CLEANUP.remove_later(paths);
}

/// Waits up to `timeout` for in-flight subtitle writes and queued removals to
/// finish, then synchronously removes any subtitle files still tracked by this
/// process. Call only on exit after the GTK main loop has returned.
pub fn drain_pending(timeout: Duration) {
    CLEANUP.drain_pending(timeout);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(lan: &str, ai: bool) -> SubtitleTrack {
        SubtitleTrack::new(lan, format!("doc {lan}"), ai, "//x/y.json")
    }

    fn lang(lan: &str, ai: bool) -> SubtitlePref {
        SubtitlePref::Lang {
            lan: lan.into(),
            ai,
        }
    }

    #[test]
    fn pick_prefers_exact_code_then_order() {
        let tracks = [t("zh-Hans", false), t("zh-CN", false), t("ai-zh", true)];
        assert_eq!(pick(&tracks, &lang("zh-CN", false)), Some(1));
        assert_eq!(pick(&tracks, &lang("zh-TW", false)), Some(0));
        assert_eq!(pick(&tracks, &lang("zh", false)), Some(0));
        assert_eq!(pick(&tracks, &lang("ai-zh", true)), Some(2));
        assert_eq!(pick(&tracks, &lang("zh", true)), Some(2));
        assert_eq!(pick(&tracks, &SubtitlePref::Off), None);
    }

    #[test]
    fn pick_keeps_manual_and_ai_apart() {
        let manual = [t("zh-CN", false)];
        let ai = [t("ai-zh", true)];
        assert_eq!(pick(&manual, &lang("ai-zh", true)), None);
        assert_eq!(pick(&ai, &lang("zh-CN", false)), None);
        assert_eq!(pick(&ai, &lang("en-US", true)), None);
        assert_eq!(pick(&[], &lang("zh-CN", false)), None);
        // `type == 1` with a plain code is AI too.
        let typed = [t("zh-CN", true)];
        assert_eq!(pick(&typed, &lang("zh-CN", false)), None);
        assert_eq!(pick(&typed, &lang("ai-zh", true)), Some(0));
    }

    #[test]
    fn toggle_turns_on_match_or_first_and_off() {
        let tracks = [t("en-US", false), t("ai-zh", true)];
        let on = |pref: &SubtitlePref| toggle_target(&tracks, pref, None, None);
        assert_eq!(on(&lang("ai-zh", true)), Some(1));
        assert_eq!(on(&SubtitlePref::Off), Some(0));
        assert_eq!(on(&lang("ja", false)), Some(0));
        assert_eq!(
            toggle_target(&tracks, &lang("ai-zh", true), Some(1), Some(1)),
            None
        );
        assert_eq!(toggle_target(&[], &SubtitlePref::Off, None, Some(0)), None);
    }

    #[test]
    fn toggle_restores_the_track_last_shown_on_this_part() {
        // Shown zh (index 1), `C` off saved `Off`: `C` on brings zh back even
        // though en is first and the saved choice no longer matches it.
        let tracks = [t("en-US", false), t("zh-CN", false), t("ai-zh", true)];
        let generation = 3;
        let shown = Some((generation, 1));
        let last = shown_on_part(shown, generation);
        assert_eq!(last, Some(1));
        assert_eq!(
            toggle_target(&tracks, &SubtitlePref::Off, None, last),
            Some(1)
        );
        assert_eq!(
            toggle_target(&tracks, &lang("ai-zh", true), None, last),
            Some(1)
        );
        // An out-of-range memory falls back to the normal rule.
        assert_eq!(
            toggle_target(&tracks, &lang("ai-zh", true), None, Some(9)),
            Some(2)
        );
    }

    #[test]
    fn new_part_forgets_the_last_shown_track() {
        // `reset` bumps the generation: the old part's memory no longer
        // applies, so `C` falls back to the saved choice / first track.
        let shown = Some((3, 1));
        assert_eq!(shown_on_part(shown, 4), None);
        assert_eq!(shown_on_part(None, 4), None);
        let tracks = [t("en-US", false), t("zh-CN", false)];
        let last = shown_on_part(shown, 4);
        assert_eq!(
            toggle_target(&tracks, &SubtitlePref::Off, None, last),
            Some(0)
        );
    }

    #[test]
    fn pref_and_labels() {
        let ai = SubtitleTrack::new("ai-zh", "中文（自动生成）", true, "//x");
        assert_eq!(pref_for(Some(&ai)), lang("ai-zh", true));
        assert_eq!(pref_for(None), SubtitlePref::Off);
        assert_eq!(track_label(&ai), "中文（AI）");
        let manual = SubtitleTrack::new("zh-CN", "中文（中国）", false, "//x");
        assert_eq!(track_label(&manual), "中文（中国）");
        let en = SubtitleTrack::new("ai-en", "English", true, "//x");
        assert_eq!(track_label(&en), "English（AI）");
    }

    #[test]
    fn settings_choices_add_the_remembered_other_language() {
        let base = settings_choices(&SubtitlePref::Off);
        let titles: Vec<&str> = base.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            titles,
            [
                "关闭",
                "中文",
                "中文（AI）",
                "英语",
                "英语（AI）",
                "日语",
                "日语（AI）"
            ]
        );
        assert_eq!(base[2].0, Some(("zh".into(), true)));
        let more = settings_choices(&lang("ko-KR", false));
        assert_eq!(more.len(), 9);
        assert_eq!(more[7].0, Some(("ko".into(), false)));
        assert_eq!(more[8].1, "ko（AI）");
        assert_eq!(settings_choices(&lang("ai-zh", true)).len(), 7);
    }

    #[test]
    fn srt_paths_are_unique_and_written_private() {
        let a = srt_path(7, "ai-zh");
        let b = srt_path(7, "ai-zh");
        assert_ne!(a, b);
        assert!(
            a.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("-7-ai_zh.srt")
        );
        let dir = std::env::temp_dir().join(format!("bilinux-sub-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("x.srt");
        write_srt(&path, "1\n").expect("write");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "1\n");
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::metadata(&path).expect("meta").mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drain_pending_waits_for_queued_removals_and_keeps_untracked_files() {
        let dir = std::env::temp_dir().join(format!(
            "bilinux-sub-drain-remove-{}-{}",
            std::process::id(),
            FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        // Best-effort cleanup of any leftover test directory.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let tracked = dir.join("sub-1.srt");
        let tracked_tmp = tracked.with_extension("srt.tmp");
        let untracked = dir.join("other-proc.srt");
        write_srt(&tracked, "1\n").expect("write tracked");
        std::fs::write(&tracked_tmp, "partial").expect("write tmp");
        write_srt(&untracked, "keep\n").expect("write untracked");

        let tracker = Arc::new(CleanupTracker::new());
        tracker.remove_later(vec![tracked.clone()]);
        tracker.drain_pending(Duration::from_secs(2));

        assert!(!tracked.exists(), "tracked .srt must be removed");
        assert!(!tracked_tmp.exists(), "tracked .srt.tmp must be removed");
        assert!(untracked.exists(), "untracked file must not be touched");
        // Best-effort temp directory cleanup at end of test.
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drain_pending_waits_for_in_flight_write_and_sweeps_without_continuation() {
        let dir = std::env::temp_dir().join(format!(
            "bilinux-sub-drain-write-{}-{}",
            std::process::id(),
            FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        // Best-effort cleanup of any leftover test directory.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let srt = dir.join("sub-inflight.srt");
        let stale_tmp_target = dir.join("sub-aborted.srt");
        let stale_tmp = stale_tmp_target.with_extension("srt.tmp");
        let untracked = dir.join("keep.srt");
        write_srt(&untracked, "keep\n").expect("write untracked");

        let tracker = Arc::new(CleanupTracker::new());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let guard = tracker.track_write(&srt);
        let srt_bg = srt.clone();
        let writer = crate::runtime::spawn_blocking(move || {
            let _guard = guard;
            // Test synchronization signal; receiver lives on the test thread.
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            write_srt(&srt_bg, "1\n00:00:00,000 --> 00:00:01,000\nhi\n").expect("write");
        });
        // Also simulate a tracked write that left a `.srt.tmp` behind.
        {
            let _guard = tracker.track_write(&stale_tmp_target);
            std::fs::write(&stale_tmp, "temp").expect("write stale tmp");
        }

        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("writer entered");
        // Release the write shortly after `drain_pending` starts waiting.
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            // Test synchronization signal; receiver may already have exited on failure.
            let _ = release_tx.send(());
        });

        // No GTK continuation calls `remove_later`: `drain_pending` must wait
        // for the in-flight write and then sweep both tracked paths.
        tracker.drain_pending(Duration::from_secs(2));
        releaser.join().expect("releaser");
        // Ensure blocking writer task settled cleanly before assertions.
        crate::runtime::handle()
            .block_on(writer)
            .expect("writer join");

        assert!(!srt.exists(), "in-flight .srt must be swept on exit");
        assert!(
            !srt.with_extension("srt.tmp").exists(),
            "in-flight .srt.tmp must not remain"
        );
        assert!(!stale_tmp.exists(), "tracked .srt.tmp must be swept");
        assert!(untracked.exists(), "untracked sibling must remain");

        // Exercise process-wide helper on an idle/clean state as well.
        drain_pending(Duration::from_millis(50));
        // Best-effort temp directory cleanup at end of test.
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "subtitles/p8_tests.rs"]
mod p8_tests;
