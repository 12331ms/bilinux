//! Message-center reads never log cookies, URLs or message content. Its own
//! test binary for the same reason as `article_logs.rs`: a scoped tracing
//! subscriber misses events when other tests run in parallel.

use std::sync::{Arc, Mutex};

use bili_api::{Client, ClientConfig, MsgCursor, Secret, Session};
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

async fn mount_get(server: &MockServer, p: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn msgfeed_reads_never_log_secrets_or_content() {
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let server = MockServer::start().await;
    mount_get(
        &server,
        "/x/msgfeed/unread",
        json!({"code": 0, "message": "0", "data": {"reply": 1, "at": 0, "like": 2}}),
    )
    .await;
    mount_get(
        &server,
        "/x/msgfeed/reply",
        json!({"code": 0, "message": "0", "data": {
            "cursor": {"is_end": true, "id": 1, "time": 1},
            "items": [{
                "id": 9,
                "user": {"mid": 2001, "nickname": "test-nickname", "avatar": ""},
                "item": {"type": "danmu", "business_id": 1, "source_content": "test-content",
                         "uri": "https://www.bilibili.com/video/BVtesturi"},
                "reply_time": 1
            }]
        }}),
    )
    .await;
    mount_get(
        &server,
        "/x/msgfeed/like",
        json!({"code": -101, "message": "账号未登录", "data": null}),
    )
    .await;
    mount_get(
        &server,
        "/x/msgfeed/like_detail",
        json!({"code": 0, "message": "0", "data": {
            "items": [{"user": {"mid": 987654321, "nickname": "fixture-like-nickname",
                               "avatar": "//i0.hdslb.com/bfs/face/fixture-like-avatar.jpg"},
                       "like_time": 1}],
            "page": {"is_end": true}
        }}),
    )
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
    client.msg_unread().await.expect("unread");
    client.msg_replies(None).await.expect("replies");
    client
        .msg_like_detail(876543219, 2, 765432198)
        .await
        .expect("likers");
    let err = client
        .msg_likes(Some(MsgCursor {
            id: 424_242,
            time: 1,
        }))
        .await
        .expect_err("-101");

    let logs = String::from_utf8_lossy(&capture.0.lock().expect("logs")).into_owned();
    assert!(logs.contains("msg_replies"), "captured: {logs}");
    assert!(logs.contains("msg_like_detail"), "captured: {logs}");
    for secret in [
        "test-sessdata",
        "SESSDATA",
        "test-bili-jct",
        "test-nickname",
        "test-content",
        "BVtesturi",
        "424242",
        "876543219",
        "765432198",
        "987654321",
        "fixture-like-nickname",
        "fixture-like-avatar",
        "card_id",
        "last_mid",
        "test-ckmd5",
        "test-refresh-token",
    ] {
        assert!(!logs.contains(secret), "{secret} in {logs}");
    }
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains("test-sessdata"), "{shown}");
    assert!(!shown.contains("424242"), "{shown}");
}
