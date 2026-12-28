use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::client::tests::{mock_client, mount_nav};
use crate::{
    Client, ClientConfig, Codec, Error, ParsedInput, Preference, Resolved, UrlKind, classify_url,
    parse_input, select,
};

const SEASON: &str = include_str!("../../tests/fixtures/pgc_season.json");
const DASH: &str = include_str!("../../tests/fixtures/pgc_dash.json");
const PREVIEW: &str = include_str!("../../tests/fixtures/pgc_preview.json");
const SEASON_PATH: &str = "/pgc/view/web/season";
const PLAY_PATH: &str = "/pgc/player/web/v2/playurl";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).expect("fixture")
}

async fn mount(server: &MockServer, endpoint: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn target(client: &Client, ep: u64) -> PgcMediaTarget {
    client
        .pgc_season(PgcId::Episode(ep))
        .await
        .expect("season")
        .media_target(ep)
        .expect("target")
}

fn assert_path(err: Error, wanted: &str) {
    match err {
        Error::Decode { detail, .. } => assert_eq!(detail, wanted),
        other => panic!("expected field path, got {other:?}"),
    }
}

#[test]
fn parses_explicit_pgc_intent_and_zero_without_ugc_page() {
    for (input, id, start) in [
        ("ss42290", PgcId::Season(42290), None),
        ("ep606591", PgcId::Episode(606591), None),
        (
            "https://www.bilibili.com/bangumi/play/ep606591?t=0&p=2",
            PgcId::Episode(606591),
            Some(0.0),
        ),
        (
            "https://m.bilibili.com/bangumi/play/ss42290?t=30.5&p=12",
            PgcId::Season(42290),
            Some(30.5),
        ),
        (
            "bilibili.com/bangumi/play/ep606591?t=-1",
            PgcId::Episode(606591),
            None,
        ),
        (
            "http://www.bilibili.com/bangumi/play/ss42290?t=NaN",
            PgcId::Season(42290),
            None,
        ),
    ] {
        assert_eq!(
            parse_input(input),
            Some(ParsedInput::Pgc(PgcRef { id, start })),
            "{input}"
        );
    }
    for input in [
        "ss0",
        "ep0",
        "ep-1",
        "ss+1",
        "ss1.0",
        "ep18446744073709551616",
        "ep1/",
        "ss1x",
        "md1",
        "606591",
        "https://www.bilibili.com/bangumi/play/ep1/extra",
        "https://www.bilibili.com/bangumi/play/ep1/",
        "https://www.bilibili.com/bangumi/play//ep1",
        "https://www.bilibili.com/bangumi/play/ignored/../ep1",
        "https://www.bilibili.com/bangumi/play/ep1/.",
        "https://www.bilibili.com/bangumi/play/ignored/%2e%2e/ep1",
        "https:///www.bilibili.com/bangumi/play/ep1",
        "https://www.bilibili.com?x=/bangumi/play/ep1",
        "https://www.bilibili.com#/bangumi/play/ep1",
        "https://www.bilibili.com.invalid/bangumi/play/ep1",
        "ftp://www.bilibili.com/bangumi/play/ep1",
        "https://user@www.bilibili.com/bangumi/play/ep1",
        "https://evil.example.test/bangumi/play/ss1",
        "https://www.bilibili.com/bangumi/play/ep\n1",
        "https://www.bilibili.com/bangumi\\play\\ep1",
    ] {
        assert_eq!(parse_input(input), None, "{input}");
    }
    for url in [
        "https://www.bilibili.com/bangumi/play/ep1?t=0",
        "https://m.bilibili.com/bangumi/play/ss1?p=3",
    ] {
        assert_eq!(classify_url(url), Some(UrlKind::Input(url.into())));
    }
}

#[tokio::test]
async fn short_links_keep_pgc_identity_at_third_hop_and_zero() {
    let server = MockServer::start().await;
    for (from, to) in [
        ("/a", "https://b23.tv/b"),
        ("/b", "https://b23.tv/c"),
        ("/c", "https://www.bilibili.com/bangumi/play/ep3002?t=0&p=3"),
    ] {
        Mock::given(method("GET"))
            .and(path(from))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", to))
            .expect(1)
            .mount(&server)
            .await;
    }
    let client = Client::new(ClientConfig {
        short_link_base: Some(server.uri()),
        persist_session: false,
        ..ClientConfig::default()
    })
    .expect("client");
    assert_eq!(
        client.resolve("https://b23.tv/a").await.expect("resolve"),
        Resolved::Pgc(PgcRef {
            id: PgcId::Episode(3002),
            start: Some(0.0)
        })
    );
}

#[tokio::test]
async fn metadata_uses_result_exact_query_real_groups_and_media() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(SEASON_PATH))
        .and(query_param("season_id", "1000"))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture(SEASON)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(SEASON_PATH))
        .and(query_param("ep_id", "3011"))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture(SEASON)))
        .expect(1)
        .mount(&server)
        .await;
    let client = mock_client(&server).await;
    let season = client
        .pgc_season(PgcId::Season(1000))
        .await
        .expect("season");
    assert_eq!(
        (season.season_id, season.media_id, season.season_type),
        (1000, 2000, 1)
    );
    assert_eq!(
        season.cover,
        "https://images.example.test/fixture-season.jpg"
    );
    assert_eq!(season.first_main_episode().expect("main").ep_id, 3001);
    assert_eq!(season.episodes[0].duration_ms, Some(1441000));
    assert_eq!(season.episodes[0].duration_s(), Some(1441.0));
    assert_eq!(
        season.sections.iter().map(|s| s.id).collect::<Vec<_>>(),
        [Some(6001), Some(6002)]
    );
    let media = season.media_target(3001).expect("media");
    assert_eq!(
        (media.ep_id(), media.aid(), media.cid()),
        (3001, 4001, 5001)
    );
    assert_eq!(media.bvid(), Some("BV1GJ411x7h7"));
    assert!(!season.episodes[2].is_playable());
    assert!(matches!(
        season.media_target(3003),
        Err(Error::Unsupported { .. })
    ));
    let additional = client
        .pgc_season(PgcId::Episode(3011))
        .await
        .expect("additional");
    assert_eq!(additional.media_target(3011).expect("media").cid(), 5011);
    for request in server.received_requests().await.expect("requests") {
        let pairs: Vec<_> = request.url.query_pairs().collect();
        assert_eq!(pairs.len(), 1, "only one unsigned id parameter");
    }
}

#[tokio::test]
async fn metadata_rejects_identity_conflicts_missing_payload_and_unplayable_members() {
    let server = MockServer::start().await;
    let client = mock_client(&server).await;
    let cases = [
        (json!({"code":0}), ".result"),
        (json!({"code":0,"result":null}), ".result"),
        (
            json!({"code":0,"data":fixture(SEASON)["result"]}),
            ".result",
        ),
        (
            json!({"code":0,"result":{"season_id":0}}),
            ".result.season_id",
        ),
    ];
    for (body, path) in cases {
        server.reset().await;
        mount(&server, SEASON_PATH, body).await;
        assert_path(
            client
                .pgc_season(PgcId::Season(1000))
                .await
                .expect_err("bad"),
            path,
        );
    }
    for (pointer, bad, path) in [
        ("/result/season_id", json!(1001), ".result.season_id"),
        (
            "/result/episodes/0/ep_id",
            json!(3002),
            ".result.episodes[0].ep_id",
        ),
        (
            "/result/episodes/0/aid",
            json!(1.5),
            ".result.episodes[0].aid",
        ),
        (
            "/result/episodes/0/cid",
            json!(-1),
            ".result.episodes[0].cid",
        ),
        (
            "/result/episodes/0/bvid",
            json!("https://private.example.test/do-not-print"),
            ".result.episodes[0].bvid",
        ),
        ("/result/media_id", json!(null), ".result.media_id"),
    ] {
        server.reset().await;
        let mut body = fixture(SEASON);
        *body.pointer_mut(pointer).expect("field") = bad;
        mount(&server, SEASON_PATH, body).await;
        assert_path(
            client
                .pgc_season(PgcId::Season(1000))
                .await
                .expect_err("bad"),
            path,
        );
    }
    server.reset().await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    assert_path(
        client
            .pgc_season(PgcId::Episode(9999))
            .await
            .expect_err("wrong ep"),
        ".result.episodes.ep_id",
    );
    server.reset().await;
    let mut body = fixture(SEASON);
    body["result"]["episodes"] = json!([]);
    mount(&server, SEASON_PATH, body).await;
    let season = client
        .pgc_season(PgcId::Season(1000))
        .await
        .expect("no main");
    assert!(season.first_main_episode().is_none());
    assert!(season.episode(3011).is_some());
}

#[tokio::test]
async fn result_business_errors_precede_payload_and_voucher_and_are_redacted() {
    let server = MockServer::start().await;
    let client = mock_client(&server).await;
    for code in [-404, -352, -799, -101] {
        server.reset().await;
        mount(
            &server,
            SEASON_PATH,
            json!({
                "code": code, "message": "https://private.example.test/do-not-print?opaque=dummy",
                "result": {"v_voucher":"dummy-challenge"}, "data":{"v_voucher":"dummy-challenge"}
            }),
        )
        .await;
        let err = client
            .pgc_season(PgcId::Season(1000))
            .await
            .expect_err("business");
        match (&err, code) {
            (Error::Api { code: got, .. }, -404 | -352) => assert_eq!(*got, code),
            (Error::RateLimited { .. }, -799) | (Error::NotLoggedIn, -101) => {}
            _ => panic!("wrong business error: {err:?}"),
        }
        assert!(!format!("{err} {err:?}").contains("do-not-print"));
    }
    for key in ["data", "result"] {
        server.reset().await;
        let mut body = fixture(SEASON);
        body[key]["v_voucher"] = json!("dummy-challenge");
        mount(&server, SEASON_PATH, body).await;
        assert!(matches!(
            client.pgc_season(PgcId::Season(1000)).await,
            Err(Error::RiskVerification { .. })
        ));
    }
}

#[tokio::test]
async fn full_dash_reuses_ugc_selector_and_actual_qns_and_signed_request() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    Mock::given(method("GET"))
        .and(path(PLAY_PATH))
        .and(query_param("ep_id", "3001"))
        .and(query_param("cid", "5001"))
        .and(query_param("qn", "127"))
        .and(query_param("fnval", "4048"))
        .and(query_param("fnver", "0"))
        .and(query_param("fourk", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture(DASH)))
        .expect(1)
        .mount(&server)
        .await;
    let client = mock_client(&server).await;
    let media_target = target(&client, 3001).await;
    let playback = client.pgc_playurl(&media_target, 127).await.expect("play");
    assert_eq!(playback.target, media_target);
    assert_eq!(playback.access, Access::Full);
    assert_eq!(playback.available_qns(), [16, 32]);
    assert_eq!(playback.playable_duration_ms, Some(1440857));
    let Some(PgcMedia::Dash(dash)) = &playback.media else {
        panic!("dash")
    };
    for preference in [
        Preference::default(),
        Preference {
            max_qn: Some(16),
            ..Default::default()
        },
        Preference {
            codecs: vec![Codec::Avc],
            ..Default::default()
        },
    ] {
        let ugc = select(dash, &preference).expect("UGC");
        let Some(SelectedMedia::Dash(pgc)) = select_pgc(&playback, &preference) else {
            panic!("PGC")
        };
        assert_eq!(
            (ugc.qn, ugc.codec, ugc.width, ugc.height, ugc.fps),
            (pgc.qn, pgc.codec, pgc.width, pgc.height, pgc.fps)
        );
        assert_eq!(ugc.video, pgc.video);
        assert_eq!(ugc.audio, pgc.audio);
    }
    for request in server.received_requests().await.expect("requests") {
        assert_ne!(request.url.path(), "/x/player/wbi/playurl");
        if request.url.path() == PLAY_PATH {
            let pairs: Vec<_> = request.url.query_pairs().collect();
            assert!(pairs.iter().any(|(k, v)| k == "w_rid" && v.len() == 32));
            assert!(pairs.iter().any(|(k, _)| k == "wts"));
            assert!(!pairs.iter().any(|(k, _)| k == "try_look" || k == "bvid"));
        }
    }
}

#[tokio::test]
async fn preview_uses_segment_milliseconds_not_complete_timelength() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    mount(&server, PLAY_PATH, fixture(PREVIEW)).await;
    let client = mock_client(&server).await;
    let target = target(&client, 3002).await;
    let play = client.pgc_playurl(&target, 127).await.expect("preview");
    assert_eq!(play.access, Access::Preview);
    assert_eq!(play.reported_duration_ms, Some(1452000));
    assert_eq!(play.playable_duration_ms, Some(180137));
    assert_eq!(play.playable_duration_s(), Some(180.137));
    assert_eq!(play.available_qns(), [16]);
    let Some(SelectedMedia::Segments(selected)) = select_pgc(&play, &Preference::default()) else {
        panic!("segments")
    };
    assert_eq!(selected.segments.len(), 1);
    assert_eq!(selected.segments[0].length_s(), 180.137);
    assert_eq!(selected.duration_s(), Some(180.137));
}

#[tokio::test]
async fn multiple_segments_preserve_timeline_and_bounded_per_segment_backups() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let mut body = fixture(PREVIEW);
    body["result"]["video_info"]["is_preview"] = json!(0);
    body["result"]["video_info"]["durl"] = json!([
        {"order":1,"length":1200,"url":"https://media.example.test/fixture-1.mp4",
         "backup_url":["https://backup.example.test/fixture-1.mp4"]},
        {"order":2,"length":1300,"url":"https://media.example.test/fixture-2.mp4",
         "backup_url":["https://backup.example.test/fixture-2.mp4","https://third.example.test/fixture-2.mp4"]}
    ]);
    mount(&server, PLAY_PATH, body).await;
    let client = mock_client(&server).await;
    let target = target(&client, 3002).await;
    let play = client.pgc_playurl(&target, 16).await.expect("multi");
    let Some(SelectedMedia::Segments(mut selected)) = select_pgc(&play, &Preference::default())
    else {
        panic!("segments")
    };
    assert_eq!(play.access, Access::Full);
    assert_eq!(selected.duration_s(), Some(2.5));
    assert_eq!(
        selected
            .segments
            .iter()
            .map(|s| (s.order, s.length_ms, s.candidates.len()))
            .collect::<Vec<_>>(),
        [(1, 1200, 2), (2, 1300, 3)]
    );
    assert!(selected.advance_candidates());
    assert_eq!(
        selected
            .segments
            .iter()
            .map(|s| s.candidate_index)
            .collect::<Vec<_>>(),
        [1, 1]
    );
    assert!(selected.advance_candidates());
    assert_eq!(
        selected
            .segments
            .iter()
            .map(|s| s.candidate_index)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(!selected.advance_candidates());
    assert_eq!(selected.duration_s(), Some(2.5));
    assert_eq!(
        selected.segments[0].current_url(),
        Some("https://backup.example.test/fixture-1.mp4")
    );
    assert_eq!(
        selected.segments[1].current_url(),
        Some("https://third.example.test/fixture-2.mp4")
    );
}

#[tokio::test]
async fn unknown_access_and_drm_never_produce_playable_selection() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let target = target(&client, 3001).await;
    for (field, value, expected) in [
        (
            "is_preview",
            json!(2),
            Access::Unknown(UnknownAccess::PreviewFlag),
        ),
        (
            "is_preview",
            json!(false),
            Access::Unknown(UnknownAccess::PreviewFlag),
        ),
        (
            "is_preview",
            json!(null),
            Access::Unknown(UnknownAccess::PreviewFlag),
        ),
        (
            "is_drm",
            json!(null),
            Access::Unknown(UnknownAccess::DrmFlag),
        ),
        ("is_drm", json!(0), Access::Unknown(UnknownAccess::DrmFlag)),
        (
            "is_drm",
            json!(true),
            Access::Unsupported(UnsupportedMedia::Drm),
        ),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(DASH);
        body["result"]["video_info"][field] = value;
        mount(&server, PLAY_PATH, body).await;
        let play = client.pgc_playurl(&target, 127).await.expect("classified");
        assert_eq!(play.access, expected);
        assert!(select_pgc(&play, &Preference::default()).is_none());
        assert!(play.playable_duration_ms.is_none());
        if expected == Access::Unsupported(UnsupportedMedia::Drm) {
            assert!(play.media.is_none());
        }
    }
    for field in ["is_preview", "is_drm"] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(DASH);
        body["result"]["video_info"]
            .as_object_mut()
            .expect("object")
            .remove(field);
        mount(&server, PLAY_PATH, body).await;
        let play = client
            .pgc_playurl(&target, 127)
            .await
            .expect("missing flag");
        assert!(matches!(play.access, Access::Unknown(_)));
        assert!(select_pgc(&play, &Preference::default()).is_none());
    }
    server.reset().await;
    mount_nav(&server).await;
    let mut body = fixture(DASH);
    body["result"]["video_info"]["dash"] = json!(null);
    body["result"]["video_info"]["format"] = json!("future-format");
    mount(&server, PLAY_PATH, body).await;
    let play = client
        .pgc_playurl(&target, 127)
        .await
        .expect("unknown format");
    assert_eq!(play.access, Access::Unsupported(UnsupportedMedia::Format));
    assert!(play.media.is_none());
}

#[tokio::test]
async fn playback_rejects_missing_media_and_both_sources_of_identity_mismatches() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let target = target(&client, 3001).await;
    for (body, wanted) in [
        (json!({"code":0,"result":{}}), ".result.video_info"),
        (
            json!({"code":0,"result":{"video_info":null}}),
            ".result.video_info",
        ),
        (
            json!({"code":0,"result":{"video_info":{"is_preview":0,"is_drm":false}}}),
            ".result.video_info.media",
        ),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        mount(&server, PLAY_PATH, body).await;
        assert_path(
            client.pgc_playurl(&target, 127).await.expect_err("missing"),
            wanted,
        );
    }
    for source in ["video_info", "play_view_business_info/episode_info"] {
        for (field, bad) in [
            ("ep_id", json!(9999)),
            ("aid", json!(9999)),
            ("cid", json!(9999)),
            ("cid", json!(null)),
            ("bvid", json!("BV1xx411c7mD")),
            ("bvid", json!("https://private.example.test/do-not-print")),
        ] {
            server.reset().await;
            mount_nav(&server).await;
            let mut body = fixture(DASH);
            let path = format!("/result/{source}");
            body.pointer_mut(&path).expect("source")[field] = bad;
            mount(&server, PLAY_PATH, body).await;
            let wanted = format!(".result.{}.{field}", source.replace('/', "."));
            assert_path(
                client
                    .pgc_playurl(&target, 127)
                    .await
                    .expect_err("identity"),
                &wanted,
            );
        }
    }
    server.reset().await;
    mount_nav(&server).await;
    let mut body = fixture(DASH);
    body["result"]["play_view_business_info"]["season_info"]["season_id"] = json!(1001);
    mount(&server, PLAY_PATH, body).await;
    assert_path(
        client
            .pgc_playurl(&target, 127)
            .await
            .expect_err("season mismatch"),
        ".result.play_view_business_info.season_info.season_id",
    );
}

#[tokio::test]
async fn segments_are_not_sorted_truncated_or_coerced_on_invalid_input() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let target = target(&client, 3002).await;
    for (durl, wanted) in [
        (json!([]), ".result.video_info.durl"),
        (json!({}), ".result.video_info.durl"),
        (
            json!([{"order":2,"length":1000,"url":"https://media.example.test/fixture.mp4"}]),
            ".result.video_info.durl[0].order",
        ),
        (
            json!([{"order":1,"length":1000,"url":"https://media.example.test/fixture-1.mp4"},
            {"order":1,"length":1000,"url":"https://media.example.test/fixture-2.mp4"}]),
            ".result.video_info.durl[1].order",
        ),
        (
            json!([{"order":1,"length":1000,"url":"https://media.example.test/fixture-1.mp4"},
            {"order":3,"length":1000,"url":"https://media.example.test/fixture-3.mp4"}]),
            ".result.video_info.durl[1].order",
        ),
        (
            json!([{"order":1,"length":0,"url":"https://media.example.test/fixture.mp4"}]),
            ".result.video_info.durl[0].length",
        ),
        (
            json!([{"order":1,"length":-1,"url":"https://media.example.test/fixture.mp4"}]),
            ".result.video_info.durl[0].length",
        ),
        (
            json!([{"order":1,"length":1.5,"url":"https://media.example.test/fixture.mp4"}]),
            ".result.video_info.durl[0].length",
        ),
        (
            json!([{"order":1,"length":1000,"url":"file:///do-not-print"}]),
            ".result.video_info.durl[0].url",
        ),
        (
            json!([{"order":1,"length":1000,"url":"https://media.example.test/fixture.mp4","backup_url":["invalid-do-not-print"]}]),
            ".result.video_info.durl[0].backup_url[0]",
        ),
        (
            json!([{"order":1,"length":u64::MAX,"url":"https://media.example.test/fixture-1.mp4"},
            {"order":2,"length":1,"url":"https://media.example.test/fixture-2.mp4"}]),
            ".result.video_info.durl.length",
        ),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(PREVIEW);
        body["result"]["video_info"]["durl"] = durl;
        mount(&server, PLAY_PATH, body).await;
        assert_path(
            client
                .pgc_playurl(&target, 16)
                .await
                .expect_err("bad segments"),
            wanted,
        );
    }
}

#[tokio::test]
async fn dash_rejects_empty_representations_invalid_ids_and_sensitive_locations() {
    let server = MockServer::start().await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let target = target(&client, 3001).await;
    for (pointer, bad, wanted) in [
        (
            "/result/video_info/dash/video",
            json!([]),
            ".result.video_info.dash.video",
        ),
        (
            "/result/video_info/dash/video/0/id",
            json!(0),
            ".result.video_info.dash.video[0].id",
        ),
        (
            "/result/video_info/dash/video/0/id",
            json!(u64::MAX),
            ".result.video_info.dash",
        ),
        (
            "/result/video_info/dash/video/0/base_url",
            json!(""),
            ".result.video_info.dash.video[0].base_url",
        ),
        (
            "/result/video_info/dash/video/0/base_url",
            json!("file:///do-not-print"),
            ".result.video_info.dash.video[0].base_url",
        ),
        (
            "/result/video_info/dash/video/0/backup_url",
            json!(["https://user:do-not-print@media.example.test/fixture.m4s"]),
            ".result.video_info.dash.video[0].backup_url[0]",
        ),
        (
            "/result/video_info/dash/audio/0/base_url",
            json!("https://media.example.test/do-not-print\n"),
            ".result.video_info.dash.audio[0].base_url",
        ),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(DASH);
        // The optional field is absent in the fixture and is added below.
        if pointer.ends_with("/backup_url") {
            body["result"]["video_info"]["dash"]["video"][0]["backup_url"] = bad;
        } else {
            *body.pointer_mut(pointer).expect("field") = bad;
        }
        mount(&server, PLAY_PATH, body).await;
        assert_path(
            client
                .pgc_playurl(&target, 127)
                .await
                .expect_err("bad DASH"),
            wanted,
        );
    }
}

#[tokio::test]
async fn signed_result_reuses_single_wbi_retry_and_risk_cooldown() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let target = target(&client, 3001).await;
    Mock::given(method("GET"))
        .and(path(PLAY_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code":-352,"message":"do-not-print",
            "data":{"v_voucher":"dummy-challenge"},
            "result":{"v_voucher":"dummy-challenge"}
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount(&server, PLAY_PATH, fixture(DASH)).await;
    let play = client
        .pgc_playurl(&target, 127)
        .await
        .expect("retry succeeds");
    assert_eq!(play.access, Access::Full);
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == PLAY_PATH)
            .count(),
        2
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/x/web-interface/nav")
            .count(),
        2
    );
    server.reset().await;
    mount_nav(&server).await;
    mount(
        &server,
        PLAY_PATH,
        json!({"code":-352,"message":"do-not-print"}),
    )
    .await;
    let err = client
        .pgc_playurl(&target, 127)
        .await
        .expect_err("bounded retry");
    assert!(matches!(err, Error::Api { code: -352, .. }));
    assert!(!format!("{err} {err:?}").contains("do-not-print"));
    assert_eq!(
        server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .filter(|r| r.url.path() == PLAY_PATH)
            .count(),
        2
    );
    server.reset().await;
    Mock::given(method("GET"))
        .and(path(PLAY_PATH))
        .respond_with(ResponseTemplate::new(412).set_body_string("do-not-print"))
        .expect(1)
        .mount(&server)
        .await;
    for _ in 0..2 {
        assert!(matches!(
            client.pgc_playurl(&target, 127).await,
            Err(Error::Blocked { .. })
        ));
    }
}

#[tokio::test]
async fn data_and_result_selection_are_explicit_and_legacy_null_stays_null() {
    let server = MockServer::start().await;
    let client = mock_client(&server).await;
    let url = format!("{}/payload", server.uri());
    mount(
        &server,
        "/payload",
        json!({"code":0,"data":{"which":"data"},"result":{"which":"result"}}),
    )
    .await;
    let data: Value = client.get_json(&url, &[]).await.expect("data");
    let result: Value = client
        .get_json_result("pgc_test", &url, &[])
        .await
        .expect("result");
    assert_eq!(data["which"], "data");
    assert_eq!(result["which"], "result");
    server.reset().await;
    mount(
        &server,
        "/payload",
        json!({"code":0,"result":{"which":"result"}}),
    )
    .await;
    let data: Value = client
        .get_json(&url, &[])
        .await
        .expect("legacy missing data");
    assert!(data.is_null(), "must not fall back from data to result");
    server.reset().await;
    mount(&server, "/payload", json!({"code":0})).await;
    let data: Value = client
        .get_json(&url, &[])
        .await
        .expect("legacy missing data");
    assert!(data.is_null());
    assert_path(
        client
            .get_json_result::<Value>("pgc_test", &url, &[])
            .await
            .expect_err("missing result"),
        ".result",
    );
    for key in ["data", "result"] {
        server.reset().await;
        let mut body = json!({"code":0,"data":{},"result":{}});
        body[key]["v_voucher"] = json!("dummy-challenge");
        mount(&server, "/payload", body).await;
        let data = client.get_json::<Value>(&url, &[]).await;
        if key == "data" {
            assert!(matches!(data, Err(Error::RiskVerification { .. })));
        } else {
            assert!(data.is_ok(), "legacy Data ignores Result vouchers");
        }
        assert!(matches!(
            client.get_json_result::<Value>("pgc_test", &url, &[]).await,
            Err(Error::RiskVerification { .. })
        ));
    }
}

#[tokio::test]
async fn metadata_and_playback_debug_hide_all_freeform_text_and_urls() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    let mut season = fixture(SEASON);
    season["result"]["title"] = json!("https://private.example.test/do-not-print");
    season["result"]["cover"] = json!("https://private.example.test/do-not-print?opaque=dummy");
    season["result"]["evaluate"] = json!("do-not-print");
    season["result"]["episodes"][0]["title"] = json!("do-not-print");
    season["result"]["episodes"][0]["cover"] = json!("https://private.example.test/do-not-print");
    season["result"]["section"][0]["title"] = json!("do-not-print");
    mount(&server, SEASON_PATH, season).await;
    let mut body = fixture(DASH);
    body["result"]["video_info"]["dash"]["video"][0]["base_url"] =
        json!("https://private.example.test/do-not-print?opaque=dummy");
    body["result"]["video_info"]["dash"]["video"][0]["frame_rate"] = json!("do-not-print");
    mount(&server, PLAY_PATH, body).await;
    let client = mock_client(&server).await;
    let season = client
        .pgc_season(PgcId::Season(1000))
        .await
        .expect("season");
    let play = client
        .pgc_playurl(&season.media_target(3001).expect("target"), 127)
        .await
        .expect("play");
    let selected = select_pgc(&play, &Preference::default()).expect("selection");
    if let Some(PgcMedia::Dash(dash)) = &play.media {
        assert!(
            !format!("{dash:?}").contains("do-not-print"),
            "the reusable DASH projection must also be safe to debug"
        );
        let video = &dash.dash.as_ref().expect("DASH").video;
        assert!(video[0].frame_rate.is_none());
        assert_eq!(video[2].frame_rate.as_deref(), Some("30000/1001"));
    }
    assert!(
        !format!(
            "{season:?} {:?} {:?} {play:?} {selected:?}",
            season.episodes[0], season.sections[0]
        )
        .contains("do-not-print")
    );
}

#[tokio::test]
async fn successive_fetches_keep_target_and_reclassify_preview_and_full_atomically() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let target = target(&client, 3002).await;
    for flag in [1, 0, 1] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(PREVIEW);
        body["result"]["video_info"]["is_preview"] = json!(flag);
        mount(&server, PLAY_PATH, body).await;
        let play = client.pgc_playurl(&target, 16).await.expect("fetch");
        assert_eq!(play.target, target);
        assert_eq!(
            play.access,
            if flag == 1 {
                Access::Preview
            } else {
                Access::Full
            }
        );
        assert_eq!(
            play.playable_duration_ms,
            Some(180137),
            "still the actual returned stream"
        );
    }
    // Preview DASH flags do not turn its complete timelength into a preview range.
    server.reset().await;
    mount_nav(&server).await;
    let mut body = fixture(DASH);
    body["result"]["play_view_business_info"]["episode_info"] = json!({
        "ep_id":target.ep_id(),"aid":target.aid(),"cid":target.cid(),"bvid":target.bvid()
    });
    body["result"]["video_info"]["is_preview"] = json!(1);
    mount(&server, PLAY_PATH, body).await;
    let play = client.pgc_playurl(&target, 16).await.expect("preview dash");
    assert_eq!(play.access, Access::Preview);
    assert!(play.playable_duration_ms.is_none());
}

const SUBTITLE_PATH: &str = "/x/player/wbi/v2";
const RELATED_PATH: &str = "/pgc/season/web/related/recommend";

fn subtitle_data() -> Value {
    json!({"aid":4001,"cid":5001,"subtitle":{"subtitles":[
        {"lan":"zh-CN","lan_doc":"测试中文","subtitle_url":"https://sub.example.test/fixture-track.json","type":0},
        {"lan":"ai-en","lan_doc":"测试英文","subtitle_url":"//sub.example.test/fixture-ai.json","type":1}
    ]},"last_play_cid":"not consumed","last_play_time":{},"permission":[],"level_info":false})
}

#[tokio::test]
async fn pgc_subtitles_four_ids_wbi_readonly_projection_and_shared_tracks() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let mut data = subtitle_data();
    // Arbitrary progress/permissions must not enter the read-only decoder.
    mount(&server, SUBTITLE_PATH, json!({"code":0,"data":data})).await;
    let client = mock_client(&server).await;
    let requested = target(&client, 3001).await;
    let metadata = client
        .pgc_subtitles(&requested)
        .await
        .expect("read-only tracks");
    assert_eq!(metadata.target, requested);
    assert_eq!(metadata.tracks.len(), 2);
    assert_eq!(metadata.tracks[0].lan, "zh-CN");
    assert!(metadata.tracks[1].ai);
    let shown = format!("{metadata:?}");
    for hidden in [
        "fixture-track",
        "fixture-ai",
        "sub.example",
        "last_play",
        "permission",
    ] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    let requests = server.received_requests().await.expect("requests");
    let req = requests
        .iter()
        .find(|r| r.url.path() == SUBTITLE_PATH)
        .expect("subtitle read");
    let pairs = req
        .url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    for (key, value) in [
        ("aid", "4001"),
        ("cid", "5001"),
        ("season_id", "1000"),
        ("ep_id", "3001"),
    ] {
        assert_eq!(pairs.get(key).map(|v| v.as_ref()), Some(value));
    }
    assert!(pairs.contains_key("w_rid") && pairs.contains_key("wts"));
    assert!(requests.iter().all(|r| r.method.as_str() == "GET"));
    // Ordinary player-info's same tracks remain equivalent and use just aid/cid.
    server.reset().await;
    mount_nav(&server).await;
    data = subtitle_data();
    data["last_play_cid"] = json!(5001);
    data["last_play_time"] = json!(9000);
    data["level_info"] = json!({"current_level":5});
    mount(&server, SUBTITLE_PATH, json!({"code":0,"data":data})).await;
    let ordinary = client.player_info(4001, 5001).await.expect("ordinary");
    assert_eq!(metadata.tracks, ordinary.subtitles);
    assert_eq!(ordinary.last.time_ms, 9000);
    let requests = server.received_requests().await.expect("requests");
    let query = requests[0].url.query().expect("query");
    assert!(!query.contains("season_id") && !query.contains("ep_id"));
}

#[tokio::test]
async fn pgc_subtitles_optional_echoes_empty_missing_and_data_only() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let requested = target(&client, 3001).await;
    for data in [
        json!({}),
        json!({"subtitle":null}),
        json!({"subtitle":{"subtitles":[]}}),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        mount(&server, SUBTITLE_PATH, json!({"code":0,"data":data})).await;
        assert!(
            client
                .pgc_subtitles(&requested)
                .await
                .expect("empty")
                .tracks
                .is_empty()
        );
    }
    server.reset().await;
    mount_nav(&server).await;
    mount(
        &server,
        SUBTITLE_PATH,
        json!({"code":0,"result":subtitle_data()}),
    )
    .await;
    assert!(matches!(
        client.pgc_subtitles(&requested).await,
        Err(Error::Decode { .. })
    ));
}

#[tokio::test]
async fn pgc_subtitles_rejects_wrong_or_malformed_echo_and_track_container() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let requested = target(&client, 3001).await;
    for data in [
        json!({"aid":4002}),
        json!({"cid":5002}),
        json!({"aid":"4001"}),
        json!({"cid":null}),
        json!({"cid":0}),
        json!({"subtitle":{"subtitles":{}}}),
        json!([]),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        mount(&server, SUBTITLE_PATH, json!({"code":0,"data":data})).await;
        assert!(matches!(
            client.pgc_subtitles(&requested).await,
            Err(Error::Decode { .. })
        ));
    }
}

#[tokio::test]
async fn pgc_subtitles_discards_unsafe_tracks_without_changing_ordinary_decoder() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let requested = target(&client, 3001).await;
    let data = json!({"subtitle":{"subtitles":[
        {"lan":"zh\u{0}CN","subtitle_url":"https://sub.example.test/fixture.json"},
        {"lan":"en","lan_doc":"bad\nlabel","subtitle_url":"https://sub.example.test/fixture.json"},
        {"lan":"en","subtitle_url":"file:///fixture.json"},
        {"lan":"en","subtitle_url":"https://"},
        {"lan":"en","subtitle_url":"https://user@sub.example.test/fixture.json"},
        {"lan":"en","subtitle_url":""},
        {"lan":"zh","subtitle_url":"https://sub.example.test/fixture.json"}
    ]}});
    mount(&server, SUBTITLE_PATH, json!({"code":0,"data":data})).await;
    assert_eq!(
        client
            .pgc_subtitles(&requested)
            .await
            .expect("PGC")
            .tracks
            .len(),
        1
    );
    assert_eq!(
        client
            .player_info(4001, 5001)
            .await
            .expect("ordinary unchanged")
            .subtitles
            .len(),
        6
    );
}

#[tokio::test]
async fn pgc_player_info_parses_and_redacts_view_points() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let requested = target(&client, 3001).await;
    let data = json!({
        "aid": 4001,
        "cid": 5001,
        "view_points": [
            {"type": 2, "from": 0, "to": 90, "content": "secret-op-title", "imgUrl": "http://private.example.test/op.jpg"},
            {"type": 2, "from": 90, "to": 180, "content": "secret-main-title", "imgUrl": "//private.example.test/main.jpg"}
        ]
    });
    mount(&server, SUBTITLE_PATH, json!({"code": 0, "data": data})).await;
    let info = client.pgc_player_info(&requested).await.expect("pgc info");
    assert_eq!(info.chapters.len(), 2);
    assert_eq!(info.chapters[0].from_s, 0);
    assert_eq!(
        info.chapters[0].img_url,
        "https://private.example.test/op.jpg"
    );
    assert_eq!(info.chapters[1].from_s, 90);
    assert_eq!(
        info.chapters[1].img_url,
        "https://private.example.test/main.jpg"
    );
    let shown = format!("{info:?}");
    for hidden in [
        "secret-op-title",
        "secret-main-title",
        "private.example.test",
        "op.jpg",
    ] {
        assert!(!shown.contains(hidden), "{hidden} leaked in {shown}");
    }
}

fn related_work() -> Value {
    json!({"season_id":1001,"season_type":1,"title":"测试推荐作品","cover":"//i0.hdslb.com/bfs/fixture-pgc.jpg","new_ep":{"index_show":"更新至第2集","cover":"//i0.hdslb.com/fixture-ep.jpg"},"subtitle":"description, not tracks","stat":{"view":1000}})
}

#[tokio::test]
async fn pgc_related_real_work_unsigned_season_container_and_redacted_debug() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(
        &server,
        RELATED_PATH,
        json!({"code":0,"data":{"season":[related_work()],"relates":[{"unverified":true}]}}),
    )
    .await;
    let client = mock_client(&server).await;
    let items = client.pgc_related(1000).await.expect("works");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].season_id, 1001);
    assert_eq!(items[0].season_type, Some(1));
    assert_eq!(items[0].title, "测试推荐作品");
    assert_eq!(items[0].index_show.as_deref(), Some("更新至第2集"));
    assert!(items[0].cover.starts_with("https://"));
    let shown = format!("{:?}", items[0]);
    assert!(!shown.contains("测试推荐") && !shown.contains("fixture") && !shown.contains("hdslb"));
    let requests = server.received_requests().await.expect("requests");
    assert!(requests.iter().all(|r| r.method.as_str() == "GET"));
    let req = requests
        .iter()
        .find(|r| r.url.path() == RELATED_PATH)
        .expect("work request");
    assert_eq!(req.url.query(), Some("season_id=1000"));
}

#[tokio::test]
async fn pgc_related_empty_optional_update_and_invalid_entries() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    let client = mock_client(&server).await;
    let mut optional = related_work();
    optional.as_object_mut().expect("object").remove("new_ep");
    optional
        .as_object_mut()
        .expect("object")
        .remove("season_type");
    let mut invalid = Vec::new();
    for (key, value) in [
        ("season_id", json!(0)),
        ("season_id", json!("1001")),
        ("title", json!("bad\u{0}title")),
        ("cover", json!("file:///fixture")),
    ] {
        let mut work = related_work();
        work[key] = value;
        invalid.push(work);
    }
    invalid.push(optional);
    mount(
        &server,
        RELATED_PATH,
        json!({"code":0,"data":{"season":invalid}}),
    )
    .await;
    let items = client.pgc_related(1000).await.expect("filtered");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].index_show, None);
    assert_eq!(items[0].season_type, None);
    server.reset().await;
    mount_nav(&server).await;
    mount(
        &server,
        RELATED_PATH,
        json!({"code":0,"data":{"season":[]}}),
    )
    .await;
    assert!(client.pgc_related(1000).await.expect("empty").is_empty());
}

#[tokio::test]
async fn pgc_related_malformed_container_is_not_empty_success_and_zero_never_requests() {
    let server = MockServer::start().await;
    let client = mock_client(&server).await;
    let before = server.received_requests().await.expect("requests").len();
    assert!(matches!(
        client.pgc_related(0).await,
        Err(Error::Decode { .. })
    ));
    assert_eq!(
        server.received_requests().await.expect("requests").len(),
        before
    );
    for data in [
        json!([]),
        json!({}),
        json!({"season":null}),
        json!({"season":{}}),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        mount(&server, RELATED_PATH, json!({"code":0,"data":data})).await;
        assert!(matches!(
            client.pgc_related(1000).await,
            Err(Error::Decode { .. })
        ));
    }
}

#[tokio::test]
async fn pgc_related_optional_label_missing_null_empty_or_invalid_keeps_genuine_work() {
    let server = MockServer::start().await;
    let client = mock_client(&server).await;
    let mut works = Vec::new();
    let mut missing = related_work();
    missing.as_object_mut().expect("work").remove("new_ep");
    works.push(missing);
    for update in [
        json!(null),
        json!({}),
        json!({"index_show":null}),
        json!({"index_show":""}),
        json!({"index_show":"  "}),
        json!({"index_show":42}),
        json!({"index_show":"bad\u{0}label"}),
        json!(false),
    ] {
        let mut work = related_work();
        work["new_ep"] = update;
        works.push(work);
    }
    let count = works.len();
    mount(
        &server,
        RELATED_PATH,
        json!({"code":0,"data":{"season":works}}),
    )
    .await;
    let works = client.pgc_related(1000).await.expect("optional labels");
    assert_eq!(works.len(), count);
    assert!(
        works
            .iter()
            .all(|w| w.season_id == 1001 && w.title == "测试推荐作品" && w.index_show.is_none())
    );
}

#[tokio::test]
async fn pgc_readonly_errors_keep_codes_without_echoing_remote_text_or_addresses() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let requested = target(&client, 3001).await;
    let rejected = json!({"code":-400,"message":"https://sub.example.test/fixture-hidden.json\u{0}","data":null});
    mount(&server, SUBTITLE_PATH, rejected.clone()).await;
    mount(&server, RELATED_PATH, rejected).await;
    for error in [
        client
            .pgc_subtitles(&requested)
            .await
            .expect_err("rejected"),
        client.pgc_related(1000).await.expect_err("rejected"),
    ] {
        assert!(matches!(error, Error::Api { code: -400, .. }));
        let shown = format!("{error} {error:?}");
        assert!(
            !shown.contains("fixture-hidden")
                && !shown.contains("sub.example")
                && !shown.contains('\0')
        );
    }
}

#[tokio::test]
async fn pgc_season_progress_decodes_seconds_and_rejects_malformed_types() {
    let server = MockServer::start().await;
    let client = mock_client(&server).await;

    // Absent / null user_status / progress / last_ep_id=0 -> None.
    for extra in [
        json!(null),
        json!({}),
        json!({"progress": null}),
        json!({"progress": {"last_ep_id": 0, "last_time": 83}}),
        json!({"progress": {"last_ep_id": null, "last_time": 83}}),
    ] {
        server.reset().await;
        let mut body = fixture(SEASON);
        body["result"]["user_status"] = extra;
        mount(&server, SEASON_PATH, body).await;
        let season = client
            .pgc_season(PgcId::Season(1000))
            .await
            .expect("empty progress");
        assert_eq!(season.user_progress, None);
    }

    // Valid seconds and watched -1 sentinel; last_ep_index is ignored and hidden from Debug.
    for (last_time, expected_s) in [(83, 83), (0, 0), (-1, -1)] {
        server.reset().await;
        let mut body = fixture(SEASON);
        body["result"]["user_status"] = json!({
            "login": 1,
            "progress": {
                "last_ep_id": 3002,
                "last_ep_index": "第2话 https://private.example.test/do-not-print",
                "last_time": last_time
            }
        });
        mount(&server, SEASON_PATH, body).await;
        let season = client
            .pgc_season(PgcId::Season(1000))
            .await
            .expect("season progress");
        assert_eq!(
            season.user_progress,
            Some(PgcSeasonProgress {
                last_ep_id: 3002,
                last_time_s: expected_s,
            })
        );
        let dbg = format!("{season:?}");
        assert!(!dbg.contains("do-not-print"), "{dbg}");
    }

    // Malformed containers/types -> field-path Decode.
    for (user_status, wanted) in [
        (json!([]), ".result.user_status"),
        (json!({"progress": []}), ".result.user_status.progress"),
        (
            json!({"progress": {"last_ep_id": "3002", "last_time": 83}}),
            ".result.user_status.progress.last_ep_id",
        ),
        (
            json!({"progress": {"last_ep_id": 3002, "last_time": "83"}}),
            ".result.user_status.progress.last_time",
        ),
        (
            json!({"progress": {"last_ep_id": 3002, "last_time": 83.5}}),
            ".result.user_status.progress.last_time",
        ),
    ] {
        server.reset().await;
        let mut body = fixture(SEASON);
        body["result"]["user_status"] = user_status;
        mount(&server, SEASON_PATH, body).await;
        assert_path(
            client
                .pgc_season(PgcId::Season(1000))
                .await
                .expect_err("malformed user_status"),
            wanted,
        );
    }
}

#[tokio::test]
async fn pgc_watch_progress_decodes_milliseconds_requires_verified_episode_info_and_rejects_bad_types()
 {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let t = target(&client, 3001).await;

    // Non-zero ms progress (including -1 sentinel).
    server.reset().await;
    mount_nav(&server).await;
    let mut body = fixture(DASH);
    body["result"]["play_view_business_info"]["user_status"] = json!({
        "watch_progress": {
            "current_watch_progress": 211000,
            "last_ep_id": 3002,
            "last_ep_index": "第2话 do-not-print",
            "last_time": 83000
        }
    });
    mount(&server, PLAY_PATH, body).await;
    let play = client.pgc_playurl(&t, 127).await.expect("watch_progress");
    assert_eq!(
        play.watch_progress,
        Some(PgcWatchProgress {
            last_ep_id: Some(3002),
            current_ms: 211_000,
            last_time_ms: 83_000,
        })
    );
    assert!(!format!("{play:?}").contains("do-not-print"));

    // Preview all-zero watch_progress.
    server.reset().await;
    mount_nav(&server).await;
    let mut preview = fixture(PREVIEW);
    preview["result"]["play_view_business_info"]["episode_info"] =
        json!({"ep_id": 3001, "aid": 4001, "bvid": "BV1GJ411x7h7", "cid": 5001});
    preview["result"]["play_view_business_info"]["user_status"] = json!({
        "watch_progress": {
            "current_watch_progress": 0,
            "last_ep_id": 0,
            "last_time": 0
        }
    });
    mount(&server, PLAY_PATH, preview).await;
    let play = client.pgc_playurl(&t, 127).await.expect("preview zero");
    assert_eq!(
        play.watch_progress,
        Some(PgcWatchProgress {
            last_ep_id: None,
            current_ms: 0,
            last_time_ms: 0,
        })
    );

    // Watched -1 sentinel.
    server.reset().await;
    mount_nav(&server).await;
    let mut body = fixture(DASH);
    body["result"]["play_view_business_info"]["user_status"] = json!({
        "watch_progress": {
            "current_watch_progress": -1,
            "last_ep_id": 3001,
            "last_time": -1
        }
    });
    mount(&server, PLAY_PATH, body).await;
    let play = client.pgc_playurl(&t, 127).await.expect("watched -1");
    assert_eq!(
        play.watch_progress,
        Some(PgcWatchProgress {
            last_ep_id: Some(3001),
            current_ms: -1,
            last_time_ms: -1,
        })
    );

    // Missing episode_info (or missing ep_id/cid in episode_info) -> watch_progress ignored (None).
    for ep_info in [json!(null), json!({"aid": 4001})] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(DASH);
        body["result"]["play_view_business_info"]["episode_info"] = ep_info;
        body["result"]["play_view_business_info"]["user_status"] = json!({
            "watch_progress": {
                "current_watch_progress": 211000,
                "last_ep_id": 3002,
                "last_time": 83000
            }
        });
        mount(&server, PLAY_PATH, body).await;
        let play = client.pgc_playurl(&t, 127).await.expect("unverified");
        assert_eq!(play.watch_progress, None);
    }

    // Mismatched episode_info still fails Decode.
    server.reset().await;
    mount_nav(&server).await;
    let mut body = fixture(DASH);
    body["result"]["play_view_business_info"]["episode_info"]["ep_id"] = json!(3999);
    body["result"]["play_view_business_info"]["user_status"] = json!({
        "watch_progress": {"current_watch_progress": 211000, "last_ep_id": 3002, "last_time": 83000}
    });
    mount(&server, PLAY_PATH, body).await;
    assert_path(
        client.pgc_playurl(&t, 127).await.expect_err("mismatch"),
        ".result.play_view_business_info.episode_info.ep_id",
    );

    // Malformed user_status/watch_progress -> field-path Decode.
    for (user_status, wanted) in [
        (json!([]), ".result.play_view_business_info.user_status"),
        (
            json!({"watch_progress": []}),
            ".result.play_view_business_info.user_status.watch_progress",
        ),
        (
            json!({"watch_progress": {"last_ep_id": "x"}}),
            ".result.play_view_business_info.user_status.watch_progress.last_ep_id",
        ),
        (
            json!({"watch_progress": {"current_watch_progress": 1.5}}),
            ".result.play_view_business_info.user_status.watch_progress.current_watch_progress",
        ),
        (
            json!({"watch_progress": {"last_time": "10"}}),
            ".result.play_view_business_info.user_status.watch_progress.last_time",
        ),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(DASH);
        body["result"]["play_view_business_info"]["user_status"] = user_status;
        mount(&server, PLAY_PATH, body).await;
        assert_path(
            client.pgc_playurl(&t, 127).await.expect_err("malformed"),
            wanted,
        );
    }
}

pub(super) async fn logged_in_client(server: &MockServer) -> Client {
    let client = mock_client(server).await;
    client.load_session(&crate::session::Session::new(
        crate::session::Secret::new("test-sessdata"),
        crate::session::Secret::new("test-bili-jct"),
        "2222".into(),
        "test-ckmd5".into(),
        None,
        crate::session::Secret::new("test-refresh-token"),
    ));
    client
}

fn form_pairs(req: &wiremock::Request) -> Vec<(String, String)> {
    url::form_urlencoded::parse(&req.body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn form_field<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn pgc_episode_web_info_parses_stat_community_coin_limit_and_validates_echo() {
    let server = MockServer::start().await;
    let client = mock_client(&server).await;
    assert_path(
        client.pgc_episode_web_info(0).await.expect_err("ep_id=0"),
        ".request.ep_id",
    );
    assert!(server.received_requests().await.expect("reqs").is_empty());

    // Original = 1 -> coin limit 2, data envelope, unsigned GET.
    mount(
        &server,
        "/pgc/season/episode/web/info",
        json!({
            "code": 0,
            "data": {
                "episode_id": 3001,
                "stat": {
                    "view": 1000, "dm": 200, "like": 300, "coin": 40,
                    "favorite": 50, "reply": 60, "share": 7
                },
                "user_community": {
                    "like": 1, "coin_number": 2, "favorite": 1, "is_original": 1
                }
            }
        }),
    )
    .await;
    let info = client.pgc_episode_web_info(3001).await.expect("web_info");
    assert_eq!(info.ep_id, 3001);
    assert_eq!(
        info.stat,
        PgcEpisodeStat {
            view: 1000,
            dm: 200,
            like: 300,
            coin: 40,
            favorite: 50,
            reply: 60,
            share: 7,
        }
    );
    assert!(info.community.like);
    assert_eq!(info.community.coin, 2);
    assert!(info.community.favorite);
    assert!(info.community.is_original);
    assert_eq!(info.community.coin_limit(), 2);
    let reqs = server.received_requests().await.expect("reqs");
    assert_eq!(reqs.len(), 1);
    let q = reqs[0].url.query().unwrap_or("");
    assert_eq!(q, "ep_id=3001");
    assert!(!q.contains("w_rid=") && !q.contains("wts="));

    // is_original = 0 -> limit 1; missing is_original -> conservative limit 1.
    for community in [
        json!({"like": 0, "coin_number": 0, "favorite": 0, "is_original": 0}),
        json!({"like": 0, "coin_number": 1, "favorite": 0}),
    ] {
        server.reset().await;
        mount(
            &server,
            "/pgc/season/episode/web/info",
            json!({"code": 0, "data": {"episode_id": 3002, "user_community": community}}),
        )
        .await;
        let info = client.pgc_episode_web_info(3002).await.expect("limit=1");
        assert_eq!(info.community.coin_limit(), 1);
    }

    // Mismatched / missing episode_id or result-only envelope -> Decode.
    for body in [
        json!({"code": 0, "data": {"episode_id": 9999}}),
        json!({"code": 0, "data": {}}),
        json!({"code": 0, "result": {"episode_id": 3001}}),
    ] {
        server.reset().await;
        mount(&server, "/pgc/season/episode/web/info", body).await;
        assert!(matches!(
            client.pgc_episode_web_info(3001).await,
            Err(Error::Decode { .. })
        ));
    }
}

#[tokio::test]
async fn pgc_like_triple_headers_is_follow_zero_fields_and_no_retry() {
    use wiremock::matchers::header;

    let server = MockServer::start().await;
    let anon = mock_client(&server).await;
    assert_path(
        anon.pgc_like_triple(0).await.expect_err("ep_id=0"),
        ".request.ep_id",
    );
    assert!(matches!(
        anon.pgc_like_triple(3001).await,
        Err(Error::NotLoggedIn)
    ));
    assert!(server.received_requests().await.expect("reqs").is_empty());

    let client = logged_in_client(&server).await;
    Mock::given(method("POST"))
        .and(path("/pgc/season/episode/like/triple"))
        .and(header("Origin", "https://www.bilibili.com"))
        .and(header(
            "Referer",
            "https://www.bilibili.com/bangumi/play/ep3001",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {"like": true, "coin": true, "favorite": true, "coin_number": 1}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let res = client.pgc_like_triple(3001).await.expect("triple");
    assert_eq!(
        res,
        crate::TripleResult {
            like: true,
            coin: true,
            fav: true,
            multiply: 1,
        }
    );
    let req = server.received_requests().await.expect("reqs").remove(0);
    let form = form_pairs(&req);
    assert_eq!(form_field(&form, "ep_id"), Some("3001"));
    assert_eq!(form_field(&form, "is_follow"), Some("0"));
    assert_eq!(form_field(&form, "csrf"), Some("test-bili-jct"));
    assert!(req.url.query().is_none());

    // Rate-limited / HTTP 500 is never retried.
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/pgc/season/episode/like/triple"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": -799})))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        client.pgc_like_triple(3001).await,
        Err(Error::RateLimited { .. })
    ));
    assert_eq!(server.received_requests().await.expect("reqs").len(), 1);
}

#[tokio::test]
async fn pgc_fav_uses_type_42_and_resource_deal_without_altering_ugc() {
    let server = MockServer::start().await;
    let anon = mock_client(&server).await;
    assert_path(
        anon.pgc_fav_folders_for(0).await.expect_err("aid=0"),
        "missing aid",
    );
    assert!(matches!(
        anon.pgc_fav_folders_for(4001).await,
        Err(Error::NotLoggedIn)
    ));
    assert_eq!(anon.pgc_fav_deal(4001, &[], &[]).await.ok(), Some(()));
    assert_path(
        anon.pgc_fav_deal(0, &[10], &[]).await.expect_err("aid=0"),
        "missing aid",
    );
    assert_path(
        anon.pgc_fav_deal(4001, &[0], &[]).await.expect_err("id<=0"),
        "invalid media_id",
    );
    assert!(matches!(
        anon.pgc_fav_deal(4001, &[10], &[]).await,
        Err(Error::NotLoggedIn)
    ));
    assert!(server.received_requests().await.expect("reqs").is_empty());

    let client = logged_in_client(&server).await;
    Mock::given(method("GET"))
        .and(path("/x/v3/fav/folder/created/list-all"))
        .and(query_param("up_mid", "2222"))
        .and(query_param("type", "42"))
        .and(query_param("rid", "4001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "list": [
                    {"id": 11, "title": "默认收藏夹", "media_count": 3, "attr": 0, "fav_state": 1},
                    {"id": 12, "title": "番剧", "media_count": 1, "attr": 1, "fav_state": 0}
                ]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let folders = client.pgc_fav_folders_for(4001).await.expect("folders");
    assert_eq!(folders.len(), 2);
    assert_eq!((folders[0].folder.id, folders[0].faved), (11, true));
    assert_eq!((folders[1].folder.id, folders[1].faved), (12, false));

    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/x/v3/fav/resource/deal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0, "data": null})))
        .expect(1)
        .mount(&server)
        .await;
    client.pgc_fav_deal(4001, &[12], &[11]).await.expect("deal");
    let req = server.received_requests().await.expect("reqs").remove(0);
    let form = form_pairs(&req);
    assert_eq!(form_field(&form, "rid"), Some("4001"));
    assert_eq!(form_field(&form, "type"), Some("42"));
    assert_eq!(form_field(&form, "add_media_ids"), Some("12"));
    assert_eq!(form_field(&form, "del_media_ids"), Some("11"));
    assert_eq!(form_field(&form, "platform"), Some("web"));
    assert_eq!(form_field(&form, "csrf"), Some("test-bili-jct"));

    // UGC fav_deal still uses type=2 and batch-deal untouched.
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/x/v3/fav/resource/batch-deal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0, "data": null})))
        .expect(1)
        .mount(&server)
        .await;
    client.fav_deal(4001, &[12], &[]).await.expect("ugc deal");
    let req = server.received_requests().await.expect("reqs").remove(0);
    let form = form_pairs(&req);
    assert_eq!(form_field(&form, "resources"), Some("4001:2"));
}

#[tokio::test]
async fn pgc_player_info_shares_tracks_and_redacted_rights_without_last_play() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let mut data = subtitle_data();
    data["level_info"] = json!({"current_level": 6});
    data["permission"] = json!("10000,1001");
    data["block_time"] = json!(0);
    data["login_mid_hash"] = json!("deadbeef");
    mount(&server, SUBTITLE_PATH, json!({"code": 0, "data": data})).await;
    let client = mock_client(&server).await;
    let requested = target(&client, 3001).await;
    let info = client.pgc_player_info(&requested).await.expect("info");
    assert_eq!(info.target, requested);
    assert_eq!(info.tracks.len(), 2);
    assert_eq!(info.level, Some(6));
    assert_eq!(info.permission.as_deref(), Some("10000,1001"));
    assert_eq!(info.block_time, 0);
    assert_eq!(info.login_mid_hash, "deadbeef");
    let shown = format!("{info:?}");
    for hidden in [
        "10000,1001",
        "deadbeef",
        "fixture-track",
        "sub.example",
        "last_play",
    ] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    assert!(shown.contains("has_permission: true") && shown.contains("has_login_mid_hash: true"));
}

#[tokio::test]
async fn pgc_season_decodes_optional_up_info_and_stat_tolerantly() {
    let server = MockServer::start().await;
    let mut body = fixture(SEASON);
    body["result"]["up_info"] = json!({
        "mid": 928123,
        "uname": "哔哩哔哩番剧",
        "avatar": "//i0.hdslb.com/bfs/up-avatar.jpg"
    });
    body["result"]["stat"] = json!({
        "views": 123456, "danmakus": 7890, "likes": 456, "coins": 78,
        "favorite": 90, "favorites": 1111, "reply": 22, "share": 3
    });
    mount(&server, SEASON_PATH, body).await;
    let client = mock_client(&server).await;
    let season = client
        .pgc_season(PgcId::Season(1000))
        .await
        .expect("season");
    let up = season.up_info.as_ref().expect("up_info");
    assert_eq!(up.mid, 928123);
    assert_eq!(up.name, "哔哩哔哩番剧");
    assert_eq!(up.avatar, "https://i0.hdslb.com/bfs/up-avatar.jpg");
    let up_debug = format!("{up:?}");
    assert!(up_debug.contains("928123"));
    assert!(!up_debug.contains("哔哩哔哩番剧") && !up_debug.contains("hdslb"));
    assert_eq!(
        season.stat,
        Some(PgcSeasonStat {
            views: 123456,
            danmakus: 7890,
            likes: 456,
            coins: 78,
            favorite: 90,
            favorites: 1111,
            reply: 22,
            share: 3,
        })
    );

    // Invalid up_info (mid <= 0 or empty uname) becomes None without failing season decode.
    for bad_up in [
        json!({"mid": 0, "uname": "ok"}),
        json!({"mid": 99, "uname": "  "}),
        json!(null),
    ] {
        server.reset().await;
        let mut body = fixture(SEASON);
        body["result"]["up_info"] = bad_up;
        mount(&server, SEASON_PATH, body).await;
        let season = client
            .pgc_season(PgcId::Season(1000))
            .await
            .expect("season");
        assert!(season.up_info.is_none());
        assert!(season.stat.is_none());
    }
}

#[tokio::test]
async fn pgc_playurl_user_followed_requires_is_login_one_and_ignores_follow_status() {
    let server = MockServer::start().await;
    mount_nav(&server).await;
    mount(&server, SEASON_PATH, fixture(SEASON)).await;
    let client = mock_client(&server).await;
    let t = target(&client, 3001).await;

    for (user_status, expected) in [
        (json!(null), None),
        (json!({}), None),
        (
            json!({"is_login": 0, "follow_info": {"follow": 1, "follow_status": 2}}),
            None,
        ),
        (
            json!({"is_login": 0, "follow_info": {"follow": 0, "follow_status": 2}}),
            None,
        ),
        (
            json!({"is_login": 1, "follow_info": {"follow_status": 2}}),
            None,
        ),
        (
            json!({"is_login": 1, "follow_info": {"follow": 0, "follow_status": 2}}),
            Some(false),
        ),
        (
            json!({"is_login": 1, "follow_info": {"follow": 1, "follow_status": 0}}),
            Some(true),
        ),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(DASH);
        body["result"]["play_view_business_info"]["user_status"] = user_status;
        mount(&server, PLAY_PATH, body).await;
        let play = client.pgc_playurl(&t, 127).await.expect("playurl");
        assert_eq!(play.user_followed, expected);
    }

    // DRM response still preserves user_followed when present.
    server.reset().await;
    mount_nav(&server).await;
    let mut drm = fixture(DASH);
    drm["result"]["video_info"]["is_drm"] = json!(true);
    drm["result"]["play_view_business_info"]["user_status"] = json!({
        "is_login": 1,
        "follow_info": {"follow": 1, "follow_status": 2}
    });
    mount(&server, PLAY_PATH, drm).await;
    let drm_play = client.pgc_playurl(&t, 127).await.expect("drm playurl");
    assert_eq!(drm_play.access, Access::Unsupported(UnsupportedMedia::Drm));
    assert_eq!(drm_play.user_followed, Some(true));

    for (user_status, wanted) in [
        (
            json!({"is_login": "1", "follow_info": {"follow": 1}}),
            ".result.play_view_business_info.user_status.is_login",
        ),
        (
            json!({"is_login": 1, "follow_info": "bad"}),
            ".result.play_view_business_info.user_status.follow_info",
        ),
        (
            json!({"is_login": 1, "follow_info": {"follow": true}}),
            ".result.play_view_business_info.user_status.follow_info.follow",
        ),
        (
            json!({"is_login": 1, "follow_info": {"follow": 2}}),
            ".result.play_view_business_info.user_status.follow_info.follow",
        ),
    ] {
        server.reset().await;
        mount_nav(&server).await;
        let mut body = fixture(DASH);
        body["result"]["play_view_business_info"]["user_status"] = user_status;
        mount(&server, PLAY_PATH, body).await;
        assert_path(
            client.pgc_playurl(&t, 127).await.expect_err("bad follow"),
            wanted,
        );
    }
}
