//! Playback window wrapper around [`crate::pages::player::PlayerPage`].
//!
//! Window-level only: key controller, Unix signals, exit watchdog, paint
//! counter. The page owns video, OSD, danmaku, and VOD events.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use player::Player;

use crate::Args;
use crate::cover_cache::CoverCache;
use crate::layout_config::LayoutStore;
use crate::live::LiveSession;
use crate::mpris::{MprisService, Track};
use crate::pages::live::{LiveOpen, LivePage};
use crate::pages::player::{PageOptions, PageSource, PlayerPage};
use crate::stats::Stats;

pub use crate::pages::player::VodBind;

pub fn build(
    app: &adw::Application,
    player: &Arc<Player>,
    args: &Args,
    stats: &Arc<Stats>,
    vod: Option<(VodBind, Track)>,
    exit_on_close: bool,
) -> adw::ApplicationWindow {
    let (vod, track) = vod.unzip();
    let title = playback_title(args, vod.as_ref());
    let track = track.unwrap_or_else(|| {
        Track::file(
            if args
                .uri
                .as_deref()
                .is_some_and(|s| s.contains("://") || s.starts_with("//"))
            {
                "bilinux"
            } else {
                &title
            },
        )
    });
    let page = PlayerPage::new(
        Arc::clone(player),
        args,
        stats,
        vod.map_or(PageSource::File, PageSource::Vod),
        PageOptions {
            show_back: false,
            has_external_header: false,
            title,
            on_back: None,
            owner_row: None,
            toasts: None,
        },
    );
    page.add_aspect_menu(crate::playback_mode::VideoAspectMode::Auto, false);

    let window = new_window(app);
    window.set_content(Some(page.widget()));
    let teardown = {
        let page = Rc::clone(&page);
        move || page.teardown()
    };
    finish(&window, page, track, stats, exit_on_close, teardown);
    window
}

/// CLI live room window: the live page (the `layout.json` live tree) as
/// the only page of a navigation view inside a toast overlay, with the
/// same window-level wiring as [`build`]. No space page: the streamer
/// avatar is not clickable.
pub fn build_live(
    app: &adw::Application,
    player: &Arc<Player>,
    args: &Args,
    stats: &Arc<Stats>,
    session: LiveSession,
    exit_on_close: bool,
) -> adw::ApplicationWindow {
    let window = new_window(app);
    let track = Track::live(&session);
    let (store, source) = LayoutStore::load();
    let cache = CoverCache::new(session.client());
    let toasts = adw::ToastOverlay::new();
    let live = LivePage::new(LiveOpen {
        player: Arc::clone(player),
        session,
        args: args.clone(),
        stats: Arc::clone(stats),
        show_back: false,
        on_back: None,
        persist_settings: false,
        independent_window_controls: true,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: window.clone(),
        toasts: toasts.clone(),
        cache,
        open_space: None,
        store: Rc::new(store),
        autosave: source.allows_autosave(),
        on_title_changed: None,
    });
    let nav = adw::NavigationView::new();
    nav.add(live.nav_page());
    toasts.set_child(Some(&nav));
    window.set_content(Some(&toasts));
    let page = Rc::clone(live.player_page());
    // Live page parts first, then its player page (`LivePage::teardown`).
    finish(&window, page, track, stats, exit_on_close, move || {
        live.teardown()
    });
    window
}

fn new_window(app: &adw::Application) -> adw::ApplicationWindow {
    adw::ApplicationWindow::builder()
        .application(app)
        .title("bilinux")
        .default_width(1280)
        .default_height(720)
        .build()
}

/// Window-level wiring shared by the playback windows: key forwarding,
/// signals, exit watchdog, paint counter; `teardown` runs on destroy.
fn finish(
    window: &adw::ApplicationWindow,
    page: Rc<PlayerPage>,
    track: Track,
    stats: &Arc<Stats>,
    exit_on_close: bool,
    teardown: impl Fn() + 'static,
) {
    let weak = window.downgrade();
    let service = RefCell::new(Some(MprisService::attach(
        window,
        &page,
        track,
        move || {
            if let Some(window) = weak.upgrade() {
                window.close();
            }
        },
    )));
    let capture_keys = gtk4::EventControllerKey::new();
    capture_keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let page = Rc::clone(&page);
        capture_keys.connect_key_pressed(move |_, key, _, mods| page.on_capture_key(key, mods));
    }
    {
        let page = Rc::clone(&page);
        capture_keys.connect_key_released(move |_, key, _, mods| page.on_key_released(key, mods));
    }
    window.add_controller(capture_keys);
    let keys = gtk4::EventControllerKey::new();
    {
        let page = Rc::clone(&page);
        keys.connect_key_pressed(move |_, key, _, mods| page.on_key(key, mods));
    }
    window.add_controller(keys);

    // Main-loop sources owned by this window; removed when it is destroyed
    // so that nothing keeps the player alive past the window.
    let mut sources = Vec::new();

    if exit_on_close {
        // SIGUSR1 toggles pause too (used by the acceptance script).
        // Does not show the OSD: E8 measures pause with the bar hidden.
        let page = Rc::clone(&page);
        sources.push(glib_unix::unix_signal_add_local(libc::SIGUSR1, move || {
            page.toggle_pause();
            glib::ControlFlow::Continue
        }));

        // SIGTERM / SIGINT close the window like the close button, so teardown
        // runs in order (render thread, then mpv) instead of the process dying
        // with the GPU work in flight. The close-request watchdog bounds it.
        for signal in [libc::SIGTERM, libc::SIGINT] {
            let window = window.downgrade();
            sources.push(glib_unix::unix_signal_add_local(signal, move || {
                tracing::info!(signal, "termination signal; closing window");
                if let Some(window) = window.upgrade() {
                    window.close();
                }
                glib::ControlFlow::Continue
            }));
        }

        window.connect_close_request(|_| {
            start_exit_watchdog();
            glib::Propagation::Proceed
        });
    }

    if stats.enabled() {
        let stats_for_paint = Arc::clone(stats);
        window.connect_realize(move |w| stats_for_paint.attach_paint_counter(w));
    }

    let sources = RefCell::new(sources);
    window.connect_destroy(move |_| {
        service.take();
        teardown();
        for id in sources.borrow_mut().drain(..) {
            id.remove();
        }
    });
}

fn playback_title(args: &Args, vod: Option<&VodBind>) -> String {
    if let Some(vod) = vod {
        return vod.session.borrow().title().to_owned();
    }
    let Some(uri) = args.uri.as_deref() else {
        return String::new();
    };
    Path::new(uri)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(uri)
        .to_owned()
}

/// Upper bound for teardown after the window is closed. Measured normal
/// teardown is ~0.1 s (render thread) plus mpv's own shutdown.
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);

/// Exits the process if teardown hangs (e.g. a driver call that never
/// returns), so closing or `kill` never leaves a stuck process. A plain
/// thread: the main loop is exactly what might be blocked.
pub(crate) fn start_exit_watchdog() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("exit-watchdog".to_owned())
        .spawn(|| {
            std::thread::sleep(EXIT_TIMEOUT);
            tracing::error!(
                timeout_s = EXIT_TIMEOUT.as_secs(),
                "teardown did not finish; exiting without cleanup"
            );
            // _exit, not process::exit: atexit handlers (libmpv, the GL
            // driver) may need the very locks the stuck thread holds.
            // SAFETY: _exit is async-signal-safe and never returns.
            unsafe { libc::_exit(1) }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "cannot start exit watchdog");
    }
}
