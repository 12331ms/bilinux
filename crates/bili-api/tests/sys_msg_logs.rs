//! System notification reads/writes never log cookies, csrf, cursors,
//! notification ids, titles, bodies or URLs. Its own test binary for the same
//! reason as `msgfeed_logs.rs`: a scoped tracing subscriber misses events when
//! other tests run in parallel.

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

async fn mount_get(server: &MockServer, p: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn sys_msg_requests_never_log_secrets_cursors_or_content() {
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
        .and(path("/x/sys-msg/query_notify_list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": [{
                "id": 9988776655u64,
                "cursor": 1705288599999999999u64,
                "title": "fixture-secret-title",
                "content": r#"{"web":"fixture-secret-body #{链接}{\"https://www.bilibili.com/video/BVsecret1234\"}"}"#,
                "time_at": "2026-12-22 10:00:00",
                "card_link": "https://example.com/secret-card-link"
            }]
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/sys-msg/query_notify_list"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": -101, "message": "账号未登录", "data": null})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/sys-msg/query_notify_list"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"code":0,"data":"fixture-secret-decode""#),
        )
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/x/sys-msg/update_cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_get(
        &server,
        "/x/sys-msg/update_cursor",
        json!({"code": -111, "message": "csrf 校验失败"}),
    )
    .await;

    let make_client = |base: String| {
        let client = Client::new(ClientConfig {
            api_base: base.clone(),
            passport_base: base.clone(),
            www_base: base.clone(),
            live_api_base: base.clone(),
            message_base: base.clone(),
            vc_api_base: base,
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        client.load_session(&Session::new(
            Secret::new("fixture-sessdata-val"),
            Secret::new("fixture-bili-jct-val"),
            "2222".into(),
            "fixture-ckmd5-val".into(),
            None,
            Secret::new("fixture-refresh-val"),
        ));
        client
    };

    let client = make_client(server.uri());
    // Success paths
    client
        .sys_msg_page(Some(1_705_288_611_111_111_111))
        .await
        .expect("sys_msg_page ok");
    client
        .sys_msg_update_cursor(1_705_288_599_999_999_999)
        .await
        .expect("sys_msg_update_cursor ok");

    // Error paths: -101, malformed JSON decode, -111, and network failure with csrf in URL
    let err_login = client
        .sys_msg_page(Some(1_705_288_611_111_111_111))
        .await
        .expect_err("-101");
    let err_decode = client
        .sys_msg_page(Some(1_705_288_611_111_111_111))
        .await
        .expect_err("decode");
    let err_csrf = client
        .sys_msg_update_cursor(1_705_288_599_999_999_999)
        .await
        .expect_err("-111");
    let dead_client = make_client("http://127.0.0.1:1".into());
    let err_net = dead_client
        .sys_msg_update_cursor(1_705_288_599_999_999_999)
        .await
        .expect_err("network");

    let logs = String::from_utf8_lossy(&capture.0.lock().expect("logs")).into_owned();
    assert!(logs.contains("sys_msg_page"), "captured: {logs}");
    assert!(logs.contains("sys_msg_update_cursor"), "captured: {logs}");
    let secrets = [
        "fixture-sessdata-val",
        "SESSDATA",
        "fixture-bili-jct-val",
        "bili_jct",
        "csrf=",
        "fixture-ckmd5-val",
        "fixture-refresh-val",
        "9988776655",
        "1705288599999999999",
        "1705288611111111111",
        "fixture-secret-title",
        "fixture-secret-body",
        "fixture-secret-decode",
        "BVsecret1234",
        "secret-card-link",
    ];
    for secret in secrets {
        assert!(!logs.contains(secret), "{secret} leaked in {logs}");
    }
    for err in [err_login, err_decode, err_csrf, err_net] {
        let shown = format!("{err} {err:?}");
        for secret in secrets {
            assert!(!shown.contains(secret), "{secret} in error {shown}");
        }
    }
}
