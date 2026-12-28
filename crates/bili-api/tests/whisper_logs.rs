//! Whisper reads, writes, management calls and IM image uploads never log
//! cookies, csrf, dev_id, uids/talker_ids, msg_key/seqno/cursors, nicknames,
//! message bodies, key_hit_infos toasts or URLs. Kept in its own test binary
//! so the global tracing subscriber does not race other tests.

use std::sync::{Arc, Mutex};

use bili_api::{
    Client, ClientConfig, Secret, Session, UploadedPic, WhisperFetchCursor, WhisperSessionFilter,
};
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
async fn whisper_requests_never_log_secrets_ids_or_content() {
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let server = MockServer::start().await;
    // WBI key source for signed whisper endpoints.
    Mock::given(method("GET"))
        .and(path("/x/web-interface/nav"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "isLogin": true,
                "uname": "fixture-secret-self",
                "mid": 22229999,
                "face": "https://i0.hdslb.com/bfs/face/secret-self.jpg",
                "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }
            }
        })))
        .mount(&server)
        .await;

    // 1. single_unread: ok then -101
    Mock::given(method("GET"))
        .and(path("/session_svr/v1/session_svr/single_unread"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "follow_unread": 2,
                "unfollow_unread": 1,
                "biz_msg_follow_unread": 3,
                "biz_msg_unfollow_unread": 0,
                "unfollow_push_msg": 0,
                "custom_unread": 0,
                "dustbin_unread": 0,
                "dustbin_push_msg": 0
            }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/session_svr/v1/session_svr/single_unread"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": -101, "message": "账号未登录", "data": null})),
        )
        .mount(&server)
        .await;

    // 2. get_sessions: ok then malformed JSON
    Mock::given(method("GET"))
        .and(path("/session_svr/v1/session_svr/get_sessions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "has_more": 1,
                "session_list": [{
                    "talker_id": 7788991122u64,
                    "session_type": 1,
                    "top_ts": 0,
                    "is_follow": 1,
                    "is_dnd": 0,
                    "session_ts": 1705288599999999u64,
                    "ack_seqno": 8877665540u64,
                    "max_seqno": 8877665544u64,
                    "unread_count": 2,
                    "biz_msg_unread_count": 0,
                    "system_msg_type": 0,
                    "account_info": {
                        "name": "fixture-secret-helper",
                        "pic_url": "https://i0.hdslb.com/bfs/face/secret-helper.jpg"
                    },
                    "last_msg": {
                        "sender_uid": 6655443322u64,
                        "receiver_id": 22229999u64,
                        "receiver_type": 1,
                        "msg_type": 1,
                        "msg_status": 0,
                        "msg_seqno": 8877665544u64,
                        "msg_key": 7412345678901234567u64,
                        "timestamp": 1705288599,
                        "content": r#"{"content":"fixture-secret-last-msg"}"#
                    }
                }]
            }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/session_svr/v1/session_svr/get_sessions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"code":0,"data":"fixture-secret-decode""#),
        )
        .mount(&server)
        .await;

    // 3. user/cards: ok then -101
    Mock::given(method("GET"))
        .and(path("/x/polymer/pc-electron/v1/user/cards"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "7788991122": {
                    "mid": "7788991122",
                    "name": "fixture-secret-nick",
                    "face": "https://i0.hdslb.com/bfs/face/secret-avatar.jpg",
                    "official": {"role": 1, "type": 0, "title": "fixture-secret-title"},
                    "vip": {"status": 1, "type": 2, "due_date": "1800000000000", "role": "3"}
                }
            }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/x/polymer/pc-electron/v1/user/cards"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": -101, "message": "账号未登录", "data": null})),
        )
        .mount(&server)
        .await;

    // 4. fetch_session_msgs: ok then -101
    Mock::given(method("GET"))
        .and(path("/svr_sync/v1/svr_sync/fetch_session_msgs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "has_more": 1,
                "min_seqno": 8877665540u64,
                "max_seqno": 8877665544u64,
                "e_infos": [
                    {"text": "[doge]", "url": "https://i0.hdslb.com/bfs/emote/secret-emote.png", "size": 1}
                ],
                "messages": [
                    {
                        "sender_uid": 6655443322u64,
                        "receiver_id": 22229999u64,
                        "receiver_type": 1,
                        "msg_type": 1,
                        "msg_status": 0,
                        "msg_seqno": 8877665544u64,
                        "msg_key": 7412345678901234567u64,
                        "timestamp": 1705288599,
                        "content": r#"{"content":"fixture-secret-msg-body https://www.bilibili.com/video/BVsecret9999"}"#
                    },
                    {
                        "sender_uid": 6655443322u64,
                        "receiver_id": 22229999u64,
                        "receiver_type": 1,
                        "msg_type": 1,
                        "msg_status": 1,
                        "msg_seqno": 8877665543u64,
                        "msg_key": 7412345678901234566u64,
                        "timestamp": 1705288598,
                        "content": r#"{"content":"fixture-recalled-secret-text"}"#
                    },
                    {
                        "sender_uid": 6655443322u64,
                        "receiver_id": 22229999u64,
                        "receiver_type": 1,
                        "msg_type": 2,
                        "msg_status": 0,
                        "msg_seqno": 8877665540u64,
                        "msg_key": 7412345678901234560u64,
                        "timestamp": 1705288590,
                        "content": r#"{"url":"https://i0.hdslb.com/bfs/im/secret-pic.png","width":300,"height":200}"#
                    }
                ]
            }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/svr_sync/v1/svr_sync/fetch_session_msgs"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": -101, "message": "账号未登录", "data": null})),
        )
        .mount(&server)
        .await;

    // 5. update_ack: ok then -111
    Mock::given(method("POST"))
        .and(path("/session_svr/v1/session_svr/update_ack"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session_svr/v1/session_svr/update_ack"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": -111, "message": "csrf 校验失败"})),
        )
        .mount(&server)
        .await;

    // 6. upload_im_image: ok then 4100001
    Mock::given(method("POST"))
        .and(path("/x/dynamic/feed/draw/upload_bfs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "image_url": "http://i0.hdslb.com/bfs/im/secret-im-upload.gif",
                "image_width": 320,
                "image_height": 240,
                "img_size": 15.5
            }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/x/dynamic/feed/draw/upload_bfs"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": 4_100_001, "message": "参数错误"})),
        )
        .mount(&server)
        .await;

    // 7. send_msg (text + image + withdraw ok, then errors for each)
    Mock::given(method("POST"))
        .and(path("/web_im/v1/web_im/send_msg"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "msg_key": 7412345678909876543u64,
                "e_infos": [
                    {"text": "[doge]", "url": "https://i0.hdslb.com/bfs/emote/secret-send-emote.png", "size": 1}
                ],
                "key_hit_infos": {
                    "toast": "fixture-secret-key-hit-toast",
                    "rule_id": 99
                }
            }
        })))
        .up_to_n_times(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/web_im/v1/web_im/send_msg"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": 21_047, "message": "对方回复前最多发1条"})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/web_im/v1/web_im/send_msg"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": 21_037, "message": "图片地址无效"})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/web_im/v1/web_im/send_msg"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": 21_041, "message": "超过2分钟不可撤回"})),
        )
        .mount(&server)
        .await;

    // 8. session_detail: ok, 1000004 (Ok(None)), then -101
    Mock::given(method("GET"))
        .and(path("/session_svr/v1/session_svr/session_detail"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "message": "0",
            "data": {
                "talker_id": 7788991122u64,
                "session_type": 1,
                "top_ts": 0,
                "is_follow": 1,
                "is_dnd": 0,
                "session_ts": 1705288599999999u64,
                "ack_seqno": 8877665540u64,
                "max_seqno": 8877665544u64,
                "unread_count": 0,
                "biz_msg_unread_count": 0,
                "system_msg_type": 0
            }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/session_svr/v1/session_svr/session_detail"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 1_000_004,
            "message": "入口节点已存在",
            "data": null
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/session_svr/v1/session_svr/session_detail"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": -101, "message": "账号未登录", "data": null})),
        )
        .mount(&server)
        .await;

    // 9. set_top / remove_session / set_msg_dnd: ok then -111
    for ep in [
        "/session_svr/v1/session_svr/set_top",
        "/session_svr/v1/session_svr/remove_session",
        "/link_setting/v1/link_setting/set_msg_dnd",
    ] {
        Mock::given(method("POST"))
            .and(path(ep))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(ep))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": -111, "message": "csrf 校验失败"})),
            )
            .mount(&server)
            .await;
    }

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
            "22229999".into(),
            "fixture-ckmd5-val".into(),
            None,
            Secret::new("fixture-refresh-val"),
        ));
        client
    };

    let client = make_client(server.uri());
    // Success paths
    client.whisper_unread().await.expect("unread ok");
    client
        .whisper_sessions(WhisperSessionFilter::All, Some(1_705_288_611_111_111), 20)
        .await
        .expect("sessions ok");
    client
        .whisper_user_cards(&[7_788_991_122])
        .await
        .expect("cards ok");
    let page = client
        .whisper_messages(7_788_991_122, WhisperFetchCursor::Initial, 20)
        .await
        .expect("messages ok");
    assert_eq!(page.messages.len(), 3);
    client
        .whisper_ack(7_788_991_122, 8_877_665_544)
        .await
        .expect("ack ok");
    let uploaded = client
        .upload_im_image(b"GIF89a-secret-upload-bytes".to_vec(), "image/gif")
        .await
        .expect("upload_im_image ok");
    let send_text_receipt = client
        .whisper_send_text(7_788_991_122, "fixture-secret-send-text [doge]")
        .await
        .expect("send text ok");
    let _send_img_receipt = client
        .whisper_send_image(7_788_991_122, &uploaded, "image/gif")
        .await
        .expect("send image ok");
    let _withdraw_receipt = client
        .whisper_withdraw(7_788_991_122, send_text_receipt.msg_key)
        .await
        .expect("withdraw ok");
    assert!(
        client
            .whisper_session_detail(7_788_991_122)
            .await
            .expect("detail ok")
            .is_some()
    );
    assert!(
        client
            .whisper_session_detail(7_788_991_122)
            .await
            .expect("detail 1000004")
            .is_none()
    );
    client
        .whisper_set_top(7_788_991_122, true)
        .await
        .expect("set_top ok");
    client
        .whisper_remove_session(7_788_991_122)
        .await
        .expect("remove ok");
    client
        .whisper_set_dnd(7_788_991_122, true)
        .await
        .expect("set_dnd ok");

    // Error paths: -101, malformed JSON decode, -111, API errors, network failures
    let err_unread = client.whisper_unread().await.expect_err("unread -101");
    let err_decode = client
        .whisper_sessions(WhisperSessionFilter::All, Some(1_705_288_611_111_111), 20)
        .await
        .expect_err("sessions decode");
    let err_cards = client
        .whisper_user_cards(&[7_788_991_122])
        .await
        .expect_err("cards -101");
    let err_msgs = client
        .whisper_messages(
            7_788_991_122,
            WhisperFetchCursor::OlderThan(8_877_665_540),
            20,
        )
        .await
        .expect_err("msgs -101");
    let err_csrf = client
        .whisper_ack(7_788_991_122, 8_877_665_544)
        .await
        .expect_err("ack -111");
    let err_upload = client
        .upload_im_image(b"GIF89a-secret-upload-bytes".to_vec(), "image/gif")
        .await
        .expect_err("upload 4100001");
    let err_send_text = client
        .whisper_send_text(7_788_991_122, "fixture-secret-send-text-err")
        .await
        .expect_err("send text 21047");
    let err_send_img = client
        .whisper_send_image(
            7_788_991_122,
            &UploadedPic {
                url: "http://i0.hdslb.com/bfs/im/secret-im-upload.gif".into(),
                width: 320,
                height: 240,
                size_kb: 15.5,
            },
            "gif",
        )
        .await
        .expect_err("send image 21037");
    let err_withdraw = client
        .whisper_withdraw(7_788_991_122, 7_412_345_678_909_876_543)
        .await
        .expect_err("withdraw 21041");
    let err_detail = client
        .whisper_session_detail(7_788_991_122)
        .await
        .expect_err("detail -101");
    let err_top = client
        .whisper_set_top(7_788_991_122, true)
        .await
        .expect_err("set_top -111");
    let err_remove = client
        .whisper_remove_session(7_788_991_122)
        .await
        .expect_err("remove -111");
    let err_dnd = client
        .whisper_set_dnd(7_788_991_122, true)
        .await
        .expect_err("set_dnd -111");

    let dead_client = make_client("http://127.0.0.1:1".into());
    let err_net = dead_client
        .whisper_ack(7_788_991_122, 8_877_665_544)
        .await
        .expect_err("ack network");
    let err_upload_net = dead_client
        .upload_im_image(b"GIF89a-secret-upload-bytes".to_vec(), "image/gif")
        .await
        .expect_err("upload network");
    let err_send_net = dead_client
        .whisper_send_text(7_788_991_122, "fixture-secret-send-text-net")
        .await
        .expect_err("send network");
    let err_dnd_net = dead_client
        .whisper_set_dnd(7_788_991_122, true)
        .await
        .expect_err("dnd network");

    // Extract actual generated w_dev_id from recorded send_msg requests to assert
    // it never leaks into tracing logs or error messages.
    let recorded = server.received_requests().await.expect("recorded");
    let dev_id = recorded
        .iter()
        .find(|r| r.url.path() == "/web_im/v1/web_im/send_msg")
        .and_then(|r| {
            r.url
                .query_pairs()
                .find(|(k, _)| k == "w_dev_id")
                .map(|(_, v)| v.into_owned())
        })
        .expect("w_dev_id recorded");
    assert_eq!(dev_id.len(), 36);

    let logs = String::from_utf8_lossy(&capture.0.lock().expect("logs")).into_owned();
    for op in [
        "whisper_unread",
        "whisper_sessions",
        "whisper_user_cards",
        "whisper_messages",
        "whisper_ack",
        "upload_im_image",
        "whisper_send_text",
        "whisper_send_image",
        "whisper_withdraw",
        "whisper_session_detail",
        "whisper_set_top",
        "whisper_remove_session",
        "whisper_set_dnd",
    ] {
        assert!(logs.contains(op), "missing op {op} in: {logs}");
    }

    let mut secrets: Vec<&str> = vec![
        "fixture-sessdata-val",
        "SESSDATA",
        "fixture-bili-jct-val",
        "bili_jct",
        "csrf=",
        "csrf_token=",
        "fixture-ckmd5-val",
        "fixture-refresh-val",
        "7788991122",
        "6655443322",
        "22229999",
        "7412345678901234567",
        "7412345678909876543",
        "8877665544",
        "8877665540",
        "1705288611111111",
        "1705288599999999",
        "fixture-secret-self",
        "secret-self.jpg",
        "fixture-secret-helper",
        "secret-helper.jpg",
        "fixture-secret-last-msg",
        "fixture-secret-nick",
        "secret-avatar.jpg",
        "fixture-secret-title",
        "secret-emote.png",
        "secret-send-emote.png",
        "fixture-secret-msg-body",
        "BVsecret9999",
        "fixture-recalled-secret-text",
        "secret-pic.png",
        "secret-im-upload.gif",
        "secret-upload-bytes",
        "fixture-secret-send-text",
        "fixture-secret-send-text-err",
        "fixture-secret-send-text-net",
        "fixture-secret-key-hit-toast",
        "fixture-secret-decode",
    ];
    secrets.push(dev_id.as_str());

    for &secret in &secrets {
        assert!(!logs.contains(secret), "{secret} leaked in logs:\n{logs}");
    }
    for err in [
        err_unread,
        err_decode,
        err_cards,
        err_msgs,
        err_csrf,
        err_upload,
        err_send_text,
        err_send_img,
        err_withdraw,
        err_detail,
        err_top,
        err_remove,
        err_dnd,
        err_net,
        err_upload_net,
        err_send_net,
        err_dnd_net,
    ] {
        let shown = format!("{err} {err:?}");
        for &secret in &secrets {
            assert!(!shown.contains(secret), "{secret} leaked in error: {shown}");
        }
    }
}
