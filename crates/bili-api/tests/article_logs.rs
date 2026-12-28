//! Article writes never log csrf. Its own test binary: a scoped tracing
//! subscriber misses events when other tests run on parallel threads in
//! the same process (callsite interest is process-global).

use std::sync::{Arc, Mutex};

use bili_api::{Client, ClientConfig, Secret, Session};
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

async fn mount_post(server: &MockServer, p: &str, body: serde_json::Value) {
    Mock::given(method("POST"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn article_writes_never_log_csrf() {
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let server = MockServer::start().await;
    mount_post(
        &server,
        "/x/web-interface/coin/add",
        json!({"code": 34_005, "message": "超过投币上限"}),
    )
    .await;
    mount_post(
        &server,
        "/x/community/cosmo/interface/simple_action",
        json!({"code": 0, "message": "0"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/x/article/list/articles"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "list": {
                    "id": 326286,
                    "mid": 42,
                    "name": "SECRET_COLLECTION_TITLE",
                    "summary": "SECRET_SUMMARY",
                    "image_url": "https://i0.hdslb.com/bfs/article/secret-list.jpg",
                    "articles_count": 1,
                    "read": 100,
                    "words": 500
                },
                "author": {
                    "mid": 42,
                    "name": "SECRET_AUTHOR_NAME",
                    "face": "https://i0.hdslb.com/bfs/face/secret-face.jpg"
                },
                "articles": [{
                    "id": 41000001,
                    "dyn_id_str": "1100000000000000101",
                    "title": "SECRET_ARTICLE_TITLE",
                    "summary": "SECRET_ARTICLE_SUMMARY",
                    "publish_time": 1_744_789_924,
                    "words": 500,
                    "image_urls": ["https://i0.hdslb.com/bfs/article/secret-cover.jpg"]
                }]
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
    client.load_session(&Session::new(
        Secret::new("test-sessdata"),
        Secret::new("test-bili-jct"),
        "2222".into(),
        "test-ckmd5".into(),
        None,
        Secret::new("test-refresh-token"),
    ));
    let coin_err = client
        .article_coin(41_000_001, 1000, 1)
        .await
        .expect_err("over limit");
    client
        .article_fav("1100000000000000101", true)
        .await
        .expect("fav");
    client
        .article_list_articles(326_286)
        .await
        .expect("article list");

    let logs = String::from_utf8_lossy(&capture.0.lock().expect("logs")).into_owned();
    assert!(logs.contains("article_fav"), "captured: {logs}");
    assert!(logs.contains("article_list_articles"), "captured: {logs}");
    assert!(!logs.contains("test-bili-jct"), "{logs}");
    assert!(!logs.contains("csrf="), "{logs}");
    for secret in [
        "SECRET_COLLECTION_TITLE",
        "SECRET_SUMMARY",
        "SECRET_AUTHOR_NAME",
        "SECRET_ARTICLE_TITLE",
        "SECRET_ARTICLE_SUMMARY",
        "secret-list.jpg",
        "secret-face.jpg",
        "secret-cover.jpg",
    ] {
        assert!(!logs.contains(secret), "leaked {secret} in logs: {logs}");
    }
    let shown = format!("{coin_err} {coin_err:?}");
    assert!(!shown.contains("test-bili-jct"), "{shown}");
}
