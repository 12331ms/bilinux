//! Heartbeats never log csrf. Its own test binary for the same reason as
//! `article_logs.rs`: a scoped tracing subscriber misses events when other
//! tests run on parallel threads in the same process.

use std::sync::{Arc, Mutex};

use bili_api::{Client, ClientConfig, Heartbeat, HeartbeatTarget, PlayType, Secret, Session};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn heartbeat_never_logs_csrf() {
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/x/click-interface/web/heartbeat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/x/click-interface/web/heartbeat"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"code": -111, "message": "csrf"})),
        )
        .mount(&server)
        .await;
    let client = Client::new(ClientConfig {
        api_base: server.uri(),
        passport_base: server.uri(),
        www_base: server.uri(),
        live_api_base: server.uri(),
        persist_session: false,
        ..ClientConfig::default()
    })
    .expect("client");
    client.load_session(&Session::new(
        Secret::new("test-sessdata"),
        Secret::new("test-bili-jct"),
        "2222".into(),
        "test-ckmd5".into(),
        None,
        Secret::new("test-refresh-token"),
    ));
    let archive_beat = Heartbeat {
        target: HeartbeatTarget::Archive {
            aid: 1000,
            bvid: "BV1xx411c7mD".into(),
            cid: 3003,
        },
        played_time: 75,
        real_played_time: 45,
        realtime: 60,
        start_ts: 1_700_000_000,
        play_type: PlayType::Playing,
    };
    let pgc_beat = Heartbeat {
        target: HeartbeatTarget::Pgc {
            aid: 4001,
            bvid: Some("BV1GJ411x7h7".into()),
            cid: 5001,
            season_id: 1000,
            ep_id: 3001,
            season_type: 1,
        },
        played_time: 83,
        real_played_time: 45,
        realtime: 60,
        start_ts: 1_700_000_000,
        play_type: PlayType::Playing,
    };
    client.heartbeat(&archive_beat).await.expect("archive beat");
    client.heartbeat(&pgc_beat).await.expect("pgc beat");
    let err = client.heartbeat(&pgc_beat).await.expect_err("-111");

    let logs = String::from_utf8_lossy(&capture.0.lock().expect("logs")).into_owned();
    assert!(logs.contains("heartbeat"), "captured: {logs}");
    assert!(!logs.contains("test-bili-jct"), "{logs}");
    assert!(!logs.contains("test-sessdata"), "{logs}");
    assert!(!logs.contains("csrf="), "{logs}");
    assert!(!logs.contains("BV1GJ411x7h7"), "{logs}");
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains("test-bili-jct"), "{shown}");
}

#[tokio::test]
async fn player_info_never_logs_chapter_urls_or_titles() {
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/x/web-interface/nav"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "isLogin": false,
                "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/player/wbi/v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "aid": 1001,
                "cid": 2001,
                "view_points": [
                    {"type": 2, "from": 0, "to": 45, "content": "secret-vp-title", "imgUrl": "https://private.example.test/secret-vp.jpg"}
                ]
            }
        })))
        .mount(&server)
        .await;
    let client = Client::new(ClientConfig {
        api_base: server.uri(),
        passport_base: server.uri(),
        www_base: server.uri(),
        live_api_base: server.uri(),
        persist_session: false,
        ..ClientConfig::default()
    })
    .expect("client");
    let info = client.player_info(1001, 2001).await.expect("player_info");
    assert_eq!(info.chapters.len(), 1);
    let debug = format!("{info:?}");
    let logs = String::from_utf8_lossy(&capture.0.lock().expect("logs")).into_owned();
    assert!(logs.contains("player_v2"), "captured: {logs}");
    for secret in ["secret-vp-title", "secret-vp.jpg", "private.example.test"] {
        assert!(!debug.contains(secret), "{secret} leaked in debug: {debug}");
        assert!(!logs.contains(secret), "{secret} leaked in logs: {logs}");
    }
}
