//! Capture the space navigation and account logs in an isolated test process.

use std::sync::{Arc, Mutex};

use bili_api::{Client, ClientConfig};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn space_and_account_logs_hide_requests_and_profile_data() {
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("bili_api=trace")
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let server = MockServer::start().await;
    let client = Client::new(ClientConfig {
        api_base: server.uri(),
        persist_session: false,
        ..ClientConfig::default()
    })
    .expect("client");
    let profile = json!({
        "mid": 42, "name": "fixture-profile", "uname": "fixture-profile",
        "face": "https://example.test/fixture-profile.jpg",
        "isLogin": true, "is_senior_member": 1,
        "wbi_img": {"img_url": "https://example.test/fixture-img.png", "sub_url": "https://example.test/fixture-sub.png"}
    });
    for (endpoint, data) in [
        (
            "/x/space/navnum",
            json!({"video": 23, "extra": "fixture-response"}),
        ),
        ("/x/web-interface/card", json!({"card": profile})),
        ("/x/web-interface/nav", profile),
    ] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 0, "data": data})),
            )
            .mount(&server)
            .await;
    }
    let counts = client.space_navnum(42).await.expect("counts");
    let card = client.card(42).await.expect("card");
    let nav = client.nav().await.expect("nav");
    assert!(card.is_senior_member && nav.is_senior_member);
    let output = String::from_utf8(capture.0.lock().expect("capture").clone()).expect("UTF-8");
    assert!(output.contains("space_navnum"));
    let debug = format!("{counts:?} {card:?} {nav:?}");
    for needle in ["fixture-", "http://", "https://", "?mid=", "/x/space/"] {
        assert!(!output.contains(needle));
        assert!(!debug.contains(needle));
    }
}
