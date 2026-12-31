//! Event/transaction mechanism checks: local mocks/PCM, no GTK or video decoding.

use super::*;
use crate::vod::page_tests::{invalid_load_title, mock, pgc};
use crate::vod::playback::tests::{LocalMock, full_body, run, season_body};
use crate::vod::playback::{Commit, RequestKind, fetch_playback};
use bili_api::Preference;

#[test]
fn osd_css_has_no_animation_and_opaque_knob() {
    assert!(CSS.contains("--osd-knob: #ffffff"));
    assert!(CSS.contains("background-color: var(--osd-knob)"));
    assert!(CSS.contains("box-shadow: 0 1px 3px rgb(0 0 0 / 0.45)"));
    assert!(CSS.contains("--osd-popover-bg: rgb(0 0 0 / 0.80)"));
    assert!(!CSS.contains("--osd-bg"));
    assert!(CSS.contains(".bilinux-osd.bilinux-osd-bottom"));
    assert!(CSS.contains(".bilinux-osd.bilinux-osd-top"));
    assert!(CSS.contains("linear-gradient(to top,"));
    assert!(CSS.contains("linear-gradient(to bottom,"));
    assert!(CSS.contains("text-shadow: 0 1px 2px rgb(0 0 0 / 0.72)"));
    assert!(CSS.contains("-gtk-icon-shadow: 0 1px 2px rgb(0 0 0 / 0.72)"));
    assert!(CSS.contains("text-shadow: none;"));
    assert!(CSS.contains("-gtk-icon-shadow: none;"));
    assert!(CSS.contains("popover.bilinux-osd-popover"));
    assert!(!CSS.contains("bilinux-osd-paused"));
    assert!(CSS.contains(
        ".bilinux-osd menubutton.bilinux-osd-val > button {\n  min-height: 32px; padding: 0 10px; background-color: transparent;\n}"
    ));
    assert!(CSS.contains(".bilinux-osd-bottom.bilinux-osd-fullscreen"));
    assert!(CSS.contains(".bilinux-osd-top.bilinux-osd-fullscreen"));
    assert!(CSS.contains("min-width: 42px; min-height: 42px;"));
    assert!(CSS.contains("-gtk-icon-size: 20px;"));
    assert!(CSS.contains("min-height: 34px;"));
    assert!(!CSS.contains("@keyframes"));
    for line in CSS.lines() {
        if line.contains("transition:") || line.contains("animation:") {
            assert!(line.contains("none"), "OSD must switch instantaneously");
        }
    }
}

#[test]
#[ignore = "needs Xvfb; deep/light x three palettes, no media or network"]
fn osd_top_single_row_and_six_palette_css_checks() {
    gtk4::test_synced(|| {
        use crate::appearance::{PaletteMode, UiStyle};
        adw::init().expect("adw");
        crate::theme::install();
        let display = gdk::Display::default().expect("display");
        let errors = Rc::new(RefCell::new(Vec::new()));
        let provider = gtk4::CssProvider::new();
        {
            let errors = errors.clone();
            provider.connect_parsing_error(move |_, _, error| {
                errors.borrow_mut().push(error.to_string());
            });
        }
        provider.load_from_string(CSS);
        assert!(errors.borrow().is_empty(), "{:?}", errors.borrow());
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            crate::theme::APP_STYLE_PRIORITY,
        );
        let user = gtk4::CssProvider::new();
        user.load_from_string("label { color: #1f1b19; }");
        gtk4::style_context_add_provider_for_display(
            &display,
            &user,
            gtk4::STYLE_PROVIDER_PRIORITY_USER,
        );
        let owner = OwnerRow {
            owner: Some(OwnerRef {
                mid: 1,
                name: "测试 UP".into(),
                face: String::new(),
            }),
            cache: CoverCache::new(
                bili_api::Client::new(bili_api::ClientConfig::default()).expect("client"),
            ),
            open: Rc::new(|_, _| {}),
        };
        let quality = gtk4::Label::builder()
            .label("试看 · 480P")
            .css_classes(["bilinux-osd-dim"])
            .build();
        let (chrome, title, owner) = build_top_chrome(true, "测试视频标题", Some(&owner), &quality);
        assert_eq!(chrome.top.orientation(), gtk4::Orientation::Horizontal);
        assert_eq!(chrome.top.spacing(), 4);
        assert_eq!(title.ellipsize(), pango::EllipsizeMode::End);
        assert!(title.hexpands());
        let owner = owner.expect("owner");
        assert!(owner.widget.is::<gtk4::Button>());
        assert_eq!(owner.avatar.size(), 24);
        assert_eq!(chrome.quality_label.label().as_str(), "试看 · 480P");
        assert_eq!(
            chrome.status_box.first_child(),
            chrome.status_box.last_child()
        );
        assert!(!chrome.status_box.can_target());
        let bottom = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .halign(gtk4::Align::Fill)
            .valign(gtk4::Align::End)
            .css_classes(["osd", "bilinux-osd", "bilinux-osd-bottom"])
            .build();
        let bottom_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .height_request(32)
            .build();
        let popover_label = gtk4::Label::new(Some("1080P"));
        let popover = gtk4::Popover::builder()
            .child(&popover_label)
            .has_arrow(false)
            .css_classes(["bilinux-osd-popover"])
            .build();
        let menu_btn = gtk4::MenuButton::builder()
            .popover(&popover)
            .css_classes(["bilinux-osd-icon"])
            .build();
        bottom_row.append(&menu_btn);
        bottom.append(&bottom_row);
        let root = gtk4::Overlay::new();
        let bg = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.set_child(Some(&bg));
        root.add_overlay(&chrome.top);
        root.add_overlay(&bottom);
        let window = gtk4::Window::builder()
            .child(&root)
            .default_width(1280)
            .default_height(240)
            .build();
        crate::app_window::reset_stale_focus_chain(&window);
        chrome.top.set_visible(true);
        bottom.set_visible(true);
        window.present();
        let pump = || {
            while glib::MainContext::default().iteration(false) {}
        };
        let wait_measure = |widget: &gtk4::Box, expected: i32| {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while widget.measure(gtk4::Orientation::Vertical, -1).0 != expected
                && std::time::Instant::now() < deadline
            {
                pump();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(widget.measure(gtk4::Orientation::Vertical, -1).0, expected);
        };
        pump();
        for scheme in [adw::ColorScheme::ForceLight, adw::ColorScheme::ForceDark] {
            adw::StyleManager::default().set_color_scheme(scheme);
            for (style, palette) in [
                (UiStyle::Bilinux, PaletteMode::Design),
                (UiStyle::Bilinux, PaletteMode::System),
                (UiStyle::System, PaletteMode::System),
            ] {
                crate::theme::apply_appearance(style, palette);
                provider.load_from_string(CSS);
                pump();
                assert!(
                    errors.borrow().is_empty(),
                    "{scheme:?}/{style:?}/{palette:?}: {:?}",
                    errors.borrow()
                );
                let title_color = title.color();
                let quality_color = quality.color();
                let pop_color = popover_label.color();
                assert!(
                    (title_color.alpha() - 0.9).abs() < 0.02,
                    "OSD title is immune to user label CSS"
                );
                assert!(
                    (quality_color.alpha() - 0.55).abs() < 0.02,
                    "OSD dim stays readable"
                );
                assert!(
                    (pop_color.alpha() - 0.9).abs() < 0.02,
                    "OSD popover label stays readable and immune to user label CSS"
                );
                // Edge-to-edge gradient scrims: 32px content box + 8px/24px
                // padding = 64px vertical measure with 0 outer margin.
                assert_eq!(chrome.top.height(), 32, "one 32px row, no second owner row");
                assert_eq!(chrome.top.measure(gtk4::Orientation::Vertical, -1).0, 64);
                assert_eq!(bottom.measure(gtk4::Orientation::Vertical, -1).0, 64);
                // Fullscreen scaling increases touch targets and scrim padding
                // instantaneously without leaking into popovers.
                chrome.top.add_css_class("bilinux-osd-fullscreen");
                bottom.add_css_class("bilinux-osd-fullscreen");
                wait_measure(&chrome.top, 88);
                wait_measure(&bottom, 88);
                assert!(
                    (popover_label.color().alpha() - 0.9).abs() < 0.02,
                    "fullscreen bar class must not distort popover label"
                );
                chrome.top.remove_css_class("bilinux-osd-fullscreen");
                bottom.remove_css_class("bilinux-osd-fullscreen");
                wait_measure(&chrome.top, 64);
                wait_measure(&bottom, 64);
            }
        }
        window.destroy();
        pump();
        gtk4::style_context_remove_provider_for_display(&display, &provider);
        gtk4::style_context_remove_provider_for_display(&display, &user);
        crate::theme::apply_appearance(UiStyle::Bilinux, PaletteMode::Design);
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    });
}

#[test]
fn pgc_current_file_loaded_alone_clears_the_unplayed_refresh_budget() {
    let mut body = full_body();
    for kind in ["video", "audio"] {
        for item in body["result"]["video_info"]["dash"][kind]
            .as_array_mut()
            .expect("dash items")
        {
            item["backupUrl"] = serde_json::json!([]);
            item["backup_url"] = serde_json::json!([]);
        }
    }
    let server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season_body()]),
        ("/pgc/player/web/v2/playurl", vec![body]),
    ]);
    for current in [false, true] {
        let mut prepared = pgc(&server, None);
        prepared.session.note_load(11);
        let ticket = prepared
            .session
            .begin_request(RequestKind::Refresh, Preference::default());
        let result = run(fetch_playback(
            &prepared.session.client(),
            &ticket.identity,
            &ticket.pref,
        ));
        assert_eq!(
            prepared.session.commit(&ticket, result, Some(0.0)),
            Commit::Applied
        );
        prepared.session.note_load(22);
        let session = RefCell::new(prepared.session);
        let progress = ProgressHooks::default();
        assert!(
            !session.borrow().is_loaded(),
            "loadfile receipt is not playback"
        );
        let entry = if current { 22 } else { 11 };
        on_vod_file_loaded(&session, &progress, Some(entry));
        assert_eq!(progress.loaded.get(), current);
        assert_eq!(session.borrow().is_loaded(), current);
        let retry = session.borrow_mut().bump_after_error();
        if current {
            assert!(matches!(retry, Retry::NeedRefresh));
        } else {
            assert!(
                matches!(retry, Retry::GiveUp(_)),
                "late FileLoaded cannot buy another refresh"
            );
        }
    }
}

#[test]
fn pgc_file_loaded_unknown_and_old_ids_never_reset_refresh_budget() {
    let server = mock();
    let mut prepared = pgc(&server, None);
    let ticket = prepared
        .session
        .begin_request(RequestKind::Refresh, Preference::default());
    let selection = run(fetch_playback(
        &prepared.session.client(),
        &ticket.identity,
        &ticket.pref,
    ))
    .expect("selection");
    for entry in [None, Some(11), Some(0), Some(-1)] {
        let mut prepared = pgc(&server, None);
        prepared.session.note_load(11);
        let ticket = prepared
            .session
            .begin_request(RequestKind::Refresh, Preference::default());
        assert_eq!(
            prepared
                .session
                .commit(&ticket, Ok(selection.clone()), Some(0.0)),
            Commit::Applied
        );
        prepared.session.note_load(22);
        let session = RefCell::new(prepared.session);
        let progress = ProgressHooks::default();
        assert!(!session.borrow().loaded_is_current(entry));
        on_vod_file_loaded(&session, &progress, entry);
        assert!(!session.borrow().is_loaded());
        assert!(!progress.loaded.get());
        // Exhaust actual candidates, then the unplayed refresh cannot recur.
        loop {
            match session.borrow_mut().bump_after_error() {
                Retry::NextUrl => {}
                Retry::GiveUp(_) => break,
                Retry::NeedRefresh => panic!("unknown/old FileLoaded bought a refresh"),
            }
        }
    }
}

#[test]
fn pgc_sync_load_error_enters_failed_state_drops_callbacks_and_never_reactivates() {
    let server = mock();
    let mut prepared = pgc(&server, Some(1.0));
    invalid_load_title(&mut prepared);
    let session = RefCell::new(prepared.session);
    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
        ..Default::default()
    })
    .expect("headless player, no media");
    player.set_pause(true).expect("pause");
    player.set("speed", 1.5f64).expect("speed");
    let path = std::env::temp_dir().join(format!("bilinux-p6-review-{}.wav", std::process::id()));
    crate::vod::page_tests::silent_wav(&path);
    let (tx, rx) = std::sync::mpsc::channel();
    player
        .subscribe_events(move |event| {
            // The test receiver stays alive until the assertions below.
            let _ = tx.send(event);
        })
        .expect("local events");
    let old_entry = player
        .load_stream(&player::StreamSource {
            video_url: path.to_str().expect("local path").into(),
            audio_url: None,
            title: "old local PCM".into(),
            start: None,
            user_agent: "fixture".into(),
            referrer: String::new(),
            extra_opts: None,
        })
        .expect("old load accepted");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let old_loaded = loop {
        if let PlayerEvent::FileLoaded { playlist_entry_id } = rx
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .expect("old FileLoaded")
        {
            assert_eq!(playlist_entry_id, Some(old_entry));
            break playlist_entry_id;
        }
    };
    let progress = ProgressHooks::default();
    let called = Rc::new(Cell::new(0));
    let count = called.clone();
    *progress.on_loaded.borrow_mut() = Some(Box::new(move || count.set(count.get() + 1)));
    assert!(load_vod_stream(&player, &session, &progress).is_err());
    assert_eq!(
        player
            .get::<i64>("playlist-count")
            .expect("stopped playlist"),
        0,
        "sync error must actually stop the previously loaded source"
    );
    assert!(session.borrow().is_failed());
    assert!(session.borrow().playback_source().is_err());
    assert!(!session.borrow().is_current_entry(11));
    assert!(session.borrow().status_text().contains("播放失败"));
    assert!(progress.on_loaded.borrow().is_none());
    on_vod_file_loaded(&session, &progress, old_loaded);
    assert!(!session.borrow().is_loaded());
    assert!(!progress.loaded.get());
    assert_eq!(called.get(), 0);
    assert_eq!(player.get::<f64>("speed").expect("speed retained"), 1.5);
    assert!(player.get::<bool>("pause").expect("pause retained"));
    assert!(matches!(
        session.borrow_mut().bump_after_error(),
        Retry::GiveUp(_)
    ));
    server.assert_pgc_only(1);
    std::fs::remove_file(path).expect("remove local PCM");
}

#[test]
fn pgc_old_loaded_callback_cannot_run_on_a_replaced_or_failed_session() {
    let server = mock();
    let prepared = pgc(&server, None);
    let session = RefCell::new(prepared.session);
    let progress = ProgressHooks::default();
    session.borrow_mut().note_load(1);
    session.borrow_mut().note_load(2);
    let called = Rc::new(Cell::new(false));
    let seen = called.clone();
    *progress.on_loaded.borrow_mut() = Some(Box::new(move || seen.set(true)));
    on_vod_file_loaded(&session, &progress, Some(1));
    assert!(!called.get());
    on_vod_file_loaded(&session, &progress, Some(2));
    assert!(called.get());
    assert!(session.borrow().is_loaded());
    assert!(progress.on_loaded.borrow().is_none());
}

#[test]
fn pgc_native_delayed_a_b_notifications_cannot_ready_reopened_c_with_same_cid() {
    use bili_api::pgc::{PgcId, PgcRef};
    use std::time::Instant;

    let mut season = season_body();
    season["result"]["episodes"][1]["cid"] = serde_json::json!(5001);
    let mut second_body = full_body();
    second_body["result"]["play_view_business_info"]["episode_info"] =
        serde_json::json!({"ep_id":3002,"aid":4002,"bvid":"BV1xx411c7mD","cid":5001});
    let server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season]),
        ("/pgc/player/web/v2/playurl", vec![full_body(), second_body]),
    ]);
    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![
            ("vo".into(), "null".into()),
            ("ao".into(), "null".into()),
            ("config".into(), "no".into()),
            ("load-scripts".into(), "no".into()),
            ("video".into(), "no".into()),
            ("audio-display".into(), "no".into()),
        ],
        ..Default::default()
    })
    .expect("audio-only player");
    player.set_pause(true).expect("pause");
    player.set("speed", 1.5f64).expect("speed");
    let path = std::env::temp_dir().join(format!("bilinux-p7-app-{}.wav", std::process::id()));
    crate::vod::page_tests::silent_wav(&path);
    let source = player::StreamSource {
        video_url: path.to_str().expect("local path").into(),
        audio_url: None,
        title: "local identity lifecycle".into(),
        start: None,
        user_agent: "fixture".into(),
        referrer: String::new(),
        extra_opts: None,
    };
    let (tx, rx) = async_channel::unbounded();
    let (witness, native) = std::sync::mpsc::channel();
    player
        .subscribe_events(move |event| {
            // Both receivers live until the assertions; the first is deliberately
            // not consumed until C. The witness only bounds native completion.
            let _ = tx.send_blocking(event);
            let _ = witness.send(event);
        })
        .expect("production weak event reader");
    let progress = ProgressHooks::default();
    let mut current = None;
    let mut entries = Vec::new();
    for (index, ep) in [3001, 3002, 3002].into_iter().enumerate() {
        let mut prepared = run(vod::prepare_pgc_page(
            server.client(),
            &PgcRef {
                id: PgcId::Episode(ep),
                start: None,
            },
            Preference::default(),
            true,
            false,
        ))
        .expect("same-cid/different-ep or reopened session");
        assert_eq!(prepared.session.cid(), 5001);
        assert!(
            !prepared.session.loaded_is_current(entries.last().copied()),
            "a newly prepared instance has no registered load"
        );
        if index == 2 {
            let ticket = prepared
                .session
                .begin_request(RequestKind::Refresh, Preference::default());
            let result = run(fetch_playback(
                &prepared.session.client(),
                &ticket.identity,
                &ticket.pref,
            ));
            assert_eq!(
                prepared.session.commit(&ticket, result, Some(0.0)),
                Commit::Applied
            );
        }
        let entry = player.load_stream(&source).expect("native load command");
        assert!(!entries.contains(&entry));
        prepared.session.note_load(entry);
        entries.push(entry);
        current = Some(RefCell::new(prepared.session));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let PlayerEvent::FileLoaded { playlist_entry_id } = native
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("bounded native completion")
            {
                assert_eq!(playlist_entry_id, Some(entry));
                break;
            }
        }
    }
    let session = current.expect("C");
    let called = Rc::new(Cell::new(0));
    let count = called.clone();
    *progress.on_loaded.borrow_mut() = Some(Box::new(move || count.set(count.get() + 1)));
    let alive = Cell::new(true);
    let mut delivered = Vec::new();
    let mut danmaku_ready = false;
    // Native A/B/C are already loaded; the app only starts consuming now.
    while delivered.len() < 3 {
        let event = run(next_playback_event(&rx, &alive)).expect("owned queued event");
        if let PlayerEvent::FileLoaded { playlist_entry_id } = event {
            delivered.push(playlist_entry_id);
            let ready = file_loaded_readiness(playlist_entry_id, Some(&session), None);
            on_vod_file_loaded(&session, &progress, playlist_entry_id);
            if delivered.len() < 3 {
                assert!(
                    !ready,
                    "the production danmaku/presentation guard rejects A/B"
                );
                assert!(!session.borrow().is_loaded());
                assert!(!progress.loaded.get());
                assert_eq!(called.get(), 0);
                assert!(progress.on_loaded.borrow().is_some());
                assert!(!danmaku_ready);
            } else {
                assert!(ready);
                danmaku_ready = ready;
            }
        }
    }
    assert_eq!(
        delivered,
        entries.iter().copied().map(Some).collect::<Vec<_>>()
    );
    assert!(session.borrow().is_loaded());
    assert!(progress.loaded.get());
    assert!(danmaku_ready);
    assert_eq!(called.get(), 1);
    assert!(progress.on_loaded.borrow().is_none());
    // Only C can reset the spent unplayed-refresh budget.
    loop {
        match session.borrow_mut().bump_after_error() {
            Retry::NextUrl => {}
            Retry::NeedRefresh => break,
            Retry::GiveUp(_) => panic!("current C did not reset its refresh budget"),
        }
    }
    assert!(player.get::<bool>("pause").expect("pause retained"));
    assert_eq!(player.get::<f64>("speed").expect("speed retained"), 1.5);
    player.command("stop", &[]).expect("stop local PCM");
    drop(player);
    std::fs::remove_file(path).expect("remove local PCM");
    server.assert_pgc_only(4);
}

#[test]
fn file_loaded_prepared_failed_and_torn_down_pages_never_release_readiness_or_callbacks() {
    let server = mock();
    let session = RefCell::new(pgc(&server, None).session);
    let progress = ProgressHooks::default();
    let calls = Rc::new(Cell::new(0));
    let counted = calls.clone();
    *progress.on_loaded.borrow_mut() = Some(Box::new(move || counted.set(counted.get() + 1)));
    for id in [None, Some(1)] {
        assert!(!file_loaded_readiness(id, Some(&session), None));
        on_vod_file_loaded(&session, &progress, id);
    }
    session.borrow_mut().note_load(1);
    session
        .borrow_mut()
        .fail_load(anyhow::anyhow!("fixture load failure"));
    for id in [None, Some(1)] {
        assert!(!file_loaded_readiness(id, Some(&session), None));
        on_vod_file_loaded(&session, &progress, id);
    }
    assert!(!progress.loaded.get());
    assert_eq!(calls.get(), 0);
    assert!(progress.on_loaded.borrow().is_some());
    // Restore a session that would accept the id, but teardown closes the
    // real receiver and stops even already queued notifications escaping.
    *session.borrow_mut() = pgc(&server, None).session;
    session.borrow_mut().note_load(2);
    assert!(file_loaded_readiness(Some(2), Some(&session), None));
    let (tx, rx) = async_channel::unbounded();
    tx.send_blocking(PlayerEvent::FileLoaded {
        playlist_entry_id: Some(2),
    })
    .expect("queued before teardown");
    let events = VodEvents {
        rx,
        alive: Rc::new(Cell::new(true)),
    };
    events.alive.set(false);
    events.rx.close();
    assert_eq!(run(next_playback_event(&events.rx, &events.alive)), None);
    assert!(!progress.loaded.get());
    assert_eq!(calls.get(), 0);
    assert!(
        !file_loaded_readiness(None, None, None),
        "unknown local fixture is not ready"
    );
    assert!(
        file_loaded_readiness(Some(0), None, None),
        "known local file keeps its path"
    );
}

#[test]
#[ignore = "Xvfb only, temporary XDG_CONFIG_HOME; no media, keyring or account"]
fn pgc_quality_sync_load_failure_does_not_save_default_widget_checks() {
    let profile =
        std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("temporary profile"));
    assert!(profile.starts_with("/tmp"));
    gtk4::init().expect("Xvfb");
    libadwaita::init().expect("adwaita");
    let server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season_body()]),
        ("/pgc/player/web/v2/playurl", vec![full_body()]),
    ]);
    let mut prepared = pgc(&server, None);
    invalid_load_title(&mut prepared);
    let session = Rc::new(RefCell::new(prepared.session));
    crate::pin_c_numeric_locale();
    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
        ..Default::default()
    })
    .expect("headless player");
    let page = PlayerPage::new(
        player,
        &Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        &Arc::new(Stats::default()),
        PageSource::Vod(VodBind {
            quality_line: prepared.quality_line,
            session: session.clone(),
            dm_first: None,
            reporter: None,
        }),
        PageOptions {
            show_back: false,
            has_external_header: false,
            title: "fixture".into(),
            on_back: None,
            owner_row: None,
            toasts: None,
        },
    );
    page.add_vod_quality_menu(&prepared.qns, Rc::new(|_| {}));
    let before = playback_mode::settings().quality;
    page.switch_quality(16);
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !session.borrow().is_failed() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        session.borrow().is_failed(),
        "synchronous player input failure was reached"
    );
    assert!(
        session.borrow().status_text().contains("mpv"),
        "failure came from the player, not the HTTP decoder"
    );
    assert_eq!(playback_mode::settings().quality, before);
    assert!(session.borrow().playback_source().is_err());
    assert!(!page.progress.loaded.get());
    // Exercise the real retry callback, not just core.commit: it must not
    // replace a business refusal with the generic transport-failure label.
    let mut body = full_body();
    body["result"]["video_info"]["dash"]["video"][2]["backup_url"] = serde_json::json!([]);
    let denied = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season_body()]),
        (
            "/pgc/player/web/v2/playurl",
            vec![
                body,
                serde_json::json!({"code":-403,"message":"request rejected"}),
            ],
        ),
    ]);
    *session.borrow_mut() = pgc(&denied, None).session;
    session.borrow_mut().note_load(91);
    let label = gtk4::Label::new(None);
    let quality = Rc::new(RefCell::new(session.borrow().quality_line()));
    let done = Rc::new(Cell::new(false));
    let completed = done.clone();
    let retry_session = session.clone();
    let progress = page.progress.clone();
    let player = page.player.clone();
    let retry_label = label.clone();
    glib::spawn_future_local(async move {
        handle_end_error(&player, &retry_label, &quality, &retry_session, &progress).await;
        completed.set(true);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done.get() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(done.get(), "bounded denied refresh");
    assert!(session.borrow().is_failed());
    assert!(!session.borrow().is_current_entry(91));
    assert!(session.borrow().status_text().contains("-403"));
    assert!(label.label().contains("-403"));
    assert!(!label.label().contains("完整播放"));
    assert!(!page.progress.loaded.get());
    denied.assert_pgc_only(2);
    page.teardown();
    server.assert_pgc_with_heatmap(2, 4001, 5001);
}

#[test]
fn pgc_player_reporter_eof_reads_cached_pos_and_failed_load_clears_reporter() {
    use crate::vod::playback::tests::preview_body;
    use bili_api::pgc::{PgcId, PgcRef};

    let mut preview = preview_body(3001);
    preview["result"]["play_view_business_info"]["episode_info"] = serde_json::json!({
        "ep_id": 3001, "aid": 4001, "bvid": "BV1GJ411x7h7", "cid": 5001
    });
    let server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season_body()]),
        ("/pgc/player/web/v2/playurl", vec![preview, full_body()]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code":0,"data":false})],
        ),
        (
            "/x/click-interface/web/heartbeat",
            vec![serde_json::json!({"code":0,"message":"0"})],
        ),
    ]);

    // 1. Preview PGC: on_vod_eof sends cached clamped seconds (never -1) with type=4/epid/sid.
    let prepared = run(vod::prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("preview prepared");
    let reporter = crate::watch_progress::Reporter::for_prepared(&prepared).expect("reporter");
    let mut session = prepared.session;
    session.note_load(10);
    session.last_pos = 240.0;
    let session = Rc::new(RefCell::new(session));
    let progress = ProgressHooks::default();
    *progress.reporter.borrow_mut() = Some(reporter);
    // Unloaded entry never marks Reporter loaded or emits EOF.
    on_vod_file_loaded(&session, &progress, Some(99));
    on_vod_eof(true, &session, &progress);
    assert!(!progress.loaded.get());
    assert!(
        server
            .post_bodies("/x/click-interface/web/heartbeat")
            .is_empty()
    );

    // Current entry FileLoaded arms Reporter; Preview EOF uses cached last_pos clamped to 180.
    on_vod_file_loaded(&session, &progress, Some(10));
    assert!(progress.loaded.get());
    on_vod_eof(true, &session, &progress);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while server
        .post_bodies("/x/click-interface/web/heartbeat")
        .is_empty()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let posts = server.post_bodies("/x/click-interface/web/heartbeat");
    assert_eq!(posts.len(), 1);
    assert!(posts[0].contains("type=4"), "{}", posts[0]);
    assert!(posts[0].contains("sub_type=1"), "{}", posts[0]);
    assert!(posts[0].contains("epid=3001"), "{}", posts[0]);
    assert!(posts[0].contains("sid=1000"), "{}", posts[0]);
    assert!(posts[0].contains("played_time=180"), "{}", posts[0]);
    assert!(!posts[0].contains("played_time=-1"), "{}", posts[0]);

    // 2. Full PGC: on_vod_eof sends -1; stop_failed_vod drops Reporter.
    let prepared_full = run(vod::prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("full prepared");
    let full_reporter =
        crate::watch_progress::Reporter::for_prepared(&prepared_full).expect("full reporter");
    let mut full_session = prepared_full.session;
    full_session.note_load(20);
    let full_session = Rc::new(RefCell::new(full_session));
    let full_progress = ProgressHooks::default();
    *full_progress.reporter.borrow_mut() = Some(full_reporter);
    on_vod_file_loaded(&full_session, &full_progress, Some(20));
    on_vod_eof(true, &full_session, &full_progress);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while server.post_bodies("/x/click-interface/web/heartbeat").len() < 2
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let posts = server.post_bodies("/x/click-interface/web/heartbeat");
    assert_eq!(posts.len(), 2);
    assert!(posts[1].contains("played_time=-1"), "{}", posts[1]);

    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
        ..Default::default()
    })
    .expect("headless player");
    stop_failed_vod(&player, &full_progress);
    assert!(full_progress.reporter.borrow().is_none());
}

#[test]
fn effective_video_aspect_maps_all_five_modes_and_detail_crop() {
    let nat = Some(2.39);
    // Auto follows detail_fill_crop and natural DAR.
    assert_eq!(
        effective_video_aspect(VideoAspectMode::Auto, nat, false),
        EffectiveAspect {
            keepaspect: true,
            aspect_override: "no",
            panscan: 0.0,
            view_dar: nat,
            fills_cell: false,
            override_dar: None,
        }
    );
    assert_eq!(
        effective_video_aspect(VideoAspectMode::Auto, nat, true),
        EffectiveAspect {
            keepaspect: true,
            aspect_override: "no",
            panscan: 1.0,
            view_dar: nat,
            fills_cell: true,
            override_dar: None,
        }
    );
    // Forced 16:9 / 4:3 override DAR and suppress detail_fill_crop.
    for (mode, wire, ratio) in [
        (VideoAspectMode::Ratio16x9, "16:9", 16.0 / 9.0),
        (VideoAspectMode::Ratio4x3, "4:3", 4.0 / 3.0),
    ] {
        for detail_crop in [false, true] {
            assert_eq!(
                effective_video_aspect(mode, nat, detail_crop),
                EffectiveAspect {
                    keepaspect: true,
                    aspect_override: wire,
                    panscan: 0.0,
                    view_dar: Some(ratio),
                    fills_cell: false,
                    override_dar: Some(ratio),
                }
            );
        }
    }
    // FillCrop crops to fill regardless of detail_fill_crop.
    for detail_crop in [false, true] {
        assert_eq!(
            effective_video_aspect(VideoAspectMode::FillCrop, nat, detail_crop),
            EffectiveAspect {
                keepaspect: true,
                aspect_override: "no",
                panscan: 1.0,
                view_dar: nat,
                fills_cell: true,
                override_dar: None,
            }
        );
    }
    // Stretch disables keepaspect and fills the cell without panscan.
    for detail_crop in [false, true] {
        assert_eq!(
            effective_video_aspect(VideoAspectMode::Stretch, nat, detail_crop),
            EffectiveAspect {
                keepaspect: false,
                aspect_override: "no",
                panscan: 0.0,
                view_dar: nat,
                fills_cell: true,
                override_dar: None,
            }
        );
    }
    // Non-positive / non-finite DAR sanitizes to None.
    assert_eq!(
        effective_video_aspect(VideoAspectMode::Auto, Some(0.0), false).view_dar,
        None
    );
    assert_eq!(
        effective_video_aspect(VideoAspectMode::Auto, Some(f64::NAN), false).view_dar,
        None
    );
}

#[test]
fn headless_mpv_accepts_all_five_aspect_mode_properties() {
    crate::pin_c_numeric_locale();
    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![
            ("vo".into(), "null".into()),
            ("ao".into(), "null".into()),
            ("config".into(), "no".into()),
            ("load-scripts".into(), "no".into()),
        ],
        ..Default::default()
    })
    .expect("headless player");
    for mode in VideoAspectMode::ALL {
        let eff = effective_video_aspect(mode, Some(16.0 / 9.0), false);
        player
            .set_video_aspect_override(eff.aspect_override)
            .unwrap_or_else(|e| panic!("mode={mode:?} aspect_override failed: {e}"));
        player
            .set("keepaspect", eff.keepaspect)
            .unwrap_or_else(|e| panic!("mode={mode:?} keepaspect failed: {e}"));
        player
            .set("panscan", eff.panscan)
            .unwrap_or_else(|e| panic!("mode={mode:?} panscan failed: {e}"));
        assert_eq!(
            player.get::<bool>("keepaspect").expect("keepaspect"),
            eff.keepaspect
        );
        assert!(
            (player.get::<f64>("panscan").expect("panscan") - eff.panscan).abs() < 1e-6,
            "mode={mode:?}"
        );
        let read_aspect = player
            .get::<String>("video-aspect-override")
            .expect("video-aspect-override");
        match mode {
            VideoAspectMode::Ratio16x9 => {
                let v: f64 = read_aspect.parse().expect("16:9 float");
                assert!((v - 16.0 / 9.0).abs() < 0.01, "{read_aspect}");
            }
            VideoAspectMode::Ratio4x3 => {
                let v: f64 = read_aspect.parse().expect("4:3 float");
                assert!((v - 4.0 / 3.0).abs() < 0.01, "{read_aspect}");
            }
            VideoAspectMode::Auto | VideoAspectMode::FillCrop | VideoAspectMode::Stretch => {
                assert!(
                    read_aspect == "no" || read_aspect.parse::<f64>().is_ok_and(|v| v < 0.0),
                    "expected unset/negative aspect override, got {read_aspect}"
                );
            }
        }
    }
}

#[test]
fn near_eof_stall_tick_triggers_reporter_and_eof_hook_once_and_dedups_late_real_eof() {
    use bili_api::pgc::{PgcId, PgcRef};

    crate::pin_c_numeric_locale();
    let server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season_body()]),
        ("/pgc/player/web/v2/playurl", vec![full_body()]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code":0,"data":false})],
        ),
        (
            "/x/click-interface/web/heartbeat",
            vec![serde_json::json!({"code":0,"message":"0"})],
        ),
    ]);
    let prepared = run(vod::prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("prepared full pgc");
    let reporter = crate::watch_progress::Reporter::for_prepared(&prepared).expect("reporter");

    let path = std::env::temp_dir().join(format!("bilinux-p4-stall-{}.wav", std::process::id()));
    crate::vod::page_tests::silent_wav(&path);
    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![
            ("vo".into(), "null".into()),
            ("ao".into(), "null".into()),
            ("config".into(), "no".into()),
            ("load-scripts".into(), "no".into()),
            ("video".into(), "no".into()),
            ("audio-display".into(), "no".into()),
            ("pause".into(), "yes".into()),
        ],
        ..Default::default()
    })
    .expect("headless player");
    let (tx, rx) = std::sync::mpsc::channel();
    player
        .subscribe_events(move |ev| {
            let _ = tx.send(ev);
        })
        .expect("subscribe");
    let entry = player
        .load_stream(&player::StreamSource {
            video_url: path.to_str().expect("local path").into(),
            audio_url: None,
            title: "near-eof stall fixture".into(),
            start: None,
            user_agent: "fixture".into(),
            referrer: String::new(),
            extra_opts: None,
        })
        .expect("load local PCM");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let PlayerEvent::FileLoaded { playlist_entry_id } = rx
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .expect("FileLoaded")
        {
            assert_eq!(playlist_entry_id, Some(entry));
            break;
        }
    }

    let mut raw_session = prepared.session;
    raw_session.note_load(entry);
    let session = Rc::new(RefCell::new(raw_session));
    let progress = ProgressHooks::default();
    *progress.reporter.borrow_mut() = Some(reporter);
    let eof_events = Rc::new(RefCell::new(Vec::<bool>::new()));
    {
        let log = Rc::clone(&eof_events);
        *progress.on_eof.borrow_mut() = Some(Rc::new(move |on| log.borrow_mut().push(on)));
    }
    on_vod_file_loaded(&session, &progress, Some(entry));

    // Seek near the end of the 30s PCM, keep position stagnant with slow speed.
    player
        .seek(28.5, player::SeekMode::Absolute)
        .expect("seek near EOF");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while player.get::<f64>("time-pos").unwrap_or(0.0) < 28.0
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    player.set("speed", 0.01f64).expect("slow speed");

    // 1. While paused, stalled near EOF must NOT trigger.
    for _ in 0..6 {
        sample_vod_tick(&player, &session, &progress, true);
    }
    assert!(eof_events.borrow().is_empty());

    // 2. While unpaused + dragging, stalled near EOF must NOT trigger.
    player.set_pause(false).expect("unpause");
    on_vod_drag(
        DragEvent {
            dragging: true,
            seeked_away: false,
            cancelled: false,
        },
        &player,
        &session,
        &progress,
    );
    for _ in 0..6 {
        sample_vod_tick(&player, &session, &progress, true);
    }
    assert!(eof_events.borrow().is_empty());
    on_vod_drag(
        DragEvent {
            dragging: false,
            seeked_away: false,
            cancelled: false,
        },
        &player,
        &session,
        &progress,
    );

    // 3. 4 stalled ticks do not trigger yet; 5th fires Reporter::on_eof (-1) + on_eof(true) once.
    for _ in 1..NearEofStallGuard::STALL_TICKS_THRESHOLD {
        sample_vod_tick(&player, &session, &progress, true);
    }
    assert!(eof_events.borrow().is_empty());
    sample_vod_tick(&player, &session, &progress, true);
    assert_eq!(*eof_events.borrow(), vec![true]);

    // 4. Additional stalled ticks and a late real EofReached(true) are deduplicated.
    sample_vod_tick(&player, &session, &progress, true);
    on_vod_eof(true, &session, &progress);
    assert_eq!(*eof_events.borrow(), vec![true]);

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while server
        .post_bodies("/x/click-interface/web/heartbeat")
        .iter()
        .all(|b| !b.contains("played_time=-1"))
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let eof_beats: Vec<_> = server
        .post_bodies("/x/click-interface/web/heartbeat")
        .into_iter()
        .filter(|b| b.contains("played_time=-1"))
        .collect();
    assert_eq!(
        eof_beats.len(),
        1,
        "expected exactly one EOF beat: {eof_beats:?}"
    );

    // 5. Seeking after a synthetic EOF cancels it via on_eof(false) even when
    // real eof-reached stayed false; drag-release with seeked_away=true drops
    // any stale held EOF.
    on_vod_seeking(&progress);
    assert_eq!(*eof_events.borrow(), vec![true, false]);
    // A second seek with no active synthetic EOF does not emit a duplicate false.
    on_vod_seeking(&progress);
    assert_eq!(*eof_events.borrow(), vec![true, false]);
    on_vod_drag(
        DragEvent {
            dragging: true,
            seeked_away: false,
            cancelled: false,
        },
        &player,
        &session,
        &progress,
    );
    on_vod_eof(true, &session, &progress);
    assert_eq!(
        *eof_events.borrow(),
        vec![true, false],
        "held while dragging"
    );
    on_vod_drag(
        DragEvent {
            dragging: false,
            seeked_away: true,
            cancelled: false,
        },
        &player,
        &session,
        &progress,
    );
    assert_eq!(
        *eof_events.borrow(),
        vec![true, false],
        "seeked_away release drops stale held EOF"
    );

    // A cancelled preview at EOF drops the held end without an exact seek.
    on_vod_drag(
        DragEvent {
            dragging: true,
            seeked_away: false,
            cancelled: false,
        },
        &player,
        &session,
        &progress,
    );
    assert!(!progress.eof_gate.borrow_mut().on_eof(true));
    on_vod_drag(
        DragEvent {
            dragging: false,
            seeked_away: false,
            cancelled: true,
        },
        &player,
        &session,
        &progress,
    );
    assert_eq!(*eof_events.borrow(), vec![true, false]);

    // 6. Failed session never triggers synthetic EOF.
    session
        .borrow_mut()
        .fail_load(anyhow::anyhow!("fixture failed"));
    for _ in 0..6 {
        sample_vod_tick(&player, &session, &progress, true);
    }
    assert_eq!(*eof_events.borrow(), vec![true, false]);

    drop(player);
    let _ = std::fs::remove_file(path);
}

#[test]
#[ignore = "requires Xvfb"]
fn watching_top_chrome_placement_widget_check() {
    gtk4::test_synced(|| {
        adw::init().unwrap();
        let client = bili_api::Client::new(Default::default()).unwrap();
        let row = OwnerRow {
            owner: Some(OwnerRef {
                mid: 1,
                name: "UP".into(),
                face: String::new(),
            }),
            cache: CoverCache::new(client),
            open: Rc::new(|_, _| {}),
        };
        let (chrome, _, owner) = build_top_chrome(
            true,
            "测试视频",
            Some(&row),
            &gtk4::Label::new(Some("1080P")),
        );
        let owner = owner.unwrap();
        assert_eq!(
            chrome.watching_label.next_sibling().as_ref(),
            Some(owner.widget.upcast_ref())
        );
        assert!(!chrome.watching_label.is_visible());
        assert!(!chrome.watching_label.can_target());
        assert_eq!(chrome.watching_label.valign(), gtk4::Align::Center);
        assert!(chrome.watching_label.has_css_class("bilinux-osd-dim"));
    });
}

#[test]
#[ignore = "Xvfb with isolated config; localhost metadata and vo=null only"]
fn heatmap_normal_player_entry_and_part_switch() {
    if crate::pages::settings::tests::isolate_widget_test(
        "pages::player::tests::heatmap_normal_player_entry_and_part_switch",
    ) {
        return;
    }
    gtk4::test_synced(|| {
        libadwaita::init().unwrap();
        crate::pin_c_numeric_locale();
        use crate::vod::playback::tests::archive_body;
        use serde_json::json;
        let payload = |values| json!({"modules":[{"name":"pbp","params":{"data":{"step_sec":3,"events":{"default":values}}}}]});
        let server = LocalMock::new(vec![
            ("/x/player/wbi/playurl", vec![archive_body()]),
            (
                "/pbp/data",
                vec![
                    payload(json!([0, 2, 1])),
                    payload(json!([1, 5, 2])),
                    json!({"modules":[]}),
                ],
            ),
        ]);
        let info = bili_api::VideoInfo {
            bvid: "BV1GJ411x7h7".into(),
            aid: 4001,
            title: "测试视频".into(),
            pic: String::new(),
            owner_name: "测试用户".into(),
            owner_mid: 1,
            owner_face: String::new(),
            pages: [5001, 5002]
                .into_iter()
                .enumerate()
                .map(|(i, cid)| bili_api::VideoPage {
                    page: i as u32 + 1,
                    cid,
                    part: format!("P{}", i + 1),
                    duration: 30,
                    width: 640,
                    height: 480,
                })
                .collect(),
            desc: String::new(),
            pubdate: 0,
            stat: Default::default(),
            season: None,
            copyright: 1,
            no_reprint: false,
            argue_msg: String::new(),
        };
        let prepare = |cid| {
            run(vod::prepare_cid(
                server.client(),
                info.clone(),
                cid,
                Preference::default(),
                vod::ProgressMode::switch(false, true),
            ))
            .unwrap()
        };
        let prepared = prepare(5001);
        assert_eq!(prepared.session.heatmap_target(), Some((4001, 5001)));
        let session = Rc::new(RefCell::new(prepared.session));
        let player = Player::new(&player::PlayerOptions {
            hwdec: "no".into(),
            extra: vec![
                ("vo".into(), "null".into()),
                ("ao".into(), "null".into()),
                ("config".into(), "no".into()),
                ("load-scripts".into(), "no".into()),
            ],
            ..Default::default()
        })
        .unwrap();
        let page = PlayerPage::new(
            player.clone(),
            &Args {
                hwdec: "no".into(),
                video_path: crate::VideoPath::GlArea,
                looping: false,
                uri: None,
                dm_file: None,
            },
            &Arc::new(Stats::default()),
            PageSource::Vod(VodBind {
                quality_line: prepared.quality_line,
                session: session.clone(),
                dm_first: None,
                reporter: None,
            }),
            PageOptions {
                show_back: false,
                has_external_header: true,
                title: "测试视频".into(),
                on_back: None,
                owner_row: None,
                toasts: None,
            },
        );
        // Never root/realize the video widget. Exercise the production event
        // subscription with local silence on a null VO instead of opening GUI.
        let wait = |condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !condition() && std::time::Instant::now() < deadline {
                while glib::MainContext::default().iteration(false) {}
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(condition(), "bounded player metadata/event delivery");
        };
        wait(&|| page.controls.heatmap.test_data().is_some());
        assert_eq!(page.controls.seek_preview.test_target(), Some((4001, 5001)));
        assert_eq!(
            page.controls.heatmap.test_data().unwrap().values(),
            [0.0, 2.0, 1.0]
        );
        assert_eq!(
            page.controls.heatmap.widget.height(),
            0,
            "no visible window was opened"
        );
        // Same target (quality/CDN state notification) does not issue a request.
        page.sync_media_state();
        assert_eq!(server.count("/pbp/data"), 1);
        let path = std::env::temp_dir().join(format!("bilinux-heatmap-{}.wav", std::process::id()));
        crate::vod::page_tests::silent_wav(&path);
        let load_local = || {
            let entry = player
                .load_stream(&player::StreamSource {
                    video_url: path.to_string_lossy().into_owned(),
                    audio_url: None,
                    start: None,
                    title: "local fixture".into(),
                    user_agent: String::new(),
                    referrer: String::new(),
                    extra_opts: None,
                })
                .unwrap();
            session.borrow_mut().note_load(entry);
            wait(&|| session.borrow().is_loaded());
        };
        load_local();
        assert!(page.progress.loaded.get());
        // Keep the production page and FileLoaded subscription, but substitute
        // a blank video child so this headless check cannot start a renderer.
        page.overlay
            .set_child(Some(&gtk4::Box::new(gtk4::Orientation::Vertical, 0)));
        let toolbar = adw::ToolbarView::new();
        toolbar.set_content(Some(page.widget()));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&toolbar));
        let window = gtk4::Window::builder()
            .child(&toasts)
            .default_width(1400)
            .default_height(600)
            .build();
        window.present();
        crate::pages::settings::tests::settle(80);
        page.controls.test_show_osd();
        crate::pages::settings::tests::settle(40);
        page.controls.seek_preview.test_assert_hover_visible();
        assert!(
            page.controls.heatmap.test_duration() > 0.0,
            "current FileLoaded opens duration gate"
        );
        page.controls.test_show_osd();
        page.controls.seek_absolute(12.0);
        wait(&|| (player.get::<f64>("time-pos").unwrap_or(0.0) - 12.0).abs() < 0.5);
        page.controls.test_set_dragging(true);
        page.controls.test_drag_to(8.0);
        assert_eq!(
            session.borrow().last_pos,
            12.0,
            "uncommitted drag preview cannot change the saved playback position"
        );
        page.controls.test_set_dragging(false);
        wait(&|| (player.get::<f64>("time-pos").unwrap_or(0.0) - 8.0).abs() < 0.5);
        assert_eq!(session.borrow().last_pos, 8.0);
        assert_eq!(
            page.controls
                .on_key(gdk::Key::Left, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        assert!(session.borrow().last_pos < 8.0);
        assert_eq!(
            server.count("/pbp/data"),
            1,
            "seek and drag do not request metadata"
        );
        let mut second = prepare(5002);
        crate::vod::page_tests::invalid_load_title(&mut second);
        assert!(
            !page.restream(second),
            "invalid title prevents fixture URLs being loaded"
        );
        assert!(
            page.controls.heatmap.test_data().is_none(),
            "clear P1 before P2 reply"
        );
        assert_eq!(page.controls.heatmap.test_duration(), 0.0);
        wait(&|| page.controls.heatmap.test_data().is_some());
        assert_eq!(
            page.controls.heatmap.test_data().unwrap().values(),
            [1.0, 5.0, 2.0]
        );
        assert_eq!(session.borrow().heatmap_target(), Some((4001, 5002)));
        assert_eq!(page.controls.seek_preview.test_target(), Some((4001, 5002)));
        load_local();
        let mut reopened = prepare(5001);
        crate::vod::page_tests::invalid_load_title(&mut reopened);
        page.restream(reopened);
        wait(&|| server.count("/pbp/data") == 3);
        crate::pages::settings::tests::settle(50);
        assert!(
            page.controls.heatmap.test_data().is_none(),
            "absent data safely hides curve"
        );
        let requests: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|r| r.starts_with("GET /pbp/data?"))
            .collect();
        for (request, cid) in requests.iter().zip([5001, 5002, 5001]) {
            assert!(request.contains("aid=4001"));
            assert!(request.contains(&format!("cid={cid}")));
            assert!(request.contains("r=loader"));
        }
        page.teardown();
        assert!(page.controls.heatmap.test_data().is_none());
        player.command("stop", &[]).unwrap();
        window.destroy();
        std::fs::remove_file(path).unwrap();
    });
}
