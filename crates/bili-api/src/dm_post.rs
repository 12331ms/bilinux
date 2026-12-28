//! Post one VOD danmaku as the logged-in user: `POST /x/v2/dm/post`, a form
//! POST whose URL carries a WBI signature plus `web_location` (as the web
//! player sends it), `csrf` = cookie `bili_jct`, never retried (a `-352` is
//! an error like any other). Business codes (`36700`–`36718`, `61001` /
//! `61002`, `-102`, `-8`, …) stay [`Error::Api`] with the server message;
//! the gaia risk hit (`message == "__GaiaRiskHit__"`) is
//! [`Error::RiskVerification`]. The message text is never logged.

use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};

/// `web_location` the web player adds to its requests.
const WEB_LOCATION: &str = "1315873";

/// Message the server puts in place of a reason when gaia blocks the post.
const GAIA_RISK_HIT: &str = "__GaiaRiskHit__";

/// Display mode of a posted comment (wire `mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmMode {
    Scroll = 1,
    Bottom = 4,
    Top = 5,
}

impl DmMode {
    pub fn code(self) -> u8 {
        self as u8
    }
}

/// One comment to post on part `cid` of archive `aid`.
#[derive(Clone, Copy)]
pub struct DmPost<'a> {
    pub aid: u64,
    pub cid: u64,
    /// Sent verbatim (not trimmed); empty after trimming is rejected
    /// without a request.
    pub msg: &'a str,
    /// Video position in milliseconds.
    pub progress_ms: u64,
    /// RGB888 (`0xFFFFFF` white); sent in decimal.
    pub color: u32,
    /// 25 standard, 18 small.
    pub fontsize: u8,
    pub mode: DmMode,
    /// Per-page counter (`rnd`), starting at 1 like the web player.
    pub rnd: u64,
}

/// Counts only: the message is user content.
impl std::fmt::Debug for DmPost<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmPost")
            .field("aid", &self.aid)
            .field("cid", &self.cid)
            .field("chars", &self.msg.chars().count())
            .field("progress_ms", &self.progress_ms)
            .field("color", &self.color)
            .field("fontsize", &self.fontsize)
            .field("mode", &self.mode)
            .field("rnd", &self.rnd)
            .finish()
    }
}

/// What a successful post returns.
#[derive(Clone, PartialEq, Eq)]
pub struct DmPostReply {
    /// The new comment's id (`dmid_str`, which exceeds 2^53).
    pub dmid: u64,
    /// `data.visible`; `true` when absent.
    pub visible: bool,
    /// Server-rewritten text (`data.dm_content`); empty when unchanged. The
    /// caller shows it instead of what was typed when non-empty.
    pub dm_content: String,
}

/// No text: `dm_content` is user content.
impl std::fmt::Debug for DmPostReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmPostReply")
            .field("dmid", &self.dmid)
            .field("visible", &self.visible)
            .field("rewritten", &!self.dm_content.is_empty())
            .finish()
    }
}

/// `dmid_str` as `u64`, else the numeric `dmid` (exact: serde_json keeps
/// integers as `u64` / `i64`, never through a float).
fn parse_dmid(data: &Value) -> Option<u64> {
    let from_str = data
        .get("dmid_str")
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<u64>().ok());
    let from_num = || {
        let v = data.get("dmid")?;
        v.as_u64()
            .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
    };
    from_str.or_else(from_num).filter(|&id| id != 0)
}

impl Client {
    /// `POST /x/v2/dm/post` (see the module docs). `aid == 0`, `cid == 0`
    /// or a message that is empty after trimming is [`Error::Decode`]
    /// without a request; no `bili_jct` is [`Error::NotLoggedIn`] without
    /// a request; `code 0` without a `dmid` is [`Error::Decode`].
    pub async fn post_danmaku(&self, post: &DmPost<'_>) -> Result<DmPostReply> {
        const OP: &str = "dm_post";
        if post.aid == 0 || post.cid == 0 {
            return Err(Error::decode(OP, "missing aid or cid"));
        }
        if post.msg.trim().is_empty() {
            return Err(Error::decode(OP, "empty message"));
        }
        let csrf = self.csrf()?;
        let base = format!("{}/x/v2/dm/post", self.config().api_base);
        let url = self
            .signed_url(&base, &[("web_location", WEB_LOCATION.to_owned())])
            .await?;
        let form = [
            ("type", "1".to_owned()),
            ("oid", post.cid.to_string()),
            ("msg", post.msg.to_owned()),
            ("aid", post.aid.to_string()),
            ("progress", post.progress_ms.to_string()),
            ("color", (post.color & 0x00ff_ffff).to_string()),
            ("fontsize", post.fontsize.to_string()),
            ("pool", "0".to_owned()),
            ("mode", post.mode.code().to_string()),
            ("rnd", post.rnd.to_string()),
            ("plat", "1".to_owned()),
            ("checkbox_type", "0".to_owned()),
            ("gaiasource", "main_web".to_owned()),
            ("csrf", csrf),
        ];
        let data = match self.post_form_data(OP, &url, &form, None, None).await {
            Ok(data) => data,
            Err(Error::Api { message, .. }) if message == GAIA_RISK_HIT => {
                return Err(Error::RiskVerification { op: OP });
            }
            Err(e) => {
                tracing::debug!(
                    target: "bili_api",
                    op = OP,
                    cid = post.cid,
                    mode = post.mode.code(),
                    chars = post.msg.chars().count(),
                    "failed"
                );
                return Err(e);
            }
        };
        let dmid = parse_dmid(&data).ok_or_else(|| Error::decode(OP, "missing .data.dmid"))?;
        let reply = DmPostReply {
            dmid,
            visible: data.get("visible").and_then(Value::as_bool).unwrap_or(true),
            dm_content: data
                .get("dm_content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            cid = post.cid,
            mode = post.mode.code(),
            chars = post.msg.chars().count(),
            dmid = reply.dmid,
            visible = reply.visible,
            rewritten = !reply.dm_content.is_empty(),
            "ok"
        );
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const POST: &str = "/x/v2/dm/post";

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

    async fn mount_post(server: &MockServer, body: Value) {
        mount_nav(server).await;
        Mock::given(method("POST"))
            .and(path(POST))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn posts(server: &MockServer) -> Vec<Request> {
        server
            .received_requests()
            .await
            .expect("recorded")
            .into_iter()
            .filter(|r| r.url.path() == POST)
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

    fn sample(msg: &str) -> DmPost<'_> {
        DmPost {
            aid: 1001,
            cid: 2001,
            msg,
            progress_ms: 12_345,
            color: 0x00ff_6699,
            fontsize: 18,
            mode: DmMode::Top,
            rnd: 3,
        }
    }

    #[tokio::test]
    async fn post_is_signed_and_sends_full_form() {
        let server = MockServer::start().await;
        mount_post(
            &server,
            json!({"code": 0, "message": "0", "data": {
                "action": "", "animation": "", "dm_content": "",
                "dmid": 1_234_567_890_123_456_789_u64,
                "dmid_str": "1234567890123456789",
                "visible": true
            }}),
        )
        .await;
        let reply = logged_in(&server)
            .await
            .post_danmaku(&sample("你好 world"))
            .await
            .expect("post");
        // > 2^53: a float round trip would change the last digits.
        assert_eq!(reply.dmid, 1_234_567_890_123_456_789);
        assert!(reply.visible);
        assert!(reply.dm_content.is_empty());

        let reqs = posts(&server).await;
        assert_eq!(reqs.len(), 1);
        let q = reqs[0].url.query().unwrap_or("");
        assert!(q.contains("w_rid="), "{q}");
        assert!(q.contains("wts="), "{q}");
        assert!(q.contains("web_location=1315873"), "{q}");
        assert!(!q.contains("csrf"), "{q}");
        let f = form(&reqs[0]);
        for (k, v) in [
            ("type", "1"),
            ("oid", "2001"),
            ("msg", "你好 world"),
            ("aid", "1001"),
            ("progress", "12345"),
            ("color", "16737945"),
            ("fontsize", "18"),
            ("pool", "0"),
            ("mode", "5"),
            ("rnd", "3"),
            ("plat", "1"),
            ("checkbox_type", "0"),
            ("gaiasource", "main_web"),
            ("csrf", "test-bili-jct"),
        ] {
            assert_eq!(field(&f, k).as_deref(), Some(v), "field {k}");
        }
        assert_eq!(f.len(), 14, "{f:?}");
    }

    #[tokio::test]
    async fn post_keeps_server_rewrite_and_falls_back_to_numeric_dmid() {
        let server = MockServer::start().await;
        mount_post(
            &server,
            json!({"code": 0, "message": "0", "data": {
                "dm_content": "改写后", "dmid": 9_007_199_254_740_993_u64, "visible": false
            }}),
        )
        .await;
        let reply = logged_in(&server)
            .await
            .post_danmaku(&sample("原文"))
            .await
            .expect("post");
        assert_eq!(reply.dmid, 9_007_199_254_740_993);
        assert_eq!(reply.dm_content, "改写后");
        assert!(!reply.visible);
        let shown = format!("{reply:?}");
        assert!(!shown.contains("改写后"), "{shown}");
    }

    #[tokio::test]
    async fn post_without_dmid_is_decode() {
        let server = MockServer::start().await;
        mount_post(&server, json!({"code": 0, "message": "0", "data": {}})).await;
        let err = logged_in(&server)
            .await
            .post_danmaku(&sample("x"))
            .await
            .expect_err("no dmid");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn post_rate_limit_is_api_with_message() {
        let server = MockServer::start().await;
        mount_post(&server, json!({"code": 36703, "message": "发送频率过快"})).await;
        let err = logged_in(&server)
            .await
            .post_danmaku(&sample("x"))
            .await
            .expect_err("36703");
        match err {
            Error::Api { code, message, .. } => {
                assert_eq!(code, 36703);
                assert_eq!(message, "发送频率过快");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(posts(&server).await.len(), 1, "not retried");
    }

    #[tokio::test]
    async fn post_maps_login_and_csrf_errors() {
        let server = MockServer::start().await;
        mount_post(&server, json!({"code": -101, "message": "账号未登录"})).await;
        let err = logged_in(&server)
            .await
            .post_danmaku(&sample("x"))
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        mount_post(&server, json!({"code": -111, "message": "csrf 校验失败"})).await;
        let err = logged_in(&server)
            .await
            .post_danmaku(&sample("x"))
            .await
            .expect_err("-111");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains("test-bili-jct"), "{shown}");
    }

    #[tokio::test]
    async fn post_maps_risk_hits() {
        let server = MockServer::start().await;
        mount_post(&server, json!({"code": -1, "message": "__GaiaRiskHit__"})).await;
        let err = logged_in(&server)
            .await
            .post_danmaku(&sample("x"))
            .await
            .expect_err("gaia");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");

        let server = MockServer::start().await;
        mount_post(
            &server,
            json!({"code": -352, "message": "风控校验失败", "data": {"v_voucher": "voucher"}}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .post_danmaku(&sample("x"))
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
        assert_eq!(posts(&server).await.len(), 1, "not retried");
    }

    #[tokio::test]
    async fn post_rejects_bad_input_without_request() {
        let server = MockServer::start().await;
        mount_post(&server, json!({"code": 0})).await;
        let client = logged_in(&server).await;
        assert!(matches!(
            client.post_danmaku(&sample(" \t")).await,
            Err(Error::Decode { .. })
        ));
        let mut p = sample("x");
        p.cid = 0;
        assert!(matches!(
            client.post_danmaku(&p).await,
            Err(Error::Decode { .. })
        ));
        let err = mock_client(&server)
            .await
            .post_danmaku(&sample("x"))
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(posts(&server).await.is_empty());
    }

    #[test]
    fn post_debug_has_no_text() {
        let shown = format!("{:?}", sample("秘密内容"));
        assert!(!shown.contains("秘密内容"), "{shown}");
        assert!(shown.contains("chars: 4"), "{shown}");
    }
}
