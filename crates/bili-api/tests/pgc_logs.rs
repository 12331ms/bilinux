//! Isolated tracing capture for PGC responses, without cookies or keyring access.

use std::sync::{Arc, Mutex};

use bili_api::{Client, ClientConfig, PgcChannel, PgcId, Secret, Session};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn pgc_response_text_and_urls_never_enter_logs_or_errors() {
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
    Mock::given(method("GET"))
        .and(path("/pgc/view/web/season"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code":-404,"message":"https://private.example.test/do-not-print?opaque=dummy"
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let mut body: Value =
        serde_json::from_str(include_str!("fixtures/pgc_season.json")).expect("fixture");
    body["result"]["cover"] = json!("https://private.example.test/do-not-print?opaque=dummy");
    body["result"]["title"] = json!("do-not-print");
    body["result"]["user_status"] = json!({
        "progress": {
            "last_ep_id": 3001,
            "last_ep_index": "https://private.example.test/do-not-print",
            "last_time": 83
        }
    });
    Mock::given(method("GET"))
        .and(path("/pgc/view/web/season"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let err = client
        .pgc_season(PgcId::Season(1000))
        .await
        .expect_err("rejected");
    let season = client
        .pgc_season(PgcId::Season(1000))
        .await
        .expect("season");
    let display = format!("{err} {err:?} {season:?}");
    assert!(!display.contains("do-not-print"), "{display}");
    let logs = String::from_utf8_lossy(&capture.0.lock().expect("capture")).into_owned();
    assert!(logs.contains("pgc_season"), "{logs}");
    assert!(!logs.contains("do-not-print"), "{logs}");
    assert!(!logs.contains("private.example.test"), "{logs}");
}

#[tokio::test]
async fn pgc_p11_responses_permissions_and_credentials_never_enter_logs_or_debug() {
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
    client.load_session(&Session::new(
        Secret::new("secret-sess-do-not-log"),
        Secret::new("secret-csrf-do-not-log"),
        "2222".into(),
        "ckmd5".into(),
        None,
        Secret::new("secret-refresh"),
    ));

    let mut body: Value =
        serde_json::from_str(include_str!("fixtures/pgc_season.json")).expect("fixture");
    body["result"]["up_info"] = json!({
        "mid": 88,
        "uname": "secret-up-name",
        "avatar": "https://private.example.test/secret-avatar.jpg"
    });
    Mock::given(method("GET"))
        .and(path("/pgc/view/web/season"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/web-interface/nav"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {"wbi_img": {
                "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
            }}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/pgc/season/episode/web/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": -404,
            "message": "secret-web-info-error"
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/pgc/season/episode/web/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "episode_id": 3001,
                "stat": {"like": 1},
                "user_community": {"like": 1, "coin_number": 0, "favorite": 0, "is_original": 1}
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/player/wbi/v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "aid": 4001,
                "cid": 5001,
                "level_info": {"current_level": 6},
                "permission": "secret-perm-10000",
                "block_time": 0,
                "login_mid_hash": "secret-mid-hash",
                "subtitle": {"subtitles": [
                    {"lan": "zh", "lan_doc": "secret-sub-doc", "subtitle_url": "https://private.example.test/secret-sub.json", "type": 0}
                ]},
                "view_points": [
                    {"type": 2, "from": 0, "to": 30, "content": "secret-chapter-title", "imgUrl": "https://private.example.test/secret-chapter.jpg"}
                ]
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/pgc/season/episode/like/triple"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {"like": true, "coin": true, "favorite": true, "coin_number": 2}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/x/v3/fav/resource/deal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0, "data": null})))
        .mount(&server)
        .await;

    let season = client
        .pgc_season(PgcId::Season(1000))
        .await
        .expect("season");
    let target = season.media_target(3001).expect("target");
    let err = client
        .pgc_episode_web_info(3001)
        .await
        .expect_err("redacted");
    let web_info = client.pgc_episode_web_info(3001).await.expect("web_info");
    let player_info = client.pgc_player_info(&target).await.expect("player_info");
    let triple = client.pgc_like_triple(3001).await.expect("triple");
    client
        .pgc_fav_deal(4001, &[11], &[])
        .await
        .expect("fav_deal");

    let debug_dump = format!("{season:?} {err} {err:?} {web_info:?} {player_info:?} {triple:?}");
    let logs = String::from_utf8_lossy(&capture.0.lock().expect("capture")).into_owned();
    for secret in [
        "secret-sess-do-not-log",
        "secret-csrf-do-not-log",
        "secret-refresh",
        "secret-up-name",
        "secret-avatar",
        "secret-web-info-error",
        "secret-perm-10000",
        "secret-mid-hash",
        "secret-sub-doc",
        "secret-sub.json",
        "secret-chapter-title",
        "secret-chapter.jpg",
        "private.example.test",
    ] {
        assert!(
            !debug_dump.contains(secret),
            "{secret} leaked in debug: {debug_dump}"
        );
        assert!(!logs.contains(secret), "{secret} leaked in logs: {logs}");
    }
}

#[tokio::test]
async fn pgc_follow_writes_and_lists_redact_credentials_titles_and_urls() {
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
    client.load_session(&Session::new(
        Secret::new("secret-sess-follow"),
        Secret::new("secret-csrf-follow"),
        "2222".into(),
        "ckmd5".into(),
        None,
        Secret::new("secret-refresh-follow"),
    ));

    Mock::given(method("POST"))
        .and(path("/pgc/web/follow/add"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "result": {"toast": "secret-toast-follow"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/pgc/web/follow/del"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": -400,
            "message": "secret-del-error"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/space/bangumi/follow/list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "pn": 1,
                "ps": 30,
                "total": 1,
                "list": [{
                    "season_id": 40551,
                    "media_id": 28236256,
                    "season_type": 1,
                    "season_type_name": "番剧",
                    "title": "secret-follow-title",
                    "cover": "https://private.example.test/secret-follow-cover.png",
                    "progress": "secret-follow-progress",
                    "summary": "secret-follow-summary"
                }]
            }
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/pgc/view/web/season/user/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": -404,
            "message": "secret-status-error"
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/pgc/view/web/season/user/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "result": {"login": 1, "follow": 1, "follow_status": 2}
        })))
        .mount(&server)
        .await;

    client.pgc_follow_add(40551).await.expect("add");
    let del_err = client.pgc_follow_del(40551).await.expect_err("del err");
    let page = client
        .pgc_follow_list(2222, PgcChannel::Bangumi, 1)
        .await
        .expect("list");
    let status_err = client
        .pgc_season_user_followed(42290)
        .await
        .expect_err("status err");
    let status_ok = client
        .pgc_season_user_followed(42290)
        .await
        .expect("status ok");
    assert_eq!(status_ok, Some(true));

    let dump = format!("{del_err} {del_err:?} {status_err} {status_err:?} {page:?}");
    let logs = String::from_utf8_lossy(&capture.0.lock().expect("capture")).into_owned();
    for secret in [
        "secret-sess-follow",
        "secret-csrf-follow",
        "secret-refresh-follow",
        "secret-toast-follow",
        "secret-del-error",
        "secret-status-error",
        "secret-follow-title",
        "secret-follow-cover",
        "secret-follow-progress",
        "secret-follow-summary",
        "private.example.test",
    ] {
        assert!(!dump.contains(secret), "{secret} leaked in dump: {dump}");
        assert!(!logs.contains(secret), "{secret} leaked in logs: {logs}");
    }
}

#[tokio::test]
async fn history_pgc_uri_and_cookies_never_enter_logs() {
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
    client.load_session(&Session::new(
        Secret::new("secret-sess-history"),
        Secret::new("secret-csrf-history"),
        "3333".into(),
        "ckmd5".into(),
        None,
        Secret::new("secret-refresh-history"),
    ));

    let item = json!({
        "title": "secret-history-title",
        "cover": "https://private.example.test/secret-history-cover.jpg",
        "uri": "https://www.bilibili.com/bangumi/play/ss26193?token=secret-history-query",
        "kid": 26193,
        "view_at": 1592985807,
        "history": {"oid": 370908663, "epid": 326789, "business": "pgc"}
    });
    Mock::given(method("GET"))
        .and(path("/x/web-interface/history/cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "cursor": {"max": 370908663, "view_at": 1592985807, "business": "pgc"},
                "list": [item.clone()]
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/web-interface/history/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "list": [item],
                "page": {"total": 1}
            }
        })))
        .mount(&server)
        .await;

    let cursor_page = client
        .history(
            bili_api::HistoryKind::All,
            &bili_api::HistoryCursor::default(),
        )
        .await
        .expect("history");
    let preview = client.history_preview().await.expect("preview");
    let search_page = client.history_search("secret-kw", 1).await.expect("search");
    assert_eq!(cursor_page.items[0].pgc, Some(PgcId::Episode(326789)));
    assert_eq!(preview.items[0].pgc, Some(PgcId::Episode(326789)));
    assert_eq!(search_page.items[0].pgc, Some(PgcId::Episode(326789)));

    let logs = String::from_utf8_lossy(&capture.0.lock().expect("capture")).into_owned();
    for secret in [
        "secret-sess-history",
        "secret-csrf-history",
        "secret-refresh-history",
        "secret-history-title",
        "secret-history-cover",
        "secret-history-query",
        "secret-kw",
        "private.example.test",
    ] {
        assert!(!logs.contains(secret), "{secret} leaked in logs: {logs}");
    }
}

#[tokio::test]
async fn pgc_playurl_logs_safe_metadata_and_redacts_urls_and_credentials() {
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
    client.load_session(&Session::new(
        Secret::new("secret-sess-playurl"),
        Secret::new("secret-csrf-playurl"),
        "4444".into(),
        "ckmd5".into(),
        None,
        Secret::new("secret-refresh-playurl"),
    ));

    let season_body: Value =
        serde_json::from_str(include_str!("fixtures/pgc_season.json")).expect("season fixture");
    Mock::given(method("GET"))
        .and(path("/pgc/view/web/season"))
        .respond_with(ResponseTemplate::new(200).set_body_json(season_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/web-interface/nav"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {"wbi_img": {
                "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
            }}
        })))
        .mount(&server)
        .await;

    let mut dash_body: Value =
        serde_json::from_str(include_str!("fixtures/pgc_dash.json")).expect("dash fixture");
    dash_body["result"]["video_info"]["dash"]["video"][0]["base_url"] =
        json!("https://secret-dash.example.test/v16.m4s?upsig=secret-dash-token");
    dash_body["result"]["video_info"]["dash"]["video"][2]["frame_rate"] =
        json!("https://secret-fps.example.test/fps?sig=secret-fps-token");
    dash_body["result"]["video_info"]["dash"]["video"][2]["backup_url"] =
        json!(["https://secret-backup.example.test/v32.m4s?token=secret-backup-token"]);
    dash_body["result"]["video_info"]["dash"]["audio"][0]["base_url"] =
        json!("https://secret-audio.example.test/a.m4s?e=secret-audio-token");
    dash_body["result"]["play_view_business_info"]["user_status"] = json!({
        "is_login": 1,
        "watch_progress": {
            "last_ep_id": 3001,
            "current_watch_progress": 12345,
            "last_time": 12345
        }
    });

    let mut preview_body: Value =
        serde_json::from_str(include_str!("fixtures/pgc_preview.json")).expect("preview fixture");
    preview_body["result"]["video_info"]["durl"] = json!([
        {
            "order": 1,
            "length": 90000,
            "url": "https://secret-seg1.example.test/part1.mp4?token=secret-seg1-token",
            "backup_url": ["https://secret-seg1-bak.example.test/part1.mp4?sig=secret-seg1-bak"]
        },
        {
            "order": 2,
            "length": 90137,
            "url": "https://secret-seg2.example.test/part2.mp4?token=secret-seg2-token",
            "backup_url": ["https://secret-seg2-bak.example.test/part2.mp4?sig=secret-seg2-bak"]
        }
    ]);

    Mock::given(method("GET"))
        .and(path("/pgc/player/web/v2/playurl"))
        .and(query_param("ep_id", "3001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": -404,
            "message": "https://secret-err.example.test/raw-err?token=secret-err-token"
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/pgc/player/web/v2/playurl"))
        .and(query_param("ep_id", "3001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(dash_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/pgc/player/web/v2/playurl"))
        .and(query_param("ep_id", "3002"))
        .respond_with(ResponseTemplate::new(200).set_body_json(preview_body))
        .mount(&server)
        .await;

    let season = client
        .pgc_season(PgcId::Season(1000))
        .await
        .expect("season");
    let dash_target = season.media_target(3001).expect("dash target");
    let preview_target = season.media_target(3002).expect("preview target");

    let err = client
        .pgc_playurl(&dash_target, 80)
        .await
        .expect_err("redacted error");
    let dash_playback = client.pgc_playurl(&dash_target, 80).await.expect("dash");
    let preview_playback = client
        .pgc_playurl(&preview_target, 16)
        .await
        .expect("preview");

    let debug_dump = format!("{err} {err:?} {dash_playback:?} {preview_playback:?}");
    let logs = String::from_utf8_lossy(&capture.0.lock().expect("capture")).into_owned();

    let dash_line = logs
        .lines()
        .find(|line| line.contains("op=\"pgc_playurl\"") && line.contains("ep_id=3001"))
        .unwrap_or_else(|| panic!("missing dash pgc_playurl log line: {logs}"));
    for expected in [
        "cid=5001",
        "access=Full",
        "media=\"dash\"",
        "segments=0",
        "playable_ms=1440857",
        "current_ms=12345",
    ] {
        assert!(
            dash_line.contains(expected),
            "{expected} missing: {dash_line}"
        );
    }

    let preview_line = logs
        .lines()
        .find(|line| line.contains("op=\"pgc_playurl\"") && line.contains("ep_id=3002"))
        .unwrap_or_else(|| panic!("missing preview pgc_playurl log line: {logs}"));
    for expected in [
        "cid=5002",
        "access=Preview",
        "media=\"segments\"",
        "segments=2",
        "playable_ms=180137",
    ] {
        assert!(
            preview_line.contains(expected),
            "{expected} missing: {preview_line}"
        );
    }

    for secret in [
        "secret-sess-playurl",
        "secret-csrf-playurl",
        "secret-refresh-playurl",
        "secret-err.example.test",
        "secret-err-token",
        "secret-dash.example.test",
        "secret-dash-token",
        "secret-fps.example.test",
        "secret-fps-token",
        "secret-backup.example.test",
        "secret-backup-token",
        "secret-audio.example.test",
        "secret-audio-token",
        "secret-seg1.example.test",
        "secret-seg1-token",
        "secret-seg1-bak.example.test",
        "secret-seg1-bak",
        "secret-seg2.example.test",
        "secret-seg2-token",
        "secret-seg2-bak.example.test",
        "secret-seg2-bak",
    ] {
        assert!(
            !debug_dump.contains(secret),
            "{secret} leaked in debug: {debug_dump}"
        );
        assert!(!logs.contains(secret), "{secret} leaked in logs: {logs}");
    }
}
