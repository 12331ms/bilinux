//! Subtitle URLs (with `auth_key`) never reach the logs. Its own test
//! binary for the same reason as `article_logs.rs`: a scoped tracing
//! subscriber misses events when other tests run on parallel threads in
//! the same process.

use std::sync::{Arc, Mutex};

use bili_api::{Client, ClientConfig};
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
async fn subtitle_urls_are_never_logged() {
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
            "code": -101,
            "message": "账号未登录",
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
    let body_url = format!(
        "{}/bfs/ai_subtitle/prod/aisubtitle-test?auth_key=test-auth-key",
        server.uri()
    );
    Mock::given(method("GET"))
        .and(path("/x/player/wbi/v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {"subtitle": {"subtitles": [
                {"lan": "ai-zh", "lan_doc": "中文", "type": 1, "subtitle_url": body_url}
            ]}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/bfs/ai_subtitle/prod/aisubtitle-test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "body": [{"from": 0.0, "to": 1.0, "content": "你好"}]
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/bfs/ai_subtitle/prod/aisubtitle-test"))
        .respond_with(ResponseTemplate::new(404))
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
    let info = client.player_info(1, 2).await.expect("player info");
    let track = info.subtitles.first().expect("track");
    let lines = client.subtitle_body(track).await.expect("body");
    assert_eq!(lines.len(), 1);
    let err = client.subtitle_body(track).await.expect_err("404");

    let logs = String::from_utf8_lossy(&capture.0.lock().expect("logs")).into_owned();
    assert!(logs.contains("subtitle_body"), "captured: {logs}");
    let shown = format!("{logs} {err} {err:?} {info:?} {track:?}");
    for needle in ["auth_key", "test-auth-key", "aisubtitle", "/bfs/"] {
        assert!(!shown.contains(needle), "{needle}: {shown}");
    }
}
