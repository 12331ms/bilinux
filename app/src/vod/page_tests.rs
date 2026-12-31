//! P6 production preparation/adapter regression tests; localhost only.

use super::*;
use bili_api::pgc::{Access, PgcId, PgcRef};
use playback::tests::{LocalMock, full_body, preview_body, run, season_body};

const SEASON: &str = "/pgc/view/web/season";
const PLAY: &str = "/pgc/player/web/v2/playurl";

pub(crate) fn mock() -> LocalMock {
    LocalMock::new(vec![
        (SEASON, vec![season_body()]),
        (PLAY, vec![full_body()]),
    ])
}

pub(crate) fn pgc(server: &LocalMock, start: Option<f64>) -> PreparedVod {
    run(prepare_pgc_page(
        server.client(),
        &PgcRef {
            id: PgcId::Episode(3001),
            start,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("mock page")
}

pub(crate) fn invalid_load_title(prepared: &mut PreparedVod) {
    prepared.session.title = "invalid\0title".into();
}

/// A local silent PCM input keeps mpv alive without video/GPU decoding.
pub(crate) fn silent_wav(path: &std::path::Path) {
    let data_len = 8000u32 * 2 * 30;
    let mut bytes = Vec::with_capacity(data_len as usize + 44);
    bytes.extend(b"RIFF");
    bytes.extend((data_len + 36).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(16000u32.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    bytes.resize(data_len as usize + 44, 0);
    std::fs::write(path, bytes).expect("temporary local audio");
}

#[test]
fn pgc_denied_refresh_preserves_typed_reason_and_invalidates_old_entry() {
    let server = mock();
    let mut prepared = pgc(&server, None);
    prepared.session.note_load(11);
    let ticket = prepared
        .session
        .begin_request(RequestKind::Refresh, prepared.session.pref());
    assert_eq!(
        prepared.session.commit(
            &ticket,
            Err(bili_api::Error::Api {
                op: "pgc_playurl",
                code: -403,
                message: "request rejected".into(),
            }
            .into()),
            None
        ),
        Commit::Blocked
    );
    assert!(prepared.session.is_failed());
    assert!(!prepared.session.is_current_entry(11));
    assert!(matches!(
        prepared
            .session
            .core
            .blocked_error()
            .and_then(|e| e.downcast_ref::<bili_api::Error>()),
        Some(bili_api::Error::Api { code: -403, .. })
    ));
    assert!(!prepared.session.status_text().contains("完整播放"));
    assert!(!prepared.session.loaded_is_current(Some(11)));
}
#[test]
fn pgc_product_inputs_keep_real_content_no_owner_reporter_or_side_requests() {
    for input in [
        "ss1000",
        "ep3001",
        "https://www.bilibili.com/bangumi/play/ep3001?t=0",
    ] {
        let server = mock();
        let req = VodRequest {
            input: input.into(),
            qn: Some(32),
            codec: None,
            page: None,
            progress: true,
        };
        let Opened::Vod(prepared) = run(prepare_any(server.client(), &req, false)).expect("open")
        else {
            panic!("PGC must enter the existing VOD slot");
        };
        let VodContent::Pgc { season, current } = &prepared.content else {
            panic!("real PGC content")
        };
        assert_eq!(
            (season.season_id, current.ep_id, prepared.session.cid()),
            (1000, 3001, 5001)
        );
        assert_eq!(prepared.session.qn(), Some(32));
        assert!(prepared.owner.is_none());
        assert!(prepared.progress, "menus/settings independent of reporting");
        assert!(!prepared.report);
        assert!(crate::watch_progress::Reporter::for_prepared(&prepared).is_none());
        assert!(prepared.resume.is_none());
        assert!(prepared.subtitles.is_empty());
        assert!(prepared.queue.is_none());
        let PlaybackSource::Dash(source) = prepared.session.playback_source().expect("source")
        else {
            panic!("DASH")
        };
        assert_eq!(source.start, Some(0.0));
        assert!(source.title.contains(&season.title));
        assert!(
            !prepared.quality_line.contains("最高 480P"),
            "do not apply UGC login ceiling"
        );
        server.assert_pgc_only(1);
    }
}

#[test]
fn heatmap_pgc_uses_real_target_and_hides_unconfirmed_timelines() {
    let server = LocalMock::new(vec![
        (SEASON, vec![season_body()]),
        (PLAY, vec![full_body(), preview_body(3001)]),
    ]);
    let full = pgc(&server, None);
    assert_eq!(full.session.heatmap_target(), Some((4001, 5001)));
    let preview = pgc(&server, None);
    assert_eq!(preview.session.heatmap_target(), None);
}

#[test]
fn pgc_segments_adapter_keeps_all_segments_global_start_unknown_codec_and_preview() {
    let mut body = preview_body(3001);
    let mut second = body["result"]["video_info"]["durl"][0].clone();
    body["result"]["video_info"]["durl"][0]["length"] = serde_json::json!(80000);
    second["order"] = serde_json::json!(2);
    second["length"] = serde_json::json!(100137);
    body["result"]["video_info"]["durl"]
        .as_array_mut()
        .expect("fixture segments")
        .push(second);
    let server = LocalMock::new(vec![(SEASON, vec![season_body()]), (PLAY, vec![body])]);
    let prepared = pgc(&server, Some(90.0));
    assert_eq!(prepared.session.access(), Some(Access::Preview));
    assert_eq!(prepared.session.heatmap_target(), None);
    assert_eq!(prepared.session.codec(), None);
    assert_eq!(prepared.session.dimensions(), None);
    assert_eq!(prepared.codecs, None);
    assert!(prepared.quality_line.contains("试看"));
    assert!(!prepared.quality_line.contains("Avc"));
    let PlaybackSource::Segments(source) = prepared.session.playback_source().expect("segments")
    else {
        panic!("segments")
    };
    assert_eq!(source.start, Some(90.0));
    assert_eq!(source.segments.len(), 2);
    assert!(source.duration_s().expect("duration") > 90.0);
    assert!(
        prepared.session.stream_source().is_none(),
        "never truncate a segment timeline to DASH"
    );
    server.assert_pgc_only(1);
}

#[test]
fn pgc_page_failed_range_and_missing_member_do_not_produce_loadable_content() {
    for (id, start) in [
        (PgcId::Episode(3003), None),
        (PgcId::Episode(3999), None),
        (PgcId::Episode(3001), Some(-1.0)),
        (PgcId::Episode(3001), Some(f64::NAN)),
        (PgcId::Episode(3001), Some(2000.0)),
    ] {
        let server = mock();
        assert!(
            run(prepare_pgc_page(
                server.client(),
                &PgcRef { id, start },
                Preference::default(),
                true,
                false
            ))
            .is_err()
        );
        assert!(server.requests().iter().all(|r| r.starts_with("GET ")));
        assert_eq!(server.count("/x/player/v2"), 0);
        assert_eq!(server.count("/x/v2/history/shadow"), 0);
        assert_eq!(server.count("/x/click-interface/web/heartbeat"), 0);
        assert_eq!(server.count("/x/player/wbi/playurl"), 0);
    }
}

#[test]
fn pgc_display_text_nul_is_rejected_before_widgets_or_early_jobs() {
    for field in ["title", "evaluate", "section", "episode"] {
        let mut body = season_body();
        match field {
            "section" => body["result"]["section"][0]["title"] = serde_json::json!("invalid\0text"),
            "episode" => {
                body["result"]["episodes"][1]["long_title"] = serde_json::json!("invalid\0text")
            }
            field => body["result"][field] = serde_json::json!("invalid\0text"),
        }
        let server = LocalMock::new(vec![(SEASON, vec![body]), (PLAY, vec![full_body()])]);
        let result = run(prepare_pgc_page(
            server.client(),
            &PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            },
            Preference::default(),
            true,
            true,
        ));
        assert_eq!(
            result.err().expect("invalid display text").to_string(),
            "PGC display text contains a NUL byte"
        );
        server.assert_pgc_only(1);
    }
}

#[test]
fn pgc_reporter_only_enabled_for_logged_in_supported_unpaused_sessions() {
    let server = mock();
    let logged_out = pgc(&server, None);
    assert!(!logged_out.report);
    assert!(crate::watch_progress::Reporter::for_prepared(&logged_out).is_none());
    let mut forced = pgc(&server, None);
    forced.report = true;
    // Logged-out prepared still builds a Reporter only if forced, whereas
    // unsupported season_type or Unknown access must return None even if forced.
    assert!(crate::watch_progress::Reporter::for_prepared(&forced).is_some());
    server.assert_pgc_only(2);

    let mut unsupported_season = season_body();
    unsupported_season["result"]["type"] = serde_json::json!(6);
    let server = LocalMock::new(vec![
        (SEASON, vec![unsupported_season]),
        (PLAY, vec![full_body()]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code":0,"data":false})],
        ),
    ]);
    let mut prepared = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("unsupported season_type still plays");
    assert!(!prepared.report);
    prepared.report = true;
    assert!(crate::watch_progress::Reporter::for_prepared(&prepared).is_none());
}

#[test]
fn pgc_cloud_resume_season_direct_via_user_progress_and_ep1_not_fetched() {
    let mut season = season_body();
    season["result"]["user_status"] = serde_json::json!({
        "progress": {
            "last_ep_id": 3002,
            "last_time": 83
        }
    });
    let mut ep2 = full_body();
    ep2["result"]["play_view_business_info"]["episode_info"] = serde_json::json!({
        "ep_id": 3002,
        "aid": 4002,
        "bvid": "BV1xx411c7mD",
        "cid": 5002
    });
    ep2["result"]["play_view_business_info"]["user_status"] = serde_json::json!({
        "watch_progress": {
            "current_watch_progress": 83000,
            "last_ep_id": 3002,
            "last_time": 83000
        }
    });
    let server = LocalMock::new(vec![
        (SEASON, vec![season]),
        (PLAY, vec![ep2]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code":0,"data":false})],
        ),
    ]);
    let prepared = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Season(1000),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("direct resume");
    assert_eq!(server.count(PLAY), 1, "must skip ep1 decision stream");
    let VodContent::Pgc { current, .. } = &prepared.content else {
        panic!("PGC")
    };
    assert_eq!(current.ep_id, 3002);
    assert_eq!(prepared.session.cid(), 5002);
    assert_eq!(prepared.session.last_pos, 83.0);
    assert_eq!(
        prepared.resume,
        Some(ResumeNote {
            target: ResumeTarget::PgcEpisode("2 测试第二集".into()),
            pos: Some(83.0),
        })
    );
    assert!(prepared.report);
    let reporter = crate::watch_progress::Reporter::for_prepared(&prepared).expect("PGC reporter");
    assert_eq!(
        reporter.target(),
        &bili_api::HeartbeatTarget::Pgc {
            aid: 4002,
            bvid: Some("BV1xx411c7mD".into()),
            cid: 5002,
            season_id: 1000,
            ep_id: 3002,
            season_type: 1,
        }
    );
    assert_eq!(
        reporter.extent(),
        crate::watch_progress::PlaybackExtent::Full
    );
    assert_eq!(server.count("/x/click-interface/web/heartbeat"), 0);
}

#[test]
fn pgc_cloud_resume_season_two_stage_fallback_and_stage2_failure() {
    let mut ep1 = full_body();
    ep1["result"]["play_view_business_info"]["user_status"] = serde_json::json!({
        "watch_progress": {
            "current_watch_progress": 0,
            "last_ep_id": 3002,
            "last_time": 83000
        }
    });
    let mut ep2 = full_body();
    ep2["result"]["play_view_business_info"]["episode_info"] = serde_json::json!({
        "ep_id": 3002,
        "aid": 4002,
        "bvid": "BV1xx411c7mD",
        "cid": 5002
    });
    ep2["result"]["play_view_business_info"]["user_status"] = serde_json::json!({
        "watch_progress": {
            "current_watch_progress": 83000,
            "last_ep_id": 3002,
            "last_time": 83000
        }
    });
    let server = LocalMock::new(vec![
        (SEASON, vec![season_body()]),
        (PLAY, vec![ep1.clone(), ep2]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code":0,"data":false})],
        ),
    ]);
    let prepared = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Season(1000),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("two-stage fallback");
    assert_eq!(server.count(PLAY), 2);
    assert_eq!(prepared.session.cid(), 5002);
    assert_eq!(prepared.session.last_pos, 83.0);
    assert_eq!(
        prepared.resume,
        Some(ResumeNote {
            target: ResumeTarget::PgcEpisode("2 测试第二集".into()),
            pos: Some(83.0),
        })
    );

    // Stage 2 failure must return Err rather than silently playing ep1.
    let fail_server = LocalMock::new(vec![
        (SEASON, vec![season_body()]),
        (
            PLAY,
            vec![
                ep1,
                serde_json::json!({"code":-403,"message":"request rejected"}),
            ],
        ),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code":0,"data":false})],
        ),
    ]);
    assert!(
        run(prepare_pgc_page(
            fail_server.logged_in_client(),
            &PgcRef {
                id: PgcId::Season(1000),
                start: None,
            },
            Preference::default(),
            true,
            false,
        ))
        .is_err()
    );
    assert_eq!(fail_server.count(PLAY), 2);
}

#[test]
fn pgc_cloud_resume_explicit_ep_never_jumps_and_explicit_t_overrides() {
    let mut season = season_body();
    season["result"]["user_status"] = serde_json::json!({
        "progress": {"last_ep_id": 3002, "last_time": 83}
    });
    let mut ep1 = full_body();
    ep1["result"]["play_view_business_info"]["user_status"] = serde_json::json!({
        "watch_progress": {
            "current_watch_progress": 42000,
            "last_ep_id": 3002,
            "last_time": 83000
        }
    });
    let server = LocalMock::new(vec![
        (SEASON, vec![season]),
        (PLAY, vec![ep1]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code":0,"data":false})],
        ),
    ]);
    let prepared = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("explicit ep");
    let VodContent::Pgc { current, .. } = &prepared.content else {
        panic!("PGC")
    };
    assert_eq!(current.ep_id, 3001, "explicit ep must never jump");
    assert_eq!(prepared.session.last_pos, 42.0);
    assert_eq!(
        prepared.resume,
        Some(ResumeNote {
            target: ResumeTarget::PgcEpisode("1 测试第一集".into()),
            pos: Some(42.0),
        })
    );

    // Explicit ?t=0 skips cloud resume (no jump, no resume note) while keeping report.
    let prepared_zero = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Season(1000),
            start: Some(0.0),
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("explicit t=0");
    let VodContent::Pgc { current, .. } = &prepared_zero.content else {
        panic!("PGC")
    };
    assert_eq!(current.ep_id, 3001);
    assert_eq!(prepared_zero.session.last_pos, 0.0);
    assert_eq!(prepared_zero.resume, None);
    assert!(prepared_zero.report);
}

#[test]
fn pgc_cloud_resume_preview_extent_watched_sentinel_and_no_next_episode_jump() {
    // 1. Preview ep matching user_progress within playable_duration_s (180.137s) resumes at 83s.
    let mut season = season_body();
    season["result"]["user_status"] = serde_json::json!({
        "progress": {"last_ep_id": 3002, "last_time": 83}
    });
    let mut preview = preview_body(3002);
    preview["result"]["play_view_business_info"]["user_status"] = serde_json::json!({
        "watch_progress": {"current_watch_progress": 0, "last_ep_id": 0, "last_time": 0}
    });
    let server = LocalMock::new(vec![
        (SEASON, vec![season]),
        (PLAY, vec![preview.clone()]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code":0,"data":false})],
        ),
    ]);
    let prepared = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Season(1000),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("preview resume within range");
    assert_eq!(prepared.session.last_pos, 83.0);
    assert_eq!(
        crate::watch_progress::Reporter::for_prepared(&prepared)
            .expect("preview reporter")
            .extent(),
        crate::watch_progress::PlaybackExtent::Preview {
            max_pos_s: Some(180.137),
        }
    );

    // 2. Out-of-preview-range (200s >= 180.137s, though < timelength 1452s) or -1 watched -> pos None, stays on ep3002.
    for last_time in [200, -1] {
        let mut season = season_body();
        season["result"]["user_status"] = serde_json::json!({
            "progress": {"last_ep_id": 3002, "last_time": last_time}
        });
        let server = LocalMock::new(vec![
            (SEASON, vec![season]),
            (PLAY, vec![preview.clone()]),
            (
                "/x/v2/history/shadow",
                vec![serde_json::json!({"code":0,"data":false})],
            ),
        ]);
        let prepared = run(prepare_pgc_page(
            server.logged_in_client(),
            &PgcRef {
                id: PgcId::Season(1000),
                start: None,
            },
            Preference::default(),
            true,
            false,
        ))
        .expect("stays on ep3002 from 0");
        let VodContent::Pgc { current, .. } = &prepared.content else {
            panic!("PGC")
        };
        assert_eq!(current.ep_id, 3002);
        assert_eq!(prepared.session.last_pos, 0.0);
        assert_eq!(
            prepared.resume,
            Some(ResumeNote {
                target: ResumeTarget::PgcEpisode("2 测试第二集".into()),
                pos: None,
            })
        );
    }
}

#[test]
fn pgc_p3_history_paused_failure_paused_logged_out_and_cli_skip_cloud_and_reporting() {
    let mut season = season_body();
    season["result"]["user_status"] = serde_json::json!({
        "progress": {"last_ep_id": 3002, "last_time": 83}
    });
    // P3: PGC history_paused failure continues playback with zero cloud resume and zero reporting.
    for shadow_body in [
        serde_json::json!({"code": -500, "message": "err"}),
        serde_json::json!({"code": 0, "data": true}),
    ] {
        let server = LocalMock::new(vec![
            (SEASON, vec![season.clone()]),
            (PLAY, vec![full_body()]),
            ("/x/v2/history/shadow", vec![shadow_body]),
        ]);
        let prepared = run(prepare_pgc_page(
            server.logged_in_client(),
            &PgcRef {
                id: PgcId::Season(1000),
                start: None,
            },
            Preference::default(),
            true,
            false,
        ))
        .expect("P3 / paused still plays");
        let VodContent::Pgc { current, .. } = &prepared.content else {
            panic!("PGC")
        };
        assert_eq!(current.ep_id, 3001);
        assert_eq!(prepared.session.last_pos, 0.0);
        assert_eq!(prepared.resume, None);
        assert!(!prepared.report);
        assert!(crate::watch_progress::Reporter::for_prepared(&prepared).is_none());
        assert_eq!(server.count("/x/click-interface/web/heartbeat"), 0);
    }

    // Logged out & CLI (in_app=false) make zero history_paused / heartbeat requests.
    let server = LocalMock::new(vec![(SEASON, vec![season]), (PLAY, vec![full_body()])]);
    for (client, in_app) in [(server.client(), true), (server.logged_in_client(), false)] {
        let prepared = run(prepare_pgc_page(
            client,
            &PgcRef {
                id: PgcId::Season(1000),
                start: None,
            },
            Preference::default(),
            in_app,
            false,
        ))
        .expect("logged-out / CLI");
        assert_eq!(prepared.session.last_pos, 0.0);
        assert_eq!(prepared.resume, None);
        assert!(!prepared.report);
        assert_eq!(server.count("/x/v2/history/shadow"), 0);
        assert_eq!(server.count("/x/click-interface/web/heartbeat"), 0);
    }

    // Ordinary UGC assemble_from_info still keeps its existing failure policy
    // (history_paused error falls back to reporting).
    let archive_server = LocalMock::new(vec![
        (
            "/x/player/wbi/playurl",
            vec![playback::tests::archive_body()],
        ),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code": -500, "message": "err"})],
        ),
        (
            "/x/player/wbi/v2",
            vec![serde_json::json!({"code": 0, "data": {}})],
        ),
    ]);
    let info = bili_api::VideoInfo {
        bvid: "BV1GJ411x7h7".into(),
        aid: 4001,
        title: "ugc".into(),
        pic: String::new(),
        owner_name: "up".into(),
        owner_mid: 1,
        owner_face: String::new(),
        pages: vec![bili_api::VideoPage {
            page: 1,
            cid: 5001,
            part: "P1".into(),
            duration: 120,
            width: 1920,
            height: 1080,
        }],
        desc: String::new(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };
    let ugc = run(assemble_from_info(
        archive_server.logged_in_client(),
        info,
        5001,
        0.0,
        Preference::default(),
        false,
        ProgressMode::switch(true, false),
    ))
    .expect("UGC regression");
    assert!(ugc.report);
}

#[test]
fn pgc_quality_transport_failure_consumes_ticket_but_preserves_usable_full_result() {
    let server = mock();
    let mut prepared = pgc(&server, Some(37.0));
    prepared.session.note_load(1);
    let ticket = prepared
        .session
        .begin_request(RequestKind::Quality, Preference::default());
    assert_eq!(
        prepared.session.commit(
            &ticket,
            Err(bili_api::Error::Http {
                op: "pgc_playurl",
                status: 503,
            }
            .into()),
            Some(38.0)
        ),
        Commit::Failed
    );
    assert!(!prepared.session.accepts(&ticket));
    assert!(!prepared.session.is_failed());
    assert_eq!(prepared.session.access(), Some(Access::Full));
    assert_eq!(prepared.session.last_pos, 37.0);
    assert!(prepared.session.playback_source().is_ok());
    server.assert_pgc_only(1);
}

#[test]
fn rejected_pgc_prepared_aborts_first_request_and_adopted_handle_is_transferred() {
    let server = mock();
    let mut prepared = pgc(&server, Some(800.0));
    let handle = crate::runtime::spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        Ok(Vec::new())
    });
    let abort = handle.abort_handle();
    let index = crate::danmaku_layer::segment_at(prepared.session.last_pos);
    assert!(index > 1);
    prepared.dm_first = Some(DmFirst {
        cid: prepared.session.cid(),
        index,
        handle: Some(handle),
    });
    assert_eq!(prepared.dm_first.as_ref().expect("first").cid, 5001);
    drop(prepared);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !abort.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(abort.is_finished());
    let handle = crate::runtime::spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        Ok(Vec::new())
    });
    let first = DmFirst {
        cid: 5001,
        index,
        handle: Some(handle),
    };
    let adopted = first.into_handle();
    assert!(!adopted.is_finished());
    adopted.abort();
}

#[test]
fn pgc_follow_status_prefers_playurl_and_falls_back_to_user_status() {
    let mut season = season_body();
    season["result"]["user_status"] = serde_json::json!({
        "login": 1,
        "follow": 0,
        "follow_status": 0
    });
    let mut play = full_body();
    play["result"]["play_view_business_info"]["user_status"] = serde_json::json!({
        "is_login": 1,
        "follow_info": {
            "follow": 1,
            "follow_status": 2
        }
    });
    let server = LocalMock::new(vec![
        (SEASON, vec![season.clone()]),
        (PLAY, vec![play]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code": 0, "data": false})],
        ),
    ]);
    let prepared = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Season(1000),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("playurl follow_info overrides season user_status");
    assert_eq!(prepared.pgc_user_followed, Some(true));
    assert_eq!(server.count("/pgc/view/web/season/user/status"), 0);

    // Omitted follow_info falls back to /pgc/view/web/season/user/status when logged in.
    let server = LocalMock::new(vec![
        (SEASON, vec![season.clone()]),
        (PLAY, vec![full_body()]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code": 0, "data": false})],
        ),
        (
            "/pgc/view/web/season/user/status",
            vec![serde_json::json!({
                "code": 0,
                "result": {"login": 1, "follow": 1, "follow_status": 2}
            })],
        ),
    ]);
    let prepared = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Season(1000),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("fallback user/status succeeds");
    assert_eq!(prepared.pgc_user_followed, Some(true));
    assert_eq!(server.count("/pgc/view/web/season/user/status"), 1);

    // Fallback failure never breaks opening.
    let server = LocalMock::new(vec![
        (SEASON, vec![season.clone()]),
        (PLAY, vec![full_body()]),
        (
            "/x/v2/history/shadow",
            vec![serde_json::json!({"code": 0, "data": false})],
        ),
        (
            "/pgc/view/web/season/user/status",
            vec![serde_json::json!({"code": -500, "message": "err"})],
        ),
    ]);
    let prepared = run(prepare_pgc_page(
        server.logged_in_client(),
        &PgcRef {
            id: PgcId::Season(1000),
            start: None,
        },
        Preference::default(),
        true,
        false,
    ))
    .expect("fallback error degrades to None");
    assert_eq!(prepared.pgc_user_followed, None);
    assert_eq!(server.count("/pgc/view/web/season/user/status"), 1);

    // Logged out and in_app=false never call season/user/status.
    let server = LocalMock::new(vec![(SEASON, vec![season]), (PLAY, vec![full_body()])]);
    for (client, in_app) in [(server.client(), true), (server.logged_in_client(), false)] {
        let prepared = run(prepare_pgc_page(
            client,
            &PgcRef {
                id: PgcId::Season(1000),
                start: None,
            },
            Preference::default(),
            in_app,
            false,
        ))
        .expect("no side user/status call");
        assert_eq!(prepared.pgc_user_followed, None);
    }
    assert_eq!(server.count("/pgc/view/web/season/user/status"), 0);
}

#[test]
fn archive_chapters_load_logged_out_without_resume_or_heartbeat_and_skip_cli() {
    let sample_info = || bili_api::VideoInfo {
        bvid: "BV1GJ411x7h7".into(),
        aid: 4001,
        title: "ugc".into(),
        pic: String::new(),
        owner_name: "up".into(),
        owner_mid: 1,
        owner_face: String::new(),
        pages: vec![bili_api::VideoPage {
            page: 1,
            cid: 5001,
            part: "P1".into(),
            duration: 120,
            width: 1920,
            height: 1080,
        }],
        desc: String::new(),
        pubdate: 0,
        stat: Default::default(),
        season: None,
        copyright: 1,
        no_reprint: false,
        argue_msg: String::new(),
    };
    let v2_body = serde_json::json!({
        "code": 0,
        "data": {
            "last_play_cid": 5001,
            "last_play_time": 42_000,
            "subtitle": {"subtitles": [
                {"lan": "zh-CN", "lan_doc": "中文", "subtitle_url": "https://sub.example.test/a.json", "type": 0}
            ]},
            "view_points": [
                {"type": 2, "from": 0, "to": 60, "content": "开场", "imgUrl": "http://i0.hdslb.com/c1.jpg"},
                {"type": 2, "from": 60, "to": 120, "content": "正文", "imgUrl": "//i0.hdslb.com/c2.jpg"}
            ]
        }
    });

    // Logged-out in-app open: fetches player/v2 only for chapters (no shadow, no resume, no subtitles).
    let out_server = LocalMock::new(vec![
        (
            "/x/player/wbi/playurl",
            vec![playback::tests::archive_body()],
        ),
        ("/x/player/wbi/v2", vec![v2_body.clone()]),
    ]);
    let out = run(assemble_from_info(
        out_server.client(),
        sample_info(),
        5001,
        0.0,
        Preference::default(),
        false,
        ProgressMode::switch(true, false),
    ))
    .expect("logged-out archive");
    assert_eq!(out_server.count("/x/player/wbi/v2"), 1);
    assert_eq!(out_server.count("/x/v2/history/shadow"), 0);
    assert!(!out.report);
    assert!(out.resume.is_none());
    assert!(out.subtitles.is_empty());
    assert_eq!(out.chapters.len(), 2);
    assert_eq!(out.chapters[0].title, "开场");
    assert_eq!(out.chapters[1].img_url, "https://i0.hdslb.com/c2.jpg");

    // CLI mode (enabled=false): never requests player/v2.
    let cli_server = LocalMock::new(vec![
        (
            "/x/player/wbi/playurl",
            vec![playback::tests::archive_body()],
        ),
        ("/x/player/wbi/v2", vec![v2_body]),
    ]);
    let cli = run(assemble_from_info(
        cli_server.client(),
        sample_info(),
        5001,
        0.0,
        Preference::default(),
        false,
        ProgressMode {
            enabled: false,
            resume: Resume::Off,
        },
    ))
    .expect("cli archive");
    assert_eq!(cli_server.count("/x/player/wbi/v2"), 0);
    assert!(cli.chapters.is_empty());
}
