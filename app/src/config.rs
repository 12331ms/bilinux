//! Shared config directory. `BILINUX_CONFIG_DIR` replaces the whole
//! `…/bilinux` directory so acceptance can isolate settings without
//! changing `XDG_CONFIG_HOME` (GTK / fontconfig would follow that).

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gtk4::glib;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn config_dir() -> PathBuf {
    match std::env::var_os("BILINUX_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => glib::user_config_dir().join("bilinux"),
    }
}

/// Atomically writes `body` to `path` with private permissions (directory
/// `0700`, file `0600`). Each call uses a unique, exclusively created temp
/// file in the destination directory so concurrent writers never collide.
pub fn write_atomic_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let pid = std::process::id();
    let mut attempt = 0u32;
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{name}.{pid}.{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        file.write_all(body)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_atomic_writes_never_corrupt_or_leak_tmp() {
        let dir =
            std::env::temp_dir().join(format!("bilinux-config-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("settings.json");

        std::thread::scope(|scope| {
            for i in 0..8 {
                let target = target.clone();
                scope.spawn(move || {
                    for j in 0..20 {
                        let payload = format!(r#"{{"writer":{i},"seq":{j}}}"#);
                        write_atomic_private(&target, payload.as_bytes()).expect("atomic write");
                    }
                });
            }
        });

        let final_body = std::fs::read_to_string(&target).expect("read final");
        let parsed: serde_json::Value = serde_json::from_str(&final_body).expect("valid json");
        assert!(parsed.get("writer").is_some() && parsed.get("seq").is_some());
        let mode = std::fs::metadata(&target)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let leftover: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "leftover tmp files: {leftover:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
