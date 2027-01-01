//! Bounded localhost mocks only; no accounts, keyring, media decoding or GTK.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use bili_api::pgc::{UnknownAccess, UnsupportedMedia};
use bili_api::{ClientConfig, Error, VideoId};
use serde_json::{Value, json};

use super::*;

const SEASON_PATH: &str = "/pgc/view/web/season";
const PGC_PATH: &str = "/pgc/player/web/v2/playurl";
const ARCHIVE_PATH: &str = "/x/player/wbi/playurl";
const NAV_PATH: &str = "/x/web-interface/nav";
const BVID: &str = "BV1GJ411x7h7";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).expect("handwritten fixture")
}

pub(crate) fn season_body() -> Value {
    fixture(include_str!(
        "../../../../crates/bili-api/tests/fixtures/pgc_season.json"
    ))
}

pub(crate) fn full_body() -> Value {
    fixture(include_str!(
        "../../../../crates/bili-api/tests/fixtures/pgc_dash.json"
    ))
}

pub(crate) fn preview_body(ep: u64) -> Value {
    let mut body = fixture(include_str!(
        "../../../../crates/bili-api/tests/fixtures/pgc_preview.json"
    ));
    // Identity is validated by bili-api; these tests use the same directory
    // member when changing access/format, not an unvalidated synthetic tuple.
    body["result"]["play_view_business_info"]["episode_info"] = match ep {
        3001 => json!({"ep_id":3001,"aid":4001,"bvid":BVID,"cid":5001}),
        3011 => json!({"ep_id":3011,"aid":4011,"cid":5011}),
        _ => json!({"ep_id":3002,"aid":4002,"bvid":"BV1xx411c7mD","cid":5002}),
    };
    body
}

pub(crate) fn archive_body() -> Value {
    json!({"code":0,"data":{"dash":full_body()["result"]["video_info"]["dash"].clone()}})
}

/// Minimal HTTP/1.1 GET/POST harness. Accept, read, write, overall lifetime
/// and async calls are bounded, including Drop on an assertion failure.
pub(crate) struct LocalMock {
    origin: String,
    requests: Arc<Mutex<Vec<String>>>,
    post_bodies: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl LocalMock {
    pub(crate) fn new(routes: Vec<(&str, Vec<Value>)>) -> Self {
        Self::build(routes, None, None)
    }

    pub(crate) fn media(bytes: Vec<u8>) -> Self {
        Self::build(Vec::new(), Some(bytes), None)
    }

    /// Keep one endpoint's replies pending while other requests can settle.
    /// Release is explicit, and Drop aborts the bounded local response jobs.
    pub(crate) fn with_held_response(
        routes: Vec<(&str, Vec<Value>)>,
        endpoint: &str,
    ) -> (Self, Arc<AtomicBool>) {
        let released = Arc::new(AtomicBool::new(false));
        let server = Self::build(routes, None, Some((endpoint.to_owned(), released.clone())));
        (server, released)
    }

    pub(crate) fn media_url(&self) -> String {
        format!("{}/p6-local.wav", self.origin)
    }

    fn build(
        routes: Vec<(&str, Vec<Value>)>,
        media: Option<Vec<u8>>,
        held: Option<(String, Arc<AtomicBool>)>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind localhost mock");
        listener.set_nonblocking(true).expect("nonblocking");
        let origin = format!("http://{}", listener.local_addr().expect("address"));
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let post_bodies = Arc::new(Mutex::new(Vec::new()));
        let mut routes: HashMap<String, VecDeque<String>> = routes
            .into_iter()
            .map(|(path, values)| {
                (
                    path.to_owned(),
                    values.into_iter().map(|v| v.to_string()).collect(),
                )
            })
            .collect();
        routes.insert(
            NAV_PATH.into(),
            VecDeque::from([json!({
                "code":0,"data":{"isLogin":false,"mid":0,"uname":"",
                    "wbi_img":{
                        "img_url":"https://keys.example.test/0123456789abcdef0123456789abcdef.png",
                        "sub_url":"https://keys.example.test/fedcba9876543210fedcba9876543210.png"
                    }}
            })
            .to_string()]),
        );
        let finished = Arc::clone(&stop);
        let seen = Arc::clone(&requests);
        let seen_posts = Arc::clone(&post_bodies);
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut replies = Vec::new();
            while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(_) => return,
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .expect("read timeout");
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .expect("write timeout");
                let mut headers = Vec::new();
                let mut chunk = [0u8; 1024];
                let mut header_end = None;
                while header_end.is_none() && headers.len() < 16384 {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            headers.extend_from_slice(&chunk[..n]);
                            header_end = headers.windows(4).position(|w| w == b"\r\n\r\n");
                        }
                    }
                }
                let header_text = header_end
                    .map(|pos| String::from_utf8_lossy(&headers[..pos]).into_owned())
                    .unwrap_or_else(|| String::from_utf8_lossy(&headers).into_owned());
                let line = header_text.lines().next().unwrap_or("").to_owned();
                let content_len = header_text
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0)
                    .min(65536);
                let mut body_bytes = header_end
                    .map(|pos| headers[pos + 4..].to_vec())
                    .unwrap_or_default();
                while body_bytes.len() < content_len {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body_bytes.extend_from_slice(&chunk[..n]),
                    }
                }
                body_bytes.truncate(content_len);
                let target = line.split_whitespace().nth(1).unwrap_or("");
                let endpoint = target.split('?').next().unwrap_or("");
                seen.lock().expect("request lock").push(line.clone());
                if line.starts_with("POST ") {
                    seen_posts.lock().expect("post lock").push((
                        endpoint.to_owned(),
                        String::from_utf8_lossy(&body_bytes).into_owned(),
                    ));
                }
                if endpoint == "/p6-local.wav"
                    && let Some(bytes) = &media
                {
                    let total = bytes.len();
                    let range = header_text.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if !k.trim().eq_ignore_ascii_case("range") {
                            return None;
                        }
                        let spec = v.trim().strip_prefix("bytes=")?;
                        let (s, e) = spec.split_once('-')?;
                        let start = s.parse::<usize>().ok()?;
                        let end = if e.is_empty() {
                            total.checked_sub(1)?
                        } else {
                            e.parse::<usize>().ok()?.min(total.checked_sub(1)?)
                        };
                        (start <= end && start < total).then_some((start, end))
                    });
                    if let Some((start, end)) = range {
                        let len = end - start + 1;
                        let headers = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(headers.as_bytes());
                        if !line.starts_with("HEAD ") {
                            let _ = stream.write_all(&bytes[start..=end]);
                        }
                    } else {
                        let headers = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(headers.as_bytes());
                        if !line.starts_with("HEAD ") {
                            let _ = stream.write_all(bytes);
                        }
                    }
                    continue;
                }
                let body = routes
                    .get_mut(endpoint)
                    .and_then(|queue| {
                        if queue.len() > 1 {
                            queue.pop_front()
                        } else {
                            queue.front().cloned()
                        }
                    })
                    .unwrap_or_else(|| json!({"code":-404}).to_string());
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                if let Some((endpoint, release)) = &held
                    && request_path(&line) == endpoint
                {
                    let release = release.clone();
                    let stop = finished.clone();
                    replies.push(thread::spawn(move || {
                        while !release.load(Ordering::Acquire)
                            && !stop.load(Ordering::Acquire)
                            && Instant::now() < deadline
                        {
                            thread::sleep(Duration::from_millis(2));
                        }
                        if release.load(Ordering::Acquire) {
                            // Best effort: the page may have gone away.
                            let _ = stream.write_all(response.as_bytes());
                        }
                    }));
                    continue;
                }
                // Best effort: a timed-out test client may already be gone.
                let _ = stream.write_all(response.as_bytes());
            }
            for reply in replies {
                // Best effort: Drop must not double-panic.
                let _ = reply.join();
            }
        });
        Self {
            origin,
            requests,
            post_bodies,
            stop,
            worker: Some(worker),
        }
    }

    pub(crate) fn client(&self) -> Client {
        Client::new(ClientConfig {
            api_base: self.origin.clone(),
            pbp_base: self.origin.clone(),
            vc_api_base: self.origin.clone(),
            message_base: self.origin.clone(),
            passport_base: self.origin.clone(),
            www_base: self.origin.clone(),
            live_api_base: self.origin.clone(),
            search_base: self.origin.clone(),
            short_link_base: Some(self.origin.clone()),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("mock client")
    }

    pub(crate) fn logged_in_client(&self) -> Client {
        let client = self.client();
        client.load_session(&bili_api::Session::new(
            bili_api::Secret::new("test-sessdata"),
            bili_api::Secret::new("test-bili-jct"),
            "2222".into(),
            "test-ckmd5".into(),
            None,
            bili_api::Secret::new("test-refresh-token"),
        ));
        client
    }

    pub(crate) fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("request lock").clone()
    }

    pub(crate) fn post_bodies(&self, endpoint: &str) -> Vec<String> {
        self.post_bodies
            .lock()
            .expect("post lock")
            .iter()
            .filter(|(p, _)| p == endpoint)
            .map(|(_, body)| body.clone())
            .collect()
    }

    pub(crate) fn count(&self, endpoint: &str) -> usize {
        self.requests()
            .iter()
            .filter(|line| request_path(line) == endpoint)
            .count()
    }

    /// The player now permits one optional, independently routed metadata read.
    /// Keep the playurl-origin guard strict, and validate the new read's tuple.
    pub(crate) fn assert_pgc_with_heatmap(&self, count: usize, aid: u64, cid: u64) {
        assert_eq!(self.count(PGC_PATH), count);
        assert_eq!(self.count(ARCHIVE_PATH), 0);
        assert!(self.count("/pbp/data") <= 1);
        for line in self.requests() {
            if request_path(&line) == "/pbp/data" {
                assert_eq!(query(&line, "aid"), Some(aid.to_string().as_str()));
                assert_eq!(query(&line, "cid"), Some(cid.to_string().as_str()));
                assert_eq!(query(&line, "r"), Some("loader"));
            } else {
                assert!(matches!(
                    request_path(&line),
                    SEASON_PATH | PGC_PATH | NAV_PATH
                ));
            }
            assert!(line.starts_with("GET "));
        }
    }

    pub(crate) fn assert_pgc_only(&self, count: usize) {
        assert_eq!(self.count(PGC_PATH), count);
        assert_eq!(self.count(ARCHIVE_PATH), 0);
        for line in self.requests() {
            assert!(matches!(
                request_path(&line),
                SEASON_PATH | PGC_PATH | NAV_PATH
            ));
            assert!(line.starts_with("GET "));
        }
    }
}

impl Drop for LocalMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            // Best effort: Drop must not double-panic during a failed assertion.
            let _ = worker.join();
        }
    }
}

fn request_path(line: &str) -> &str {
    line.split_whitespace()
        .nth(1)
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("")
}

pub(crate) fn query<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace()
        .nth(1)?
        .split_once('?')?
        .1
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(k, value)| (k == key).then_some(value))
}

pub(crate) fn run<F: Future>(future: F) -> F::Output {
    crate::runtime::handle().block_on(async {
        tokio::time::timeout(Duration::from_secs(10), future)
            .await
            .expect("bounded mock test")
    })
}

fn assert_selection_equal(old: &Selection, new: &Selection) {
    assert_eq!(old.qn, new.qn);
    assert_eq!(old.codec, new.codec);
    assert_eq!(old.width, new.width);
    assert_eq!(old.height, new.height);
    assert_eq!(old.fps, new.fps);
    assert_eq!(old.video, new.video);
    assert_eq!(old.audio, new.audio);
}

fn assert_source_fields(
    source: &StreamSource,
    selection: &Selection,
    title: &str,
    start: Option<f64>,
) {
    assert_eq!(source.video_url, selection.video[0]);
    assert_eq!(source.audio_url, selection.audio.first().cloned());
    assert_eq!(source.title, title);
    assert_eq!(source.start, start);
    assert_eq!(source.user_agent, bili_api::DESKTOP_USER_AGENT);
    assert_eq!(source.referrer, REFERER);
    assert!(source.extra_opts.is_none());
}

#[test]
fn archive_shared_fetch_preserves_request_selection_and_all_source_fields() {
    run(async {
        let server = LocalMock::new(vec![(ARCHIVE_PATH, vec![archive_body()])]);
        let client = server.client();
        let pref = Preference {
            max_qn: Some(16),
            ..Default::default()
        };
        let raw = client.playurl(BVID, 5001).await.expect("old request");
        let original = select(&raw, &pref).expect("old selection");
        let identity = PlaybackIdentity::Archive {
            bvid: BVID.into(),
            cid: 5001,
        };
        let selected = fetch_playback(&client, &identity, &pref)
            .await
            .expect("shared request");
        assert_selection_equal(&original, selected.dash().expect("dash"));
        assert_eq!(selected.identity, identity);
        assert_eq!(selected.qns, [16, 32]);
        assert_eq!(selected.codecs, Some(vec![Codec::Avc, Codec::Hevc]));
        assert_eq!(selected.access, None);
        assert_eq!(selected.playable_duration_s, None);
        let core = PlaybackSession::new(client, selected, pref);
        let mut facade = crate::vod::VodSession {
            core,
            archive_aid: Some(170001),
            last_pos: 0.0,
            title: "archive title".into(),
            logged_in: false,
            state: crate::vod::LoadState::Prepared,
        };
        for pos in [0.0, 0.01, 0.05, 0.051, 37.5] {
            facade.last_pos = pos;
            assert_source_fields(
                &facade.stream_source().expect("source"),
                &original,
                "archive title",
                (pos > 0.05).then_some(pos),
            );
        }
        assert_eq!(server.count(ARCHIVE_PATH), 2);
        for request in server
            .requests()
            .iter()
            .filter(|r| request_path(r) == ARCHIVE_PATH)
        {
            for (key, value) in [
                ("bvid", BVID),
                ("cid", "5001"),
                ("qn", "127"),
                ("fnval", "4048"),
                ("fnver", "0"),
                ("fourk", "1"),
                ("web_location", "1315873"),
            ] {
                assert_eq!(query(request, key), Some(value));
            }
            assert_eq!(query(request, "w_rid").map(str::len), Some(32));
            assert!(query(request, "wts").is_some());
        }
        assert_eq!(server.count(PGC_PATH), 0);
    });
}

#[test]
fn archive_initial_prepare_keeps_raw_request_then_pure_selection_then_nav() {
    run(async {
        let view = json!({"code":0,"data":{"bvid":BVID,"aid":4001,"title":"real archive",
            "pages":[{"page":1,"cid":5001,"part":"P1","duration":600}]}});
        let server = LocalMock::new(vec![
            ("/x/web-interface/view", vec![view]),
            (
                ARCHIVE_PATH,
                vec![archive_body(), json!({"code":0,"data":{"dash":null}})],
            ),
        ]);
        let client = server.client();
        // WBI fetch is separate from the post-selection login nav.
        let _ = client.playurl(BVID, 5001).await.expect("warm WBI");
        let info = client
            .view(&VideoId::Bvid(BVID.into()))
            .await
            .expect("view");
        let before = server.count(NAV_PATH);
        let result = crate::vod::assemble_from_info(
            client,
            info,
            5001,
            0.0,
            Preference::default(),
            false,
            crate::vod::ProgressMode::switch(false, false),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(
            result.err().expect("failure").to_string(),
            "playurl returned no dash"
        );
        // A selection failure still precedes the login-state request, as
        // before; history/player-info/DM were never requested.
        assert_eq!(server.count(NAV_PATH), before);
        assert_eq!(server.count(ARCHIVE_PATH), 2);
        assert_eq!(server.count("/x/player/v2"), 0);
        assert_eq!(server.count("/x/v2/history/shadow"), 0);
        assert_eq!(server.count("/x/click-interface/web/heartbeat"), 0);
    });
}

#[test]
fn pgc_prepare_season_episode_extras_and_explicit_zero_use_only_v2() {
    run(async {
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![season_body()]),
            (
                PGC_PATH,
                vec![full_body(), preview_body(3002), preview_body(3011)],
            ),
        ]);
        let client = server.client();
        let season = prepare_pgc(
            client.clone(),
            &PgcRef {
                id: PgcId::Season(1000),
                start: Some(0.0),
            },
            Preference::default(),
        )
        .await
        .expect("first main");
        assert_eq!(season.season.season_id, 1000);
        assert_eq!(season.current.ep_id, 3001);
        assert_eq!(season.start, Some(0.0));
        assert_eq!(season.season.episodes.len(), 3);
        assert_eq!(season.season.sections.len(), 2);
        assert_eq!(season.current.duration_s(), Some(1441.0));
        let PlaybackSource::Dash(source) = season
            .session
            .source("real episode", season.start)
            .expect("source")
        else {
            panic!("dash")
        };
        assert_eq!(source.start, Some(0.0));
        let episode = prepare_pgc(
            client.clone(),
            &PgcRef {
                id: PgcId::Episode(3002),
                start: Some(3.5),
            },
            Preference {
                max_qn: Some(64),
                ..Default::default()
            },
        )
        .await
        .expect("explicit ep");
        assert_eq!(episode.current.ep_id, 3002);
        assert_eq!(episode.session.selection().qns, [16]);
        assert_eq!(episode.session.selection().codecs, None);
        assert_eq!(episode.session.selection().access, Some(Access::Preview));
        assert_eq!(
            episode.session.selection().playable_duration_s,
            Some(180.137)
        );
        let extra = prepare_pgc(
            client,
            &PgcRef {
                id: PgcId::Episode(3011),
                start: None,
            },
            Preference::default(),
        )
        .await
        .expect("explicit extra");
        assert_eq!(extra.current.ep_id, 3011);
        assert_eq!(extra.start, None);
        server.assert_pgc_only(3);
        let requests: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|r| request_path(r) == PGC_PATH)
            .collect();
        for (request, ep, cid, qn) in [
            (&requests[0], "3001", "5001", "127"),
            (&requests[1], "3002", "5002", "64"),
            (&requests[2], "3011", "5011", "127"),
        ] {
            for (key, value) in [
                ("ep_id", ep),
                ("cid", cid),
                ("qn", qn),
                ("fnval", "4048"),
                ("fnver", "0"),
                ("fourk", "1"),
            ] {
                assert_eq!(query(request, key), Some(value));
            }
            assert_eq!(query(request, "bvid"), None);
            assert_eq!(query(request, "w_rid").map(str::len), Some(32));
        }
        let requests = server.requests();
        let metadata: Vec<_> = requests
            .iter()
            .filter(|r| request_path(r) == SEASON_PATH)
            .collect();
        assert_eq!(query(metadata[0], "season_id"), Some("1000"));
        assert_eq!(query(metadata[0], "ep_id"), None);
        assert_eq!(query(metadata[1], "ep_id"), Some("3002"));
        assert_eq!(query(metadata[1], "season_id"), None);
    });
}

#[test]
fn pgc_prepare_never_skips_missing_main_media_or_missing_explicit_member() {
    run(async {
        let mut missing_main = season_body();
        missing_main["result"]["episodes"][0]
            .as_object_mut()
            .expect("episode")
            .remove("cid");
        for (body, intent) in [
            (missing_main, PgcId::Season(1000)),
            (season_body(), PgcId::Episode(3003)),
            (season_body(), PgcId::Episode(9999)),
        ] {
            let server = LocalMock::new(vec![
                (SEASON_PATH, vec![body]),
                (PGC_PATH, vec![full_body()]),
            ]);
            let result = prepare_pgc(
                server.client(),
                &PgcRef {
                    id: intent,
                    start: None,
                },
                Preference::default(),
            )
            .await;
            assert!(result.is_err());
            assert_eq!(server.count(PGC_PATH), 0);
            assert_eq!(server.count(ARCHIVE_PATH), 0);
        }
        let mut only_extras = season_body();
        only_extras["result"]["episodes"] = json!([]);
        let server = LocalMock::new(vec![(SEASON_PATH, vec![only_extras])]);
        let result = prepare_pgc(
            server.client(),
            &PgcRef {
                id: PgcId::Season(1000),
                start: None,
            },
            Preference::default(),
        )
        .await;
        assert_eq!(
            result.err().expect("no main").to_string(),
            "PGC season has no main episode"
        );
        assert_eq!(server.count(PGC_PATH), 0);
    });
}

#[test]
fn pgc_prepare_range_errors_leave_existing_session_and_pending_ticket_untouched() {
    run(async {
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![season_body()]),
            (PGC_PATH, vec![full_body(), preview_body(3002)]),
        ]);
        let client = server.client();
        let mut existing = prepare_pgc(
            client.clone(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
        )
        .await
        .expect("old");
        let ticket = existing
            .session
            .begin_request(RequestKind::Refresh, Preference::default());
        let before = format!("{:?}", existing.session);
        for start in [f64::NAN, f64::INFINITY, -1.0, 180.137, 1452.0] {
            let result = prepare_pgc(
                client.clone(),
                &PgcRef {
                    id: PgcId::Episode(3002),
                    start: Some(start),
                },
                Preference::default(),
            )
            .await;
            assert!(matches!(
                result
                    .err()
                    .expect("invalid start")
                    .downcast_ref::<PlaybackError>(),
                Some(PlaybackError::Start)
            ));
            assert_eq!(format!("{:?}", existing.session), before);
            assert!(existing.session.accepts(&ticket));
        }
        assert!(existing.session.source("old", Some(1000.0)).is_ok());
        server.assert_pgc_only(6);
    });
}

#[test]
fn pgc_quality_and_refresh_commit_whole_full_preview_results_with_real_qns() {
    run(async {
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![season_body()]),
            (PGC_PATH, vec![full_body(), preview_body(3001), full_body()]),
        ]);
        let mut prepared = prepare_pgc(
            server.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
        )
        .await
        .expect("full");
        let core = &mut prepared.session;
        assert!(!core.loaded_is_current(None));
        assert!(
            !core.loaded_is_current(Some(42)),
            "selection alone registers no load"
        );
        let mut pref = core.pref();
        pref.max_qn = Some(80);
        let quality = core.begin_request(RequestKind::Quality, pref);
        let response = fetch_playback(&core.client(), &quality.identity, &quality.pref).await;
        assert_eq!(core.commit(&quality, response, Some(12.5)), Commit::Applied);
        let selected = core.selection();
        assert_eq!(selected.qns, [16]);
        assert_eq!(selected.codecs, None);
        assert_eq!(selected.access, Some(Access::Preview));
        assert_eq!(selected.playable_duration_s, Some(180.137));
        let PlaybackSource::Segments(source) =
            core.source("current", Some(12.5)).expect("preview source")
        else {
            panic!("segments")
        };
        assert_eq!(source.segments.len(), 1);
        assert_eq!(source.start, Some(12.5));
        assert_eq!(source.duration_s().expect("duration"), 180.137);
        assert_eq!(core.pref().max_qn, Some(80));
        let refresh = core.begin_request(RequestKind::Refresh, core.pref());
        let response = fetch_playback(&core.client(), &refresh.identity, &refresh.pref).await;
        assert_eq!(core.commit(&refresh, response, Some(12.5)), Commit::Applied);
        assert_eq!(core.selection().access, Some(Access::Full));
        assert_eq!(core.selection().playable_duration_s, Some(1440.857));
        assert_eq!(core.selection().qns, [16, 32]);
        assert_eq!(core.selection().codecs, Some(vec![Codec::Avc, Codec::Hevc]));
        assert!(core.refreshed_without_play);
        // Committing a response or sending a loadfile isn't FileLoaded.
        core.note_load(42);
        assert!(core.refreshed_without_play);
        assert!(!core.loaded_is_current(Some(41)));
        assert!(!core.loaded_is_current(None));
        assert!(core.loaded_is_current(Some(42)));
        core.mark_playing();
        assert!(!core.refreshed_without_play);
        server.assert_pgc_only(3);
        let requests: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|r| request_path(r) == PGC_PATH)
            .collect();
        assert_eq!(query(&requests[1], "qn"), Some("80"));
        assert_eq!(query(&requests[2], "qn"), Some("80"));
        for request in requests {
            assert_eq!(query(&request, "ep_id"), Some("3001"));
        }
    });
}

#[test]
fn pgc_shrinking_range_blocks_instead_of_retaining_old_full_authorization() {
    run(async {
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![season_body()]),
            (PGC_PATH, vec![full_body(), preview_body(3001), full_body()]),
        ]);
        let mut prepared = prepare_pgc(
            server.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
        )
        .await
        .expect("full");
        let core = &mut prepared.session;
        let ticket = core.begin_request(RequestKind::Refresh, core.pref());
        let response = fetch_playback(&core.client(), &ticket.identity, &ticket.pref).await;
        assert_eq!(core.commit(&ticket, response, Some(500.0)), Commit::Blocked);
        assert!(core.selected.is_none());
        assert_eq!(
            core.blocked.as_ref().expect("blocked").access,
            Some(Access::Preview)
        );
        assert_eq!(
            core.blocked_error()
                .expect("error")
                .downcast_ref::<PlaybackError>(),
            Some(&PlaybackError::Start)
        );
        assert!(core.source("old full", Some(500.0)).is_err());
        let next = core.begin_request(RequestKind::Quality, core.pref());
        let response = fetch_playback(&core.client(), &next.identity, &next.pref).await;
        assert_eq!(core.commit(&next, response, Some(500.0)), Commit::Applied);
        assert!(core.blocked_error().is_none());
        assert_eq!(core.selection().access, Some(Access::Full));
    });
}

#[test]
fn pgc_unknown_extent_never_borrows_metadata_and_same_dash_quality_still_updates_access() {
    run(async {
        let mut unknown_range = full_body();
        unknown_range["result"]["video_info"]["is_preview"] = json!(1);
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![season_body()]),
            (PGC_PATH, vec![full_body(), unknown_range]),
        ]);
        let mut old = prepare_pgc(
            server.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
        )
        .await
        .expect("full");
        let core = &mut old.session;
        let ticket = core.begin_request(RequestKind::Quality, core.pref());
        let response = fetch_playback(&core.client(), &ticket.identity, &ticket.pref).await;
        assert_eq!(core.commit(&ticket, response, Some(0.0)), Commit::Applied);
        assert_eq!(core.selection().access, Some(Access::Preview));
        assert_eq!(core.selection().playable_duration_s, None);
        assert!(core.source("preview", None).is_ok());
        assert!(core.source("preview", Some(0.0)).is_ok());
        assert_eq!(
            core.source("preview", Some(1.0))
                .expect_err("unknown range")
                .downcast_ref::<PlaybackError>(),
            Some(&PlaybackError::UnknownExtent)
        );
        let invalid = prepare_pgc(
            core.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: Some(10.0),
            },
            Preference::default(),
        )
        .await;
        assert_eq!(
            invalid
                .err()
                .expect("unknown start")
                .downcast_ref::<PlaybackError>(),
            Some(&PlaybackError::UnknownExtent)
        );
        assert_eq!(old.current.duration_s(), Some(1441.0));
        // Missing Full DASH duration is also unknown, even with metadata.
        let mut full_unknown = full_body();
        full_unknown["result"]["video_info"]
            .as_object_mut()
            .expect("video")
            .remove("timelength");
        let other = LocalMock::new(vec![
            (SEASON_PATH, vec![season_body()]),
            (PGC_PATH, vec![full_unknown]),
        ]);
        let unknown = prepare_pgc(
            other.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
        )
        .await
        .expect("zero allowed");
        assert_eq!(unknown.session.selection().playable_duration_s, None);
        assert!(unknown.session.source("full unknown", Some(1.0)).is_err());
    });
}

#[test]
fn pgc_unknown_drm_and_denial_keep_typed_reasons_without_source_or_ugc_fallback() {
    run(async {
        let mut unknown = full_body();
        unknown["result"]["video_info"]
            .as_object_mut()
            .expect("video")
            .remove("is_preview");
        let mut drm = full_body();
        drm["result"]["video_info"]["is_drm"] = json!(true);
        for (body, expected_access) in [
            (unknown, Some(Access::Unknown(UnknownAccess::PreviewFlag))),
            (drm, Some(Access::Unsupported(UnsupportedMedia::Drm))),
            (
                json!({"code":-403,"message":"https://private.example.test/title-secret"}),
                None,
            ),
        ] {
            let server = LocalMock::new(vec![
                (SEASON_PATH, vec![season_body()]),
                (PGC_PATH, vec![full_body(), body]),
            ]);
            let mut old = prepare_pgc(
                server.client(),
                &PgcRef {
                    id: PgcId::Episode(3001),
                    start: None,
                },
                Preference::default(),
            )
            .await
            .expect("full");
            let core = &mut old.session;
            let ticket = core.begin_request(RequestKind::Refresh, core.pref());
            let response = fetch_playback(&core.client(), &ticket.identity, &ticket.pref).await;
            assert_eq!(core.commit(&ticket, response, Some(0.0)), Commit::Blocked);
            assert!(core.selected.is_none());
            assert_eq!(
                core.blocked.as_ref().expect("blocked response").access,
                expected_access
            );
            assert!(core.source("old", None).is_err());
            let error = core.blocked_error().expect("typed reason");
            if let Some(access) = expected_access {
                assert_eq!(
                    error.downcast_ref::<PlaybackError>(),
                    Some(&PlaybackError::Access(access))
                );
            } else {
                assert!(matches!(
                    error.downcast_ref::<Error>(),
                    Some(Error::Api { code: -403, .. })
                ));
            }
            assert!(!format!("{error:#}").contains("private.example"));
            let first = prepare_pgc(
                core.client(),
                &PgcRef {
                    id: PgcId::Episode(3001),
                    start: None,
                },
                Preference::default(),
            )
            .await;
            assert!(first.is_err());
            server.assert_pgc_only(3);
        }
    });
}

#[test]
fn pgc_valid_access_without_supported_codec_reports_no_media_not_permission_denial() {
    run(async {
        for (preview_flag, access) in [(0, Access::Full), (1, Access::Preview)] {
            let mut unsupported_codec = full_body();
            unsupported_codec["result"]["video_info"]["is_preview"] = json!(preview_flag);
            for video in unsupported_codec["result"]["video_info"]["dash"]["video"]
                .as_array_mut()
                .expect("DASH videos")
            {
                video["codecid"] = json!(99);
            }
            let server = LocalMock::new(vec![
                (SEASON_PATH, vec![season_body()]),
                (PGC_PATH, vec![full_body(), unsupported_codec]),
            ]);
            let client = server.client();
            let mut prepared = prepare_pgc(
                client.clone(),
                &PgcRef {
                    id: PgcId::Episode(3001),
                    start: None,
                },
                Preference::default(),
            )
            .await
            .expect("initial supported media");
            let core = &mut prepared.session;
            let ticket = core.begin_request(RequestKind::Refresh, core.pref());
            let response = fetch_playback(&client, &ticket.identity, &ticket.pref)
                .await
                .expect("valid access response");
            assert_eq!(response.access, Some(access));
            assert!(response.media.is_none());
            assert_eq!(response.qns, [16, 32]);
            assert_eq!(response.codecs, Some(vec![]));
            assert_eq!(core.commit(&ticket, Ok(response), None), Commit::Blocked);
            assert!(core.selected.is_none());
            assert_eq!(core.blocked.as_ref().expect("blocked").access, Some(access));
            let error = core.blocked_error().expect("selection failure");
            assert_eq!(
                error.downcast_ref::<PlaybackError>(),
                Some(&PlaybackError::NoMedia)
            );
            assert_eq!(error.to_string(), "no playable media");
            assert!(core.source("old media", None).is_err());

            let initial = prepare_pgc(
                client,
                &PgcRef {
                    id: PgcId::Episode(3001),
                    start: None,
                },
                Preference::default(),
            )
            .await;
            assert_eq!(
                initial
                    .err()
                    .expect("unsupported codec")
                    .downcast_ref::<PlaybackError>(),
                Some(&PlaybackError::NoMedia)
            );
            server.assert_pgc_only(3);
        }
    });
}

#[test]
fn stale_duplicate_wrong_identity_and_replaced_session_tickets_cannot_partially_commit() {
    run(async {
        let mut same_cid = season_body();
        same_cid["result"]["episodes"][1]["cid"] = json!(5001);
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![same_cid]),
            (PGC_PATH, vec![full_body()]),
        ]);
        let client = server.client();
        let season = client
            .pgc_season(PgcId::Season(1000))
            .await
            .expect("season");
        let id = PlaybackIdentity::Pgc(season.media_target(3001).expect("target"));
        let other = PlaybackIdentity::Pgc(season.media_target(3002).expect("other ep same cid"));
        let selected = fetch_playback(&client, &id, &Preference::default())
            .await
            .expect("selection");
        let mut core =
            PlaybackSession::new(client.clone(), selected.clone(), Preference::default());
        let old = core.begin_request(RequestKind::Refresh, core.pref());
        let newer = core.begin_request(RequestKind::Quality, core.pref());
        let before = format!("{core:?}");
        assert_eq!(core.commit(&old, Ok(selected.clone()), None), Commit::Stale);
        assert_eq!(
            core.commit(&old, Err(PlaybackError::Start.into()), None),
            Commit::Stale
        );
        assert_eq!(format!("{core:?}"), before);
        assert_eq!(
            core.commit(&newer, Ok(selected.clone()), None),
            Commit::Applied
        );
        let after = format!("{core:?}");
        assert_eq!(
            core.commit(&newer, Ok(selected.clone()), None),
            Commit::Stale
        );
        assert_eq!(format!("{core:?}"), after);
        let pending = core.begin_request(RequestKind::Refresh, core.pref());
        // Same identity in a newly constructed session has a distinct nonce.
        let mut replacement =
            PlaybackSession::new(client.clone(), selected.clone(), Preference::default());
        let own = replacement.begin_request(RequestKind::Refresh, replacement.pref());
        assert_eq!(
            replacement.commit(&pending, Ok(selected.clone()), None),
            Commit::Stale
        );
        assert!(replacement.accepts(&own));
        let mut different = selected.clone();
        different.identity = other;
        let other_session = PlaybackSession::new(client, different.clone(), Preference::default());
        assert!(!other_session.accepts(&pending));
        let wrong = core.begin_request(RequestKind::Refresh, core.pref());
        assert_eq!(core.commit(&wrong, Ok(different), None), Commit::Blocked);
        assert_eq!(
            core.blocked_error()
                .expect("identity error")
                .downcast_ref::<PlaybackError>(),
            Some(&PlaybackError::Identity)
        );
        assert!(core.selected.is_none());
        core.invalidate_requests();
        assert!(!core.accepts(&wrong));
    });
}

#[test]
fn archive_refresh_tickets_reject_quality_restream_teardown_and_intervening_load() {
    let identity = PlaybackIdentity::Archive {
        bvid: BVID.into(),
        cid: 5001,
    };
    let selection = Selection {
        qn: 32,
        codec: Codec::Avc,
        width: 852,
        height: 480,
        fps: None,
        video: vec!["v0".into(), "v1".into()],
        audio: vec!["a0".into(), "a1".into()],
    };
    let selected = test_archive_selection(identity.clone(), selection.clone());
    let client = Client::new(ClientConfig::default()).expect("client");
    let pref = Preference {
        max_qn: Some(32),
        codecs: vec![Codec::Avc, Codec::Hevc],
    };
    let mut core = PlaybackSession::new(client.clone(), selected.clone(), pref.clone());
    let old = core.begin_request(RequestKind::Refresh, core.pref());
    let mut want = core.pref();
    want.max_qn = Some(80);
    let quality = core.begin_request(RequestKind::Quality, want);
    assert_eq!(core.commit(&old, Ok(selected.clone()), None), Commit::Stale);
    // Same qn/codec preserves all ordinary preference/TTL/retry state.
    core.video_idx = 1;
    core.audio_idx = 1;
    core.refreshed_without_play = true;
    core.retries.push_back(Instant::now());
    let ttl = core.playurl_at;
    let mut fallback = selected.clone();
    fallback.qns.push(80);
    if let Some(SelectedMedia::Dash(dash)) = &mut fallback.media {
        dash.video = vec!["new-video".into()];
        dash.audio = vec!["new-audio".into()];
    }
    assert_eq!(core.commit(&quality, Ok(fallback), None), Commit::Unchanged);
    assert_eq!(core.pref().max_qn, pref.max_qn);
    assert_eq!(core.pref().codecs, pref.codecs);
    assert_eq!((core.video_idx, core.audio_idx), (1, 1));
    assert!(core.refreshed_without_play);
    assert_eq!(core.retries.len(), 1);
    assert_eq!(core.playurl_at, ttl);
    assert_eq!(core.selection().qns, [32]);
    assert_selection_equal(core.selection().dash().expect("unchanged"), &selection);
    assert!(!core.accepts(&quality));
    let token = core.begin_request(RequestKind::Refresh, core.pref());
    let mut replacement = PlaybackSession::new(client, selected.clone(), Preference::default());
    replacement.begin_request(RequestKind::Refresh, replacement.pref());
    assert!(!replacement.accepts(&token));
    core.note_load(3);
    assert!(!core.accepts(&token));
    let token = core.begin_request(RequestKind::Refresh, core.pref());
    core.invalidate_requests();
    assert!(!core.accepts(&token));
    let token = core.begin_request(RequestKind::Refresh, core.pref());
    let mut wrong = selected.clone();
    wrong.identity = PlaybackIdentity::Archive {
        bvid: "BV1xx411c7mD".into(),
        cid: 5001,
    };
    assert_eq!(core.commit(&token, Ok(wrong), None), Commit::Failed);
    assert_selection_equal(
        core.selection().dash().expect("archive still intact"),
        &selection,
    );
    assert_eq!(core.selection().identity, identity);
    let token = core.begin_request(RequestKind::Refresh, core.pref());
    core.retries = VecDeque::from([Instant::now(); RETRY_MAX]);
    assert!(matches!(core.bump_after_error(), Retry::GiveUp(_)));
    assert_eq!(core.commit(&token, Ok(selected), None), Commit::Stale);
}

#[test]
fn ticket_nonce_and_full_identity_guards_are_independent_and_failures_are_single_use() {
    run(async {
        let mut same_cid = season_body();
        same_cid["result"]["episodes"][1]["cid"] = json!(5001);
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![same_cid]),
            (PGC_PATH, vec![full_body()]),
        ]);
        let client = server.client();
        let season = client
            .pgc_season(PgcId::Season(1000))
            .await
            .expect("season");
        let identity = PlaybackIdentity::Pgc(season.media_target(3001).expect("target"));
        let selected = fetch_playback(&client, &identity, &Preference::default())
            .await
            .expect("selection");
        let mut first =
            PlaybackSession::new(client.clone(), selected.clone(), Preference::default());
        let mut second = PlaybackSession::new(client, selected.clone(), Preference::default());
        let ticket = first.begin_request(RequestKind::Refresh, first.pref());
        let own = second.begin_request(RequestKind::Refresh, second.pref());
        assert_eq!(ticket.generation, own.generation);
        assert_eq!(ticket.entry, own.entry);
        assert_eq!(ticket.identity, own.identity);
        assert!(!second.accepts(&ticket));
        assert!(second.accepts(&own));

        // Keep nonce, generation, entry and pending state equal; only the
        // validated episode differs, despite both episodes having cid 5001.
        let mut wrong_episode = ticket.clone();
        wrong_episode.identity =
            PlaybackIdentity::Pgc(season.media_target(3002).expect("same cid"));
        let before = format!("{first:?}");
        assert!(!first.accepts(&wrong_episode));
        assert_eq!(
            first.commit(&wrong_episode, Ok(selected.clone()), None),
            Commit::Stale
        );
        assert_eq!(format!("{first:?}"), before);
        assert!(first.accepts(&ticket));
        assert_eq!(
            first.commit(&ticket, Err(PlaybackError::Start.into()), None),
            Commit::Blocked
        );
        let blocked = format!("{first:?}");
        assert_eq!(
            first.commit(&ticket, Ok(selected.clone()), None),
            Commit::Stale
        );
        assert_eq!(format!("{first:?}"), blocked);
        assert!(first.source("blocked", None).is_err());

        // Generation rollover must change the nonce, even if a cloned
        // expired ticket happens to carry the new generation value.
        second.generation = u64::MAX;
        let next = second.begin_request(RequestKind::Refresh, second.pref());
        let mut expired = own;
        expired.generation = next.generation;
        assert_eq!(next.generation, 0);
        assert!(!second.accepts(&expired));
        assert!(second.accepts(&next));
        server.assert_pgc_only(1);
    });
}

fn segment_body() -> Value {
    let mut body = preview_body(3001);
    body["result"]["video_info"]["durl"] = json!([
        {"order":1,"length":1000,"url":"https://a.example.test/1",
         "backup_url":["https://b.example.test/1","https://c.example.test/1"]},
        {"order":2,"length":2000,"url":"https://a.example.test/2","backup_url":["https://b.example.test/2"]},
        {"order":3,"length":3000,"url":"https://a.example.test/3"}
    ]);
    body
}

#[test]
fn segments_keep_full_global_timeline_in_every_finite_candidate_round_and_refresh() {
    run(async {
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![season_body()]),
            (PGC_PATH, vec![segment_body()]),
        ]);
        let mut prepared = prepare_pgc(
            server.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: Some(4.5),
            },
            Preference::default(),
        )
        .await
        .expect("three segments");
        let core = &mut prepared.session;
        for (round, expected) in [
            (
                0,
                [
                    "https://a.example.test/1",
                    "https://a.example.test/2",
                    "https://a.example.test/3",
                ],
            ),
            (
                1,
                [
                    "https://b.example.test/1",
                    "https://b.example.test/2",
                    "https://a.example.test/3",
                ],
            ),
            (
                2,
                [
                    "https://c.example.test/1",
                    "https://b.example.test/2",
                    "https://a.example.test/3",
                ],
            ),
        ] {
            if round > 0 {
                assert!(matches!(core.bump_after_error(), Retry::NextUrl));
            }
            let PlaybackSource::Segments(source) =
                core.source("current", Some(4.5)).expect("whole source")
            else {
                panic!("segments")
            };
            assert_eq!(source.start, Some(4.5));
            assert_eq!(source.duration_s().expect("duration"), 6.0);
            assert_eq!(
                source
                    .segments
                    .iter()
                    .map(MediaSegment::length_s)
                    .collect::<Vec<_>>(),
                [1.0, 2.0, 3.0]
            );
            assert_eq!(
                source
                    .segments
                    .iter()
                    .map(MediaSegment::url)
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(source.user_agent, bili_api::DESKTOP_USER_AGENT);
            assert_eq!(source.referrer, REFERER);
            assert!(source.extra_opts.is_none());
        }
        assert!(matches!(core.bump_after_error(), Retry::NeedRefresh));
        let ticket = core.begin_request(RequestKind::Refresh, core.pref());
        let selected = fetch_playback(&core.client(), &ticket.identity, &ticket.pref).await;
        assert_eq!(core.commit(&ticket, selected, Some(4.5)), Commit::Applied);
        // Expire the window without sleeping; retry budget is still retained
        // by refresh, and new unplayed candidates exhaust only once.
        for retry in &mut core.retries {
            *retry = Instant::now() - RETRY_WINDOW - Duration::from_secs(1);
        }
        assert!(matches!(core.bump_after_error(), Retry::NextUrl));
        assert!(matches!(core.bump_after_error(), Retry::NextUrl));
        assert!(matches!(
            core.bump_after_error(),
            Retry::GiveUp("playback failed")
        ));
        assert!(core.source("current", Some(6.0)).is_err());
        assert!(core.source("current", Some(f64::NAN)).is_err());
        assert!(core.source("current", Some(-1.0)).is_err());
        server.assert_pgc_only(2);
    });
}

#[test]
fn segment_retries_ttl_and_no_progress_refresh_endpoints_are_bounded() {
    run(async {
        let server = LocalMock::new(vec![
            (SEASON_PATH, vec![season_body()]),
            (PGC_PATH, vec![segment_body(), json!({"code":-404})]),
        ]);
        let mut old = prepare_pgc(
            server.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
        )
        .await
        .expect("segments");
        let core = &mut old.session;
        core.playurl_at = Instant::now() - PLAYURL_TTL;
        assert!(matches!(core.bump_after_error(), Retry::NeedRefresh));
        let ticket = core.begin_request(RequestKind::Refresh, core.pref());
        let result = fetch_playback(&core.client(), &ticket.identity, &ticket.pref).await;
        assert_eq!(core.commit(&ticket, result, None), Commit::Blocked);
        for _ in 0..10 {
            assert!(matches!(core.bump_after_error(), Retry::GiveUp(_)));
        }
        assert!(core.source("current", None).is_err());
        server.assert_pgc_only(2);
        // No segment attribution and no request inside the retry state
        // machine: quality alone resets the existing bounded retry budget.
    });
}

#[test]
fn shared_debug_and_errors_hide_urls_titles_and_request_text() {
    run(async {
        let mut metadata = season_body();
        metadata["result"]["title"] = json!("title-secret https://private.example.test/secret");
        metadata["result"]["episodes"][0]["long_title"] = metadata["result"]["title"].clone();
        let mut dash = full_body();
        dash["result"]["video_info"]["dash"]["video"][2]["frame_rate"] =
            json!("https://private.example.test/frame");
        dash["result"]["video_info"]["dash"]["video"][2]["base_url"] =
            json!("https://private.example.test/video?fixture-secret");
        let server = LocalMock::new(vec![(SEASON_PATH, vec![metadata]), (PGC_PATH, vec![dash])]);
        let mut prepared = prepare_pgc(
            server.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
        )
        .await
        .expect("prepared");
        let source = prepared
            .session
            .source(&prepared.current.long_title, None)
            .expect("source");
        let ticket = prepared
            .session
            .begin_request(RequestKind::Quality, prepared.session.pref());
        let debug = format!(
            "{:?} {:?} {:?} {:?} {:?} {source:?} {ticket:?}",
            prepared.season,
            prepared.current,
            prepared.session,
            prepared.session.selection().media,
            prepared.session.identity
        );
        for secret in [
            "title-secret",
            "private.example",
            "fixture-secret",
            "https://",
            "frame",
        ] {
            assert!(!debug.contains(secret), "{secret} leaked");
        }
        for err in [
            PlaybackError::Start,
            PlaybackError::UnknownExtent,
            PlaybackError::Identity,
        ] {
            assert!(!format!("{err:?} {err}").contains("secret"));
        }
    });
}
