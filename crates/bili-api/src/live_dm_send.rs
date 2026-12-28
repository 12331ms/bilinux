//! Post one live danmaku as the logged-in user: `POST msg/send` on the live
//! API, a plain form POST (no WBI; the docs say it is not enforced) with
//! `csrf` = `csrf_token` = cookie `bili_jct`, white / scroll / 25 only,
//! never retried. `code 0` with a non-empty `message` is a soft failure
//! (`msg in 1s`, `msg repeat`, `max limit`, `k`, `u`, `fire`, …) and becomes
//! [`Error::Api`] with `code: 0`; the gaia risk hit is
//! [`Error::RiskVerification`]. Also the viewer's per-room danmaku length
//! (`getInfoByUser`). Neither the message text nor the reply's `id_str` is
//! ever logged.

use serde_json::Value;

use crate::client::{Client, unix_secs};
use crate::error::{Error, Result};

/// `web_location` the live room page adds to its signed requests.
const WEB_LOCATION: &str = "444.8";
/// Message the server puts in place of a reason when gaia blocks the post.
const GAIA_RISK_HIT: &str = "__GaiaRiskHit__";
/// Wire values of the only style sent: white, scroll, standard size.
const WHITE: &str = "16777215";
const MODE_SCROLL: &str = "1";
const FONTSIZE: &str = "25";

/// One comment to post in live room `room_id` (the long id).
#[derive(Clone, Copy)]
pub struct LiveDmPost<'a> {
    pub room_id: u64,
    /// Sent verbatim (not trimmed); empty after trimming is rejected
    /// without a request.
    pub msg: &'a str,
}

/// Counts only: the message is user content.
impl std::fmt::Debug for LiveDmPost<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveDmPost")
            .field("room_id", &self.room_id)
            .field("chars", &self.msg.chars().count())
            .finish()
    }
}

/// What a successful post returns.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveDmReply {
    /// `data.mode_info.extra.id_str` (the same value as the websocket
    /// echo's `info[0][15].extra.id_str`); `None` when absent.
    pub id_str: Option<String>,
}

/// No id: kept out of logs with the rest of the comment's identity.
impl std::fmt::Debug for LiveDmReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveDmReply")
            .field("has_id", &self.id_str.is_some())
            .finish()
    }
}

/// The viewer's danmaku settings in one room (`getInfoByUser`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveDmUserInfo {
    /// `data.property.danmu.length`; `None` when absent or not positive.
    pub max_len: Option<u32>,
}

/// `extra.id_str` of `data.mode_info`; `extra` is a JSON string on the
/// wire (an object is accepted too).
fn parse_id_str(data: &Value) -> Option<String> {
    let extra = data.get("mode_info")?.get("extra")?;
    let parsed;
    let extra = match extra {
        Value::String(s) => {
            parsed = serde_json::from_str::<Value>(s).ok()?;
            &parsed
        }
        other => other,
    };
    extra
        .get("id_str")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// `property.danmu.length` as a number or a numeric string, > 0.
fn parse_max_len(data: &Value) -> Option<u32> {
    let v = data.get("property")?.get("danmu")?.get("length")?;
    let n = match v {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    u32::try_from(n).ok().filter(|&n| n > 0)
}

impl Client {
    /// `POST msg/send` (see the module docs). `room_id == 0` or a message
    /// that is empty after trimming is [`Error::Decode`] without a request;
    /// no `bili_jct` is [`Error::NotLoggedIn`] without a request. A missing
    /// `id_str` is not a failure.
    pub async fn live_send_danmaku(&self, post: &LiveDmPost<'_>) -> Result<LiveDmReply> {
        const OP: &str = "live_dm_send";
        if post.room_id == 0 {
            return Err(Error::decode(OP, "missing room_id"));
        }
        if post.msg.trim().is_empty() {
            return Err(Error::decode(OP, "empty message"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/msg/send", self.config().live_api_base);
        let form = [
            ("bubble", "0".to_owned()),
            ("msg", post.msg.to_owned()),
            ("color", WHITE.to_owned()),
            ("mode", MODE_SCROLL.to_owned()),
            ("fontsize", FONTSIZE.to_owned()),
            ("rnd", unix_secs().to_string()),
            ("roomid", post.room_id.to_string()),
            ("csrf", csrf.clone()),
            ("csrf_token", csrf),
        ];
        let chars = post.msg.chars().count();
        let result = match self.post_form_data_with_message(OP, &url, &form).await {
            Ok((message, data)) => match soft_failure(&message) {
                None => Ok(data),
                Some(message) => Err(Error::Api {
                    op: OP,
                    code: 0,
                    message,
                }),
            },
            Err(e) => Err(e),
        };
        let data = match result {
            Ok(data) => data,
            Err(Error::Api { message, .. }) if message.trim() == GAIA_RISK_HIT => {
                tracing::debug!(target: "bili_api", op = OP, room_id = post.room_id, chars, "risk hit");
                return Err(Error::RiskVerification { op: OP });
            }
            Err(e) => {
                let code = match &e {
                    Error::Api { code, .. } => Some(*code),
                    _ => None,
                };
                tracing::debug!(
                    target: "bili_api",
                    op = OP,
                    room_id = post.room_id,
                    chars,
                    code,
                    "failed"
                );
                return Err(e);
            }
        };
        let reply = LiveDmReply {
            id_str: parse_id_str(&data),
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            room_id = post.room_id,
            chars,
            has_id = reply.id_str.is_some(),
            "ok"
        );
        Ok(reply)
    }

    /// `GET xlive/web-room/v1/index/getInfoByUser` with WBI
    /// (`web_location=444.8`). Logged out (no `SESSDATA`) is
    /// [`Error::NotLoggedIn`] without a request.
    pub async fn live_dm_user_info(&self, room_id: u64) -> Result<LiveDmUserInfo> {
        const OP: &str = "live_dm_user_info";
        if !self.has_cookie("SESSDATA") {
            return Err(Error::NotLoggedIn);
        }
        if room_id == 0 {
            return Err(Error::decode(OP, "missing room_id"));
        }
        let url = format!(
            "{}/xlive/web-room/v1/index/getInfoByUser",
            self.config().live_api_base
        );
        let params = [
            ("room_id", room_id.to_string()),
            ("from", "0".to_owned()),
            ("not_mock_enter_effect", "1".to_owned()),
            ("web_location", WEB_LOCATION.to_owned()),
        ];
        let data: Value = self.get_signed(&url, &params).await?;
        let info = LiveDmUserInfo {
            max_len: parse_max_len(&data),
        };
        tracing::debug!(target: "bili_api", op = OP, room_id, max_len = info.max_len, "ok");
        Ok(info)
    }
}

/// The soft-failure reason in a `code 0` envelope's `message`; `None` for a
/// real success (empty, or the `"0"` / `"ok"` / `"success"` some live
/// endpoints put there).
fn soft_failure(message: &str) -> Option<String> {
    let m = message.trim();
    let success = m.is_empty()
        || m == "0"
        || m.eq_ignore_ascii_case("ok")
        || m.eq_ignore_ascii_case("success");
    (!success).then(|| m.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const SEND: &str = "/msg/send";
    const INFO: &str = "/xlive/web-room/v1/index/getInfoByUser";

    async fn logged_in(server: &MockServer) -> Client {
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

    async fn mount(server: &MockServer, verb: &str, at: &str, body: Value) {
        mount_nav(server).await;
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn requests(server: &MockServer, at: &str) -> Vec<Request> {
        server
            .received_requests()
            .await
            .expect("recorded")
            .into_iter()
            .filter(|r| r.url.path() == at)
            .collect()
    }

    fn form(req: &Request) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn field(form: &[(String, String)], key: &str) -> Option<String> {
        form.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn sample(msg: &str) -> LiveDmPost<'_> {
        LiveDmPost {
            room_id: 21_452_505,
            msg,
        }
    }

    fn api_err(err: Error) -> (i64, String) {
        match err {
            Error::Api { code, message, .. } => (code, message),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn live_dm_send_posts_full_form_and_reads_id_str() {
        let server = MockServer::start().await;
        let extra = json!({"id_str": "abc123def", "send_from_me": true, "content": "x"});
        mount(
            &server,
            "POST",
            SEND,
            json!({"code": 0, "message": "", "msg": "", "data": {
                "mode_info": {"mode": 0, "extra": extra.to_string(), "user": {"uid": 2222}}
            }}),
        )
        .await;
        let before = unix_secs();
        let reply = logged_in(&server)
            .await
            .live_send_danmaku(&sample("你好 world"))
            .await
            .expect("send");
        let after = unix_secs();
        assert_eq!(reply.id_str.as_deref(), Some("abc123def"));

        let reqs = requests(&server, SEND).await;
        assert_eq!(reqs.len(), 1);
        let q = reqs[0].url.query().unwrap_or("");
        assert!(!q.contains("w_rid"), "no WBI: {q}");
        assert!(!q.contains("csrf"), "{q}");
        let f = form(&reqs[0]);
        for (k, v) in [
            ("bubble", "0"),
            ("msg", "你好 world"),
            ("color", "16777215"),
            ("mode", "1"),
            ("fontsize", "25"),
            ("roomid", "21452505"),
            ("csrf", "test-bili-jct"),
            ("csrf_token", "test-bili-jct"),
        ] {
            assert_eq!(field(&f, k).as_deref(), Some(v), "field {k}");
        }
        let rnd: i64 = field(&f, "rnd").expect("rnd").parse().expect("secs");
        assert!((before..=after).contains(&rnd), "rnd is unix seconds");
        assert_eq!(f.len(), 9, "{f:?}");
    }

    #[tokio::test]
    async fn live_dm_send_accepts_object_extra_and_missing_id() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            SEND,
            json!({"code": 0, "message": "", "data": {
                "mode_info": {"extra": {"id_str": "obj-id"}}
            }}),
        )
        .await;
        let reply = logged_in(&server)
            .await
            .live_send_danmaku(&sample("x"))
            .await
            .expect("send");
        assert_eq!(reply.id_str.as_deref(), Some("obj-id"));
        assert!(!format!("{reply:?}").contains("obj-id"));

        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            SEND,
            json!({"code": 0, "message": "", "data": []}),
        )
        .await;
        let reply = logged_in(&server)
            .await
            .live_send_danmaku(&sample("x"))
            .await
            .expect("no id is still a success");
        assert_eq!(reply.id_str, None);
    }

    #[tokio::test]
    async fn live_dm_send_soft_failure_is_api_code_0() {
        for soft in ["msg repeat", "msg in 1s", "max limit", "k", "你被禁言啦"] {
            let server = MockServer::start().await;
            mount(
                &server,
                "POST",
                SEND,
                json!({"code": 0, "message": soft, "msg": soft, "data": []}),
            )
            .await;
            let err = logged_in(&server)
                .await
                .live_send_danmaku(&sample("x"))
                .await
                .expect_err(soft);
            assert_eq!(api_err(err), (0, soft.to_owned()));
            assert_eq!(requests(&server, SEND).await.len(), 1, "not retried");
        }
    }

    #[tokio::test]
    async fn live_dm_send_maps_error_codes() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            SEND,
            json!({"code": 10031, "message": "您发送弹幕的频率过快"}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .live_send_danmaku(&sample("x"))
            .await
            .expect_err("10031");
        assert_eq!(api_err(err), (10031, "您发送弹幕的频率过快".to_owned()));
        assert_eq!(requests(&server, SEND).await.len(), 1, "not retried");

        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            SEND,
            json!({"code": -101, "message": "账号未登录"}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .live_send_danmaku(&sample("x"))
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            SEND,
            json!({"code": -111, "message": "csrf 校验失败"}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .live_send_danmaku(&sample("x"))
            .await
            .expect_err("-111");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains("test-bili-jct"), "{shown}");

        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            SEND,
            json!({"code": -1, "message": "__GaiaRiskHit__"}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .live_send_danmaku(&sample("x"))
            .await
            .expect_err("gaia");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn live_dm_send_rejects_bad_input_without_request() {
        let server = MockServer::start().await;
        mount(&server, "POST", SEND, json!({"code": 0, "message": ""})).await;
        let client = logged_in(&server).await;
        assert!(matches!(
            client.live_send_danmaku(&sample(" \n")).await,
            Err(Error::Decode { .. })
        ));
        let mut p = sample("x");
        p.room_id = 0;
        assert!(matches!(
            client.live_send_danmaku(&p).await,
            Err(Error::Decode { .. })
        ));
        let err = mock_client(&server)
            .await
            .live_send_danmaku(&sample("x"))
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(requests(&server, SEND).await.is_empty());
    }

    #[test]
    fn live_dm_debug_has_no_text() {
        let shown = format!("{:?}", sample("秘密内容"));
        assert!(!shown.contains("秘密内容"), "{shown}");
        assert!(shown.contains("chars: 4"), "{shown}");
    }

    #[test]
    fn live_dm_soft_failure_judgement() {
        assert_eq!(soft_failure(""), None);
        assert_eq!(soft_failure("  "), None);
        assert_eq!(soft_failure("0"), None);
        assert_eq!(soft_failure("OK"), None);
        assert_eq!(soft_failure(" msg repeat "), Some("msg repeat".to_owned()));
    }

    #[tokio::test]
    async fn live_dm_user_info_is_signed_and_reads_length() {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            INFO,
            json!({"code": 0, "message": "0", "data": {
                "property": {"danmu": {"mode": 1, "color": 16777215, "length": 30, "room_id": 1}}
            }}),
        )
        .await;
        let info = logged_in(&server)
            .await
            .live_dm_user_info(21_452_505)
            .await
            .expect("info");
        assert_eq!(info.max_len, Some(30));
        let reqs = requests(&server, INFO).await;
        assert_eq!(reqs.len(), 1);
        let q = reqs[0].url.query().unwrap_or("");
        for part in [
            "room_id=21452505",
            "from=0",
            "not_mock_enter_effect=1",
            "web_location=444.8",
            "w_rid=",
            "wts=",
        ] {
            assert!(q.contains(part), "{part} in {q}");
        }
    }

    #[tokio::test]
    async fn live_dm_user_info_string_missing_and_zero_length() {
        for (data, want) in [
            (json!({"property": {"danmu": {"length": "40"}}}), Some(40)),
            (json!({"property": {"danmu": {}}}), None),
            (json!({"property": {}}), None),
            (json!({"property": {"danmu": {"length": 0}}}), None),
            (json!({"property": {"danmu": {"length": -5}}}), None),
        ] {
            let server = MockServer::start().await;
            mount(
                &server,
                "GET",
                INFO,
                json!({"code": 0, "message": "0", "data": data}),
            )
            .await;
            let info = logged_in(&server)
                .await
                .live_dm_user_info(1)
                .await
                .expect("info");
            assert_eq!(info.max_len, want, "{data}");
        }
    }

    #[tokio::test]
    async fn live_dm_user_info_logged_out_sends_nothing() {
        let server = MockServer::start().await;
        mount(&server, "GET", INFO, json!({"code": 0, "data": {}})).await;
        let err = mock_client(&server)
            .await
            .live_dm_user_info(1)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(requests(&server, INFO).await.is_empty());
    }
}
