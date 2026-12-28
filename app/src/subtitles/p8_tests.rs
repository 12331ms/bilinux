//! Actual subtitle controller; localhost/PCM/temp profile only.
use super::*;
use crate::vod::playback::tests::LocalMock;
use serde_json::json;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn pump(until: impl Fn() -> bool) {
    let ctx = glib::MainContext::default();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        while ctx.pending() {
            ctx.iteration(false);
        }
        if until() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(until(), "bounded subtitle probe");
}
fn body() -> serde_json::Value {
    json!({"body":[{"from":0,"to":2,"content":"fixture subtitle"}]})
}
fn track(server: &LocalMock, lan: &str, path: &str) -> SubtitleTrack {
    let base = server
        .media_url()
        .trim_end_matches("/p6-local.wav")
        .to_owned();
    SubtitleTrack::new(lan, "fixture language", false, &format!("{base}{path}"))
}
fn subtitles(player: Arc<Player>, client: Client) -> Rc<Subtitles> {
    Subtitles::new(
        player,
        client,
        5001,
        Vec::new(),
        false,
        Rc::new(|_| {}),
        Rc::new(|_| {}),
    )
}

#[test]
#[ignore = "isolated Xvfb/local fixtures/temp XDG_CONFIG_HOME, no real account"]
fn pgc_subtitle_requests_early_late_loaded_http_abort_and_stale_write_reclaim_widget_checks() {
    let profile = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("temp profile"));
    assert!(profile.starts_with("/tmp"));
    let runtime_dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("temp runtime"));
    assert!(runtime_dir.starts_with("/tmp"));
    playback_mode::update(|s| {
        s.subtitle = SubtitlePref::Lang {
            lan: "zh".into(),
            ai: false,
        }
    })
    .expect("temporary pref");
    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
        ..Default::default()
    })
    .expect("local player");
    player.set_pause(true).expect("pause");
    let media = profile.join("p8-sub-local.wav");
    crate::vod::page_tests::silent_wav(&media);
    let (tx, rx) = std::sync::mpsc::channel();
    player
        .subscribe_events(move |event| {
            let _ = tx.send(event);
        })
        .expect("events");
    let reload = || {
        let entry = player
            .load_stream(&player::StreamSource {
                video_url: media.to_str().expect("path").into(),
                audio_url: None,
                title: "fixture PCM".into(),
                start: None,
                user_agent: "fixture".into(),
                referrer: String::new(),
                extra_opts: None,
            })
            .expect("local load");
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let event = rx
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .expect("file loaded");
            if matches!(event,player::PlayerEvent::FileLoaded { playlist_entry_id: Some(id) } if id==entry)
            {
                break;
            }
        }
    };
    reload();
    let server = LocalMock::new(vec![
        ("/fixture-early.json", vec![body()]),
        ("/fixture-other.json", vec![body()]),
        ("/fixture-late.json", vec![body()]),
    ]);
    let subs = subtitles(player.clone(), server.client());
    subs.install_tracks(vec![
        track(&server, "zh", "/fixture-early.json"),
        track(&server, "en", "/fixture-other.json"),
    ]);
    pump(|| subs.files.borrow().len() == 1);
    assert!(!subs.loaded.get());
    assert_eq!(subs.last_shown.get(), None);
    assert_eq!(server.count("/fixture-early.json"), 1);
    assert_eq!(
        server.count("/fixture-other.json"),
        0,
        "never pre-download every track"
    );
    subs.on_file_loaded();
    assert_eq!(subs.last_shown.get(), Some((subs.generation.get(), 0)));
    assert!(player.get::<i64>("secondary-sid").expect("secondary sid") > 0);
    // Late list installation preserves accepted readiness, and chooses the
    // remembered language without waiting for a second FileLoaded event.
    subs.install_tracks(vec![track(&server, "zh", "/fixture-late.json")]);
    assert!(subs.loaded.get());
    pump(|| subs.last_shown.get() == Some((subs.generation.get(), 0)));
    assert_eq!(server.count("/fixture-late.json"), 1);
    subs.on_load_sent();
    assert!(!subs.loaded.get());
    reload();
    subs.on_file_loaded();
    assert!(subs.loaded.get());
    assert_eq!(
        server.count("/fixture-late.json"),
        1,
        "same-file reload uses the cached selected SRT"
    );
    let saved = playback_mode::settings().subtitle;
    subs.on_media_failed();
    subs.install_tracks(vec![track(&server, "zh", "/fixture-other.json")]);
    subs.on_file_loaded();
    assert!(!subs.loaded.get());
    assert!(subs.files.borrow().is_empty());
    assert_eq!(
        server.count("/fixture-other.json"),
        0,
        "Failed cannot download or sub-add stale tracks"
    );
    assert_eq!(playback_mode::settings().subtitle, saved);
    subs.teardown();

    let (held, release) = LocalMock::with_held_response(
        vec![
            ("/fixture-held.json", vec![body()]),
            ("/fixture-new.json", vec![body()]),
        ],
        "/fixture-held.json",
    );
    let subs = subtitles(player.clone(), held.client());
    subs.install_tracks(vec![track(&held, "zh", "/fixture-held.json")]);
    pump(|| held.count("/fixture-held.json") == 1);
    let handle = subs
        .pending
        .borrow()
        .get(&0)
        .and_then(|p| p.network.clone())
        .expect("actual HTTP abort handle");
    subs.reset(5002, vec![track(&held, "zh", "/fixture-new.json")]);
    pump(|| handle.is_finished() && subs.files.borrow().len() == 1);
    release.store(true, Ordering::Release);
    assert_eq!(held.count("/fixture-new.json"), 1);
    assert!(subs.pending.borrow().is_empty());
    assert!(subs.files.borrow().values().all(|p| {
        p.file_name()
            .expect("name")
            .to_string_lossy()
            .contains("-5002-")
    }));
    subs.teardown();

    // Deterministically hold the ACTUAL blocking write, not a parallel
    // model of it. Reset and teardown must not cancel its owning await.
    let (next, next_release) = LocalMock::with_held_response(
        vec![("/fixture-next.json", vec![body()])],
        "/fixture-next.json",
    );
    for teardown in [false, true] {
        let subs = subtitles(player.clone(), server.client());
        let started = Arc::new(AtomicBool::new(false));
        let written = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let path = Arc::new(Mutex::new(None::<PathBuf>));
        let (a, b, c, d) = (
            started.clone(),
            written.clone(),
            release.clone(),
            path.clone(),
        );
        *subs.write_gate.borrow_mut() = Some(Arc::new(move |p, after| {
            if after {
                b.store(true, Ordering::Release);
                return;
            }
            *d.lock().expect("path") = Some(p.to_owned());
            a.store(true, Ordering::Release);
            let end = Instant::now() + Duration::from_secs(10);
            while !c.load(Ordering::Acquire) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(2));
            }
        }));
        subs.install_tracks(vec![track(&server, "zh", "/fixture-early.json")]);
        pump(|| started.load(Ordering::Acquire));
        assert!(
            subs.pending
                .borrow()
                .get(&0)
                .expect("writing slot")
                .network
                .is_none()
        );
        let live = if teardown {
            subs.teardown();
            drop(subs);
            None
        } else {
            // A new index-0 request is already in flight when the old write
            // completes. Its generation and handle must survive old cleanup.
            *subs.write_gate.borrow_mut() = None;
            subs.reset(6001, vec![track(&next, "zh", "/fixture-next.json")]);
            pump(|| next.count("/fixture-next.json") == 1);
            Some(subs)
        };
        release.store(true, Ordering::Release);
        let stale = path.lock().expect("path").clone().expect("stale path");
        pump(|| written.load(Ordering::Acquire) && !stale.exists());
        assert!(!stale.with_extension("srt.tmp").exists());
        if let Some(subs) = live {
            assert!(
                subs.pending
                    .borrow()
                    .get(&0)
                    .is_some_and(|p| p.generation == subs.generation.get() && p.network.is_some()),
                "stale write completion cannot clear the new generation's pending HTTP"
            );
            next_release.store(true, Ordering::Release);
            pump(|| subs.files.borrow().len() == 1);
            assert!(subs.files.borrow().values().all(|p| p != &stale));
            let current = subs
                .files
                .borrow()
                .values()
                .next()
                .expect("current SRT")
                .clone();
            assert_eq!(
                std::fs::metadata(&current)
                    .expect("file metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(current.parent().expect("directory"))
                    .expect("directory metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            subs.teardown();
        }
    }
    playback_mode::update(|s| s.subtitle = SubtitlePref::Off).expect("reset temporary pref");
    std::fs::remove_file(media).expect("remove local PCM");
}
