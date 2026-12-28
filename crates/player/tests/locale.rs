//! libmpv refuses to start under a non-C `LC_NUMERIC` ("Non-C locale
//! detected"). GTK sets `LC_ALL` from the environment during init, so an app
//! that creates a `Player` after GTK is up must first pin `LC_NUMERIC` back to
//! `C`. This lives in its own test binary because the locale is process-wide.

use player::{Player, PlayerOptions};

fn headless() -> PlayerOptions {
    PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
        ..Default::default()
    }
}

#[test]
fn player_needs_c_numeric_locale() {
    // SAFETY: static NUL-terminated strings; no other thread in this test
    // binary reads the locale while it changes.
    let set = unsafe { libc::setlocale(libc::LC_ALL, c"zh_CN.UTF-8".as_ptr()) };
    if set.is_null() {
        // SAFETY: as above.
        let fallback = unsafe { libc::setlocale(libc::LC_ALL, c"en_US.UTF-8".as_ptr()) };
        if fallback.is_null() {
            eprintln!("no non-C locale installed; skipping");
            return;
        }
    }
    assert!(
        Player::new(&headless()).is_err(),
        "libmpv accepted a non-C LC_NUMERIC; the app-side pin may be unnecessary"
    );

    // SAFETY: as above.
    let pinned = unsafe { libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr()) };
    assert!(!pinned.is_null());
    Player::new(&headless()).expect("Player::new after pinning LC_NUMERIC=C");
}
