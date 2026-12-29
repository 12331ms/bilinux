//! Local search history (`config_dir()/search_history.json`): keywords
//! only, newest first, at most [`MAX_WORDS`]. A repeated word moves to the
//! front. A missing, unreadable or corrupt file reads as an empty history
//! and is left alone until the next write replaces it.
//!
//! The list itself is pure; [`save`] writes atomically (temp file +
//! `rename`) and is meant for the blocking pool, never the GTK main thread.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Most words kept; older ones drop off the end.
pub const MAX_WORDS: usize = 30;
const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchHistory {
    words: Vec<String>,
}

/// One user edit. Edits made while the file is still loading are kept
/// and replayed on top of the loaded list ([`Self::apply`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    Push(String),
    Remove(String),
    Clear,
}

#[derive(Serialize, Deserialize)]
struct FileFormat {
    version: u32,
    #[serde(default)]
    words: Vec<String>,
}

impl SearchHistory {
    /// Newest first.
    pub fn words(&self) -> &[String] {
        &self.words
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Record `word` (trimmed) at the front, removing an earlier copy and
    /// cutting the list to [`MAX_WORDS`]. Returns whether the list changed
    /// (an empty word, or the word already first, does not).
    pub fn push(&mut self, word: &str) -> bool {
        let word = word.trim();
        if word.is_empty() || self.words.first().is_some_and(|w| w == word) {
            return false;
        }
        self.words.retain(|w| w != word);
        self.words.insert(0, word.to_owned());
        self.words.truncate(MAX_WORDS);
        true
    }

    /// Remove `word`; returns whether it was there.
    pub fn remove(&mut self, word: &str) -> bool {
        let before = self.words.len();
        self.words.retain(|w| w != word);
        self.words.len() != before
    }

    /// Returns whether anything was removed.
    pub fn clear(&mut self) -> bool {
        let had = !self.words.is_empty();
        self.words.clear();
        had
    }

    /// Append an older snapshot after words entered since it was cleared.
    pub fn restore_older(&mut self, words: &[String]) {
        for word in words {
            if !self.words.contains(word) {
                self.words.push(word.clone());
            }
        }
        self.words.truncate(MAX_WORDS);
    }

    /// Apply one edit; returns whether the list changed.
    pub fn apply(&mut self, edit: &Edit) -> bool {
        match edit {
            Edit::Push(word) => self.push(word),
            Edit::Remove(word) => self.remove(word),
            Edit::Clear => self.clear(),
        }
    }

    /// Parse a file body; anything malformed → `None`. Words are trimmed,
    /// deduplicated (first wins) and capped like [`Self::push`] would.
    fn parse(raw: &str) -> Option<Self> {
        let file: FileFormat = serde_json::from_str(raw).ok()?;
        if file.version != VERSION {
            return None;
        }
        let mut words: Vec<String> = Vec::new();
        for word in file.words {
            let word = word.trim();
            if !word.is_empty() && !words.iter().any(|w| w == word) {
                words.push(word.to_owned());
            }
        }
        words.truncate(MAX_WORDS);
        Some(Self { words })
    }

    fn to_json(&self) -> Vec<u8> {
        let file = FileFormat {
            version: VERSION,
            words: self.words.clone(),
        };
        serde_json::to_vec(&file).unwrap_or_default()
    }
}

pub fn history_path() -> PathBuf {
    crate::config::config_dir().join("search_history.json")
}

/// Read the history (blocking pool, never the GTK main thread); missing / unreadable / corrupt → empty (logged
/// without the file content).
pub fn load(path: &Path) -> SearchHistory {
    match std::fs::read_to_string(path) {
        Ok(raw) => SearchHistory::parse(&raw).unwrap_or_else(|| {
            tracing::warn!("search history invalid; starting empty");
            SearchHistory::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SearchHistory::default(),
        Err(_) => {
            tracing::warn!("search history unreadable; starting empty");
            SearchHistory::default()
        }
    }
}

/// Process-wide snapshot numbers, so every saver (and every page) orders
/// against the same [`LAST_SAVED`].
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Number for the next snapshot; call on the main thread when the
/// snapshot is taken.
pub fn next_seq() -> u64 {
    NEXT_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Serialises concurrent saves and remembers the newest snapshot written,
/// so a slower, older snapshot never overwrites a newer one.
static LAST_SAVED: Mutex<u64> = Mutex::new(0);

/// Atomic write of snapshot number `seq` (callers number snapshots in
/// order): directory 0700, temp file `create_new` 0600, `sync_all`,
/// `rename`. A snapshot older than one already written is skipped.
pub fn save(path: &Path, history: &SearchHistory, seq: u64) -> std::io::Result<()> {
    let mut last = LAST_SAVED.lock().unwrap_or_else(|e| e.into_inner());
    if seq < *last {
        return Ok(());
    }
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty())
        && !dir.exists()
    {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&history.to_json())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    *last = seq;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bilinux-search-history-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn words(h: &SearchHistory) -> Vec<&str> {
        h.words().iter().map(String::as_str).collect()
    }

    #[test]
    fn restore_older_keeps_new_words_first_and_caps_duplicates() {
        let mut history = SearchHistory::default();
        history.push("新词");
        history.restore_older(&["旧词".into(), "新词".into(), "更早".into()]);
        assert_eq!(history.words(), &["新词", "旧词", "更早"]);
        history.restore_older(&(0..40).map(|i| format!("词{i}")).collect::<Vec<_>>());
        assert_eq!(history.words().len(), MAX_WORDS);
        assert_eq!(&history.words()[..3], &["新词", "旧词", "更早"]);
    }

    #[test]
    fn push_trims_moves_repeats_to_the_front_and_caps() {
        let mut h = SearchHistory::default();
        assert!(!h.push("   "), "empty word ignored");
        assert!(h.push(" 原神 "));
        assert!(h.push("影视飓风"));
        assert!(!h.push("影视飓风"), "already first");
        assert!(h.push("原神"));
        assert_eq!(words(&h), ["原神", "影视飓风"]);
        for i in 0..40 {
            h.push(&format!("词{i}"));
        }
        assert_eq!(h.words().len(), MAX_WORDS);
        assert_eq!(h.words()[0], "词39");
        assert_eq!(h.words()[MAX_WORDS - 1], "词10", "oldest dropped");
    }

    #[test]
    fn remove_and_clear() {
        let mut h = SearchHistory::default();
        h.push("a");
        h.push("b");
        assert!(h.remove("a"));
        assert!(!h.remove("a"));
        assert_eq!(words(&h), ["b"]);
        assert!(h.clear());
        assert!(!h.clear());
        assert!(h.is_empty());
    }

    #[test]
    fn save_load_round_trip_and_format() {
        let dir = tmp_dir();
        let path = dir.join("search_history.json");
        assert!(load(&path).is_empty(), "missing file is empty");
        let mut h = SearchHistory::default();
        h.push("b");
        h.push("a");
        let older = next_seq();
        save(&path, &h, next_seq()).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v, serde_json::json!({"version": 1, "words": ["a", "b"]}));
        assert_eq!(load(&path), h);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!path.with_extension("json.tmp").exists());
        // An older snapshot never overwrites a newer one.
        save(&path, &SearchHistory::default(), older).unwrap();
        assert_eq!(load(&path), h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edits_made_while_loading_replay_on_the_loaded_list() {
        let mut loaded = SearchHistory::default();
        for w in ["c", "b", "a"] {
            loaded.push(w);
        }
        let edits = [
            Edit::Push("x".into()),
            Edit::Push("b".into()),
            Edit::Remove("c".into()),
        ];
        let changed = edits.iter().fold(false, |acc, e| loaded.apply(e) | acc);
        assert!(changed);
        assert_eq!(words(&loaded), ["b", "x", "a"]);
        assert!(loaded.apply(&Edit::Clear));
        assert!(!loaded.apply(&Edit::Remove("b".into())));
    }

    #[test]
    fn corrupt_file_reads_empty_and_is_kept() {
        let dir = tmp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("search_history.json");
        for body in [
            "{not json",
            "[]",
            r#"{"version":2,"words":["a"]}"#,
            r#"{"words":["a"]}"#,
        ] {
            std::fs::write(&path, body).unwrap();
            assert!(load(&path).is_empty(), "{body}");
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                body,
                "not rewritten"
            );
        }
        // Duplicates / blanks in a hand-edited file are cleaned on read.
        std::fs::write(&path, r#"{"version":1,"words":[" a ","a","","b"]}"#).unwrap();
        assert_eq!(words(&load(&path)), ["a", "b"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
