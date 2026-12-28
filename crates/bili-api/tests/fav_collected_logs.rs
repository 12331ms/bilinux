//! The subscribed-list read and the four subscribe / unsubscribe writes
//! never log titles, covers, intros, creator names, URLs, form fields, csrf
//! or the server's reply text. Its own test binary for the same reason as
//! `article_logs.rs`: a scoped tracing subscriber misses events when other
//! tests run on parallel threads in the same process.

use std::sync::{Arc, Mutex};

use bili_api::{Client, ClientConfig, CollectedKind, Error, Secret, Session};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LIST_PATH: &str = "/x/v3/fav/folder/collected/list";

/// Every write endpoint: path, whether it is the folder call, `subscribe`,
/// and the error code its second call gets.
const WRITES: [(&str, bool, bool, i64); 4] = [
    ("/x/v3/fav/folder/fav", true, true, -111),
    ("/x/v3/fav/folder/unfav", true, false, 11_201),
    ("/x/v3/fav/season/fav", false, true, -101),
    ("/x/v3/fav/season/unfav", false, false, -799),
];

/// Text the server sends with a business error; bili-api must not log it.
const SERVER_MESSAGE: &str = "测试服务端消息";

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

async fn mount_list_page(server: &MockServer, pn: &str, data: Value) {
    Mock::given(method("GET"))
        .and(path(LIST_PATH))
        .and(query_param("pn", pn))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": 0, "message": "0", "data": data})),
        )
        .mount(server)
        .await;
}

/// `p` succeeds once, then answers `code`.
async fn mount_write(server: &MockServer, p: &str, code: i64) {
    Mock::given(method("POST"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})))
        .up_to_n_times(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(p))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": code, "message": SERVER_MESSAGE})),
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn fav_collected_never_logs_content_or_csrf() {
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let server = MockServer::start().await;
    mount_list_page(
        &server,
        "1",
        json!({
            "count": 2,
            "has_more": true,
            "list": [
                {
                    "id": 1234567,
                    "type": 11,
                    "title": "secret-folder-title",
                    "cover": "http://i0.hdslb.com/bfs/archive/secret-cover.jpg",
                    "intro": "secret-intro",
                    "upper": {"mid": 7, "name": "secret-upper"},
                    "media_count": 8
                },
                {"id": 3, "type": 99, "title": "secret-unknown-title"}
            ]
        }),
    )
    .await;
    // A malformed page: the decode error must not quote the reply.
    mount_list_page(&server, "2", json!({"list": "secret-raw-list"})).await;
    for (p, _, _, code) in WRITES {
        mount_write(&server, p, code).await;
    }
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

    let page = client.fav_collected(2222, 1).await.expect("collected");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].kind, CollectedKind::Folder);
    let mut errors = vec![
        client
            .fav_collected(2222, 2)
            .await
            .expect_err("malformed list"),
    ];
    assert!(matches!(errors[0], Error::Decode { .. }), "{:?}", errors[0]);

    // All four writes, each once successfully and once failing.
    for (p, is_folder, subscribe, code) in WRITES {
        for round in 0..2 {
            let result = if is_folder {
                client.fav_folder_subscribe(1_234_567, subscribe).await
            } else {
                client.fav_season_subscribe(998_877, subscribe).await
            };
            match (round, result) {
                (0, Ok(())) => {}
                (1, Err(err)) => {
                    let expected = match code {
                        -111 => matches!(err, Error::CsrfInvalid { .. }),
                        -101 => matches!(err, Error::NotLoggedIn),
                        -799 => matches!(err, Error::RateLimited { .. }),
                        _ => matches!(err, Error::Api { .. }),
                    };
                    assert!(expected, "{p} code {code}: {err:?}");
                    errors.push(err);
                }
                (_, other) => panic!("{p} round {round}: {other:?}"),
            }
        }
    }
    let requests = server.received_requests().await.expect("recorded");
    for (p, ..) in WRITES {
        let hits = requests.iter().filter(|r| r.url.path() == p).count();
        assert_eq!(hits, 2, "{p} is called once per round, never retried");
    }

    let logs = String::from_utf8_lossy(&capture.0.lock().expect("logs")).into_owned();
    for op in [
        "fav_collected",
        "fav_folder_subscribe",
        "fav_season_subscribe",
    ] {
        assert!(logs.contains(op), "{op} missing; captured: {logs}");
    }
    for needle in [
        "secret-",
        "hdslb.com",
        "test-bili-jct",
        "test-sessdata",
        "test-refresh-token",
        "test-ckmd5",
        "csrf=",
        "platform=web",
        "up_mid=",
        "/x/v3/",
        SERVER_MESSAGE,
    ] {
        assert!(!logs.contains(needle), "logs contain {needle}: {logs}");
    }
    for err in &errors {
        let shown = format!("{err} {err:?}");
        for needle in [
            "secret-",
            "test-bili-jct",
            "test-sessdata",
            "csrf=",
            "/x/v3/",
        ] {
            assert!(!shown.contains(needle), "error text has {needle}: {shown}");
        }
    }
}
