//! P6 content/real-page isolation checks; the widget probe is Xvfb only.

use super::*;
use crate::panels::comments::CommentsHost;
use crate::vod::page_tests::{invalid_load_title, mock, pgc, silent_wav};
use crate::vod::playback::RequestKind;
use crate::vod::playback::tests::{LocalMock, archive_body, full_body, run, season_body};
use bili_api::Preference;
use bili_api::pgc::{PgcId, PgcRef};
use std::time::{Duration, Instant};

#[test]
fn pgc_targets_use_season_episode_and_explicit_start_not_cid() {
    let server = mock();
    let prepared = pgc(&server, None);
    let target = |season_id, ep, start| PlayTarget::Pgc {
        season_id: Some(season_id),
        intent: PgcRef {
            id: PgcId::Episode(ep),
            start,
        },
    };
    assert!(target_is_playing(
        &prepared.content,
        5001,
        &target(1000, 3001, None)
    ));
    assert!(!target_is_playing(
        &prepared.content,
        5001,
        &target(1000, 3001, Some(0.0))
    ));
    assert!(!target_is_playing(
        &prepared.content,
        5001,
        &target(1001, 3001, None)
    ));
    assert!(!target_is_playing(
        &prepared.content,
        5001,
        &target(1000, 3002, None)
    ));
    assert!(!target_is_playing(
        &prepared.content,
        5001,
        &PlayTarget::Cid(5001)
    ));
    assert!(!target_is_playing(
        &prepared.content,
        5001,
        &PlayTarget::Video {
            bvid: "BV1GJ411x7h7".into(),
            cid: Some(5001),
        }
    ));
    assert_eq!(
        kind_for_content(&prepared.content, 5001, None),
        DetailKind::Landscape
    );
    assert_eq!(
        kind_for_content(&prepared.content, 5001, Some((720, 1280))),
        DetailKind::Portrait
    );
    assert_eq!(api_dar(&prepared.content, 5001, None), None);
}

fn pump(until: impl Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        if until() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(until(), "bounded widget probe");
}

fn widgets(root: &gtk4::Widget) -> Vec<gtk4::Widget> {
    let mut out = vec![root.clone()];
    let mut index = 0;
    while index < out.len() {
        let mut child = out[index].first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            out.push(widget);
        }
        index += 1;
    }
    out
}

fn local_dash(mut body: serde_json::Value, path: &str, pgc: bool) -> serde_json::Value {
    let dash = if pgc {
        &mut body["result"]["video_info"]["dash"]
    } else {
        &mut body["data"]["dash"]
    };
    for kind in ["video", "audio"] {
        for item in dash[kind].as_array_mut().expect("DASH fixture") {
            item["baseUrl"] = serde_json::json!(path);
            item["base_url"] = serde_json::json!(path);
            item["backupUrl"] = serde_json::json!([]);
            item["backup_url"] = serde_json::json!([]);
        }
    }
    body
}

#[test]
#[ignore = "Xvfb only, local media and temporary XDG_CONFIG_HOME; no keyring or account"]
fn pgc_detail_page_reuses_player_tree_and_rebinds_capabilities_widget_checks() {
    let profile = std::env::var_os("XDG_CONFIG_HOME").expect("temporary profile required");
    let profile = std::path::PathBuf::from(profile);
    assert!(profile.starts_with("/tmp"), "never use the real profile");
    let settings = crate::danmaku_settings::settings_path();
    assert!(settings.starts_with(&profile));
    std::fs::create_dir_all(settings.parent().expect("settings directory"))
        .expect("temp directory");
    std::fs::write(&settings, r#"{"enabled":false}"#)
        .expect("disable network danmaku for this probe");
    let media = profile.join("p6-local.wav");
    silent_wav(&media);
    let media_server = LocalMock::media(std::fs::read(&media).expect("local PCM"));
    gtk4::init().expect("Xvfb display");
    libadwaita::init().expect("adwaita");
    let mut season = season_body();
    season["result"]["evaluate"] = serde_json::json!("fixture long description ".repeat(20));
    let (server, comments_release) = LocalMock::with_held_response(
        vec![
            ("/pgc/view/web/season", vec![season]),
            (
                "/pgc/player/web/v2/playurl",
                vec![local_dash(full_body(), &media_server.media_url(), true)],
            ),
            (
                "/x/player/wbi/playurl",
                vec![local_dash(archive_body(), &media_server.media_url(), false)],
            ),
            (
                "/x/v2/reply/wbi/main",
                vec![serde_json::json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[]}})],
            ),
        ],
        "/x/v2/reply/wbi/main",
    );
    let client = server.client();
    let info = bili_api::VideoInfo {
        bvid: "BV1GJ411x7h7".into(),
        aid: 4001,
        title: "fixture archive".into(),
        pic: String::new(),
        owner_name: "fixture UP".into(),
        owner_mid: 42,
        owner_face: String::new(),
        pages: (1..=2)
            .map(|page| bili_api::VideoPage {
                page,
                cid: 5000 + u64::from(page),
                part: format!("fixture P{page}"),
                duration: 30,
                width: 1920,
                height: 1080,
            })
            .collect(),
        desc: "fixture archive description".into(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };
    let archive = || {
        let mut prepared = run(vod::prepare_cid(
            client.clone(),
            info.clone(),
            5001,
            Preference::default(),
            ProgressMode::switch(false, true),
        ))
        .expect("archive mock");
        prepared.progress = true; // Same UI policy as a logged-out in-app open, no Reporter.
        prepared
    };
    let prepared = archive();
    crate::pin_c_numeric_locale();
    let player = player::Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("ao".into(), "null".into())],
        ..Default::default()
    })
    .expect("local player");
    player
        .set_pause(true)
        .expect("pause stays across manual switches");
    let window = adw::ApplicationWindow::builder()
        .default_width(1400)
        .default_height(900)
        .build();
    crate::app_window::reset_stale_focus_chain(window.upcast_ref());
    let toasts = adw::ToastOverlay::new();
    let router = crate::link_open::LinkRouter::new(
        client.clone(),
        &window,
        crate::link_open::LinkHooks {
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            open_dynamic: Rc::new(|_| {}),
            open_article: Rc::new(|_| {}),
            open_prepared: Rc::new(|_| Ok(())),
            open_live: Rc::new(|_| Ok(())),
            toast: Rc::new(|_| {}),
        },
    );
    use crate::layout_config::{Node, Orientation};
    let split = |orientation, start, end| Node::Split {
        orientation,
        ratio: 0.5,
        start: Box::new(start),
        end: Box::new(end),
    };
    let mut config = crate::layout_config::LayoutConfig::default();
    config.detail.landscape.root = split(
        Orientation::Horizontal,
        split(
            Orientation::Vertical,
            Node::Panel(PanelId::Video),
            split(
                Orientation::Horizontal,
                Node::Panel(PanelId::Intro),
                Node::Panel(PanelId::Parts),
            ),
        ),
        split(
            Orientation::Vertical,
            Node::Panel(PanelId::Comments),
            Node::Panel(PanelId::Related),
        ),
    );
    let layout_file = profile.join("p6-layout.json");
    let store = Rc::new(LayoutStore::new(layout_file.clone(), config.clone()));
    let page = DetailPage::new(DetailOpen {
        player: player.clone(),
        prepared,
        queue: None,
        args: Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        stats: Arc::new(Stats::default()),
        cache: CoverCache::new(client.clone()),
        layout: config.detail.clone(),
        store: store.clone(),
        autosave: false,
        toasts: toasts.clone(),
        open_space: Rc::new(|_, _| {}),
        open_search: Rc::new(|_| {}),
        router,
        show_back: true,
        on_back: Some(Box::new(|| {})),
        independent_window_controls: false,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: window.clone(),
        own_mid: 0,
        on_subscription_changed: Rc::new(|_, _| {}),
        pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
        initial_paused: false,
        initial_speed: None,
        on_content_changed: None,
        on_before_switch: None,
        open_tab_bg: None,
    });
    let root = page.nav_page.child().expect("tree root");
    let video_root = page.player_page.widget().clone();
    let parent = video_root.parent().expect("video parent");
    let session = page.player_page.test_session();
    let tree = widgets(&root)
        .into_iter()
        .filter(|w| w.is::<gtk4::Paned>())
        .collect::<Vec<_>>();
    let navigation = adw::NavigationView::new();
    navigation.set_animate_transitions(false);
    navigation.push(&page.nav_page);
    toasts.set_child(Some(&navigation));
    window.set_content(Some(&toasts));
    window.present();
    pump(|| root.is_mapped());
    page.player_page.test_assert_binding(false, true, true);
    player
        .set("speed", 1.25f64)
        .expect("speed after saved-speed initialization");
    assert!(CommentsHost::target(page.ctx.as_ref()).is_some());
    // A failed prepare must leave the old host generation/target usable.
    pump(|| server.count("/x/v2/reply/wbi/main") > 0);
    let comments_status = widgets(&root)
        .into_iter()
        .filter_map(|w| w.downcast::<adw::StatusPage>().ok())
        .find(|status| status.title() == "评论")
        .expect("old comments request is pending");
    assert_eq!(comments_status.description().as_deref(), Some("加载中…"));
    let old_gen = page.ctx.generation.get();
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3003),
            start: None,
        },
    });
    pump(|| page.switch_worker.borrow().is_none());
    assert_eq!(page.ctx.generation.get(), old_gen);
    assert!(!page.ctx.content.borrow().is_pgc());
    assert!(CommentsHost::target(page.ctx.as_ref()).is_some());
    assert_eq!(comments_status.description().as_deref(), Some("加载中…"));
    comments_release.store(true, std::sync::atomic::Ordering::Release);
    pump(|| comments_status.title() == "暂无评论");
    assert_eq!(
        server.count("/x/v2/reply/wbi/main"),
        1,
        "the pending old-host result completes without a compensating reload"
    );
    pump(|| session.borrow().is_loaded());
    // Capture a real old-session quality ticket, then replace its content.
    let ticket = session
        .borrow_mut()
        .begin_request(RequestKind::Quality, Preference::default());
    let pgc_prepared = pgc(&server, Some(0.0));
    page.apply_prepared(pgc_prepared, SwitchDecision::Keep, None);
    assert!(!session.borrow().accepts(&ticket));
    page.player_page.test_assert_binding(true, true, true);
    assert_eq!(
        CommentsHost::target(page.ctx.as_ref()),
        Some(bili_api::ReplyTarget::archive(4001))
    );
    assert!(CommentsHost::write_allowed(page.ctx.as_ref()));
    assert!(page.ctx.queue.borrow().is_none());
    let _ = playback_mode::set(PlaybackMode::AutoNext);
    assert_eq!(page.mode(), PlaybackMode::AutoNext);
    page.on_eof(true);
    assert!(page.autoplay.borrow().is_some());
    page.cancel_autoplay();
    assert!(page.autoplay.borrow().is_none());
    assert_eq!(player.get::<f64>("speed").expect("speed"), 1.25);
    assert!(player.get::<bool>("pause").expect("pause"));
    let labels = widgets(&root)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::Label>().ok())
        .map(|l| l.label().to_string())
        .collect::<Vec<_>>();
    assert!(!labels.iter().any(|l| l == "fixture UP"));
    assert!(labels.iter().any(|l| l.contains("测试作品")));
    assert!(
        labels.iter().any(|l| l == "完整播放" || l == "试看"),
        "PGC intro phase label: {labels:?}"
    );
    assert!(!labels.iter().any(|l| l.contains("本阶段未接入")));
    let expand = widgets(&root)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::Button>().ok())
        .find(|button| button.is_mapped() && button.label().as_deref() == Some("展开"))
        .expect("mapped intro expansion button");
    expand.emit_clicked();
    assert_eq!(expand.label().as_deref(), Some("收起"));
    assert!(expand.grab_focus());
    page.refresh_content_state();
    assert_eq!(
        expand.label().as_deref(),
        Some("收起"),
        "same-identity selection notification preserves expansion"
    );
    assert_eq!(
        gtk4::prelude::GtkWindowExt::focus(&window),
        Some(expand.upcast()),
        "same-identity media notification must not move keyboard focus"
    );
    // Focus on a panel that will be replaced: commit parks it in the video
    // before removing any row; Tab must still move through live controls.
    let list = widgets(&root)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::ListView>().ok())
        .find(|list| list.is_mapped())
        .expect("mapped panel list");
    list.grab_focus();
    page.apply_prepared(archive(), SwitchDecision::Keep, None);
    page.player_page.test_assert_binding(false, true, true);
    assert!(CommentsHost::target(page.ctx.as_ref()).is_some());
    assert!(window.child_focus(gtk4::DirectionType::TabForward));
    assert!(gtk4::prelude::GtkWindowExt::focus(&window).is_some());
    assert_eq!(page.nav_page.child().as_ref(), Some(&root));
    assert_eq!(page.player_page.widget(), &video_root);
    assert_eq!(video_root.parent().as_ref(), Some(&parent));
    assert!(Rc::ptr_eq(&session, &page.player_page.test_session()));
    assert_eq!(
        tree,
        widgets(&root)
            .into_iter()
            .filter(|w| w.is::<gtk4::Paned>())
            .collect::<Vec<_>>()
    );
    assert_eq!(store.current(), config);
    assert!(!layout_file.exists(), "switches never save layout");
    // A synchronous command error is not a successful episode switch.
    let mut failed = pgc(&server, None);
    invalid_load_title(&mut failed);
    page.apply_prepared(failed, SwitchDecision::Keep, None);
    assert!(session.borrow().is_failed());
    assert!(session.borrow().status_text().contains("播放失败"));
    page.player_page.test_assert_binding(true, true, false);
    assert_eq!(page.mode(), PlaybackMode::PauseAtEnd);
    assert_eq!(
        page.player_page.test_mode_tooltip().as_deref(),
        Some("当前状态播完暂停")
    );
    page.on_eof(true);
    assert!(page.autoplay.borrow().is_none());
    page.teardown();
    page.teardown();
    window.close();
    drop(page);
    pump(|| !window.is_visible());
    std::fs::remove_file(media).expect("remove local media");
    // P8 permits companion GETs, never writes/history or real network hosts.
    // LocalMock records accepted TCP sockets too. An aborted read may
    // close before sending ANY HTTP bytes (empty line), not a write.
    assert!(
        server
            .requests()
            .iter()
            .all(|r| r.is_empty() || r.starts_with("GET "))
    );
    assert_eq!(server.count("/x/player/v2"), 0);
    assert_eq!(server.count("/x/v2/history/shadow"), 0);
    assert_eq!(server.count("/x/click-interface/web/heartbeat"), 0);
}

fn orientation_info(bvid: &str, aid: u64, cid: u64, w: u32, h: u32) -> bili_api::VideoInfo {
    bili_api::VideoInfo {
        bvid: bvid.into(),
        aid,
        title: format!("video {bvid}"),
        pic: String::new(),
        owner_name: "UP".into(),
        owner_mid: 1,
        owner_face: String::new(),
        pages: vec![bili_api::VideoPage {
            page: 1,
            cid,
            part: "P1".into(),
            duration: 30,
            width: w,
            height: h,
        }],
        desc: String::new(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    }
}

#[test]
#[ignore = "Xvfb only, local media and isolated profile"]
fn portrait_real_panels_fit() {
    use crate::layout_config::Node;
    use crate::pages::settings::tests::{isolate_widget_test, settle};
    if isolate_widget_test("pages::detail::tests::portrait_real_panels_fit") {
        return;
    }
    adw::init().unwrap();
    crate::pin_c_numeric_locale();
    crate::theme::install();
    let profile = crate::config::config_dir();
    // A small raw 9:16 stream lets libmpv report its own DAR without a
    // network source, encoder dependency or hardware decoder.
    let media = profile.join("portrait.y4m");
    let mut frames = b"YUV4MPEG2 W90 H160 F1:1 Ip A1:1 C420jpeg\n".to_vec();
    for _ in 0..30 {
        frames.extend_from_slice(b"FRAME\n");
        frames.resize(frames.len() + 90 * 160 * 3 / 2, 128);
    }
    std::fs::write(&media, frames).unwrap();
    let audio = profile.join("portrait.wav");
    silent_wav(&audio);
    let mut dash = local_dash(archive_body(), media.to_str().unwrap(), false);
    for item in dash["data"]["dash"]["audio"].as_array_mut().unwrap() {
        item["baseUrl"] = serde_json::json!(audio);
        item["base_url"] = serde_json::json!(audio);
    }
    let server = LocalMock::new(vec![
        ("/x/player/wbi/playurl", vec![dash; 2]),
        (
            "/x/player/wbi/v2",
            vec![serde_json::json!({"code":0,"data":{"subtitle":{"subtitles":[]}}}); 2],
        ),
    ]);
    for cramped in [false, true] {
        let mut info = orientation_info("BV1port01", 103, 203, 1080, 1920);
        info.stat.view = 9876543;
        info.stat.danmaku = 123456;
        info.pubdate = 1700000000;
        info.owner_name = "这是非常长的测试用户名".into();
        let prepared = run(vod::prepare_cid(
            server.client(),
            info,
            203,
            Preference::default(),
            ProgressMode::switch(true, false),
        ))
        .unwrap();
        let mut config = crate::layout_config::LayoutConfig::default();
        if cramped {
            let Node::Split { ratio, start, .. } = &mut config.detail.portrait.root else {
                panic!()
            };
            *ratio = 0.5857;
            let Node::Split { ratio, .. } = start.as_mut() else {
                panic!()
            };
            *ratio = 0.7484;
        }
        let (page, window) = configured_page(prepared, &profile, config);
        window.set_decorated(false);
        let (initial_w, initial_h) = if cramped { (1070, 735) } else { (730, 961) };
        window.set_default_size(initial_w, initial_h);
        window.present();
        pump(|| page.player_page.test_session().borrow().is_loaded());
        pump(|| page.player_page.video_display_aspect().is_some());
        assert!((page.player_page.video_display_aspect().unwrap() - 9.0 / 16.0).abs() < 0.001);
        assert_eq!(page.test_kind(), DetailKind::Portrait);
        let video = page.player_page.widget();
        let surface = &page.chrome.as_ref().unwrap().surface;
        let outer = surface
            .first_child()
            .unwrap()
            .downcast::<gtk4::Paned>()
            .unwrap();
        let inner = outer
            .start_child()
            .unwrap()
            .downcast::<gtk4::Paned>()
            .unwrap();
        let left = inner.start_child().unwrap();
        let right = outer.end_child().unwrap();
        settle(250);
        let dw = initial_w - outer.width();
        let dh = initial_h - outer.height();
        // Include a capped first allocation and a height-only resize.
        let initial = (outer.width(), outer.height());
        for (w, h) in [
            initial,
            (1440, initial.1),
            (1060, 674),
            (1200, 720),
            (1440, 900),
            (1440, 1080),
            (1920, 1080),
            (720, 900),
            (1440, 900),
        ] {
            outer.set_size_request(w, h);
            window.set_default_size(w + dw, h + dh);
            settle(250);
            let min = |x: &gtk4::Widget| x.measure(gtk4::Orientation::Horizontal, outer.height()).0;
            eprintln!(
                "portrait cramped={cramped} requested={w}x{h} detail={}x{} min={}/{} allocated={}/{}/{} expected={:.1} positions={}/{}",
                outer.width(),
                outer.height(),
                min(&left),
                min(&right),
                left.width(),
                video.width(),
                right.width(),
                video.height() as f64 * 9.0 / 16.0,
                inner.position(),
                outer.position()
            );
            assert_eq!((outer.width(), outer.height()), (w, h));
            assert!(min(&left) <= 240 && min(&right) <= 240);
            let handles = outer.width() - left.width() - video.width() - right.width();
            let expected = (h * 9 / 16).min(w - min(&left) - min(&right) - handles);
            assert!((video.width() - expected).abs() <= 1);
        }
        page.teardown();
        window.destroy();
    }
}

fn readonly_page(
    prepared: PreparedVod,
    profile: &std::path::Path,
    panels: bool,
) -> (Rc<DetailPage>, adw::ApplicationWindow) {
    use crate::layout_config::{Node, Orientation};
    let mut config = crate::layout_config::LayoutConfig::default();
    config.detail.landscape.root = if panels {
        Node::Split {
            orientation: Orientation::Vertical,
            ratio: 0.6,
            start: Box::new(Node::Panel(PanelId::Video)),
            end: Box::new(Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.5,
                start: Box::new(Node::Panel(PanelId::Comments)),
                end: Box::new(Node::Panel(PanelId::Related)),
            }),
        }
    } else {
        Node::Panel(PanelId::Video)
    };
    configured_page(prepared, profile, config)
}
fn configured_page(
    prepared: PreparedVod,
    profile: &std::path::Path,
    config: crate::layout_config::LayoutConfig,
) -> (Rc<DetailPage>, adw::ApplicationWindow) {
    let client = prepared.session.client();
    let player = player::Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("ao".into(), "null".into())],
        ..Default::default()
    })
    .expect("local player");
    player.set_pause(true).expect("pause");
    let window = adw::ApplicationWindow::builder()
        .default_width(1200)
        .default_height(800)
        .build();
    crate::app_window::reset_stale_focus_chain(window.upcast_ref());
    let toasts = adw::ToastOverlay::new();
    let router = crate::link_open::LinkRouter::new(
        client.clone(),
        &window,
        crate::link_open::LinkHooks {
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            open_dynamic: Rc::new(|_| {}),
            open_article: Rc::new(|_| {}),
            open_prepared: Rc::new(|_| Ok(())),
            open_live: Rc::new(|_| Ok(())),
            toast: Rc::new(|_| {}),
        },
    );
    let page = DetailPage::new(DetailOpen {
        player,
        prepared,
        queue: None,
        args: Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        stats: Arc::new(Stats::default()),
        cache: CoverCache::new(client),
        layout: config.detail.clone(),
        store: Rc::new(LayoutStore::new(profile.join("p8-layout.json"), config)),
        autosave: false,
        toasts: toasts.clone(),
        open_space: Rc::new(|_, _| {}),
        open_search: Rc::new(|_| {}),
        router,
        show_back: true,
        on_back: Some(Box::new(|| {})),
        independent_window_controls: false,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: window.clone(),
        own_mid: 0,
        on_subscription_changed: Rc::new(|_, _| {}),
        pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
        initial_paused: false,
        initial_speed: None,
        on_content_changed: None,
        on_before_switch: None,
        open_tab_bg: None,
    });
    let navigation = adw::NavigationView::new();
    navigation.set_animate_transitions(false);
    navigation.push(&page.nav_page);
    toasts.set_child(Some(&navigation));
    window.set_content(Some(&toasts));
    (page, window)
}
fn subtitle_metadata(server: &LocalMock) -> serde_json::Value {
    let origin = server
        .media_url()
        .trim_end_matches("/p6-local.wav")
        .to_owned();
    serde_json::json!({"code":0,"data":{"subtitle":{"subtitles":[{"lan":"zh","lan_doc":"fixture subtitle","subtitle_url":format!("{origin}/fixture-sub.json"),"type":0}]},"last_play_time":"not consumed","permission":{}}})
}

#[test]
#[ignore = "Xvfb/local mock/PCM/temp XDG_CONFIG_HOME only; no real PGC acceptance"]
fn pgc_readonly_metadata_related_resource_and_same_page_link_lifetimes_widget_checks() {
    let profile =
        std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("temp profile"));
    assert!(profile.starts_with("/tmp"));
    let settings = crate::danmaku_settings::settings_path();
    std::fs::create_dir_all(settings.parent().expect("settings dir")).expect("temp directory");
    std::fs::write(settings, r#"{"enabled":false}"#).expect("no network danmaku");
    gtk4::init().expect("Xvfb");
    libadwaita::init().expect("adwaita");
    crate::pin_c_numeric_locale();
    crate::playback_mode::update(|s| s.subtitle = crate::playback_mode::SubtitlePref::Off)
        .expect("temporary subtitle pref");
    let media = profile.join("p8-detail.wav");
    silent_wav(&media);
    let media_server = LocalMock::media(std::fs::read(&media).expect("PCM"));
    let mut directory = season_body();
    directory["result"]["episodes"][1]["cid"] = serde_json::json!(5001);
    let a = local_dash(full_body(), &media_server.media_url(), true);
    let mut b = a.clone();
    b["result"]["play_view_business_info"]["episode_info"] =
        serde_json::json!({"ep_id":3002,"aid":4002,"cid":5001,"bvid":"BV1xx411c7mD"});
    let related = "/pgc/season/web/related/recommend";
    let metadata = "/x/player/wbi/v2";
    let recommendations = serde_json::json!({"code":0,"data":{"season":[{"season_id":1000,"title":"fixture recommended work","cover":media_server.media_url(),"new_ep":{"index_show":"fixture update"}}]}});
    // Related HTTP stays pending across an accepted same-season episode
    // change, despite the page content generation advancing.
    let (server, release) = LocalMock::with_held_response(
        vec![
            ("/pgc/view/web/season", vec![directory.clone()]),
            ("/pgc/player/web/v2/playurl", vec![a.clone(), b.clone()]),
            (metadata, vec![subtitle_metadata(&media_server)]),
            (related, vec![recommendations.clone()]),
            (
                "/x/v2/reply/wbi/main",
                vec![serde_json::json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[]}})],
            ),
        ],
        related,
    );
    let (page, window) = readonly_page(pgc(&server, None), &profile, true);
    assert_eq!(server.count(metadata), 0);
    assert_eq!(server.count(related), 0);
    let root = page.nav_page.child().expect("root");
    let video = page.player_page.widget().clone();
    let parent = video.parent().expect("parent");
    let session = page.player_page.test_session();
    window.present();
    pump(|| {
        session.borrow().is_loaded()
            && server.count(related) == 1
            && page.player_page.test_subtitles().menu_options().len() == 2
    });
    let related_panel = page
        .related
        .borrow()
        .as_ref()
        .expect("real factory panel")
        .clone();
    let (resource_gen, handle, store) = related_panel.test_state();
    let handle = handle.expect("actual related read");
    page.ctx.open_link(&crate::link_open::RichLink::Open(
        bili_api::RichTarget::Url("https://www.bilibili.com/bangumi/play/ep3002?t=0".into()),
    ));
    pump(|| {
        page.switch_worker.borrow().is_none()
            && matches!(&*page.ctx.content.borrow(),VodContent::Pgc {current,..} if current.ep_id==3002)
    });
    assert_eq!(
        page.ctx.current_cid.get(),
        5001,
        "same cid never substitutes for episode identity"
    );
    assert_eq!(
        CommentsHost::target(page.ctx.as_ref()),
        Some(bili_api::ReplyTarget::archive(4002))
    );
    assert!(CommentsHost::write_allowed(page.ctx.as_ref()));
    assert_eq!(related_panel.test_state().0, resource_gen);
    assert!(!handle.is_finished());
    assert_eq!(server.count(related), 1);
    release.store(true, std::sync::atomic::Ordering::Release);
    pump(|| store.n_items() == 1);
    let obj = store
        .item(0)
        .and_downcast::<crate::widgets::related_row::RelatedObject>()
        .expect("PGC work");
    assert!(
        matches!(obj.item(),crate::widgets::related_row::RelatedData::Pgc(item) if item.season_id==1000 && item.index_show.as_deref()==Some("fixture update"))
    );
    assert_eq!(page.nav_page.child().as_ref(), Some(&root));
    assert_eq!(page.player_page.widget(), &video);
    assert_eq!(video.parent().as_ref(), Some(&parent));
    assert!(Rc::ptr_eq(&session, &page.player_page.test_session()));
    let before = server.count(metadata);
    page.player_page.test_reload_current();
    assert!(!page.player_page.test_subtitles().test_ready());
    pump(|| session.borrow().is_loaded());
    page.refresh_content_state();
    assert_eq!(
        server.count(metadata),
        before,
        "same-episode actual media reload does not re-list tracks"
    );
    assert_eq!(server.count(related), 1);
    release.store(false, std::sync::atomic::Ordering::Release);
    let _ = playback_mode::set(PlaybackMode::AutoNext);
    page.on_eof(true);
    pump(|| server.count(related) == 2);
    let eof_related = page
        .autoplay
        .borrow()
        .as_ref()
        .and_then(|p| p.related.as_ref())
        .cloned()
        .expect("EOF pgc_related handle");
    page.cancel_autoplay();
    pump(|| eof_related.is_finished());
    assert!(page.autoplay.borrow().is_none());
    let before_panel_related = server.count(related);
    // Switching away cancels a pending resource, not a shared cover cache.
    release.store(false, std::sync::atomic::Ordering::Release);
    let mut content = page.ctx.content.borrow().clone();
    if let VodContent::Pgc { season, .. } = &mut content {
        season.season_id = 1001;
    }
    related_panel.on_video_changed(&content);
    pump(|| server.count(related) == before_panel_related + 1);
    let old = related_panel.test_state().1.expect("new season job");
    related_panel.on_video_changed(&page.ctx.content.borrow());
    pump(|| old.is_finished() && server.count(related) == before_panel_related + 2);
    let live = related_panel
        .test_state()
        .1
        .expect("replacement survives old completion");
    assert!(!live.is_finished());
    page.teardown();
    pump(|| live.is_finished());
    window.close();
    release.store(true, std::sync::atomic::Ordering::Release);

    // Metadata genuinely arrives AFTER the current native FileLoaded;
    // installing it must keep the accepted file ready.
    let (server, release) = LocalMock::with_held_response(
        vec![
            ("/pgc/view/web/season", vec![directory]),
            ("/pgc/player/web/v2/playurl", vec![a.clone(), b]),
            (metadata, vec![subtitle_metadata(&media_server)]),
            (
                related,
                vec![serde_json::json!({"code":0,"data":{"season":[]}})],
            ),
            (
                "/x/v2/reply/wbi/main",
                vec![serde_json::json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[]}})],
            ),
        ],
        metadata,
    );
    let (page, window) = readonly_page(pgc(&server, None), &profile, true);
    window.present();
    pump(|| page.player_page.test_session().borrow().is_loaded() && server.count(metadata) == 1);
    let subs = page.player_page.test_subtitles();
    assert!(subs.test_ready());
    assert!(subs.menu_options().is_empty());
    let old = page.subtitle_job.test_handle().expect("metadata A read");
    page.ctx.open_link(&crate::link_open::RichLink::Open(
        bili_api::RichTarget::Url("https://www.bilibili.com/bangumi/play/ep3002?t=0".into()),
    ));
    pump(|| {
        old.is_finished()
            && server.count(metadata) == 2
            && page.player_page.test_session().borrow().is_loaded()
    });
    let current = page
        .subtitle_job
        .test_handle()
        .expect("metadata B read survives cancelled A");
    assert!(!current.is_finished());
    release.store(true, std::sync::atomic::Ordering::Release);
    pump(|| subs.menu_options().len() == 2);
    assert!(subs.test_ready());
    let requests = server.requests();
    let requests = requests
        .iter()
        .filter(|r| r.contains(metadata))
        .collect::<Vec<_>>();
    assert_eq!(
        crate::vod::playback::tests::query(requests[0], "ep_id"),
        Some("3001")
    );
    assert_eq!(
        crate::vod::playback::tests::query(requests[1], "ep_id"),
        Some("3002")
    );
    assert_eq!(
        crate::vod::playback::tests::query(requests[1], "cid"),
        Some("5001")
    );
    assert_eq!(
        crate::vod::playback::tests::query(requests[1], "aid"),
        Some("4002")
    );
    assert_eq!(
        crate::vod::playback::tests::query(requests[1], "season_id"),
        Some("1000")
    );
    page.teardown();
    window.close();

    // Panels omitted from the actual layout are neither constructed nor read.
    let server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season_body()]),
        ("/pgc/player/web/v2/playurl", vec![a]),
        (
            metadata,
            vec![serde_json::json!({"code":0,"data":{"subtitle":{"subtitles":[]}}})],
        ),
    ]);
    let (page, window) = readonly_page(pgc(&server, None), &profile, false);
    assert!(page.comments.borrow().is_none() && page.related.borrow().is_none());
    window.present();
    pump(|| page.player_page.test_session().borrow().is_loaded());
    assert_eq!(server.count(related), 0);
    assert_eq!(server.count("/x/v2/reply/wbi/main"), 0);
    page.teardown();
    window.close();
    assert!(!profile.join("p8-layout.json").exists());
    std::fs::remove_file(media).expect("remove PCM");
}

#[test]
#[ignore = "Xvfb/local mock/PCM/temp XDG_CONFIG_HOME only; no real PGC acceptance"]
fn pgc_autoplay_menu_downgrade_abort_queue_and_guest_teardown_widget_checks() {
    use crate::play_queue::{PlayQueue, QueueItem};
    use crate::vod::playback::tests::preview_body;
    use bili_api::pgc::Access;

    let profile =
        std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("temp profile"));
    assert!(profile.starts_with("/tmp"));
    let settings = crate::danmaku_settings::settings_path();
    std::fs::create_dir_all(settings.parent().expect("settings dir")).expect("temp directory");
    std::fs::write(settings, r#"{"enabled":false}"#).expect("no network danmaku");
    gtk4::init().expect("Xvfb");
    libadwaita::init().expect("adwaita");
    crate::pin_c_numeric_locale();
    playback_mode::set(PlaybackMode::AutoNext).expect("seed AutoNext");

    let media = profile.join("p9-local.wav");
    silent_wav(&media);
    let media_server = LocalMock::media(std::fs::read(&media).expect("local PCM"));
    let dash_a = local_dash(full_body(), &media_server.media_url(), true);
    let mut dash_b = dash_a.clone();
    dash_b["result"]["play_view_business_info"]["episode_info"] =
        serde_json::json!({"ep_id":3002,"aid":4002,"cid":5002,"bvid":"BV1xx411c7mD"});
    let mut preview_a = preview_body(3001);
    preview_a["result"]["video_info"]["durl"][0]["url"] =
        serde_json::json!(media_server.media_url());
    preview_a["result"]["video_info"]["durl"][0]["backup_url"] = serde_json::json!([]);
    preview_a["result"]["video_info"]["durl"][0]["length"] = serde_json::json!(30000);

    let related_path = "/pgc/season/web/related/recommend";
    let related_ok = serde_json::json!({
        "code": 0,
        "data": {
            "season": [{
                "season_id": 2001,
                "title": "推荐番剧",
                "cover": media_server.media_url(),
                "new_ep": {"index_show": "全12话"}
            }]
        }
    });
    let (server, release) = LocalMock::with_held_response(
        vec![
            ("/pgc/view/web/season", vec![season_body()]),
            (
                "/pgc/player/web/v2/playurl",
                vec![
                    dash_a.clone(), // 1: initial ep3001
                    dash_b.clone(), // 2: AutoNext countdown ep3001 -> ep3002
                    dash_a.clone(), // 3: manual switch back to ep3001
                    dash_b.clone(), // 4: switch to ep3002 for related tests
                    dash_a.clone(), // 5: switch back to ep3001 for quality downgrade
                    preview_a,      // 6: quality switch Full -> Preview on ep3001
                    dash_a.clone(), // 7: standalone Preview test won't use this; keep Full for CLI? Wait below
                ],
            ),
            (
                related_path,
                vec![
                    related_ok.clone(), // held & aborted on on_eof(false)
                    related_ok.clone(), // held & aborted on mode -> PauseAtEnd
                    serde_json::json!({"code":0,"data":{"season":[]}}),
                    serde_json::json!({"code":-500,"message":"err"}),
                    related_ok.clone(),
                ],
            ),
            (
                "/x/v2/reply/wbi/main",
                vec![serde_json::json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[]}})],
            ),
        ],
        related_path,
    );

    let (page, window) = readonly_page(pgc(&server, None), &profile, false);
    let session = page.player_page.test_session();
    let player = page.player_page.test_player();
    window.present();
    pump(|| session.borrow().is_loaded());

    // 1. Full PGC ep3001 under AutoNext -> 3s countdown -> ep3002, auto-unpaused;
    //    manual switch back to ep3001 preserves pause=true.
    page.player_page.test_assert_binding(true, true, true);
    assert_eq!(page.player_page.test_mode_tooltip(), None);
    assert!(player.get::<bool>("pause").expect("initially paused"));
    page.on_eof(true);
    assert!(page.autoplay.borrow().as_ref().is_some_and(|p| {
        p.toast.as_ref().is_some_and(|t| t.custom_title().is_some()) && p.related.is_none()
    }));
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3002
        ) && session.borrow().is_loaded()
    });
    assert!(
        !player.get::<bool>("pause").expect("autoplay unpauses"),
        "autoplay countdown must unpause the next PGC episode"
    );
    player.set_pause(true).expect("pause before manual switch");
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
    });
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3001
        ) && session.borrow().is_loaded()
    });
    assert!(
        player.get::<bool>("pause").expect("manual keeps pause"),
        "manual episode switch must keep pause state"
    );

    // 2. EofGate holds EOF while dragging; drag away clears it, release at EOF runs it.
    page.player_page.test_trigger_drag(true);
    page.player_page.test_trigger_eof(true);
    assert!(page.autoplay.borrow().is_none());
    page.player_page.test_trigger_eof(false);
    page.player_page.test_trigger_drag(false);
    assert!(page.autoplay.borrow().is_none());

    player
        .seek(29.85, player::SeekMode::Absolute)
        .expect("seek near end of 30s local PCM");
    page.player_page.test_trigger_drag(true);
    player.set_pause(false).expect("play to EOF while dragging");
    pump(|| player.get::<bool>("eof-reached").unwrap_or(false));
    assert!(
        page.autoplay.borrow().is_none(),
        "EOF mid-drag must stay held by EofGate"
    );
    page.player_page.test_trigger_drag(false);
    assert!(
        page.autoplay.borrow().is_some(),
        "releasing seek bar while still at EOF triggers PGC autoplay"
    );
    page.cancel_autoplay();
    player.set_pause(true).expect("re-pause");
    player
        .seek(0.0, player::SeekMode::Absolute)
        .expect("rewind to 0");
    pump(|| !player.get::<bool>("eof-reached").unwrap_or(true));

    // 3. Group-end ep3002: pgc_related abort on drag-away & mode change,
    //    empty / error stay silent, valid response enters countdown.
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3002),
            start: None,
        },
    });
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3002
        ) && session.borrow().is_loaded()
    });
    page.on_eof(true);
    pump(|| server.count(related_path) == 1);
    let h1 = page
        .autoplay
        .borrow()
        .as_ref()
        .and_then(|p| p.related.as_ref())
        .cloned()
        .expect("related handle 1");
    page.on_eof(false);
    pump(|| h1.is_finished());
    assert!(page.autoplay.borrow().is_none());

    page.on_eof(true);
    pump(|| server.count(related_path) == 2);
    let h2 = page
        .autoplay
        .borrow()
        .as_ref()
        .and_then(|p| p.related.as_ref())
        .cloned()
        .expect("related handle 2");
    playback_mode::set(PlaybackMode::PauseAtEnd).expect("switch mode to PauseAtEnd");
    pump(|| h2.is_finished());
    assert!(page.autoplay.borrow().is_none());

    playback_mode::set(PlaybackMode::AutoNext).expect("restore AutoNext");
    release.store(true, std::sync::atomic::Ordering::Release);
    // Empty list -> silent hold.
    page.on_eof(true);
    pump(|| server.count(related_path) == 3 && page.autoplay.borrow().is_none());
    // Error -> silent hold.
    page.on_eof(true);
    pump(|| server.count(related_path) == 4 && page.autoplay.borrow().is_none());
    // Valid recommendation -> countdown.
    page.on_eof(true);
    pump(|| {
        server.count(related_path) == 5
            && page.autoplay.borrow().as_ref().is_some_and(|p| {
                p.toast.as_ref().is_some_and(|t| t.custom_title().is_some()) && p.related.is_none()
            })
    });
    page.cancel_autoplay();

    // 4. Quality switch Full -> Preview cancels pending autoplay, disables menu
    //    with "试看播完暂停", and never rewrites playback.json.
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
    });
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3001
        ) && session.borrow().is_loaded()
    });
    playback_mode::set(PlaybackMode::LoopList).expect("save LoopList");
    page.on_eof(true);
    assert!(page.autoplay.borrow().is_some());
    page.player_page.test_switch_quality(16);
    pump(|| session.borrow().access() == Some(Access::Preview) && session.borrow().is_loaded());
    assert!(
        page.autoplay.borrow().is_none(),
        "Full -> Preview downgrade must cancel pending autoplay"
    );
    page.player_page.test_assert_binding(true, true, false);
    assert_eq!(
        page.player_page.test_mode_tooltip().as_deref(),
        Some("试看播完暂停")
    );
    assert_eq!(page.mode(), PlaybackMode::PauseAtEnd);
    let saved_after_quality =
        std::fs::read_to_string(playback_mode::settings_path()).expect("read playback.json");
    assert!(saved_after_quality.contains("\"mode\":\"loop_list\""));
    page.player_page.test_select_mode(PlaybackMode::LoopOne);
    assert_eq!(playback_mode::get(), PlaybackMode::LoopList);
    assert_eq!(
        std::fs::read_to_string(playback_mode::settings_path()).expect("read playback.json"),
        saved_after_quality,
        "disabled menu must never rewrite playback.json"
    );
    let related_count_before_preview_eof = server.count(related_path);
    page.on_eof(true);
    assert!(page.autoplay.borrow().is_none());
    assert_eq!(server.count(related_path), related_count_before_preview_eof);

    page.teardown();
    window.close();
    pump(|| !window.is_visible());

    // 5. CLI (progress = false) never attaches mode menu and always holds EOF.
    let cli_server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season_body()]),
        ("/pgc/player/web/v2/playurl", vec![dash_a.clone()]),
    ]);
    let cli_prepared = run(vod::prepare_pgc_page(
        cli_server.client(),
        &PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
        Preference::default(),
        false,
        false,
    ))
    .expect("CLI PGC");
    let (cli_page, cli_window) = readonly_page(cli_prepared, &profile, false);
    cli_window.present();
    pump(|| cli_page.player_page.test_session().borrow().is_loaded());
    assert!(!cli_page.player_page.test_has_sender());
    assert_eq!(cli_page.player_page.test_mode_available(), None);
    assert_eq!(cli_page.mode(), PlaybackMode::PauseAtEnd);
    cli_page.on_eof(true);
    assert!(cli_page.autoplay.borrow().is_none());
    cli_page.teardown();
    cli_window.close();
    pump(|| !cli_window.is_visible());

    // 6. UGC PlayQueue -> switching to PGC leaves queue and follows PGC group,
    //    and guest-mode pop_to_page(&root) tears down and aborts in-flight related.
    let (q_server, q_release) = LocalMock::with_held_response(
        vec![
            ("/pgc/view/web/season", vec![season_body()]),
            ("/pgc/player/web/v2/playurl", vec![dash_a.clone(), dash_b]),
            (
                "/x/player/wbi/playurl",
                vec![local_dash(archive_body(), &media_server.media_url(), false)],
            ),
            (related_path, vec![related_ok]),
        ],
        related_path,
    );
    let q_client = q_server.client();
    let archive_info = bili_api::VideoInfo {
        bvid: "BV1GJ411x7h7".into(),
        aid: 4001,
        title: "fixture archive".into(),
        pic: String::new(),
        owner_name: "fixture UP".into(),
        owner_mid: 42,
        owner_face: String::new(),
        pages: vec![bili_api::VideoPage {
            page: 1,
            cid: 5001,
            part: "P1".into(),
            duration: 30,
            width: 1920,
            height: 1080,
        }],
        desc: String::new(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };
    let mut ugc_prepared = run(vod::prepare_cid(
        q_client.clone(),
        archive_info,
        5001,
        Preference::default(),
        ProgressMode::switch(false, true),
    ))
    .expect("UGC mock");
    ugc_prepared.progress = true;
    ugc_prepared.queue = PlayQueue::new(
        "稍后再看",
        vec![
            QueueItem {
                bvid: "BV1GJ411x7h7".into(),
                title: "q1".into(),
                duration: 30,
            },
            QueueItem {
                bvid: "BV1xx411c7mD".into(),
                title: "q2".into(),
                duration: 30,
            },
        ],
    );
    let q_player = player::Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("ao".into(), "null".into())],
        ..Default::default()
    })
    .expect("local player");
    q_player.set_pause(true).expect("pause");
    let q_window = adw::ApplicationWindow::builder()
        .default_width(1000)
        .default_height(700)
        .build();
    crate::app_window::reset_stale_focus_chain(q_window.upcast_ref());
    let q_toasts = adw::ToastOverlay::new();
    let q_router = crate::link_open::LinkRouter::new(
        q_client.clone(),
        &q_window,
        crate::link_open::LinkHooks {
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            open_dynamic: Rc::new(|_| {}),
            open_article: Rc::new(|_| {}),
            open_prepared: Rc::new(|_| Ok(())),
            open_live: Rc::new(|_| Ok(())),
            toast: Rc::new(|_| {}),
        },
    );
    let mut q_cfg = crate::layout_config::LayoutConfig::default();
    q_cfg.detail.landscape.root = crate::layout_config::Node::Panel(PanelId::Video);
    let q_queue = ugc_prepared.queue.take();
    let q_page = DetailPage::new(DetailOpen {
        player: q_player,
        prepared: ugc_prepared,
        queue: q_queue,
        args: Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        stats: Arc::new(Stats::default()),
        cache: CoverCache::new(q_client),
        layout: q_cfg.detail.clone(),
        store: Rc::new(LayoutStore::new(profile.join("p9-layout.json"), q_cfg)),
        autosave: false,
        toasts: q_toasts.clone(),
        open_space: Rc::new(|_, _| {}),
        open_search: Rc::new(|_| {}),
        router: q_router,
        show_back: true,
        on_back: Some(Box::new(|| {})),
        independent_window_controls: false,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: q_window.clone(),
        own_mid: 0,
        on_subscription_changed: Rc::new(|_, _| {}),
        pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
        initial_paused: false,
        initial_speed: None,
        on_content_changed: None,
        on_before_switch: None,
        open_tab_bg: None,
    });
    let root_page =
        adw::NavigationPage::new(&gtk4::Box::new(gtk4::Orientation::Vertical, 0), "root");
    let navigation = adw::NavigationView::new();
    navigation.set_animate_transitions(false);
    navigation.push(&root_page);
    navigation.push(&q_page.nav_page);
    {
        let q_page_weak = Rc::downgrade(&q_page);
        let nav_tag = q_page.nav_page.clone();
        navigation.connect_popped(move |_, popped| {
            if *popped == nav_tag
                && let Some(page) = q_page_weak.upgrade()
            {
                page.teardown();
            }
        });
    }
    q_toasts.set_child(Some(&navigation));
    q_window.set_content(Some(&q_toasts));
    q_window.present();
    pump(|| q_page.player_page.test_session().borrow().is_loaded());
    assert!(q_page.ctx.queue.borrow().is_some());

    playback_mode::set(PlaybackMode::AutoNext).expect("AutoNext for queue->PGC");
    q_page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
    });
    pump(|| {
        matches!(
            &*q_page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3001
        ) && q_page.player_page.test_session().borrow().is_loaded()
    });
    assert!(
        q_page.ctx.queue.borrow().is_none(),
        "switching from UGC PlayQueue into PGC must exit the queue"
    );
    // EOF follows PGC main group (ep3001 -> ep3002), not PlayQueue (BV1xx411c7mD).
    q_page.on_eof(true);
    pump(|| {
        matches!(
            &*q_page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3002
        ) && q_page.player_page.test_session().borrow().is_loaded()
    });

    // Trigger held pgc_related on ep3002, then pop_to_page(&root_page) as guest mode does.
    q_page.on_eof(true);
    pump(|| q_server.count(related_path) == 1);
    let guest_related = q_page
        .autoplay
        .borrow()
        .as_ref()
        .and_then(|p| p.related.as_ref())
        .cloned()
        .expect("pending guest related");
    let _ = navigation.pop_to_page(&root_page);
    assert!(q_page.torn_down.get());
    assert!(q_page.autoplay.borrow().is_none());
    pump(|| guest_related.is_finished());
    q_release.store(true, std::sync::atomic::Ordering::Release);
    q_window.close();
    pump(|| !q_window.is_visible());
    let _ = playback_mode::set(PlaybackMode::AutoNext);
    std::fs::remove_file(media).expect("remove local PCM");
}

#[test]
#[ignore = "Xvfb/local mock/PCM/temp XDG_CONFIG_HOME only; no real PGC acceptance"]
fn pgc_progress_resume_toast_preview_eof_extent_sync_and_teardown_widget_checks() {
    use crate::vod::playback::tests::preview_body;
    use crate::watch_progress::PlaybackExtent;
    use bili_api::pgc::Access;

    let profile =
        std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("temp profile"));
    assert!(profile.starts_with("/tmp"));
    let settings = crate::danmaku_settings::settings_path();
    std::fs::create_dir_all(settings.parent().expect("settings dir")).expect("temp directory");
    std::fs::write(settings, r#"{"enabled":false}"#).expect("no network danmaku");
    gtk4::init().expect("Xvfb");
    libadwaita::init().expect("adwaita");
    crate::pin_c_numeric_locale();
    playback_mode::set(PlaybackMode::AutoNext).expect("seed AutoNext");

    let media = profile.join("p10-local.wav");
    silent_wav(&media);
    let media_server = LocalMock::media(std::fs::read(&media).expect("local PCM"));

    let mut season = season_body();
    season["result"]["user_status"] = serde_json::json!({
        "progress": {"last_ep_id": 3001, "last_time": 10}
    });
    let mut dash_a = local_dash(full_body(), &media_server.media_url(), true);
    dash_a["result"]["play_view_business_info"]["user_status"] = serde_json::json!({
        "watch_progress": {
            "current_watch_progress": 10000,
            "last_ep_id": 3001,
            "last_time": 10000
        }
    });
    let mut dash_b = local_dash(full_body(), &media_server.media_url(), true);
    dash_b["result"]["play_view_business_info"]["episode_info"] = serde_json::json!({
        "ep_id": 3002,
        "aid": 4002,
        "bvid": "BV1xx411c7mD",
        "cid": 5002
    });
    let mut preview_a = preview_body(3001);
    preview_a["result"]["video_info"]["durl"][0]["url"] =
        serde_json::json!(media_server.media_url());
    preview_a["result"]["video_info"]["durl"][0]["backup_url"] = serde_json::json!([]);
    preview_a["result"]["video_info"]["durl"][0]["length"] = serde_json::json!(30000);

    let server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season]),
        (
            "/pgc/player/web/v2/playurl",
            vec![
                dash_a.clone(),    // 1: initial ss1000 -> ep3001 at 10s
                dash_b.clone(),    // 2: manual switch -> ep3002 Full
                dash_a.clone(),    // 3: manual switch -> ep3001 Full
                preview_a.clone(), // 4: quality switch Full -> Preview on ep3001
                dash_b.clone(),    // 5: switch -> ep3002 Full for teardown finish_report
                dash_a.clone(),    // 6: paused subtitle decoupling check
                dash_a.clone(),    // 7: P3 failure subtitle decoupling check
            ],
        ),
        (
            "/x/v2/history/shadow",
            vec![
                serde_json::json!({"code": 0, "data": false}),
                serde_json::json!({"code": 0, "data": false}),
                serde_json::json!({"code": 0, "data": false}),
                serde_json::json!({"code": 0, "data": false}),
                serde_json::json!({"code": 0, "data": true}),
                serde_json::json!({"code": -500, "message": "err"}),
            ],
        ),
        (
            "/x/click-interface/web/heartbeat",
            vec![serde_json::json!({"code": 0, "message": "0"})],
        ),
        (
            "/x/player/wbi/v2",
            vec![serde_json::json!({
                "code": 0,
                "data": {
                    "aid": 4001,
                    "cid": 5001,
                    "subtitle": {
                        "subtitles": [{
                            "lan": "zh-CN",
                            "lan_doc": "测试中文",
                            "subtitle_url": media_server.media_url(),
                            "type": 0
                        }]
                    }
                }
            })],
        ),
        (
            "/x/v2/reply/wbi/main",
            vec![serde_json::json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[]}})],
        ),
        (
            "/pgc/season/web/related/recommend",
            vec![serde_json::json!({
                "code": 0,
                "data": {
                    "season": [{
                        "season_id": 2001,
                        "title": "推荐番剧",
                        "cover": media_server.media_url(),
                        "new_ep": {"index_show": "全12话"}
                    }]
                }
            })],
        ),
    ]);

    // 1. Initial ss1000 open resumes ep3001 at 10s, shows ResumeNote with real ep title.
    let prepared = run(vod::prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Season(1000),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("resumed pgc");
    assert!(prepared.report);
    let (page, window) = readonly_page(prepared, &profile, false);
    let session = page.player_page.test_session();
    let player = page.player_page.test_player();
    let toasts = window.content().expect("toast overlay");
    window.present();
    pump(|| session.borrow().is_loaded());
    pump(|| {
        widgets(&toasts)
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Label>().ok())
            .any(|l| l.label().contains("从 1 测试第一集 00:10 继续"))
    });
    let restart_btn = widgets(&toasts)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::Button>().ok())
        .find(|b| b.label().as_deref() == Some("从头播放"))
        .expect("resume toast restart button");
    assert_eq!(
        page.player_page.test_reporter_extent(),
        Some(PlaybackExtent::Full)
    );

    // Start reporting on ep3001, then switch to ep3002: finish_report() sends ep3001 End before replacement.
    pump(|| player.get::<f64>("time-pos").unwrap_or(0.0) >= 9.0);
    page.player_page.test_sample_now(12.0, false, false, false);
    pump(|| server.post_bodies("/x/click-interface/web/heartbeat").len() == 1);
    let expected_switch_pos = player
        .get::<f64>("time-pos")
        .ok()
        .filter(|p| p.is_finite() && *p >= 0.0)
        .map_or(12, |p| p as i64);
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3002),
            start: None,
        },
    });
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3002
        ) && session.borrow().is_loaded()
    });
    pump(|| server.post_bodies("/x/click-interface/web/heartbeat").len() >= 2);
    let posts = server.post_bodies("/x/click-interface/web/heartbeat");
    assert!(posts[1].contains("epid=3001"), "{}", posts[1]);
    assert!(posts[1].contains("play_type=4"), "{}", posts[1]);
    assert!(
        posts[1].contains(&format!("played_time={expected_switch_pos}")),
        "{}",
        posts[1]
    );

    // Stale resume toast button from ep3001 must NOT seek ep3002 back to 0.
    page.player_page.seek_to(5.0);
    pump(|| player.get::<f64>("time-pos").unwrap_or(0.0) >= 4.0);
    restart_btn.emit_clicked();
    let context = glib::MainContext::default();
    for _ in 0..10 {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        player.get::<f64>("time-pos").unwrap_or(0.0) >= 4.0,
        "stale resume button must not seek the new episode"
    );

    // 2. Full PGC EOF sends played_time=-1 first, then starts P9 AutoNext countdown.
    page.player_page.test_sample_now(15.0, false, false, false);
    pump(|| server.post_bodies("/x/click-interface/web/heartbeat").len() == 3);
    let before_eof = server.post_bodies("/x/click-interface/web/heartbeat").len();
    page.player_page.test_trigger_eof(true);
    pump(|| {
        server.post_bodies("/x/click-interface/web/heartbeat").len() > before_eof
            && page.autoplay.borrow().is_some()
    });
    let posts = server.post_bodies("/x/click-interface/web/heartbeat");
    let full_eof_beat = posts.last().expect("full eof beat");
    assert!(full_eof_beat.contains("epid=3002"), "{full_eof_beat}");
    assert!(full_eof_beat.contains("play_type=4"), "{full_eof_beat}");
    assert!(full_eof_beat.contains("played_time=-1"), "{full_eof_beat}");
    page.cancel_autoplay();

    // 3. Quality switch Full -> Preview syncs Reporter extent; EofGate + Preview EOF sends clamped seconds, never -1.
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3001),
            start: Some(0.0),
        },
    });
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3001
        ) && session.borrow().is_loaded()
    });
    assert_eq!(
        page.player_page.test_reporter_extent(),
        Some(PlaybackExtent::Full)
    );
    page.player_page.test_switch_quality(16);
    pump(|| session.borrow().access() == Some(Access::Preview) && session.borrow().is_loaded());
    assert_eq!(
        page.player_page.test_reporter_extent(),
        Some(PlaybackExtent::Preview {
            max_pos_s: Some(30.0),
        })
    );
    page.player_page.test_sample_now(45.0, false, false, false);
    pump(|| server.post_bodies("/x/click-interface/web/heartbeat").len() == 5);
    let before_preview_eof = server.post_bodies("/x/click-interface/web/heartbeat").len();
    page.player_page.test_trigger_drag(true);
    page.player_page.test_trigger_eof(true);
    assert!(
        page.autoplay.borrow().is_none(),
        "Preview EOF held and never autoplays"
    );
    pump(|| server.post_bodies("/x/click-interface/web/heartbeat").len() > before_preview_eof);
    let posts = server.post_bodies("/x/click-interface/web/heartbeat");
    let preview_eof_beat = posts.last().expect("preview eof beat");
    assert!(preview_eof_beat.contains("epid=3001"), "{preview_eof_beat}");
    assert!(
        preview_eof_beat.contains("played_time=30"),
        "{preview_eof_beat}"
    );
    assert!(
        !preview_eof_beat.contains("played_time=-1"),
        "{preview_eof_beat}"
    );
    page.player_page.test_trigger_drag(false);

    // 4. Switch to ep3002 and teardown() sends finish_report() for the leaving session.
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3002),
            start: None,
        },
    });
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3002
        ) && session.borrow().is_loaded()
    });
    page.player_page.test_sample_now(22.0, false, false, false);
    pump(|| server.post_bodies("/x/click-interface/web/heartbeat").len() == 7);
    let expected_teardown_pos = player
        .get::<f64>("time-pos")
        .ok()
        .filter(|p| p.is_finite() && *p >= 0.0)
        .map_or(22, |p| p as i64);
    let before_teardown = server.post_bodies("/x/click-interface/web/heartbeat").len();
    page.teardown();
    pump(|| server.post_bodies("/x/click-interface/web/heartbeat").len() > before_teardown);
    let posts = server.post_bodies("/x/click-interface/web/heartbeat");
    let teardown_beat = posts.last().expect("teardown beat");
    assert!(teardown_beat.contains("epid=3002"), "{teardown_beat}");
    assert!(teardown_beat.contains("play_type=4"), "{teardown_beat}");
    assert!(
        teardown_beat.contains(&format!("played_time={expected_teardown_pos}")),
        "{teardown_beat}"
    );
    window.close();
    drop(page);
    pump(|| !window.is_visible());

    // 5. Subtitle decoupling: paused history and P3 failure still install read-only subtitles with zero heartbeats.
    let beats_before_sub_checks = server.post_bodies("/x/click-interface/web/heartbeat").len();
    for label in ["history_paused=true", "P3 history_paused error"] {
        let sub_prepared = run(vod::prepare_pgc_page(
            server.logged_in_client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
            true,
            false,
        ))
        .expect(label);
        assert!(!sub_prepared.report, "{label}");
        let (sub_page, sub_window) = readonly_page(sub_prepared, &profile, false);
        assert!(!sub_page.player_page.test_has_reporter(), "{label}");
        let sub_session = sub_page.player_page.test_session();
        sub_window.present();
        pump(|| {
            sub_session.borrow().is_loaded()
                && !sub_page
                    .player_page
                    .test_subtitles()
                    .menu_options()
                    .is_empty()
        });
        assert_eq!(
            server.post_bodies("/x/click-interface/web/heartbeat").len(),
            beats_before_sub_checks,
            "{label} must never emit heartbeats"
        );
        sub_page.teardown();
        sub_window.close();
        drop(sub_page);
        pump(|| !sub_window.is_visible());
    }

    let _ = playback_mode::set(PlaybackMode::AutoNext);
    std::fs::remove_file(media).expect("remove local PCM");
}

#[test]
#[ignore = "Xvfb/local mock/PCM/temp XDG_CONFIG_HOME only; no real PGC acceptance"]
fn pgc_interactions_danmaku_comments_share_and_up_info_widget_checks() {
    use crate::interact::Status;
    use gtk4::gdk;

    let profile =
        std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("temp profile"));
    assert!(profile.starts_with("/tmp"));
    let settings = crate::danmaku_settings::settings_path();
    std::fs::create_dir_all(settings.parent().expect("settings dir")).expect("temp directory");
    std::fs::write(settings, r#"{"enabled":false}"#).expect("no network danmaku");
    gtk4::init().expect("Xvfb");
    libadwaita::init().expect("adwaita");
    crate::pin_c_numeric_locale();

    let media = profile.join("p11-detail.wav");
    silent_wav(&media);
    let media_server = LocalMock::media(std::fs::read(&media).expect("PCM"));

    let mut season_up = season_body();
    season_up["result"]["up_info"] = serde_json::json!({
        "mid": 88,
        "uname": "番剧官方",
        "avatar": ""
    });
    season_up["result"]["stat"] = serde_json::json!({
        "views": 12000,
        "danmakus": 340,
        "likes": 5,
        "coins": 6,
        "favorite": 7,
        "favorites": 888,
        "reply": 2,
        "share": 1
    });
    season_up["result"]["episodes"][1]["cid"] = serde_json::json!(5002);
    let dash_a = local_dash(full_body(), &media_server.media_url(), true);
    let mut dash_b = dash_a.clone();
    dash_b["result"]["play_view_business_info"]["episode_info"] = serde_json::json!({
        "ep_id": 3002,
        "aid": 4002,
        "bvid": "BV1xx411c7mD",
        "cid": 5002
    });
    let dash_ugc = local_dash(archive_body(), &media_server.media_url(), false);
    let player_meta = |aid: u64, cid: u64, level: i64| {
        let origin = media_server
            .media_url()
            .trim_end_matches("/p6-local.wav")
            .to_owned();
        serde_json::json!({
            "code": 0,
            "data": {
                "aid": aid,
                "cid": cid,
                "level_info": {"current_level": level},
                "permission": "10000,1001",
                "block_time": 0,
                "login_mid_hash": "hash1234",
                "subtitle": {"subtitles": [
                    {"lan": "zh", "lan_doc": "fixture sub", "subtitle_url": format!("{origin}/sub.json"), "type": 0}
                ]}
            }
        })
    };

    // Build IntroPanel layout alongside Video.
    let make_detail_window = |prepared: PreparedVod| {
        let client = prepared.session.client();
        let player = player::Player::new(&player::PlayerOptions {
            hwdec: "no".into(),
            extra: vec![("ao".into(), "null".into())],
            ..Default::default()
        })
        .expect("local player");
        player.set_pause(true).expect("pause");
        let window = adw::ApplicationWindow::builder()
            .default_width(1200)
            .default_height(800)
            .build();
        crate::app_window::reset_stale_focus_chain(window.upcast_ref());
        let toasts = adw::ToastOverlay::new();
        let router = crate::link_open::LinkRouter::new(
            client.clone(),
            &window,
            crate::link_open::LinkHooks {
                open_space: Rc::new(|_, _| {}),
                open_search: Rc::new(|_| {}),
                open_dynamic: Rc::new(|_| {}),
                open_article: Rc::new(|_| {}),
                open_prepared: Rc::new(|_| Ok(())),
                open_live: Rc::new(|_| Ok(())),
                toast: Rc::new(|_| {}),
            },
        );
        use crate::layout_config::{Node, Orientation};
        let mut config = crate::layout_config::LayoutConfig::default();
        config.detail.landscape.root = Node::Split {
            orientation: Orientation::Horizontal,
            ratio: 0.65,
            start: Box::new(Node::Panel(PanelId::Video)),
            end: Box::new(Node::Panel(PanelId::Intro)),
        };
        let page = DetailPage::new(DetailOpen {
            player,
            prepared,
            queue: None,
            args: Args {
                hwdec: "no".into(),
                video_path: crate::VideoPath::GlArea,
                looping: false,
                uri: None,
                dm_file: None,
            },
            stats: Arc::new(Stats::default()),
            cache: CoverCache::new(client),
            layout: config.detail.clone(),
            store: Rc::new(LayoutStore::new(profile.join("p11-layout.json"), config)),
            autosave: false,
            toasts: toasts.clone(),
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            router,
            show_back: true,
            on_back: Some(Box::new(|| {})),
            independent_window_controls: false,
            external_header: false,
            on_expanded: None,
            on_focus_main: None,
            window: window.clone(),
            own_mid: 0,
            on_subscription_changed: Rc::new(|_, _| {}),
            pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
            initial_paused: false,
            initial_speed: None,
            on_content_changed: None,
            on_before_switch: None,
            open_tab_bg: None,
        });
        let nav = adw::NavigationView::new();
        nav.set_animate_transitions(false);
        nav.push(&page.nav_page);
        toasts.set_child(Some(&nav));
        window.set_content(Some(&toasts));
        (page, window)
    };

    // 1. Logged-out PGC with up_info/stat: zero web/info or fav list requests,
    //    InteractBar & share visible, watch_later hidden, up_info & Follow shown,
    //    sender blocked as logged out.
    let out_server = LocalMock::new(vec![
        ("/pgc/view/web/season", vec![season_up.clone()]),
        ("/pgc/player/web/v2/playurl", vec![dash_a.clone()]),
        ("/x/player/wbi/v2", vec![player_meta(4001, 5001, 0)]),
    ]);
    let out_prepared = pgc(&out_server, None);
    let (out_page, out_win) = make_detail_window(out_prepared);
    let out_root = out_page.nav_page.child().expect("root");
    out_win.present();
    pump(|| {
        out_page.player_page.test_session().borrow().is_loaded()
            && out_server.count("/x/player/wbi/v2") == 1
    });
    assert_eq!(out_server.count("/pgc/season/episode/web/info"), 0);
    assert_eq!(out_server.count("/x/v3/fav/folder/created/list-all"), 0);
    assert_eq!(
        out_page.ctx.interactions.model().status(),
        Status::LoggedOut
    );
    assert!(
        !out_page
            .ctx
            .interactions
            .model()
            .can(crate::interact::Op::Like)
    );
    let all_out = widgets(&out_root);
    let labels_out: Vec<String> = all_out
        .iter()
        .filter_map(|w| {
            w.downcast_ref::<gtk4::Label>()
                .map(|l| l.label().to_string())
        })
        .collect();
    assert!(labels_out.iter().any(|l| l == "番剧官方"));
    assert!(labels_out.iter().any(|l| l == "1.2万"));
    assert!(labels_out.iter().any(|l| l == "340"));
    let share_out = all_out
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk4::MenuButton>())
        .find(|b| b.tooltip_text().as_deref() == Some("分享"))
        .expect("share button");
    assert!(share_out.is_visible() && share_out.is_sensitive());
    let watch_later_out = all_out
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk4::Button>())
        .find(|b| b.icon_name().as_deref() == Some(crate::icons::WATCH_LATER))
        .expect("watch_later button");
    assert!(!watch_later_out.is_visible());
    let out_sender = out_page
        .player_page
        .test_danmaku_sender()
        .expect("logged-out playable PGC keeps blocked sender");
    assert_eq!(out_sender.test_limits().blocked, Some("登录后发弹幕"));
    assert_eq!(
        out_page
            .player_page
            .on_key(gdk::Key::q, gdk::ModifierType::empty()),
        glib::Propagation::Stop
    );
    assert_eq!(out_server.count("/pgc/season/episode/web/info"), 0);
    out_page.teardown();
    out_win.close();
    pump(|| !out_win.is_visible());

    // 2. Logged-in PGC with history_paused=true: single 4-param /x/player/wbi/v2
    //    feeds both subtitles & DmRights (held then released), Interactions web/info
    //    (original=2, non-original=1), triple (is_follow=0) + reconcile, fav (type=42),
    //    comments write enabled vs unplayable readonly, danmaku post, Archive switch.
    let (server, meta_release) = LocalMock::with_held_response(
        vec![
            (
                "/x/v2/history/shadow",
                vec![serde_json::json!({"code": 0, "data": true})],
            ),
            ("/pgc/view/web/season", vec![season_up.clone()]),
            ("/pgc/player/web/v2/playurl", vec![dash_a, dash_b]),
            (
                "/x/player/wbi/v2",
                vec![
                    player_meta(4001, 5001, 5),
                    player_meta(4002, 5002, 4),
                    player_meta(4001, 5001, 5),
                ],
            ),
            (
                "/pgc/season/episode/web/info",
                vec![
                    serde_json::json!({
                        "code": 0,
                        "data": {
                            "episode_id": 3001,
                            "stat": {"view": 100, "dm": 20, "like": 555, "coin": 10, "favorite": 30, "reply": 4, "share": 1},
                            "user_community": {"like": 0, "coin_number": 0, "favorite": 0, "is_original": 1}
                        }
                    }),
                    serde_json::json!({
                        "code": 0,
                        "data": {
                            "episode_id": 3001,
                            "stat": {"view": 100, "dm": 20, "like": 556, "coin": 12, "favorite": 31, "reply": 4, "share": 1},
                            "user_community": {"like": 1, "coin_number": 2, "favorite": 1, "is_original": 1}
                        }
                    }),
                    serde_json::json!({
                        "code": 0,
                        "data": {
                            "episode_id": 3002,
                            "stat": {"view": 200, "dm": 30, "like": 88, "coin": 5, "favorite": 9, "reply": 1, "share": 0},
                            "user_community": {"like": 1, "coin_number": 0, "favorite": 0, "is_original": 0}
                        }
                    }),
                ],
            ),
            (
                "/x/web-interface/archive/like",
                vec![serde_json::json!({"code": 0, "message": "0"})],
            ),
            (
                "/pgc/season/episode/like/triple",
                vec![serde_json::json!({
                    "code": 0,
                    "data": {"like": true, "coin": true, "favorite": true, "coin_number": 1}
                })],
            ),
            (
                "/x/v3/fav/folder/created/list-all",
                vec![serde_json::json!({
                    "code": 0,
                    "data": {"list": [{"id": 11, "title": "番剧夹", "media_count": 1, "attr": 0, "fav_state": 0}]}
                })],
            ),
            (
                "/x/v3/fav/resource/deal",
                vec![serde_json::json!({"code": 0, "data": null})],
            ),
            (
                "/x/v2/dm/post",
                vec![
                    serde_json::json!({"code": 0, "data": {"dmid": 777, "dmid_str": "777", "visible": true}}),
                ],
            ),
            ("/x/player/wbi/playurl", vec![dash_ugc]),
            (
                "/x/web-interface/archive/relation",
                vec![serde_json::json!({
                    "code": 0,
                    "data": {"attention": false, "favorite": false, "season_fav": false, "like": false, "coin": 0}
                })],
            ),
        ],
        "/x/player/wbi/v2",
    );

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
    .expect("logged-in playable PGC");
    assert!(!prepared.report, "history_paused=true disables reporting");
    let (page, window) = make_detail_window(prepared);
    let sender = page
        .player_page
        .test_danmaku_sender()
        .expect("logged-in playable PGC attaches sender");
    assert!(sender.test_pending_rights());
    window.present();
    pump(|| {
        page.player_page.test_session().borrow().is_loaded()
            && server.count("/x/player/wbi/v2") == 1
            && page.ctx.interactions.model().status() == Status::Ready
    });
    assert_eq!(
        server.count("/x/player/v2"),
        0,
        "never uses 2-param player_info for PGC"
    );
    assert!(
        sender.test_pending_rights(),
        "held 4-param request still pending"
    );
    meta_release.store(true, std::sync::atomic::Ordering::Release);
    pump(|| {
        !sender.test_pending_rights() && page.player_page.test_subtitles().menu_options().len() == 2
    });
    assert_eq!(
        server.count("/x/player/wbi/v2"),
        1,
        "single 4-param request serves both"
    );
    let lim = sender.test_limits();
    assert_eq!(
        (
            lim.blocked,
            lim.max_chars,
            lim.top_bottom,
            lim.color,
            lim.assumed
        ),
        (None, 100, true, true, false)
    );
    assert_eq!(sender.test_target_vod(), Some((4001, 5001)));

    // Post PGC danmaku via actual entry widget.
    let dm_entry = sender.test_entry();
    dm_entry.set_text("hello pgc danmaku");
    dm_entry.emit_activate();
    pump(|| server.post_bodies("/x/v2/dm/post").len() == 1);
    let dm_post = &server.post_bodies("/x/v2/dm/post")[0];
    assert!(
        dm_post.contains("aid=4001") && dm_post.contains("oid=5001") && dm_post.contains("type=1"),
        "{dm_post}"
    );

    // Per-episode stat, original coin cap=2, SeasonSub=0, Q shortcut, triple + reconcile.
    let ix = &page.ctx.interactions;
    assert_eq!(ix.season_sub().id(), 0);
    assert_eq!(ix.model().coin_limit(), 2);
    assert_eq!(ix.model().like_count(), 555);
    assert!(CommentsHost::write_allowed(page.ctx.as_ref()));
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::q, gdk::ModifierType::empty()),
        glib::Propagation::Stop
    );
    pump(|| ix.model().liked() && ix.model().like_count() == 556);
    assert!(server.post_bodies("/x/web-interface/archive/like")[0].contains("aid=4001"));

    ix.triple();
    pump(|| {
        ix.model().faved()
            && ix.model().coins() == 2
            && server.count("/pgc/season/episode/web/info") >= 2
    });
    let triple_post = &server.post_bodies("/pgc/season/episode/like/triple")[0];
    assert!(
        triple_post.contains("ep_id=3001") && triple_post.contains("is_follow=0"),
        "{triple_post}"
    );

    // FavDialog -> list-all type=42 & resource/deal type=42 platform=web.
    ix.open_fav();
    let dialog = gtk4::Window::list_toplevels()
        .into_iter()
        .find_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .expect("fav dialog");
    pump(|| {
        server.count("/x/v3/fav/folder/created/list-all") == 1
            && widgets(dialog.upcast_ref())
                .into_iter()
                .any(|w| w.downcast_ref::<gtk4::CheckButton>().is_some())
    });
    let fav_check = widgets(dialog.upcast_ref())
        .into_iter()
        .find_map(|w| w.downcast::<gtk4::CheckButton>().ok())
        .expect("folder check");
    fav_check.set_active(true);
    dialog.response("confirm");
    pump(|| server.post_bodies("/x/v3/fav/resource/deal").len() == 1);
    let fav_req = server
        .requests()
        .into_iter()
        .find(|r| r.contains("/x/v3/fav/folder/created/list-all"))
        .expect("list-all req");
    assert_eq!(
        crate::vod::playback::tests::query(&fav_req, "type"),
        Some("42")
    );
    assert_eq!(
        crate::vod::playback::tests::query(&fav_req, "rid"),
        Some("4001")
    );
    let deal_post = &server.post_bodies("/x/v3/fav/resource/deal")[0];
    assert!(
        deal_post.contains("rid=4001")
            && deal_post.contains("type=42")
            && deal_post.contains("add_media_ids=11")
            && deal_post.contains("platform=web"),
        "{deal_post}"
    );
    dialog.close();

    // Switch to ep3002 (is_original=0 -> coin_limit=1, liked=true, sender moves to 4002/5002).
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3002),
            start: None,
        },
    });
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3002
        ) && page.player_page.test_session().borrow().is_loaded()
            && ix.model().status() == Status::Ready
            && !sender.test_pending_rights()
    });
    assert_eq!(ix.model().coin_limit(), 1);
    assert!(ix.model().liked() && ix.model().like_count() == 88);
    assert_eq!(sender.test_target_vod(), Some((4002, 5002)));
    assert_eq!(server.count("/x/player/wbi/v2"), 2);

    // Unplayable PGC episode keeps comments read-only & suspends interactions.
    let mut unplayable_season: bili_api::PgcSeason = {
        let mut s = season_body();
        s["result"]["episodes"][0]["aid"] = serde_json::json!(0);
        s["result"]["episodes"][0]["cid"] = serde_json::json!(0);
        let u_srv = LocalMock::new(vec![("/pgc/view/web/season", vec![s])]);
        run(u_srv.client().pgc_season(PgcId::Season(1000))).expect("unplayable")
    };
    unplayable_season.up_info = None;
    unplayable_season.stat = None;
    let unplayable_ep = unplayable_season.episodes[0].clone();
    let unplayable_content = VodContent::Pgc {
        season: unplayable_season,
        current: unplayable_ep,
    };
    *page.ctx.content.borrow_mut() = unplayable_content.clone();
    reset_interactions(ix, &unplayable_content);
    for panel in page.panels.borrow().iter() {
        panel.on_video_changed(&unplayable_content);
    }
    assert!(!CommentsHost::write_allowed(page.ctx.as_ref()));
    assert_eq!(ix.aid(), 0);

    // Season without up_info hides owner_row & stats in IntroPanel;
    // switching back to Archive restores watch_later.
    let intro_widget = page.panels.borrow()[0].widget();
    let labels_no_up: Vec<String> = widgets(&intro_widget)
        .into_iter()
        .filter(|w| w.is_visible())
        .filter_map(|w| {
            w.downcast_ref::<gtk4::Label>()
                .map(|l| l.label().to_string())
        })
        .collect();
    assert!(!labels_no_up.iter().any(|l| l == "番剧官方"));

    let ugc_info = bili_api::VideoInfo {
        bvid: "BV1GJ411x7h7".into(),
        aid: 4001,
        title: "fixture archive".into(),
        pic: String::new(),
        owner_name: "fixture UP".into(),
        owner_mid: 42,
        owner_face: String::new(),
        pages: vec![bili_api::VideoPage {
            page: 1,
            cid: 5001,
            part: "P1".into(),
            duration: 30,
            width: 1920,
            height: 1080,
        }],
        desc: String::new(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };
    let ugc_prepared = run(vod::prepare_cid(
        server.logged_in_client(),
        ugc_info,
        5001,
        Preference::default(),
        ProgressMode::switch(true, false),
    ))
    .expect("UGC restore");
    page.apply_prepared(ugc_prepared, SwitchDecision::Keep, None);
    pump(|| page.player_page.test_session().borrow().is_loaded());
    assert!(!ix.is_pgc());
    assert!(CommentsHost::write_allowed(page.ctx.as_ref()));
    let watch_later_ugc = widgets(&intro_widget)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::Button>().ok())
        .find(|b| b.icon_name().as_deref() == Some(crate::icons::WATCH_LATER))
        .expect("watch_later button");
    assert!(watch_later_ugc.is_visible());

    page.teardown();
    window.close();
    drop(page);
    pump(|| !window.is_visible());
    std::fs::remove_file(media).expect("remove local PCM");
}

#[test]
fn orientation_helpers_handle_missing_dims_and_dar_boundary() {
    assert_eq!(kind_for_dar(16.0 / 9.0), Some(DetailKind::Landscape));
    assert_eq!(kind_for_dar(1.0), Some(DetailKind::Landscape));
    assert_eq!(kind_for_dar(4.0 / 3.0), Some(DetailKind::Landscape));
    assert_eq!(kind_for_dar(9.0 / 16.0), Some(DetailKind::Portrait));
    assert_eq!(kind_for_dar(0.99), Some(DetailKind::Portrait));
    assert_eq!(kind_for_dar(0.0), None);
    assert_eq!(kind_for_dar(-1.0), None);
    assert_eq!(kind_for_dar(f64::NAN), None);
    assert_eq!(kind_for_dar(f64::INFINITY), None);

    let archive = |w: u32, h: u32| {
        VodContent::Archive(bili_api::VideoInfo {
            bvid: "BV1orient".into(),
            aid: 1,
            title: "t".into(),
            pic: String::new(),
            owner_name: String::new(),
            owner_mid: 0,
            owner_face: String::new(),
            pages: vec![bili_api::VideoPage {
                page: 1,
                cid: 11,
                part: String::new(),
                duration: 60,
                width: w,
                height: h,
            }],
            desc: String::new(),
            pubdate: 0,
            stat: Default::default(),
            season: None,
            copyright: 1,
            no_reprint: false,
            argue_msg: String::new(),
        })
    };
    assert_eq!(
        known_kind_for_content(&archive(1920, 1080), 11, None),
        Some(DetailKind::Landscape)
    );
    assert_eq!(
        known_kind_for_content(&archive(1080, 1920), 11, None),
        Some(DetailKind::Portrait)
    );
    assert_eq!(
        known_kind_for_content(&archive(1080, 1080), 11, None),
        Some(DetailKind::Landscape)
    );
    assert_eq!(known_kind_for_content(&archive(0, 0), 11, None), None);
    let server = mock();
    let pgc_content = pgc(&server, None).content;
    assert_eq!(known_kind_for_content(&pgc_content, 5001, None), None);
    assert_eq!(
        known_kind_for_content(&pgc_content, 5001, Some((720, 1280))),
        Some(DetailKind::Portrait)
    );
    assert_eq!(
        known_kind_for_content(&pgc_content, 5001, Some((1920, 1080))),
        Some(DetailKind::Landscape)
    );
}

#[test]
#[ignore = "Xvfb only, local media and temporary XDG_CONFIG_HOME; no keyring or account"]
fn detail_orientation_rebuild_reuses_player_and_defers_fullscreen() {
    use crate::playback_mode::VideoAspectMode;

    if crate::pages::settings::tests::isolate_widget_test(
        "pages::detail::tests::detail_orientation_rebuild_reuses_player_and_defers_fullscreen",
    ) {
        return;
    }
    gtk4::init().expect("display");
    adw::init().expect("adw");
    crate::pin_c_numeric_locale();
    let profile = crate::config::config_dir();
    assert!(profile.starts_with(std::env::temp_dir()));

    let media = profile.join("orient-silent.wav");
    silent_wav(&media);
    let media_str = media.to_str().expect("utf8 path");
    let dash_body = local_dash(archive_body(), media_str, false);

    let server = LocalMock::new(vec![
        (
            "/x/player/wbi/playurl",
            vec![
                dash_body.clone(),
                dash_body.clone(),
                dash_body.clone(),
                dash_body.clone(),
            ],
        ),
        (
            "/x/player/wbi/v2",
            vec![
                serde_json::json!({"code":0,"data":{"subtitle":{"subtitles":[]}}}),
                serde_json::json!({"code":0,"data":{"subtitle":{"subtitles":[]}}}),
                serde_json::json!({"code":0,"data":{"subtitle":{"subtitles":[]}}}),
                serde_json::json!({"code":0,"data":{"subtitle":{"subtitles":[]}}}),
            ],
        ),
    ]);

    let prep = |bvid: &str, aid: u64, cid: u64, w: u32, h: u32| {
        run(vod::prepare_cid(
            server.client(),
            orientation_info(bvid, aid, cid, w, h),
            cid,
            Preference::default(),
            ProgressMode::switch(true, false),
        ))
        .expect("prepared archive")
    };

    // Set default aspect in playback settings to verify restream resets to saved default.
    playback_mode::update(|s| {
        s.aspect = VideoAspectMode::Ratio16x9;
        s.detail_default_fit = true;
    })
    .expect("seed settings");

    let initial = prep("BV1land01", 101, 201, 1920, 1080);
    let player = player::Player::new(&player::PlayerOptions {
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
    let player_weak = Arc::downgrade(&player);
    let window = adw::ApplicationWindow::builder()
        .default_width(1200)
        .default_height(720)
        .build();
    let toasts = adw::ToastOverlay::new();
    let config = crate::layout_config::LayoutConfig::default();
    let store = Rc::new(LayoutStore::new(
        profile.join("orient-layout.json"),
        config.clone(),
    ));
    let router = crate::link_open::LinkRouter::new(
        server.client(),
        &window,
        crate::link_open::LinkHooks {
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            open_dynamic: Rc::new(|_| {}),
            open_article: Rc::new(|_| {}),
            open_prepared: Rc::new(|_| Ok(())),
            open_live: Rc::new(|_| Ok(())),
            toast: Rc::new(|_| {}),
        },
    );
    let page = DetailPage::new(DetailOpen {
        player: Arc::clone(&player),
        prepared: initial,
        queue: None,
        args: Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        stats: Arc::new(Stats::default()),
        cache: CoverCache::new(server.client()),
        layout: config.detail,
        store,
        autosave: true,
        toasts: toasts.clone(),
        open_space: Rc::new(|_, _| {}),
        open_search: Rc::new(|_| {}),
        router,
        show_back: true,
        on_back: Some(Box::new(|| {})),
        independent_window_controls: false,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: window.clone(),
        own_mid: 0,
        on_subscription_changed: Rc::new(|_, _| {}),
        pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
        initial_paused: false,
        initial_speed: None,
        on_content_changed: None,
        on_before_switch: None,
        open_tab_bg: None,
    });
    let nav = adw::NavigationView::new();
    nav.set_animate_transitions(false);
    let home = adw::NavigationPage::with_tag(
        &gtk4::Box::new(gtk4::Orientation::Vertical, 0),
        "Home",
        "home",
    );
    nav.add(&home);
    nav.push(&page.nav_page);
    toasts.set_child(Some(&nav));
    window.set_content(Some(&toasts));
    window.present();
    pump(|| page.player_page.test_session().borrow().is_loaded());

    // Initial state: Landscape, aspect initialized from saved default (Ratio16x9).
    let player_ptr = Rc::as_ptr(&page.player_page);
    let video_widget = page.player_page.widget().clone();
    assert_eq!(page.test_kind(), DetailKind::Landscape);
    assert_eq!(
        page.player_page.test_aspect_mode(),
        VideoAspectMode::Ratio16x9
    );

    // Bidirectional sync for `detail_default_fit`: Settings → open DetailPage → Settings.
    assert!(!page.layout.borrow().fit_user_off());
    playback_mode::update(|s| s.detail_default_fit = false).expect("disable fit in settings");
    assert!(page.layout.borrow().fit_user_off());
    playback_mode::update(|s| s.detail_default_fit = true).expect("re-enable fit in settings");
    assert!(!page.layout.borrow().fit_user_off());

    // Temporary OSD aspect switch does NOT overwrite saved default and does NOT rebuild layout.
    let surface = &page.chrome.as_ref().expect("chrome").surface;
    let root_before = surface.first_child().expect("root");
    page.player_page
        .test_set_aspect_mode(VideoAspectMode::Ratio4x3);
    assert_eq!(playback_mode::settings().aspect, VideoAspectMode::Ratio16x9);
    assert_eq!(page.test_kind(), DetailKind::Landscape);
    assert_eq!(surface.first_child(), Some(root_before.clone()));

    // Same-orientation restream keeps the layout tree intact (zero rebuild) and resets aspect to saved default.
    page.test_apply_prepared(prep("BV1land02", 102, 202, 1920, 1080));
    pump(|| page.player_page.test_session().borrow().is_loaded());
    assert_eq!(page.test_kind(), DetailKind::Landscape);
    assert_eq!(surface.first_child(), Some(root_before.clone()));
    assert_eq!(
        page.player_page.test_aspect_mode(),
        VideoAspectMode::Ratio16x9
    );

    // Switch to a portrait video (API dims): rebuilds to Portrait while reusing the exact same PlayerPage.
    page.test_apply_prepared(prep("BV1port01", 103, 203, 1080, 1920));
    pump(|| page.player_page.test_session().borrow().is_loaded());
    assert_eq!(page.test_kind(), DetailKind::Portrait);
    assert_eq!(Rc::as_ptr(&page.player_page), player_ptr);
    assert!(video_widget.is_ancestor(surface));
    let portrait_root = surface.first_child().expect("portrait root");
    assert_ne!(portrait_root, root_before);

    // Fullscreen + mpv natural DAR back to Landscape: defers until fullscreen exit.
    page.test_set_fullscreen(true);
    page.player_page.test_emit_display_aspect(16.0 / 9.0);
    assert_eq!(
        page.test_kind(),
        DetailKind::Portrait,
        "must not rebuild while fullscreen"
    );
    assert_eq!(page.test_pending_kind(), Some(DetailKind::Landscape));
    assert_eq!(surface.first_child(), Some(portrait_root.clone()));

    // Exiting fullscreen immediately flushes pending orientation and rebuilds to Landscape.
    page.test_set_fullscreen(false);
    assert_eq!(page.test_kind(), DetailKind::Landscape);
    assert_eq!(page.test_pending_kind(), None);
    assert_eq!(Rc::as_ptr(&page.player_page), player_ptr);
    assert!(video_widget.is_ancestor(surface));
    assert_ne!(surface.first_child(), Some(portrait_root.clone()));

    // A real window-fill exit can replace the layout callback synchronously.
    let key = |key| {
        assert_eq!(
            page.player_page
                .on_key(key, gtk4::gdk::ModifierType::empty()),
            glib::Propagation::Stop
        )
    };
    key(gtk4::gdk::Key::t);
    assert!(!page.chrome.as_ref().unwrap().header.is_visible());
    page.player_page.test_emit_display_aspect(9.0 / 16.0);
    assert_eq!(page.test_pending_kind(), Some(DetailKind::Portrait));
    assert_eq!(page.test_kind(), DetailKind::Landscape);
    key(gtk4::gdk::Key::Escape);
    assert_eq!(page.test_kind(), DetailKind::Portrait);
    assert!(page.chrome.as_ref().unwrap().header.is_visible());
    assert_eq!(Rc::as_ptr(&page.player_page), player_ptr);

    // Popping the detail page while the window stays open must release
    // DetailPage, PlayerPage, the video widget, and Player with zero cycles.
    let page_weak = Rc::downgrade(&page);
    let player_page_weak = Rc::downgrade(&page.player_page);
    let video_weak = video_widget.downgrade();
    drop(root_before);
    drop(portrait_root);
    drop(video_widget);
    nav.pop();
    page.teardown();
    drop(page);
    drop(player);
    pump(|| {
        page_weak.upgrade().is_none()
            && player_page_weak.upgrade().is_none()
            && video_weak.upgrade().is_none()
            && player_weak.upgrade().is_none()
    });
    assert!(
        page_weak.upgrade().is_none(),
        "DetailPage leaked after rebuild"
    );
    assert!(
        player_page_weak.upgrade().is_none(),
        "PlayerPage leaked after rebuild"
    );
    assert!(
        video_weak.upgrade().is_none(),
        "video widget leaked after rebuild"
    );
    assert!(
        player_weak.upgrade().is_none(),
        "Player Arc leaked after rebuild"
    );
    window.destroy();
    let _ = std::fs::remove_file(&media);
}

#[test]
#[ignore = "Xvfb only, local media and temporary XDG_CONFIG_HOME; no keyring or account"]
fn autoplay_switch_edge_cases_widget_checks() {
    use crate::play_queue::{PlayQueue, QueueItem};
    use std::sync::atomic::Ordering;

    if crate::pages::settings::tests::isolate_widget_test(
        "pages::detail::tests::autoplay_switch_edge_cases_widget_checks",
    ) {
        return;
    }
    gtk4::init().expect("Xvfb display");
    adw::init().expect("adw");
    crate::pin_c_numeric_locale();
    let profile = crate::config::config_dir();
    assert!(profile.starts_with(std::env::temp_dir()));
    let dm_settings = crate::danmaku_settings::settings_path();
    std::fs::create_dir_all(dm_settings.parent().expect("settings dir")).expect("dir");
    std::fs::write(&dm_settings, r#"{"enabled":false}"#).expect("disable network dm");

    let media = profile.join("p4-edge-local.wav");
    silent_wav(&media);
    let media_server = LocalMock::media(std::fs::read(&media).expect("PCM"));
    let dash = local_dash(archive_body(), &media_server.media_url(), false);

    let archive_view = |bvid: &str, aid: u64, cids: (u64, u64)| {
        serde_json::json!({
            "code": 0,
            "data": {
                "bvid": bvid,
                "aid": aid,
                "title": format!("fixture {bvid}"),
                "owner": {"mid": 42, "name": "fixture UP", "face": ""},
                "desc": "",
                "pubdate": 0,
                "stat": {},
                "copyright": 1,
                "pages": [
                    {"page": 1, "cid": cids.0, "part": "P1", "duration": 30, "dimension": {"width": 1920, "height": 1080}},
                    {"page": 2, "cid": cids.1, "part": "P2", "duration": 30, "dimension": {"width": 1920, "height": 1080}}
                ]
            }
        })
    };

    let (server, playurl_release) = LocalMock::with_held_response(
        vec![
            (
                "/x/web-interface/view",
                vec![
                    archive_view("BV1edge0002", 4002, (5101, 5102)),
                    archive_view("BV1edge0001", 4001, (5001, 5002)),
                ],
            ),
            (
                "/x/player/wbi/playurl",
                vec![
                    dash.clone(), // 1: initial P1
                    dash.clone(), // 2: R1 EOF manual switch -> P2
                    dash.clone(), // 3: R1 mid-video paused manual switch -> P1
                    dash.clone(), // 4: R1 EOF queue jump -> BV1edge0002
                    dash.clone(), // 5: R2 held autoplay switch -> P2 (paused once in flight)
                    dash.clone(), // 6: R2 held autoplay switch -> BV1edge0001 (paused twice in flight)
                ],
            ),
            (
                "/x/player/wbi/v2",
                vec![serde_json::json!({"code":0,"data":{"subtitle":{"subtitles":[]}}}); 8],
            ),
            (
                "/x/web-interface/archive/related",
                vec![serde_json::json!({
                    "code": 0,
                    "data": [{
                        "bvid": "BV1edge0001",
                        "title": "fixture BV1edge0001",
                        "owner": {"name": "fixture UP", "mid": 42, "face": ""},
                        "pic": "",
                        "duration": 30,
                        "stat": {}
                    }]
                })],
            ),
        ],
        "/x/player/wbi/playurl",
    );
    // Start unheld for initial open & R1 checks.
    playurl_release.store(true, Ordering::Release);

    let info_1 = bili_api::VideoInfo {
        bvid: "BV1edge0001".into(),
        aid: 4001,
        title: "fixture BV1edge0001".into(),
        pic: String::new(),
        owner_name: "fixture UP".into(),
        owner_mid: 42,
        owner_face: String::new(),
        pages: vec![
            bili_api::VideoPage {
                page: 1,
                cid: 5001,
                part: "P1".into(),
                duration: 30,
                width: 1920,
                height: 1080,
            },
            bili_api::VideoPage {
                page: 2,
                cid: 5002,
                part: "P2".into(),
                duration: 30,
                width: 1920,
                height: 1080,
            },
        ],
        desc: String::new(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };

    playback_mode::set(PlaybackMode::PauseAtEnd).expect("seed PauseAtEnd");
    let mut initial = run(vod::prepare_cid(
        server.client(),
        info_1,
        5001,
        Preference::default(),
        ProgressMode::switch(false, true),
    ))
    .expect("initial archive");
    initial.progress = true;
    let queue = PlayQueue::new(
        "稍后再看",
        vec![
            QueueItem {
                bvid: "BV1edge0001".into(),
                title: "q1".into(),
                duration: 30,
            },
            QueueItem {
                bvid: "BV1edge0002".into(),
                title: "q2".into(),
                duration: 30,
            },
        ],
    );

    // Audio-only PCM WAV has no video track; `keep-open=always` reproduces the
    // exact `keep-open=yes` EOF `pause=yes` behavior mpv applies to video files.
    let player = player::Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![
            ("ao".into(), "null".into()),
            ("keep-open".into(), "always".into()),
        ],
        ..Default::default()
    })
    .expect("local player");
    let player_weak = Arc::downgrade(&player);
    let window = adw::ApplicationWindow::builder()
        .default_width(1000)
        .default_height(700)
        .build();
    crate::app_window::reset_stale_focus_chain(window.upcast_ref());
    let toasts = adw::ToastOverlay::new();
    let router = crate::link_open::LinkRouter::new(
        server.client(),
        &window,
        crate::link_open::LinkHooks {
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            open_dynamic: Rc::new(|_| {}),
            open_article: Rc::new(|_| {}),
            open_prepared: Rc::new(|_| Ok(())),
            open_live: Rc::new(|_| Ok(())),
            toast: Rc::new(|_| {}),
        },
    );
    let mut config = crate::layout_config::LayoutConfig::default();
    config.detail.landscape.root = crate::layout_config::Node::Panel(PanelId::Video);
    let page = DetailPage::new(DetailOpen {
        player: Arc::clone(&player),
        prepared: initial,
        queue,
        args: Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        stats: Arc::new(Stats::default()),
        cache: CoverCache::new(server.client()),
        layout: config.detail.clone(),
        store: Rc::new(LayoutStore::new(profile.join("p4-layout.json"), config)),
        autosave: false,
        toasts: toasts.clone(),
        open_space: Rc::new(|_, _| {}),
        open_search: Rc::new(|_| {}),
        router,
        show_back: true,
        on_back: Some(Box::new(|| {})),
        independent_window_controls: false,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: window.clone(),
        own_mid: 0,
        on_subscription_changed: Rc::new(|_, _| {}),
        pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
        initial_paused: false,
        initial_speed: None,
        on_content_changed: None,
        on_before_switch: None,
        open_tab_bg: None,
    });
    let nav = adw::NavigationView::new();
    nav.set_animate_transitions(false);
    let home = adw::NavigationPage::with_tag(
        &gtk4::Box::new(gtk4::Orientation::Vertical, 0),
        "Home",
        "home",
    );
    nav.add(&home);
    nav.push(&page.nav_page);
    toasts.set_child(Some(&nav));
    window.set_content(Some(&toasts));
    window.present();
    let session = page.player_page.test_session();
    pump(|| session.borrow().is_loaded());

    let play_to_real_eof = |player: &player::Player, page: &DetailPage| {
        player
            .seek(29.85, player::SeekMode::Absolute)
            .expect("seek near end");
        page.player_page.resume_playing();
        pump(|| page.player_page.is_at_eof() && player.get::<bool>("pause").unwrap_or(false));
        assert!(
            player.get::<bool>("pause").expect("keep-open pause"),
            "mpv keep-open pauses at EOF"
        );
        assert!(
            !page.player_page.is_user_paused(),
            "user did not pause before reaching EOF"
        );
    };

    // --- R1a: Natural EOF stop -> manual part switch auto-unpauses ---
    play_to_real_eof(&player, &page);
    page.switch(PlayTarget::Cid(5002));
    pump(|| page.ctx.current_cid.get() == 5002 && session.borrow().is_loaded());
    assert!(
        !player
            .get::<bool>("pause")
            .expect("pause after EOF manual switch"),
        "R1: manual part switch after EOF must auto-play"
    );

    // --- R1b: Mid-video manual pause -> manual part switch stays paused ---
    page.player_page.toggle_pause();
    assert!(player.get::<bool>("pause").expect("mid-video paused"));
    assert!(page.player_page.is_user_paused());
    assert!(!page.player_page.is_at_eof());
    page.switch(PlayTarget::Cid(5001));
    pump(|| page.ctx.current_cid.get() == 5001 && session.borrow().is_loaded());
    assert!(
        player.get::<bool>("pause").expect("pause preserved"),
        "R1: mid-video manual pause must be preserved across manual switch"
    );

    // --- R1c: Natural EOF stop -> manual queue jump auto-unpauses ---
    play_to_real_eof(&player, &page);
    page.jump_queue(1);
    pump(|| page.ctx.current_cid.get() == 5101 && session.borrow().is_loaded());
    assert!(
        !player
            .get::<bool>("pause")
            .expect("queue jump after EOF unpauses"),
        "R1: manual queue switch after EOF must auto-play"
    );

    // --- R2a: Countdown active at EOF -> toggle_pause flips user intent & cancels countdown ---
    playback_mode::set(PlaybackMode::AutoNext).expect("AutoNext");
    play_to_real_eof(&player, &page);
    pump(|| page.autoplay.borrow().is_some());
    page.player_page.toggle_pause();
    assert!(
        page.player_page.is_user_paused(),
        "R2: toggle_pause at EOF must record user_paused=true instead of flipping mpv keep-open pause to false"
    );
    assert!(
        page.autoplay.borrow().is_none(),
        "R2: pausing during countdown must cancel pending autoplay"
    );
    // Toggle back to unpaused intent before next check.
    page.player_page.toggle_pause();
    assert!(!page.player_page.is_user_paused());

    // --- R2b: Countdown expires -> playurl in flight -> toggle_pause ONCE -> loads PAUSED ---
    playurl_release.store(false, Ordering::Release);
    page.on_eof(true);
    pump(|| page.autoplay.borrow().is_some());
    // Wait for the 3s countdown to fire and launch the held playurl worker.
    pump(|| page.switch_worker.borrow().is_some());
    page.player_page.toggle_pause();
    assert!(page.player_page.is_user_paused());
    playurl_release.store(true, Ordering::Release);
    pump(|| page.ctx.current_cid.get() == 5102 && session.borrow().is_loaded());
    assert!(
        player
            .get::<bool>("pause")
            .expect("pause respected after in-flight toggle"),
        "R2: pressing pause while autoplay switch is in flight must keep the new video paused"
    );
    assert!(page.player_page.is_user_paused());

    // --- R2c: Countdown expires -> playurl in flight -> pause then resume TWICE -> loads PLAYING ---
    play_to_real_eof(&player, &page);
    playurl_release.store(false, Ordering::Release);
    // Already at EOF (last part of last queue item -> related BV1edge0001 -> countdown).
    pump(|| page.autoplay.borrow().is_some());
    pump(|| page.switch_worker.borrow().is_some());
    page.player_page.toggle_pause();
    assert!(page.player_page.is_user_paused());
    page.player_page.toggle_pause();
    assert!(!page.player_page.is_user_paused());
    playurl_release.store(true, Ordering::Release);
    pump(|| page.ctx.current_cid.get() == 5001 && session.borrow().is_loaded());
    assert!(
        !player.get::<bool>("pause").expect("resumed in flight"),
        "R2: pausing then resuming while switch is in flight must resume playback"
    );
    assert!(!page.player_page.is_user_paused());

    // --- R3a: Natural EOF during drag, then release before EOF -> resumes & later triggers EOF ---
    page.player_page.seek_to(29.2);
    pump(|| player.get::<f64>("time-pos").unwrap_or(0.0) >= 28.5);
    assert!(!player.get::<bool>("pause").expect("playing before drag"));
    page.player_page.test_set_dragging(true);
    page.player_page.test_drag_to(30.0);
    // Previewing does not seek: wait for the playing file to naturally reach
    // EOF mid-drag (keep-open sets mpv pause=true, EofGate holds it).
    pump(|| {
        player.get::<bool>("eof-reached").unwrap_or(false)
            && player.get::<bool>("pause").unwrap_or(false)
    });
    assert!(
        player
            .get::<bool>("pause")
            .expect("keep-open set pause mid-drag")
    );
    assert!(
        page.autoplay.borrow().is_none(),
        "EOF mid-drag must stay held by EofGate"
    );
    // Rapid preview moves ending 0.6s before EOF, then one seek on release.
    page.player_page.test_drag_to(29.8);
    page.player_page.test_drag_to(29.6);
    page.player_page.test_drag_to(29.4);
    page.player_page.test_set_dragging(false);
    assert!(
        page.autoplay.borrow().is_none(),
        "R3: releasing drag after seeking away from EOF must drop stale held EOF"
    );
    assert!(
        !player.get::<bool>("pause").expect("ghost pause cleared"),
        "R3: dragging past EOF and back must clear keep-open ghost pause"
    );
    // Must naturally play the remaining ~0.6s to EOF and open the AutoNext countdown.
    pump(|| page.autoplay.borrow().is_some());
    page.cancel_autoplay();

    // --- R3b: Non-drag seek (arrow key / click) leaving EOF auto-resumes when not user-paused ---
    assert!(page.player_page.is_at_eof());
    assert!(!page.player_page.is_user_paused());
    page.player_page.seek_to(25.0);
    assert!(
        !player
            .get::<bool>("pause")
            .expect("seek leaving EOF unpauses"),
        "R3: seeking back from natural EOF must resume playback"
    );

    // --- R3c: restart_from_zero immediately syncs visible OSD timeline and stays silent when hidden ---
    pump(|| player.get::<f64>("time-pos").unwrap_or(0.0) >= 24.0);
    // Re-show OSD after mpv settles at ~25s so scale & pos_label reflect > 0.
    page.player_page.hide_osd_now();
    page.player_page.test_show_osd();
    let (visible, shown_pos, pos_label, scale_val) = page.player_page.test_timeline_state();
    assert!(visible, "OSD should be visible before restart check");
    assert!(
        shown_pos.is_some_and(|s| s >= 24),
        "shown_pos should reflect seeked position, got {shown_pos:?}"
    );
    assert_ne!(pos_label, "0:00");
    assert!(scale_val >= 24.0, "scale should be > 0, got {scale_val}");

    // Immediately after restart_from_zero (without waiting for the 1 Hz timer):
    page.player_page.restart_from_zero();
    let (visible, shown_pos, pos_label, scale_val) = page.player_page.test_timeline_state();
    assert!(visible);
    assert_eq!(shown_pos, Some(0));
    assert_eq!(pos_label, "0:00");
    assert_eq!(scale_val, 0.0);

    // Immediately after seek_to (without pumping or waiting for the 1 Hz timer):
    page.player_page.seek_to(15.0);
    let (visible, shown_pos, pos_label, scale_val) = page.player_page.test_timeline_state();
    assert!(visible);
    assert_eq!(shown_pos, Some(15));
    assert_eq!(pos_label, "0:15");
    assert!(
        (scale_val - 15.0).abs() < 0.01,
        "scale should jump immediately to 15.0, got {scale_val}"
    );
    pump(|| player.get::<f64>("time-pos").unwrap_or(0.0) >= 14.0);

    // When OSD is hidden, restart_from_zero must keep it hidden and leave shown_pos/scale untouched.
    page.player_page.seek_to(25.0);
    pump(|| player.get::<f64>("time-pos").unwrap_or(0.0) >= 24.0);
    page.player_page.hide_osd_now();
    page.player_page.test_show_osd();
    let (visible, _, pos_before_hide, scale_before_hide) = page.player_page.test_timeline_state();
    assert!(visible);
    assert_ne!(pos_before_hide, "0:00");
    assert!(scale_before_hide >= 24.0);
    page.player_page.hide_osd_now();
    let (visible, shown_pos, pos_hidden, scale_hidden) = page.player_page.test_timeline_state();
    assert!(!visible);
    assert_eq!(shown_pos, None);
    assert_eq!(pos_hidden, pos_before_hide);
    assert_eq!(scale_hidden, scale_before_hide);

    page.player_page.restart_from_zero();
    let (visible, shown_pos, pos_after, scale_after) = page.player_page.test_timeline_state();
    assert!(!visible, "restart_from_zero must not show a hidden OSD");
    assert_eq!(
        shown_pos, None,
        "restart_from_zero must not update shown_pos while OSD is hidden"
    );
    assert_eq!(
        pos_after, pos_hidden,
        "restart_from_zero must not update pos_label while OSD is hidden"
    );
    assert_eq!(
        scale_after, scale_hidden,
        "restart_from_zero must not update scale while OSD is hidden"
    );

    // Clean teardown and zero-leak check.
    let page_weak = Rc::downgrade(&page);
    let player_page_weak = Rc::downgrade(&page.player_page);
    nav.pop();
    page.teardown();
    drop(page);
    drop(player);
    drop(session);
    pump(|| {
        page_weak.upgrade().is_none()
            && player_page_weak.upgrade().is_none()
            && player_weak.upgrade().is_none()
    });
    assert!(page_weak.upgrade().is_none(), "DetailPage leaked");
    assert!(player_page_weak.upgrade().is_none(), "PlayerPage leaked");
    assert!(player_weak.upgrade().is_none(), "Player Arc leaked");
    window.destroy();
    let _ = playback_mode::set(PlaybackMode::AutoNext);
    let _ = std::fs::remove_file(&media);
}

#[test]
#[ignore = "Xvfb only, local media and temporary XDG_CONFIG_HOME; no keyring or account"]
fn player_focus_parking_click_recovery_and_idle_paints_widget_checks() {
    use gtk4::gdk;
    use std::sync::atomic::Ordering;

    if crate::pages::settings::tests::isolate_widget_test(
        "pages::detail::tests::player_focus_parking_click_recovery_and_idle_paints_widget_checks",
    ) {
        return;
    }
    gtk4::init().expect("Xvfb display");
    adw::init().expect("adw");
    crate::pin_c_numeric_locale();
    let profile = crate::config::config_dir();
    assert!(profile.starts_with(std::env::temp_dir()));
    let dm_settings = crate::danmaku_settings::settings_path();
    std::fs::create_dir_all(dm_settings.parent().expect("settings dir")).expect("temp dir");
    std::fs::write(&dm_settings, r#"{"enabled":false}"#).expect("disable danmaku");

    let media = profile.join("focus-silent.wav");
    silent_wav(&media);
    let media_str = media.to_str().expect("utf8 path");
    let dash_body = local_dash(archive_body(), media_str, false);

    // Hold /x/v2/reply/wbi/main so CommentsPanel stays in loading state with
    // ReplyComposer mounted, reproducing the real entry focus race.
    let (server, comments_release) = LocalMock::with_held_response(
        vec![
            (
                "/x/player/wbi/playurl",
                vec![dash_body.clone(), dash_body.clone()],
            ),
            (
                "/x/v2/reply/wbi/main",
                vec![
                    serde_json::json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[]}}),
                    serde_json::json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[]}}),
                ],
            ),
        ],
        "/x/v2/reply/wbi/main",
    );
    let client = server.logged_in_client();
    let info = bili_api::VideoInfo {
        bvid: "BV1focus01".into(),
        aid: 4101,
        title: "focus fixture".into(),
        pic: String::new(),
        owner_name: "fixture UP".into(),
        owner_mid: 42,
        owner_face: String::new(),
        pages: vec![bili_api::VideoPage {
            page: 1,
            cid: 5101,
            part: "P1".into(),
            duration: 30,
            width: 1920,
            height: 1080,
        }],
        desc: "fixture description".into(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };
    let mut prepared = run(vod::prepare_cid(
        client.clone(),
        info,
        5101,
        Preference::default(),
        ProgressMode::switch(false, true),
    ))
    .expect("prepared archive");
    prepared.progress = true;

    let player = player::Player::new(&player::PlayerOptions {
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
    player.set_pause(true).expect("start paused");
    let player_weak = Arc::downgrade(&player);

    let window = adw::ApplicationWindow::builder()
        .default_width(1280)
        .default_height(720)
        .build();
    crate::app_window::reset_stale_focus_chain(window.upcast_ref());
    let toasts = adw::ToastOverlay::new();
    let nav = adw::NavigationView::new();
    nav.set_animate_transitions(false);

    // Root page simulates SearchPage with a focused SearchEntry.
    let search_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let search_entry = crate::widgets::search_entry::new("搜索关键词，回车");
    search_box.append(&search_entry);
    let root_page = adw::NavigationPage::with_tag(&search_box, "Search", "search");
    nav.add(&root_page);
    toasts.set_child(Some(&nav));
    window.set_content(Some(&toasts));
    window.present();
    pump(|| search_entry.is_mapped());
    assert!(search_entry.grab_focus());
    pump(|| {
        gtk4::prelude::GtkWindowExt::focus(&window)
            .is_some_and(|w| w.ancestor(gtk4::Editable::static_type()).is_some())
    });

    // Build DetailPage with Video + Intro + Comments (ReplyComposer visible)
    // and push it from the focused SearchEntry page.
    use crate::layout_config::{Node, Orientation};
    let mut config = crate::layout_config::LayoutConfig::default();
    config.detail.landscape.root = Node::Split {
        orientation: Orientation::Horizontal,
        ratio: 0.65,
        start: Box::new(Node::Split {
            orientation: Orientation::Vertical,
            ratio: 0.65,
            start: Box::new(Node::Panel(PanelId::Video)),
            end: Box::new(Node::Panel(PanelId::Intro)),
        }),
        end: Box::new(Node::Panel(PanelId::Comments)),
    };
    let store = Rc::new(LayoutStore::new(
        profile.join("focus-layout.json"),
        config.clone(),
    ));
    let router = crate::link_open::LinkRouter::new(
        client.clone(),
        &window,
        crate::link_open::LinkHooks {
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            open_dynamic: Rc::new(|_| {}),
            open_article: Rc::new(|_| {}),
            open_prepared: Rc::new(|_| Ok(())),
            open_live: Rc::new(|_| Ok(())),
            toast: Rc::new(|_| {}),
        },
    );
    let page = DetailPage::new(DetailOpen {
        player: Arc::clone(&player),
        prepared,
        queue: None,
        args: Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        stats: Arc::new(Stats::default()),
        cache: CoverCache::new(client.clone()),
        layout: config.detail,
        store,
        autosave: false,
        toasts: toasts.clone(),
        open_space: Rc::new(|_, _| {}),
        open_search: Rc::new(|_| {}),
        router,
        show_back: true,
        on_back: Some(Box::new(|| {})),
        independent_window_controls: false,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: window.clone(),
        own_mid: 42,
        on_subscription_changed: Rc::new(|_, _| {}),
        pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
        initial_paused: false,
        initial_speed: None,
        on_content_changed: None,
        on_before_switch: None,
        open_tab_bg: None,
    });

    let settle = |ms: u64| {
        let context = glib::MainContext::default();
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    // 1. Push DetailPage from focused SearchEntry: focus must land on PlayerPage::overlay.
    nav.push(page.nav_page());
    page.player_page.park_focus();
    pump(|| page.player_page.widget().is_mapped() && page.player_page.widget().width() > 0);
    settle(80);
    let player_root = page.player_page.widget().clone();
    assert!(
        player_root.has_css_class("bilinux-player-root"),
        "player overlay must carry bilinux-player-root CSS class"
    );
    assert_eq!(
        gtk4::prelude::GtkWindowExt::focus(&window),
        Some(player_root.clone()),
        "pushing DetailPage from a focused SearchEntry must park focus on PlayerPage::overlay"
    );
    assert!(!page.player_page.editable_focused());

    // Direct shortcuts (Space, f, arrow keys) work immediately without clicking.
    let paused_before = player.get::<bool>("pause").expect("pause");
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::space, gdk::ModifierType::empty()),
        glib::Propagation::Stop
    );
    assert_eq!(
        player.get::<bool>("pause").expect("pause toggled"),
        !paused_before
    );
    // Toggle back to paused.
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::space, gdk::ModifierType::empty()),
        glib::Propagation::Stop
    );
    assert_eq!(player.get::<bool>("pause").expect("pause"), paused_before);
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::f, gdk::ModifierType::empty()),
        glib::Propagation::Stop
    );
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::Right, gdk::ModifierType::empty()),
        glib::Propagation::Stop
    );
    if window.is_fullscreen() {
        window.unfullscreen();
        settle(40);
    }

    // Locate the primary GestureClick attached to the player overlay.
    let primary_click = {
        let list = player_root.observe_controllers();
        let mut found = None;
        for i in 0..list.n_items() {
            if let Some(g) = list
                .item(i)
                .and_then(|obj| obj.downcast::<gtk4::GestureClick>().ok())
                && g.button() == gdk::BUTTON_PRIMARY
            {
                found = Some(g);
                break;
            }
        }
        found.expect("primary GestureClick on player overlay")
    };
    let cx = f64::from(player_root.width()) / 2.0;
    let cy = f64::from(player_root.height()) / 2.0;

    // 2a. Focus on a normal button (HeaderBar back button / intro button) -> press recovers focus immediately, release toggles once.
    let nav_root = page.nav_page.child().expect("nav child");
    let normal_btn = widgets(&nav_root)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::Button>().ok())
        .find(|b| b.is_mapped() && b.is_sensitive() && b.is_focusable())
        .expect("focusable button in detail page");
    assert!(normal_btn.grab_focus());
    assert_eq!(
        gtk4::prelude::GtkWindowExt::focus(&window),
        Some(normal_btn.clone().upcast())
    );
    let pause_before_click = player.get::<bool>("pause").expect("pause");
    primary_click.emit_by_name::<()>("pressed", &[&1i32, &cx, &cy]);
    assert_eq!(
        gtk4::prelude::GtkWindowExt::focus(&window),
        Some(player_root.clone()),
        "clicking video picture must recover focus from a normal button"
    );
    assert_eq!(
        player.get::<bool>("pause").expect("pause"),
        pause_before_click,
        "press must wait for release"
    );

    primary_click.emit_by_name::<()>("released", &[&1i32, &cx, &cy]);
    settle(280);
    assert_eq!(player.get::<bool>("pause").unwrap(), !pause_before_click);
    assert!(
        widgets(&player_root)
            .iter()
            .any(|w| w.has_css_class("bilinux-osd-bottom") && w.is_mapped())
    );

    // 2b. Focus on ReplyComposer (TextView) with draft text -> shortcuts proceed while typing,
    //     clicking video returns focus to player while preserving draft text.
    let composer_tv = widgets(&nav_root)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::TextView>().ok())
        .find(|tv| tv.is_mapped() && tv.is_focusable())
        .expect("mapped ReplyComposer TextView");
    composer_tv.buffer().set_text("hello draft");
    assert!(composer_tv.grab_focus());
    assert!(page.player_page.editable_focused());
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::f, gdk::ModifierType::empty()),
        glib::Propagation::Proceed,
        "shortcuts must pass through while typing in ReplyComposer"
    );
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::space, gdk::ModifierType::empty()),
        glib::Propagation::Proceed
    );
    assert_eq!(
        player.get::<bool>("pause").expect("pause"),
        !pause_before_click
    );
    primary_click.emit_by_name::<()>("pressed", &[&1i32, &cx, &cy]);
    assert_eq!(
        gtk4::prelude::GtkWindowExt::focus(&window),
        Some(player_root.clone()),
        "clicking video picture must recover focus from ReplyComposer"
    );
    assert!(!page.player_page.editable_focused());
    let buf = composer_tv.buffer();
    assert_eq!(
        buf.text(&buf.start_iter(), &buf.end_iter(), false).as_str(),
        "hello draft",
        "draft text must be preserved after clicking video"
    );
    assert_eq!(
        player.get::<bool>("pause").expect("pause"),
        !pause_before_click
    );
    primary_click.emit_by_name::<()>("released", &[&1i32, &cx, &cy]);
    settle(280);
    assert_eq!(player.get::<bool>("pause").unwrap(), pause_before_click);
    assert_eq!(
        buf.text(&buf.start_iter(), &buf.end_iter(), false).as_str(),
        "hello draft"
    );
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::space, gdk::ModifierType::empty()),
        glib::Propagation::Stop,
        "Space must work again immediately after clicking video"
    );
    // Return to paused state.
    assert_eq!(
        page.player_page
            .on_key(gdk::Key::space, gdk::ModifierType::empty()),
        glib::Propagation::Stop
    );

    // 3. Push an overlay page (simulating SpacePage) and pop back: connect_shown parks focus on player.
    let overlay_btn = gtk4::Button::with_label("Space Follow");
    let overlay_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    overlay_box.append(&overlay_btn);
    let overlay_page = adw::NavigationPage::with_tag(&overlay_box, "Space", "space");
    nav.push(&overlay_page);
    pump(|| overlay_btn.is_mapped());
    assert!(overlay_btn.grab_focus());
    assert_eq!(
        gtk4::prelude::GtkWindowExt::focus(&window),
        Some(overlay_btn.clone().upcast())
    );
    nav.pop();
    pump(|| nav.visible_page().as_ref() == Some(page.nav_page()) && player_root.is_mapped());
    settle(80);
    assert_eq!(
        gtk4::prelude::GtkWindowExt::focus(&window),
        Some(player_root.clone()),
        "returning from an overlay page must park focus back on PlayerPage::overlay"
    );

    // 4. Orientation layout rebuild (Landscape -> Portrait) keeps focus parked on player.
    page.rebuild_layout(DetailKind::Portrait, Some(9.0 / 16.0), Some(9.0 / 16.0));
    pump(|| page.test_kind() == DetailKind::Portrait && player_root.is_mapped());
    settle(60);
    assert_eq!(
        gtk4::prelude::GtkWindowExt::focus(&window),
        Some(player_root.clone()),
        "rebuild_layout must park focus on PlayerPage::overlay"
    );

    // 5. Idle paints == 0 while focus stays parked on PlayerPage::overlay
    //    (release held comments fetch so no loading spinner is active, paused, OSD hidden).
    comments_release.store(true, Ordering::Release);
    pump(|| {
        widgets(page.nav_page.child().as_ref().expect("nav child"))
            .into_iter()
            .filter_map(|w| w.downcast::<adw::StatusPage>().ok())
            .any(|s| s.title() == "暂无评论")
    });
    page.player_page.hide_osd_now();
    player.set_pause(true).expect("ensure paused");
    settle(200);
    let paints = Rc::new(Cell::new(0u32));
    let clock = window.surface().expect("window surface").frame_clock();
    let paint_id = {
        let paints = Rc::clone(&paints);
        clock.connect_after_paint(move |_| {
            paints.set(paints.get() + 1);
        })
    };
    settle(500);
    clock.disconnect(paint_id);
    assert_eq!(
        paints.get(),
        0,
        "idle focus parked on PlayerPage::overlay must emit 0 paints"
    );

    // Clean teardown / zero leaks.
    let page_weak = Rc::downgrade(&page);
    let player_page_weak = Rc::downgrade(&page.player_page);
    drop(normal_btn);
    drop(composer_tv);
    drop(nav_root);
    drop(primary_click);
    drop(player_root);
    nav.pop();
    page.teardown();
    drop(page);
    drop(player);
    pump(|| {
        page_weak.upgrade().is_none()
            && player_page_weak.upgrade().is_none()
            && player_weak.upgrade().is_none()
    });
    assert!(page_weak.upgrade().is_none(), "DetailPage leaked");
    assert!(player_page_weak.upgrade().is_none(), "PlayerPage leaked");
    assert!(player_weak.upgrade().is_none(), "Player Arc leaked");
    window.destroy();
    let _ = std::fs::remove_file(&media);
}

#[test]
#[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
fn capture_space_pauses_from_button_and_thread_but_yields_to_inputs_and_popovers() {
    use crate::vod::playback::tests::LocalMock;
    use gtk4::gdk;
    use std::sync::atomic::Ordering;

    if crate::pages::settings::tests::isolate_widget_test(
        "pages::detail::tests::capture_space_pauses_from_button_and_thread_but_yields_to_inputs_and_popovers",
    ) {
        return;
    }
    gtk4::init().expect("Xvfb display");
    adw::init().expect("adw");
    crate::pin_c_numeric_locale();
    crate::theme::install();

    let profile = crate::config::config_dir();
    assert!(profile.starts_with(std::env::temp_dir()));
    let dm_settings = crate::danmaku_settings::settings_path();
    std::fs::create_dir_all(dm_settings.parent().expect("settings dir")).expect("temp dir");
    std::fs::write(&dm_settings, r#"{"enabled":false}"#).expect("disable danmaku");

    let media = profile.join("capture-space-silent.wav");
    silent_wav(&media);
    let media_str = media.to_str().expect("utf8 path");
    let dash_body = local_dash(archive_body(), media_str, false);

    let (server, comments_release) = LocalMock::with_held_response(
        vec![
            ("/x/player/wbi/playurl", vec![dash_body]),
            (
                "/x/v2/reply/wbi/main",
                vec![serde_json::json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[]}})],
            ),
        ],
        "/x/v2/reply/wbi/main",
    );
    let client = server.logged_in_client();
    let info = bili_api::VideoInfo {
        bvid: "BV1space01".into(),
        aid: 4102,
        title: "capture space fixture".into(),
        pic: String::new(),
        owner_name: "fixture UP".into(),
        owner_mid: 42,
        owner_face: String::new(),
        pages: vec![bili_api::VideoPage {
            page: 1,
            cid: 5102,
            part: "P1".into(),
            duration: 30,
            width: 1920,
            height: 1080,
        }],
        desc: "fixture description".into(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };
    let mut prepared = run(vod::prepare_cid(
        client.clone(),
        info,
        5102,
        Preference::default(),
        ProgressMode::switch(false, true),
    ))
    .expect("prepared archive");
    prepared.progress = true;

    let player = player::Player::new(&player::PlayerOptions {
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
    player.set_pause(true).expect("start paused");
    let player_weak = Arc::downgrade(&player);

    let window = adw::ApplicationWindow::builder()
        .default_width(1280)
        .default_height(720)
        .build();
    crate::app_window::reset_stale_focus_chain(window.upcast_ref());
    let toasts = adw::ToastOverlay::new();
    let nav = adw::NavigationView::new();
    nav.set_animate_transitions(false);
    let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let root_page = adw::NavigationPage::with_tag(&root_box, "Root", "root");
    nav.add(&root_page);
    toasts.set_child(Some(&nav));
    window.set_content(Some(&toasts));

    use crate::layout_config::{Node, Orientation};
    let mut config = crate::layout_config::LayoutConfig::default();
    config.detail.landscape.root = Node::Split {
        orientation: Orientation::Horizontal,
        ratio: 0.65,
        start: Box::new(Node::Split {
            orientation: Orientation::Vertical,
            ratio: 0.65,
            start: Box::new(Node::Panel(PanelId::Video)),
            end: Box::new(Node::Panel(PanelId::Intro)),
        }),
        end: Box::new(Node::Panel(PanelId::Comments)),
    };
    let store = Rc::new(LayoutStore::new(
        profile.join("capture-space-layout.json"),
        config.clone(),
    ));
    let router = crate::link_open::LinkRouter::new(
        client.clone(),
        &window,
        crate::link_open::LinkHooks {
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            open_dynamic: Rc::new(|_| {}),
            open_article: Rc::new(|_| {}),
            open_prepared: Rc::new(|_| Ok(())),
            open_live: Rc::new(|_| Ok(())),
            toast: Rc::new(|_| {}),
        },
    );
    let page = DetailPage::new(DetailOpen {
        player: Arc::clone(&player),
        prepared,
        queue: None,
        args: Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        stats: Arc::new(Stats::default()),
        cache: CoverCache::new(client),
        layout: config.detail,
        store,
        autosave: false,
        toasts,
        open_space: Rc::new(|_, _| {}),
        open_search: Rc::new(|_| {}),
        router,
        show_back: true,
        on_back: Some(Box::new(|| {})),
        independent_window_controls: false,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: window.clone(),
        own_mid: 42,
        on_subscription_changed: Rc::new(|_, _| {}),
        pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
        initial_paused: false,
        initial_speed: None,
        on_content_changed: None,
        on_before_switch: None,
        open_tab_bg: None,
    });
    nav.push(page.nav_page());
    window.present();
    pump(|| page.player_page.widget().is_mapped() && page.player_page.widget().width() > 0);

    let nav_root = page.nav_page.child().expect("nav child");
    let empty = gdk::ModifierType::empty();

    // 1. Focused GtkButton: plain Space pauses/resumes; Shift+Space / Ctrl+Space proceed.
    let btn = widgets(&nav_root)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::Button>().ok())
        .find(|b| b.is_mapped() && b.is_sensitive() && b.is_focusable())
        .expect("mapped focusable button");
    assert!(btn.grab_focus());
    let p0 = player.get::<bool>("pause").expect("pause");
    assert_eq!(
        page.player_page.on_capture_key(gdk::Key::space, empty),
        glib::Propagation::Stop
    );
    assert_eq!(player.get::<bool>("pause").expect("pause toggled"), !p0);
    assert_eq!(
        page.player_page
            .on_capture_key(gdk::Key::space, gdk::ModifierType::SHIFT_MASK),
        glib::Propagation::Proceed
    );
    assert_eq!(
        page.player_page
            .on_capture_key(gdk::Key::space, gdk::ModifierType::CONTROL_MASK),
        glib::Propagation::Proceed
    );
    assert_eq!(player.get::<bool>("pause").expect("pause unchanged"), !p0);
    assert_eq!(
        page.player_page.on_capture_key(gdk::Key::space, empty),
        glib::Propagation::Stop
    );
    assert_eq!(player.get::<bool>("pause").expect("pause back"), p0);

    // 2. Focused ReplyComposer TextView: Space yields.
    let composer_tv = widgets(&nav_root)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::TextView>().ok())
        .find(|tv| tv.is_mapped() && tv.is_focusable())
        .expect("mapped composer TextView");
    assert!(composer_tv.grab_focus());
    assert!(page.player_page.editable_focused());
    assert_eq!(
        page.player_page.on_capture_key(gdk::Key::space, empty),
        glib::Propagation::Proceed
    );
    assert_eq!(player.get::<bool>("pause").expect("pause unchanged"), p0);

    // 3. Focused child inside open GtkPopover: Space yields.
    let pop_btn = gtk4::Button::with_label("popover action");
    let popover = gtk4::Popover::builder()
        .has_arrow(false)
        .autohide(false)
        .child(&pop_btn)
        .build();
    popover.set_parent(&btn);
    popover.popup();
    pump(|| pop_btn.is_mapped());
    assert!(pop_btn.grab_focus());
    assert_eq!(
        page.player_page.on_capture_key(gdk::Key::space, empty),
        glib::Propagation::Proceed
    );
    assert_eq!(player.get::<bool>("pause").expect("pause unchanged"), p0);
    popover.popdown();
    popover.unparent();
    pump(|| !popover.is_mapped());

    comments_release.store(true, Ordering::Release);
    let page_weak = Rc::downgrade(&page);
    drop(pop_btn);
    drop(popover);
    drop(composer_tv);
    drop(btn);
    drop(nav_root);
    nav.pop();
    page.teardown();
    drop(page);
    drop(player);
    pump(|| page_weak.upgrade().is_none() && player_weak.upgrade().is_none());
    assert!(page_weak.upgrade().is_none(), "DetailPage leaked");
    assert!(player_weak.upgrade().is_none(), "Player Arc leaked");
    window.destroy();
    let _ = std::fs::remove_file(&media);
}

#[test]
#[ignore = "needs Xvfb, isolated BILINUX_CONFIG_DIR and XDG_RUNTIME_DIR"]
fn episode_nav_related_and_pgc_chapters_widget_checks() {
    gtk4::test_synced(episode_nav_related_and_pgc_chapters_body);
}

fn episode_nav_related_and_pgc_chapters_body() {
    use bili_api::pgc::{PgcId, PgcRef};

    let profile = std::path::PathBuf::from(
        std::env::var_os("BILINUX_CONFIG_DIR").expect("isolated config required"),
    );
    assert!(profile.starts_with(std::env::temp_dir()));
    crate::pin_c_numeric_locale();
    adw::init().expect("adw");

    let media = std::env::temp_dir().join(format!("bilinux-epnav-{}.wav", std::process::id()));
    crate::vod::page_tests::silent_wav(&media);
    let media_server = LocalMock::media(std::fs::read(&media).expect("wav"));
    let dash = local_dash(
        crate::vod::playback::tests::archive_body(),
        &media_server.media_url(),
        false,
    );
    let server = LocalMock::new(vec![
        (
            "/x/web-interface/view",
            vec![serde_json::json!({
                "code": 0,
                "data": {
                    "bvid": "BV1rel000002",
                    "aid": 4002,
                    "title": "related video",
                    "pic": "",
                    "owner": {"mid": 42, "name": "fixture UP", "face": ""},
                    "pages": [{"page": 1, "cid": 5002, "part": "P1", "duration": 30, "dimension": {"width": 1920, "height": 1080}}],
                    "desc": "",
                    "pubdate": 0,
                    "stat": {},
                    "copyright": 1
                }
            })],
        ),
        ("/x/player/wbi/playurl", vec![dash.clone(), dash.clone()]),
        (
            "/x/player/wbi/v2",
            vec![
                serde_json::json!({
                    "code": 0,
                    "data": {
                        "aid": 4002,
                        "cid": 5002,
                        "subtitle": {"subtitles": []},
                        "view_points": []
                    }
                }),
                serde_json::json!({
                    "code": 0,
                    "data": {
                        "aid": 4001,
                        "cid": 5001,
                        "subtitle": {"subtitles": []},
                        "view_points": [
                            {"type": 2, "from": 0, "to": 15, "content": "PGC 序幕", "imgUrl": ""}
                        ]
                    }
                }),
            ],
        ),
        (
            "/x/web-interface/archive/related",
            vec![serde_json::json!({
                "code": 0,
                "data": [{
                    "bvid": "BV1rel000002",
                    "title": "related video",
                    "owner": {"name": "fixture UP", "mid": 42, "face": ""},
                    "pic": "",
                    "duration": 30,
                    "stat": {}
                }]
            })],
        ),
        ("/pgc/view/web/season", vec![season_body()]),
        (
            "/pgc/player/web/v2/playurl",
            vec![local_dash(full_body(), &media_server.media_url(), true)],
        ),
    ]);

    let info_1 = bili_api::VideoInfo {
        bvid: "BV1one000001".into(),
        aid: 4001,
        title: "single part".into(),
        pic: String::new(),
        owner_name: "fixture UP".into(),
        owner_mid: 42,
        owner_face: String::new(),
        pages: vec![bili_api::VideoPage {
            page: 1,
            cid: 5001,
            part: "P1".into(),
            duration: 30,
            width: 1920,
            height: 1080,
        }],
        desc: String::new(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };
    let mut initial = run(vod::prepare_cid(
        server.client(),
        info_1,
        5001,
        Preference::default(),
        ProgressMode::switch(false, true),
    ))
    .expect("initial");
    initial.progress = true;
    initial.chapters = vec![bili_api::VideoChapter {
        from_s: 0,
        to_s: 15,
        title: "Initial Ch".into(),
        img_url: String::new(),
        kind: 2,
    }];

    let player = player::Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("ao".into(), "null".into())],
        ..Default::default()
    })
    .expect("player");
    let player_weak = Arc::downgrade(&player);
    let window = adw::ApplicationWindow::builder()
        .default_width(1280)
        .default_height(720)
        .build();
    crate::app_window::reset_stale_focus_chain(window.upcast_ref());
    let toasts = adw::ToastOverlay::new();
    let router = crate::link_open::LinkRouter::new(
        server.client(),
        &window,
        crate::link_open::LinkHooks {
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            open_dynamic: Rc::new(|_| {}),
            open_article: Rc::new(|_| {}),
            open_prepared: Rc::new(|_| Ok(())),
            open_live: Rc::new(|_| Ok(())),
            toast: Rc::new(|_| {}),
        },
    );
    let mut config = crate::layout_config::LayoutConfig::default();
    config.detail.landscape.root = crate::layout_config::Node::Panel(PanelId::Video);
    let page = DetailPage::new(DetailOpen {
        player: Arc::clone(&player),
        prepared: initial,
        queue: None,
        args: Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        },
        stats: Arc::new(Stats::default()),
        cache: CoverCache::new(server.client()),
        layout: config.detail.clone(),
        store: Rc::new(LayoutStore::new(profile.join("epnav-layout.json"), config)),
        autosave: false,
        toasts: toasts.clone(),
        open_space: Rc::new(|_, _| {}),
        open_search: Rc::new(|_| {}),
        router,
        show_back: true,
        on_back: Some(Box::new(|| {})),
        independent_window_controls: false,
        external_header: false,
        on_expanded: None,
        on_focus_main: None,
        window: window.clone(),
        own_mid: 0,
        on_subscription_changed: Rc::new(|_, _| {}),
        pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
        initial_paused: false,
        initial_speed: None,
        on_content_changed: None,
        on_before_switch: None,
        open_tab_bg: None,
    });
    let nav = adw::NavigationView::new();
    nav.set_animate_transitions(false);
    let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let root_page = adw::NavigationPage::with_tag(&root_box, "Root", "root");
    nav.add(&root_page);
    toasts.set_child(Some(&nav));
    window.set_content(Some(&toasts));
    nav.push(page.nav_page());
    window.present();
    pump(|| page.player_page.test_session().borrow().is_loaded());

    // Initial single-part archive has prev disabled, next = Related, and Initial Ch installed.
    assert_eq!(
        page.current_episode_nav(),
        playback_mode::EpisodeNav {
            prev: None,
            next: Some(playback_mode::EpisodeStep::Related),
        }
    );
    assert!(page.player_page.test_has_chapters());

    // Pressing next fetches related and switches to BV1rel000002 (no chapters -> clears stale).
    page.step_episode(true);
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Archive(info) if info.bvid == "BV1rel000002"
        ) && page.player_page.test_session().borrow().is_loaded()
    });
    assert!(
        !page.player_page.test_has_chapters(),
        "restream to chapterless video must clear previous chapters"
    );

    // Switching to PGC installs chapters from its single 4-param pgc_player_info read.
    page.switch(PlayTarget::Pgc {
        season_id: Some(1000),
        intent: PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
    });
    pump(|| {
        matches!(
            &*page.ctx.content.borrow(),
            VodContent::Pgc { current, .. } if current.ep_id == 3001
        ) && page.player_page.test_has_chapters()
    });
    assert_eq!(server.count("/x/player/wbi/v2"), 2);

    let page_weak = Rc::downgrade(&page);
    nav.pop();
    page.teardown();
    drop(page);
    drop(player);
    pump(|| page_weak.upgrade().is_none() && player_weak.upgrade().is_none());
    assert!(page_weak.upgrade().is_none(), "DetailPage leaked");
    assert!(player_weak.upgrade().is_none(), "Player Arc leaked");
    window.destroy();
    let _ = std::fs::remove_file(&media);
}

#[test]
fn watching_count_format_and_identity() {
    for (raw, expected) in [
        (None, None),
        (Some(""), None),
        (Some(" - "), None),
        (Some("0"), None),
        (Some(" 1 "), Some("1 人在看")),
        (Some("128"), Some("128 人在看")),
        (Some("1000+"), Some("1000+ 人在看")),
        (Some("1.2万+"), Some("1.2万+ 人在看")),
    ] {
        assert_eq!(watching_text(raw).as_deref(), expected);
    }
    let mut info = orientation_info("BV1test000001", 11, 22, 1920, 1080);
    assert_eq!(
        watching_identity(&VodContent::Archive(info.clone()), 22),
        Some((bili_api::VideoId::Bvid(info.bvid.clone()), 22))
    );
    assert_eq!(
        watching_identity(&VodContent::Archive(info.clone()), 0),
        None
    );
    info.bvid.clear();
    assert_eq!(
        watching_identity(&VodContent::Archive(info.clone()), 33),
        Some((bili_api::VideoId::Aid(11), 33))
    );
    info.aid = 0;
    assert_eq!(watching_identity(&VodContent::Archive(info), 22), None);
    let server = mock();
    let prepared = pgc(&server, None);
    assert_eq!(
        watching_identity(&prepared.content, 5001),
        Some((bili_api::VideoId::Aid(4001), 5001))
    );
    assert_eq!(watching_identity(&prepared.content, 5002), None);
}

#[test]
#[ignore = "Xvfb with isolated config and local media"]
fn watching_count_shared_fetch_widget_check() {
    use crate::layout_config::{Node, Orientation};
    use crate::pages::settings::tests::{isolate_widget_test, settle};
    use std::sync::atomic::Ordering;
    if isolate_widget_test("pages::detail::tests::watching_count_shared_fetch_widget_check") {
        return;
    }
    adw::init().unwrap();
    crate::pin_c_numeric_locale();
    crate::theme::install();
    let profile = crate::config::config_dir();
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(profile.join("danmaku.json"), r#"{"enabled":false}"#).unwrap();
    let media = profile.join("watching-silent.wav");
    silent_wav(&media);
    let online = "/x/player/online/total";
    let (server, release) = LocalMock::with_held_response(
        vec![
            (
                "/x/player/wbi/playurl",
                vec![local_dash(archive_body(), media.to_str().unwrap(), false)],
            ),
            (
                "/x/player/wbi/v2",
                vec![serde_json::json!({"code":0,"data":{}})],
            ),
            (
                online,
                vec![
                    serde_json::json!({"code":0,"data":{"total":"54"}}),
                    serde_json::json!({"code":0,"data":{"total":"128"}}),
                    serde_json::json!({"code":0,"data":{"total":"128"}}),
                    serde_json::json!({"code":0,"data":{"total":"-"}}),
                    serde_json::json!({"code":0,"data":{"total":"999"}}),
                ],
            ),
        ],
        online,
    );
    let prepare = |cid| {
        run(vod::prepare_cid(
            server.client(),
            orientation_info("BV1test000001", 11, cid, 1920, 1080),
            cid,
            Preference::default(),
            ProgressMode::switch(true, false),
        ))
        .unwrap()
    };
    let mut config = crate::layout_config::LayoutConfig::default();
    let root = Node::Split {
        orientation: Orientation::Vertical,
        ratio: 0.6,
        start: Box::new(Node::Panel(PanelId::Video)),
        end: Box::new(Node::Panel(PanelId::Intro)),
    };
    config.detail.landscape.root = root.clone();
    config.detail.portrait.root = root;
    let (page, window) = configured_page(prepare(22), &profile, config);
    assert_eq!(server.count(online), 0);
    assert!(page.watching_timer.borrow().is_some());
    window.present();
    pump(|| server.count(online) == 1);
    assert!(page.watching_job.is_active());
    let old_handle = page.watching_job.test_handle().unwrap();
    page.refresh_watching();
    assert_eq!(server.count(online), 1, "one shared in-flight request");
    page.set_watching_text(Some("54 人在看".into()));
    let labels = || {
        widgets(page.nav_page.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Label>().ok())
            .filter(|l| l.label() == "54 人在看")
            .count()
    };
    assert_eq!(labels(), 2, "intro and OSD receive the same value");
    page.apply_prepared(prepare(33), SwitchDecision::Keep, None);
    assert!(page.watching_text.borrow().is_none());
    assert_eq!(labels(), 0, "switches immediately clear both labels");
    pump(|| old_handle.is_finished() && server.count(online) == 2);
    release.store(true, Ordering::Release);
    pump(|| {
        page.watching_text.borrow().as_deref() == Some("128 人在看")
            && !page.watching_job.is_active()
    });
    assert_eq!(server.count(online), 2);
    let reqs = server.requests();
    assert!(
        reqs.iter().any(|r| r.contains(online)
            && r.contains("bvid=BV1test000001")
            && r.contains("cid=33"))
    );
    let intro = page.panels.borrow()[0].widget();
    let watching_label = widgets(&intro)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk4::Label>().ok())
        .find(|l| l.label() == "128 人在看")
        .unwrap();
    let changes = Rc::new(Cell::new(0));
    let observed = changes.clone();
    watching_label.connect_label_notify(move |_| observed.set(observed.get() + 1));
    window.set_visible(false);
    pump(|| !page.mapped.get());
    page.refresh_watching();
    settle(50);
    assert_eq!(server.count(online), 2, "unmapped pages do not refresh");
    window.present();
    pump(|| page.mapped.get());
    page.player_page.ensure_paused();
    page.refresh_watching();
    settle(50);
    assert_eq!(server.count(online), 2, "paused pages do not refresh");
    page.player_page.resume_playing();
    page.refresh_watching();
    page.refresh_watching();
    pump(|| server.count(online) == 3 && !page.watching_job.is_active());
    assert_eq!(changes.get(), 0, "unchanged values do not touch labels");
    page.rebuild_layout(DetailKind::Portrait, Some(9.0 / 16.0), None);
    assert!(widgets(&page.panels.borrow()[0].widget()).iter().any(|w| {
        w.downcast_ref::<gtk4::Label>()
            .is_some_and(|l| l.label() == "128 人在看")
    }));
    assert_eq!(
        server.count(online),
        3,
        "layout rebuild reuses the cached audience"
    );
    page.refresh_watching();
    pump(|| server.count(online) == 4 && !page.watching_job.is_active());
    assert!(page.watching_text.borrow().is_none());
    release.store(false, Ordering::Release);
    page.refresh_watching();
    pump(|| server.count(online) == 5);
    let handle = page.watching_job.test_handle().unwrap();
    page.teardown();
    assert!(page.watching_timer.borrow().is_none());
    assert!(!page.watching_job.is_active());
    pump(|| handle.is_finished());
    release.store(true, Ordering::Release);
    settle(50);
    assert!(page.watching_text.borrow().is_none());
    page.refresh_watching();
    assert_eq!(server.count(online), 5);
    window.destroy();
}
