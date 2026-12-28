//! Comment writes for the logged-in user: like / dislike a comment, post a
//! root comment or a reply, delete one's own comment. All are form POSTs to
//! `/x/v2/reply/*` keyed by the same [`ReplyTarget`] (`type` + `oid`) as the
//! read endpoints, not WBI-signed, with `csrf` = cookie `bili_jct`, never
//! retried. Business codes stay [`Error::Api`]; only `12022` (already
//! deleted) on delete is idempotent success. Comment text is never logged.
//! Images go up first ([`Client::upload_bfs`]) and ride along as `pictures`.

use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::reply::{Reply, ReplyTarget, i64_field, parse_reply};
use crate::upload::UploadedPic;

/// Content and position of a new comment. `root` / `parent` are both 0 for
/// a root comment; replying to root comment R sends `root = parent = R`;
/// replying to child N of R sends `root = R`, `parent = N`. The web
/// 「回复 @名字 :」 prefix for the latter is the caller's to add (and is not
/// a mention). `at` are the users picked for `@名字` in the message (name
/// without `@` → mid, deduplicated by the caller); sent as
/// `at_name_to_mid` when non-empty. `pictures` are images uploaded with
/// [`Client::upload_bfs`], in display order; sent as `pictures` when
/// non-empty (the message may then be empty). `sync_to_dynamic` sends
/// `sync_to_dynamic=1` when `true` and is omitted when `false`.
#[derive(Clone, Copy)]
pub struct ReplyDraft<'a> {
    pub message: &'a str,
    pub root: u64,
    pub parent: u64,
    pub at: &'a [(String, i64)],
    pub pictures: &'a [UploadedPic],
    pub sync_to_dynamic: bool,
}

/// Counts and flags only: the message and the mentioned names are comment content.
impl std::fmt::Debug for ReplyDraft<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplyDraft")
            .field("chars", &self.message.chars().count())
            .field("root", &self.root)
            .field("parent", &self.parent)
            .field("at", &self.at.len())
            .field("pictures", &self.pictures.len())
            .field("sync_to_dynamic", &self.sync_to_dynamic)
            .finish()
    }
}

/// `at_name_to_mid` value: a JSON object `{"名字":mid}` with integer mids
/// (never through a float: uids can have 16 digits).
fn at_name_to_mid(at: &[(String, i64)]) -> String {
    let map: serde_json::Map<String, Value> = at
        .iter()
        .map(|(name, mid)| (name.clone(), Value::from(*mid)))
        .collect();
    Value::Object(map).to_string()
}

/// `pictures` value: a JSON array string of `{img_src, img_width,
/// img_height, img_size}`, the upload answers renamed; `img_size` stays
/// fractional.
fn pictures_json(pictures: &[UploadedPic]) -> String {
    let list: Vec<Value> = pictures
        .iter()
        .map(|p| {
            serde_json::json!({
                "img_src": p.url,
                "img_width": p.width,
                "img_height": p.height,
                "img_size": p.size_kb,
            })
        })
        .collect();
    Value::Array(list).to_string()
}

/// Result of [`Client::reply_add`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    pub rpid: i64,
    /// `data.reply` parsed like a list item; `None` when the server sent
    /// none (do not insert anything then).
    pub reply: Option<Reply>,
}

impl Client {
    /// The logged-in user's mid (cookie `DedeUserID`, with `SESSDATA`
    /// present); `None` when logged out or the value is not a positive
    /// number. No request.
    pub fn viewer_mid(&self) -> Option<i64> {
        if !self.has_cookie("SESSDATA") {
            return None;
        }
        self.cookie_value("DedeUserID")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|mid| *mid > 0)
    }

    /// Like (`on = true`) or clear the like of comment `rpid`. Liking also
    /// clears a dislike on the server.
    pub async fn reply_like(&self, target: ReplyTarget, rpid: i64, on: bool) -> Result<()> {
        self.reply_vote("reply_like", "action", target, rpid, on)
            .await
    }

    /// Dislike (`on = true`) or clear the dislike of comment `rpid`.
    /// Disliking also clears a like on the server.
    pub async fn reply_dislike(&self, target: ReplyTarget, rpid: i64, on: bool) -> Result<()> {
        self.reply_vote("reply_dislike", "hate", target, rpid, on)
            .await
    }

    async fn reply_vote(
        &self,
        op: &'static str,
        endpoint: &str,
        target: ReplyTarget,
        rpid: i64,
        on: bool,
    ) -> Result<()> {
        check_ids(op, target, rpid)?;
        let csrf = self.csrf()?;
        let url = format!("{}/x/v2/reply/{endpoint}", self.config().api_base);
        let form = [
            ("type", target.kind.to_string()),
            ("oid", target.oid.to_string()),
            ("rpid", rpid.to_string()),
            ("action", u8::from(on).to_string()),
            ("csrf", csrf),
        ];
        self.post_form_with(op, &url, &form, None, None).await?;
        tracing::debug!(
            target: "bili_api",
            op,
            kind = target.kind,
            oid = target.oid,
            rpid,
            on,
            "ok"
        );
        Ok(())
    }

    /// Post a root comment or a reply (see [`ReplyDraft`]). The message is
    /// sent verbatim; empty after trimming with no pictures is
    /// [`Error::Decode`] without a request. `root` / `parent` are only sent
    /// when non-zero.
    pub async fn reply_add(&self, target: ReplyTarget, draft: ReplyDraft<'_>) -> Result<Posted> {
        const OP: &str = "reply_add";
        if target.oid == 0 {
            return Err(Error::decode(OP, "missing oid"));
        }
        if draft.message.trim().is_empty() && draft.pictures.is_empty() {
            return Err(Error::decode(OP, "empty message"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/v2/reply/add", self.config().api_base);
        let mut form = vec![
            ("type", target.kind.to_string()),
            ("oid", target.oid.to_string()),
            ("message", draft.message.to_owned()),
            ("plat", "1".to_owned()),
        ];
        if draft.root != 0 {
            form.push(("root", draft.root.to_string()));
        }
        if draft.parent != 0 {
            form.push(("parent", draft.parent.to_string()));
        }
        if !draft.at.is_empty() {
            form.push(("at_name_to_mid", at_name_to_mid(draft.at)));
        }
        if !draft.pictures.is_empty() {
            form.push(("pictures", pictures_json(draft.pictures)));
        }
        if draft.sync_to_dynamic {
            form.push(("sync_to_dynamic", "1".to_owned()));
        }
        form.push(("csrf", csrf));
        let data = self.post_form_data(OP, &url, &form, None, None).await?;
        let posted = parse_posted(&data);
        tracing::debug!(
            target: "bili_api",
            op = OP,
            kind = target.kind,
            oid = target.oid,
            root = draft.root,
            parent = draft.parent,
            chars = draft.message.chars().count(),
            at = draft.at.len(),
            pictures = draft.pictures.len(),
            sync_to_dynamic = draft.sync_to_dynamic,
            rpid = posted.rpid,
            has_reply = posted.reply.is_some(),
            "ok"
        );
        Ok(posted)
    }

    /// Delete comment `rpid` (one's own). `12022` (already deleted) is
    /// success.
    pub async fn reply_del(&self, target: ReplyTarget, rpid: i64) -> Result<()> {
        const OP: &str = "reply_del";
        check_ids(OP, target, rpid)?;
        let csrf = self.csrf()?;
        let url = format!("{}/x/v2/reply/del", self.config().api_base);
        let form = [
            ("type", target.kind.to_string()),
            ("oid", target.oid.to_string()),
            ("rpid", rpid.to_string()),
            ("csrf", csrf),
        ];
        match self.post_form_with(OP, &url, &form, None, None).await {
            Ok(()) => {}
            Err(Error::Api { code: 12022, .. }) => {
                tracing::debug!(
                    target: "bili_api",
                    op = OP,
                    rpid,
                    code = 12022,
                    "already deleted; treated as success"
                );
            }
            Err(e) => return Err(e),
        }
        tracing::debug!(
            target: "bili_api",
            op = OP,
            kind = target.kind,
            oid = target.oid,
            rpid,
            "ok"
        );
        Ok(())
    }
}

fn check_ids(op: &'static str, target: ReplyTarget, rpid: i64) -> Result<()> {
    if target.oid == 0 {
        return Err(Error::decode(op, "missing oid"));
    }
    if rpid <= 0 {
        return Err(Error::decode(op, "invalid rpid"));
    }
    Ok(())
}

/// `data` of `reply/add`: `reply` (null / missing / no rpid → `None`) and
/// `rpid` (int, else `rpid_str`, else the reply's).
fn parse_posted(data: &Value) -> Posted {
    let reply = data
        .get("reply")
        .filter(|v| v.is_object())
        .and_then(|v| parse_reply(v, false));
    let rpid = [i64_field(data, "rpid"), i64_field(data, "rpid_str")]
        .into_iter()
        .find(|id| *id > 0)
        .or_else(|| reply.as_ref().map(|r| r.rpid))
        .unwrap_or(0);
    Posted { rpid, reply }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const TARGET: ReplyTarget = ReplyTarget {
        oid: 900_001,
        kind: 1,
    };

    fn ok(data: Value) -> Value {
        json!({"code": 0, "message": "0", "ttl": 1, "data": data})
    }

    fn err_body(code: i64) -> Value {
        json!({"code": code, "message": "测试错误", "ttl": 1})
    }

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

    async fn mount_post(server: &MockServer, p: &str, body: Value) {
        Mock::given(method("POST"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn only_request(server: &MockServer) -> Request {
        let mut reqs = server.received_requests().await.expect("recorded");
        assert_eq!(reqs.len(), 1, "exactly one request");
        reqs.remove(0)
    }

    /// Form pairs, after checking the request is unsigned.
    fn form(req: &Request) -> Vec<(String, String)> {
        let q = req.url.query().unwrap_or("");
        assert!(
            !q.contains("w_rid=") && !q.contains("wts="),
            "must not be WBI-signed"
        );
        url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn field(form: &[(String, String)], key: &str) -> Option<String> {
        form.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn reply_value(rpid: i64, root: u64, parent: u64, message: &str) -> Value {
        json!({
            "rpid": rpid, "rpid_str": rpid.to_string(),
            "oid": 900_001, "type": 1, "mid": 2222,
            "root": root, "parent": parent, "dialog": 0,
            "like": 0, "action": 0, "ctime": 1_762_400_000, "rcount": 0,
            "member": {"mid": "2222", "uname": "测试我", "avatar": "http://i0.hdslb.com/bfs/face/fixture-me.jpg",
                       "level_info": {"current_level": 4}},
            "content": {
                "message": message,
                "emote": {"[doge]": {"url": "http://i0.hdslb.com/bfs/emote/fixture-doge.png", "meta": {"size": 1}}}
            },
            "replies": null
        })
    }

    #[tokio::test]
    async fn like_and_dislike_post_forms() {
        for (call, p) in [(0, "/x/v2/reply/action"), (1, "/x/v2/reply/hate")] {
            for on in [true, false] {
                let server = MockServer::start().await;
                mount_post(&server, p, err_body(0)).await;
                let client = logged_in(&server).await;
                let res = if call == 0 {
                    client.reply_like(TARGET, 5001, on).await
                } else {
                    client.reply_dislike(TARGET, 5001, on).await
                };
                res.expect("vote");
                let f = form(&only_request(&server).await);
                assert_eq!(field(&f, "type").as_deref(), Some("1"));
                assert_eq!(field(&f, "oid").as_deref(), Some("900001"));
                assert_eq!(field(&f, "rpid").as_deref(), Some("5001"));
                assert_eq!(
                    field(&f, "action").as_deref(),
                    Some(if on { "1" } else { "0" })
                );
                assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));
            }
        }
    }

    #[tokio::test]
    async fn add_root_comment_omits_root_and_parent() {
        let server = MockServer::start().await;
        mount_post(
            &server,
            "/x/v2/reply/add",
            ok(json!({
                "success_toast": "发送成功",
                "need_captcha": false,
                "rpid": 7001, "rpid_str": "7001",
                "root": 0, "parent": 0, "dialog": 0,
                "reply": reply_value(7001, 0, 0, "两行\n文字[doge]")
            })),
        )
        .await;
        let posted = logged_in(&server)
            .await
            .reply_add(
                TARGET,
                ReplyDraft {
                    message: "两行\n文字[doge]",
                    root: 0,
                    parent: 0,
                    at: &[],
                    pictures: &[],
                    sync_to_dynamic: false,
                },
            )
            .await
            .expect("add");
        assert_eq!(posted.rpid, 7001);
        let reply = posted.reply.expect("reply");
        assert_eq!(reply.rpid, 7001);
        assert_eq!(reply.author.mid, 2222);
        assert_eq!(reply.text, "两行\n文字[doge]");
        assert!(reply.preview.is_empty());
        assert!(matches!(
            reply.spans.last(),
            Some(crate::reply::ReplySpan::Emote { .. })
        ));

        let f = form(&only_request(&server).await);
        assert_eq!(field(&f, "type").as_deref(), Some("1"));
        assert_eq!(field(&f, "oid").as_deref(), Some("900001"));
        assert_eq!(field(&f, "message").as_deref(), Some("两行\n文字[doge]"));
        assert_eq!(field(&f, "plat").as_deref(), Some("1"));
        assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));
        assert!(field(&f, "root").is_none(), "root 0 must not be sent");
        assert!(field(&f, "parent").is_none(), "parent 0 must not be sent");
    }

    #[tokio::test]
    async fn add_reply_sends_root_and_parent() {
        let server = MockServer::start().await;
        mount_post(
            &server,
            "/x/v2/reply/add",
            ok(json!({
                "rpid": 0, "rpid_str": "7002",
                "reply": reply_value(7002, 2001, 3001, "回复 @测试路人甲 :好")
            })),
        )
        .await;
        let posted = logged_in(&server)
            .await
            .reply_add(
                TARGET,
                ReplyDraft {
                    message: "回复 @测试路人甲 :好",
                    root: 2001,
                    parent: 3001,
                    at: &[],
                    pictures: &[],
                    sync_to_dynamic: false,
                },
            )
            .await
            .expect("add");
        assert_eq!(posted.rpid, 7002, "falls back to rpid_str");
        let reply = posted.reply.expect("reply");
        assert_eq!((reply.root, reply.parent), (2001, 3001));
        let f = form(&only_request(&server).await);
        assert_eq!(field(&f, "root").as_deref(), Some("2001"));
        assert_eq!(field(&f, "parent").as_deref(), Some("3001"));
        assert!(
            field(&f, "at_name_to_mid").is_none(),
            "no mentions: field omitted"
        );
        assert!(
            field(&f, "pictures").is_none(),
            "no pictures: field omitted"
        );
    }

    fn pic(n: u32, size_kb: f64) -> UploadedPic {
        UploadedPic {
            url: format!("http://i0.hdslb.com/bfs/new_dyn/fixture-{n}.png"),
            width: 640 + n,
            height: 480,
            size_kb,
        }
    }

    #[tokio::test]
    async fn add_sends_pictures_as_json_array() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/v2/reply/add", ok(json!({"rpid": 7006}))).await;
        let pictures = [pic(1, 6.261), pic(2, 120.0)];
        logged_in(&server)
            .await
            .reply_add(
                TARGET,
                ReplyDraft {
                    message: "带图",
                    root: 0,
                    parent: 0,
                    at: &[],
                    pictures: &pictures,
                    sync_to_dynamic: false,
                },
            )
            .await
            .expect("add");
        let f = form(&only_request(&server).await);
        let raw = field(&f, "pictures").expect("pictures");
        assert!(raw.contains("6.261"), "fractional size kept: {raw}");
        let parsed: Value = serde_json::from_str(&raw).expect("json");
        assert_eq!(
            parsed,
            json!([
                {"img_src": "http://i0.hdslb.com/bfs/new_dyn/fixture-1.png",
                 "img_width": 641, "img_height": 480, "img_size": 6.261},
                {"img_src": "http://i0.hdslb.com/bfs/new_dyn/fixture-2.png",
                 "img_width": 642, "img_height": 480, "img_size": 120.0}
            ])
        );
        assert_eq!(field(&f, "message").as_deref(), Some("带图"));
    }

    #[tokio::test]
    async fn add_pictures_only_is_allowed() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/v2/reply/add", ok(json!({"rpid": 7007}))).await;
        let pictures = [pic(1, 1.5)];
        let posted = logged_in(&server)
            .await
            .reply_add(
                TARGET,
                ReplyDraft {
                    message: "",
                    root: 0,
                    parent: 0,
                    at: &[],
                    pictures: &pictures,
                    sync_to_dynamic: false,
                },
            )
            .await
            .expect("pictures only");
        assert_eq!(posted.rpid, 7007);
        let f = form(&only_request(&server).await);
        assert_eq!(field(&f, "message").as_deref(), Some(""));
        assert!(field(&f, "pictures").is_some());
    }

    #[tokio::test]
    async fn add_sends_mentions_as_json_object() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/v2/reply/add", ok(json!({"rpid": 7005}))).await;
        let at = [
            ("测试关注甲".to_owned(), 1000),
            ("测试 \"引号\"".to_owned(), 3_546_589_855_484_501),
        ];
        logged_in(&server)
            .await
            .reply_add(
                TARGET,
                ReplyDraft {
                    message: "@测试关注甲 @测试 \"引号\" 你好",
                    root: 0,
                    parent: 0,
                    at: &at,
                    pictures: &[],
                    sync_to_dynamic: false,
                },
            )
            .await
            .expect("add");
        let f = form(&only_request(&server).await);
        let raw = field(&f, "at_name_to_mid").expect("at_name_to_mid");
        assert!(raw.contains("3546589855484501"), "integer, no float: {raw}");
        assert!(!raw.contains('@'), "names without @: {raw}");
        let parsed: Value = serde_json::from_str(&raw).expect("json");
        assert_eq!(
            parsed,
            json!({"测试关注甲": 1000, "测试 \"引号\"": 3_546_589_855_484_501_i64})
        );
        assert_eq!(
            at_name_to_mid(&[("甲".to_owned(), 1)]),
            r#"{"甲":1}"#,
            "compact object string"
        );
    }

    #[tokio::test]
    async fn add_sync_to_dynamic_sends_flag_only_when_true() {
        for sync in [true, false] {
            let server = MockServer::start().await;
            mount_post(&server, "/x/v2/reply/add", ok(json!({"rpid": 7008}))).await;
            logged_in(&server)
                .await
                .reply_add(
                    TARGET,
                    ReplyDraft {
                        message: "同步测试",
                        root: 0,
                        parent: 0,
                        at: &[],
                        pictures: &[],
                        sync_to_dynamic: sync,
                    },
                )
                .await
                .expect("add");
            let f = form(&only_request(&server).await);
            if sync {
                assert_eq!(field(&f, "sync_to_dynamic").as_deref(), Some("1"));
            } else {
                assert!(
                    field(&f, "sync_to_dynamic").is_none(),
                    "sync_to_dynamic must be omitted when false"
                );
            }
        }
    }

    #[test]
    fn draft_debug_has_counts_only() {
        let at = [("测试关注甲".to_owned(), 1000)];
        let pictures = [pic(1, 2.5)];
        let draft = ReplyDraft {
            message: "秘密正文",
            root: 1,
            parent: 2,
            at: &at,
            pictures: &pictures,
            sync_to_dynamic: true,
        };
        let text = format!("{draft:?}");
        assert!(
            !text.contains("秘密")
                && !text.contains("测试")
                && !text.contains("1000")
                && !text.contains("hdslb.com")
                && !text.contains("fixture-1")
        );
        assert!(text.contains("at: 1"), "{text}");
        assert!(text.contains("pictures: 1"), "{text}");
        assert!(text.contains("sync_to_dynamic: true"), "{text}");
    }

    #[tokio::test]
    async fn add_null_reply_is_none() {
        let server = MockServer::start().await;
        mount_post(
            &server,
            "/x/v2/reply/add",
            ok(json!({"rpid": 7003, "reply": null})),
        )
        .await;
        let posted = logged_in(&server)
            .await
            .reply_add(
                TARGET,
                ReplyDraft {
                    message: "x",
                    root: 0,
                    parent: 0,
                    at: &[],
                    pictures: &[],
                    sync_to_dynamic: false,
                },
            )
            .await
            .expect("add");
        assert_eq!(
            posted,
            Posted {
                rpid: 7003,
                reply: None
            }
        );
        assert_eq!(
            parse_posted(&Value::Null),
            Posted {
                rpid: 0,
                reply: None
            }
        );
        // Missing data.rpid: the reply's own rpid.
        let only_reply = json!({"reply": reply_value(7004, 0, 0, "y")});
        assert_eq!(parse_posted(&only_reply).rpid, 7004);
    }

    #[tokio::test]
    async fn add_business_codes_stay_api() {
        for code in [12015, 12025, 12002, 12052, 12051] {
            let server = MockServer::start().await;
            mount_post(&server, "/x/v2/reply/add", err_body(code)).await;
            let err = logged_in(&server)
                .await
                .reply_add(
                    TARGET,
                    ReplyDraft {
                        message: "x",
                        root: 0,
                        parent: 0,
                        at: &[],
                        pictures: &[],
                        sync_to_dynamic: false,
                    },
                )
                .await
                .expect_err("business code");
            assert!(
                matches!(err, Error::Api { code: c, .. } if c == code),
                "{code}: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn stale_csrf_is_csrf_invalid() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/v2/reply/action", err_body(-111)).await;
        let err = logged_in(&server)
            .await
            .reply_like(TARGET, 5001, true)
            .await
            .expect_err("-111");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn del_posts_form_and_12022_is_ok() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/v2/reply/del", err_body(0)).await;
        logged_in(&server)
            .await
            .reply_del(TARGET, 7001)
            .await
            .expect("del");
        let f = form(&only_request(&server).await);
        assert_eq!(field(&f, "type").as_deref(), Some("1"));
        assert_eq!(field(&f, "oid").as_deref(), Some("900001"));
        assert_eq!(field(&f, "rpid").as_deref(), Some("7001"));
        assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));

        let server = MockServer::start().await;
        mount_post(&server, "/x/v2/reply/del", err_body(12022)).await;
        mount_post(&server, "/x/v2/reply/action", err_body(12022)).await;
        let client = logged_in(&server).await;
        client
            .reply_del(TARGET, 7001)
            .await
            .expect("already deleted");
        let err = client
            .reply_like(TARGET, 7001, true)
            .await
            .expect_err("12022 on like");
        assert!(matches!(err, Error::Api { code: 12022, .. }), "{err:?}");

        let server = MockServer::start().await;
        mount_post(&server, "/x/v2/reply/del", err_body(-403)).await;
        let err = logged_in(&server)
            .await
            .reply_del(TARGET, 7001)
            .await
            .expect_err("-403");
        assert!(matches!(err, Error::Api { code: -403, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn writes_without_csrf_or_ids_send_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(0)))
            .expect(0)
            .mount(&server)
            .await;
        let draft = ReplyDraft {
            message: "x",
            root: 0,
            parent: 0,
            at: &[],
            pictures: &[],
            sync_to_dynamic: false,
        };
        let client = mock_client(&server).await;
        let errs = [
            client.reply_like(TARGET, 1, true).await.expect_err("like"),
            client
                .reply_dislike(TARGET, 1, true)
                .await
                .expect_err("hate"),
            client.reply_add(TARGET, draft).await.expect_err("add"),
            client.reply_del(TARGET, 1).await.expect_err("del"),
        ];
        for err in errs {
            assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        }

        let client = logged_in(&server).await;
        let blank = ReplyDraft {
            message: " \n ",
            ..draft
        };
        let no_oid = ReplyTarget { oid: 0, kind: 1 };
        let errs = [
            client.reply_add(TARGET, blank).await.expect_err("blank"),
            client.reply_add(no_oid, draft).await.expect_err("no oid"),
            client
                .reply_like(TARGET, 0, true)
                .await
                .expect_err("rpid 0"),
            client.reply_del(TARGET, -1).await.expect_err("rpid < 0"),
        ];
        for err in errs {
            assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        }
        assert!(server.received_requests().await.expect("rec").is_empty());
    }

    #[tokio::test]
    async fn viewer_mid_needs_a_session() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;
        assert_eq!(client.viewer_mid(), None);
        let client = logged_in(&server).await;
        assert_eq!(client.viewer_mid(), Some(2222));

        let client = mock_client(&server).await;
        client.insert_cookie("SESSDATA", "test-sessdata");
        client.insert_cookie("DedeUserID", "not-a-mid");
        assert_eq!(client.viewer_mid(), None);
        client.insert_cookie("DedeUserID", "0");
        assert_eq!(client.viewer_mid(), None);

        let client = mock_client(&server).await;
        client.insert_cookie("DedeUserID", "2222");
        assert_eq!(client.viewer_mid(), None, "no SESSDATA");
    }
}
