//! Guest mode flag (`guest.json`): while enabled the app behaves exactly as
//! logged out, but the keyring session is kept so leaving guest mode
//! restores it without a QR login. Only the boolean flag is stored, never
//! credentials.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestState {
    #[serde(default)]
    pub enabled: bool,
}

pub fn path() -> PathBuf {
    crate::config::config_dir().join("guest.json")
}

/// Successful identity transitions this run. The shell's startup boot compares
/// it before and after so a boot that raced a switch does not report a
/// stale login state.
static SWITCHES: AtomicU64 = AtomicU64::new(0);

pub fn switches() -> u64 {
    SWITCHES.load(Ordering::SeqCst)
}

/// [`save`] at the default path, then count the switch.
pub fn store(state: &GuestState) -> std::io::Result<()> {
    save(&path(), state)?;
    identity_changed();
    Ok(())
}

/// Invalidate a pending startup restore without changing the guest flag.
pub fn identity_changed() {
    SWITCHES.fetch_add(1, Ordering::SeqCst);
}

/// The flag at the default path.
pub fn current() -> GuestState {
    load(&path())
}

/// Missing file → not in guest mode. Unreadable or invalid file → fail closed
/// (stay in guest mode) so a corrupted flag never silently re-enables a stored
/// keyring session.
pub fn load(path: &Path) -> GuestState {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<GuestState>(&raw) {
            Ok(state) => state,
            Err(_) => {
                tracing::warn!("guest mode file invalid; staying in guest mode");
                GuestState { enabled: true }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => GuestState::default(),
        Err(_) => {
            tracing::warn!("guest mode file unreadable; staying in guest mode");
            GuestState { enabled: true }
        }
    }
}

/// Atomic write via [`crate::config::write_atomic_private`].
pub fn save(path: &Path, state: &GuestState) -> std::io::Result<()> {
    let body = serde_json::to_vec(state).map_err(std::io::Error::other)?;
    crate::config::write_atomic_private(path, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("bilinux-guest-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("guest.json");
        (dir, path)
    }

    #[test]
    fn missing_is_not_guest_while_bad_file_fails_closed() {
        let (dir, path) = temp_path("bad");
        assert_eq!(load(&path), GuestState::default(), "missing file");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(&path, "not json").expect("write");
        assert_eq!(load(&path), GuestState { enabled: true }, "bad json");
        std::fs::write(&path, "[1, 2]").expect("write");
        assert_eq!(load(&path), GuestState { enabled: true }, "not an object");
        std::fs::write(&path, "{}").expect("write");
        assert_eq!(load(&path), GuestState::default(), "empty object");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_round_trip() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, path) = temp_path("round");
        let on = GuestState { enabled: true };
        save(&path, &on).expect("save");
        assert_eq!(load(&path), on);
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Legacy files carrying `uname` continue to deserialize cleanly.
        std::fs::write(&path, r#"{"enabled":true,"uname":"旧昵称"}"#).expect("legacy");
        assert_eq!(load(&path), GuestState { enabled: true });
        save(&path, &GuestState::default()).expect("save off");
        assert_eq!(load(&path), GuestState::default());
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
