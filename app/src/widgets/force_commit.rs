//! Runtime use of GTK 4.18's `gdk_wayland_surface_force_next_commit`.
//!
//! The workspace builds against GTK 4.14, so the symbol cannot be linked
//! (the crates' `v4_18` feature would make loading fail on an older GTK).
//! It is looked up once in the already loaded process image
//! (`dlopen(NULL)`); a GTK older than 4.18, a missing symbol or
//! `BILINUX_FORCE_COMMIT=0` select the caller's fallback instead.

use std::cell::OnceCell;

use gtk4::{gdk, glib::translate::ToGlibPtr, prelude::*};

type ForceNextCommit = unsafe extern "C" fn(*mut gdk::ffi::GdkSurface);

const SYMBOL: &[u8] = b"gdk_wayland_surface_force_next_commit\0";

/// How the toplevel is made to commit pending subsurface state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    /// The GTK 4.18 call is usable (if the symbol is found).
    ForceNextCommit,
    /// Damage something for one frame; `forced` = chosen by the env var.
    Damage { forced: bool },
}

/// The method before the symbol lookup: `env` is `BILINUX_FORCE_COMMIT`,
/// `(major, minor)` the runtime GTK version.
pub(crate) fn choose(env: Option<&str>, major: u32, minor: u32) -> Method {
    if env == Some("0") {
        Method::Damage { forced: true }
    } else if major > 4 || (major == 4 && minor >= 18) {
        Method::ForceNextCommit
    } else {
        Method::Damage { forced: false }
    }
}

thread_local! {
    // Main thread only (GTK); looked up once per process.
    static FN: OnceCell<Option<ForceNextCommit>> = const { OnceCell::new() };
}

fn lookup() -> Option<ForceNextCommit> {
    let env = std::env::var("BILINUX_FORCE_COMMIT").ok();
    let (major, minor) = (gtk4::major_version(), gtk4::minor_version());
    let f = match choose(env.as_deref(), major, minor) {
        Method::ForceNextCommit => {
            let lib = libloading::os::unix::Library::this();
            // SAFETY: the type matches the GTK 4.18 declaration
            // `void gdk_wayland_surface_force_next_commit (GdkSurface *)`.
            // libgtk-4 is a load-time dependency of this executable and is
            // never unloaded, so the copied function pointer outlives `lib`
            // (dropping a `dlopen(NULL)` handle unloads nothing).
            unsafe { lib.get::<ForceNextCommit>(SYMBOL) }
                .ok()
                .map(|s| *s)
        }
        Method::Damage { .. } => None,
    };
    match (f.is_some(), env.as_deref()) {
        (true, _) => tracing::info!(
            gtk = %format_args!("{major}.{minor}"),
            "danmaku stacking commit: force_next_commit"
        ),
        (false, Some("0")) => tracing::info!(
            gtk = %format_args!("{major}.{minor}"),
            "danmaku stacking commit: place_flip (forced by BILINUX_FORCE_COMMIT=0)"
        ),
        (false, _) => tracing::info!(
            gtk = %format_args!("{major}.{minor}"),
            "danmaku stacking commit: place_flip (GTK < 4.18 or symbol missing)"
        ),
    }
    f
}

/// Makes `surface`'s next frame commit even without damage. False when the
/// GTK call is unavailable or `surface` is not a Wayland surface; the
/// caller then forces the commit another way.
pub(crate) fn force_next_commit(surface: &gdk::Surface) -> bool {
    let Some(f) = FN.with(|c| *c.get_or_init(lookup)) else {
        return false;
    };
    if !surface.is::<gdk4_wayland::WaylandSurface>() {
        return false;
    }
    let ptr: *mut gdk::ffi::GdkSurface = surface.to_glib_none().0;
    // SAFETY: `ptr` is a live GdkWaylandSurface borrowed from `surface`,
    // which stays alive across the call; the function only sets a flag on
    // it, on the main thread that owns it.
    unsafe { f(ptr) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_zero_forces_damage() {
        assert_eq!(choose(Some("0"), 4, 24), Method::Damage { forced: true });
    }

    #[test]
    fn other_env_values_choose_automatically() {
        assert_eq!(choose(Some("1"), 4, 24), Method::ForceNextCommit);
        assert_eq!(choose(Some(""), 4, 18), Method::ForceNextCommit);
        assert_eq!(choose(None, 4, 18), Method::ForceNextCommit);
    }

    #[test]
    fn gtk_older_than_4_18_uses_damage() {
        assert_eq!(choose(None, 4, 17), Method::Damage { forced: false });
        assert_eq!(choose(None, 4, 14), Method::Damage { forced: false });
        assert_eq!(choose(None, 5, 0), Method::ForceNextCommit);
    }
}
