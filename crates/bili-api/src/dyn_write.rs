//! Dynamic writes for the logged-in user: like / unlike a dynamic and
//! repost one with an optional comment. Both are JSON POSTs to
//! `/x/dynamic/feed/*` with `csrf` = cookie `bili_jct` in the URL query,
//! not WBI-signed, never retried. Business codes (e.g. `4126021`, no bound
//! phone) stay [`Error::Api`]; user-facing text is the app's job. Repost
//! text is never logged.

use std::time::{SystemTime, UNIX_EPOCH};

use rand::Rng;
use serde_json::{Value, json};

use crate::client::Client;
use crate::dynamics::{DynAuthor, RichKind, RichNode};
use crate::error::{Error, Result};

/// Body sent when the repost carries no comment, as the web client does.
const DEFAULT_REPOST_TEXT: &str = "转发动态";

/// One node of a repost's `content.contents[]`.
#[derive(Clone, PartialEq, Eq)]
pub enum RepostNode {
    /// `type: 1`, plain text.
    Text(String),
    /// `type: 2`, a real mention: `raw_text` is `@name`, `biz_id` the mid.
    At { mid: i64, name: String },
}

/// Kinds and lengths only: the text is user content.
impl std::fmt::Debug for RepostNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(t) => f.debug_tuple("Text").field(&t.chars().count()).finish(),
            Self::At { mid, .. } => f.debug_struct("At").field("mid", mid).finish(),
        }
    }
}

impl RepostNode {
    fn to_json(&self) -> Value {
        match self {
            Self::Text(t) => json!({"raw_text": t, "type": 1, "biz_id": ""}),
            Self::At { mid, name } => {
                json!({"raw_text": format!("@{name}"), "type": 2, "biz_id": mid.to_string()})
            }
        }
    }

    fn has_content(&self) -> bool {
        match self {
            Self::Text(t) => !t.trim().is_empty(),
            Self::At { .. } => true,
        }
    }
}

/// Repost body: the comment, then — when reposting a repost — the chain
/// `//@previous:their comment`, with `@`s as real mentions (mid kept).
/// `chain` is the reposted entry's author and its own comment nodes.
/// Adjacent text nodes are merged and empty ones dropped; with nothing
/// left the body is the web default 「转发动态」.
pub fn repost_contents(comment: &str, chain: Option<(&DynAuthor, &[RichNode])>) -> Vec<RepostNode> {
    let mut raw = Vec::new();
    if !comment.trim().is_empty() {
        raw.push(RepostNode::Text(comment.to_owned()));
    }
    if let Some((author, nodes)) = chain {
        raw.push(RepostNode::Text("//".into()));
        raw.push(mention(author.mid, &author.name));
        raw.push(RepostNode::Text(":".into()));
        for node in nodes {
            raw.push(match node {
                RichNode::Highlight {
                    kind: RichKind::Mention(mid),
                    text,
                    ..
                } => mention(*mid, text.strip_prefix('@').unwrap_or(text)),
                RichNode::Text(t)
                | RichNode::Emoji { text: t, .. }
                | RichNode::Highlight { text: t, .. } => RepostNode::Text(t.clone()),
            });
        }
    }
    let mut out: Vec<RepostNode> = Vec::with_capacity(raw.len());
    for node in raw {
        match (out.last_mut(), node) {
            (_, RepostNode::Text(t)) if t.is_empty() => {}
            (Some(RepostNode::Text(prev)), RepostNode::Text(t)) => prev.push_str(&t),
            (_, node) => out.push(node),
        }
    }
    if !out.iter().any(RepostNode::has_content) {
        return vec![RepostNode::Text(DEFAULT_REPOST_TEXT.into())];
    }
    out
}

/// A real mention for `mid > 0`, else the plain text `@name`.
fn mention(mid: i64, name: &str) -> RepostNode {
    if mid > 0 {
        RepostNode::At {
            mid,
            name: name.to_owned(),
        }
    } else {
        RepostNode::Text(format!("@{name}"))
    }
}

impl Client {
    /// `POST /x/dynamic/feed/dyn/thumb?csrf=`: like (`like = true`, `up=1`)
    /// or unlike (`up=2`) the dynamic `dyn_id` (its `id_str`). Empty
    /// `dyn_id` is [`Error::Decode`] and no csrf is [`Error::NotLoggedIn`],
    /// both without a request. No idempotent codes are known.
    pub async fn dyn_like(&self, dyn_id: &str, like: bool) -> Result<()> {
        const OP: &str = "dyn_like";
        let dyn_id = dyn_id.trim();
        if dyn_id.is_empty() {
            return Err(Error::decode(OP, "missing dyn_id"));
        }
        let csrf = self.csrf()?;
        let url = self.dyn_write_url("/x/dynamic/feed/dyn/thumb", &csrf);
        let body = json!({"dyn_id_str": dyn_id, "up": if like { 1 } else { 2 }});
        self.post_json_data(OP, &url, &body).await?;
        tracing::debug!(target: "bili_api", op = OP, like, "ok");
        Ok(())
    }

    /// `POST /x/dynamic/feed/create/dyn?csrf=`: repost the dynamic `dyn_id`
    /// with `contents` (see [`repost_contents`]; empty is sent as the
    /// default 「转发动态」). Returns the new dynamic's `dyn_id_str` (empty
    /// when the success answer omits it: the repost exists either way, so
    /// it is not reported as a failure). Empty `dyn_id` is
    /// [`Error::Decode`]; no csrf or no `DedeUserID` (needed for
    /// `upload_id`) is [`Error::NotLoggedIn`]; neither sends a request.
    pub async fn dyn_repost(&self, dyn_id: &str, contents: &[RepostNode]) -> Result<String> {
        const OP: &str = "dyn_repost";
        let dyn_id = dyn_id.trim();
        if dyn_id.is_empty() {
            return Err(Error::decode(OP, "missing dyn_id"));
        }
        let csrf = self.csrf()?;
        let mid = self
            .cookie_value("DedeUserID")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|mid| *mid > 0)
            .ok_or(Error::NotLoggedIn)?;
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let nonce: u32 = rand::thread_rng().gen_range(1000..=9999);
        let nodes: Vec<Value> = if contents.is_empty() {
            vec![RepostNode::Text(DEFAULT_REPOST_TEXT.into()).to_json()]
        } else {
            contents.iter().map(RepostNode::to_json).collect()
        };
        let node_count = nodes.len();
        let body = json!({
            "dyn_req": {
                "content": {"contents": nodes},
                "scene": 4,
                "upload_id": format!("{mid}_{secs}_{nonce}"),
                "meta": {"app_meta": {"from": "create.dynamic.web", "mobi_app": "web"}},
            },
            "web_repost_src": {"dyn_id_str": dyn_id},
        });
        let url = self.dyn_write_url("/x/dynamic/feed/create/dyn", &csrf);
        let data = self.post_json_data(OP, &url, &body).await?;
        let new_id = match data.get("dyn_id_str") {
            Some(Value::String(s)) => s.clone(),
            _ => match data.get("dyn_id") {
                Some(Value::Number(n)) => n.to_string(),
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            },
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            nodes = node_count,
            has_id = !new_id.is_empty(),
            "ok"
        );
        Ok(new_id)
    }

    fn dyn_write_url(&self, path: &str, csrf: &str) -> String {
        let csrf: String = url::form_urlencoded::byte_serialize(csrf.as_bytes()).collect();
        format!("{}{path}?csrf={csrf}", self.config().api_base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const DYN: &str = "1100000000000000001";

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

    async fn mount(server: &MockServer, p: &str, body: Value) {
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

    fn json_body(req: &Request) -> Value {
        assert!(
            req.headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("application/json")),
            "JSON body"
        );
        serde_json::from_slice(&req.body).expect("json body")
    }

    fn query(req: &Request) -> Vec<(String, String)> {
        req.url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn assert_csrf_only(req: &Request) {
        assert_eq!(
            query(req),
            vec![("csrf".to_owned(), "test-bili-jct".to_owned())],
            "csrf in the query, nothing signed"
        );
    }

    fn author(mid: i64, name: &str) -> DynAuthor {
        DynAuthor {
            mid,
            name: name.into(),
            face: String::new(),
            pub_ts: 0,
            pub_time: String::new(),
            pub_action: String::new(),
        }
    }

    fn text(t: &str) -> RepostNode {
        RepostNode::Text(t.into())
    }

    fn at(mid: i64, name: &str) -> RepostNode {
        RepostNode::At {
            mid,
            name: name.into(),
        }
    }

    // ---- dyn_like ----

    #[tokio::test]
    async fn dyn_like_sends_json_body_and_csrf_query() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/dynamic/feed/dyn/thumb"))
            .and(query_param("csrf", "test-bili-jct"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": 0, "message": "0", "ttl": 1})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client = logged_in(&server).await;
        client.dyn_like(DYN, true).await.expect("like");
        let req = only_request(&server).await;
        assert_csrf_only(&req);
        assert_eq!(json_body(&req), json!({"dyn_id_str": DYN, "up": 1}));
    }

    #[tokio::test]
    async fn dyn_unlike_sends_up_2() {
        let server = MockServer::start().await;
        mount(
            &server,
            "/x/dynamic/feed/dyn/thumb",
            json!({"code": 0, "message": "0", "data": {}}),
        )
        .await;
        logged_in(&server)
            .await
            .dyn_like(DYN, false)
            .await
            .expect("unlike");
        let req = only_request(&server).await;
        assert_eq!(json_body(&req)["up"], json!(2));
    }

    #[tokio::test]
    async fn dyn_like_maps_error_codes() {
        for (code, check) in [
            (
                -101,
                (|e: &Error| matches!(e, Error::NotLoggedIn)) as fn(&Error) -> bool,
            ),
            (-111, |e| matches!(e, Error::CsrfInvalid { op: "dyn_like" })),
            (4_100_001, |e| {
                matches!(
                    e,
                    Error::Api {
                        op: "dyn_like",
                        code: 4_100_001,
                        ..
                    }
                )
            }),
        ] {
            let server = MockServer::start().await;
            mount(
                &server,
                "/x/dynamic/feed/dyn/thumb",
                json!({"code": code, "message": "测试错误"}),
            )
            .await;
            let err = logged_in(&server)
                .await
                .dyn_like(DYN, true)
                .await
                .expect_err("error");
            assert!(check(&err), "code {code}: {err:?}");
        }
    }

    #[tokio::test]
    async fn dyn_like_without_csrf_or_id_sends_nothing() {
        let server = MockServer::start().await;
        let anon = mock_client(&server).await;
        let err = anon.dyn_like(DYN, true).await.expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let err = logged_in(&server)
            .await
            .dyn_like("  ", true)
            .await
            .expect_err("no id");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        let reqs = server.received_requests().await.expect("recorded");
        assert!(
            reqs.iter().all(|r| r.method.as_str() != "POST"),
            "no POST sent"
        );
    }

    // ---- dyn_repost ----

    #[tokio::test]
    async fn dyn_repost_sends_dyn_req_and_returns_new_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/dynamic/feed/create/dyn"))
            .and(query_param("csrf", "test-bili-jct"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"dyn_id": 1_100_000_000_000_000_009_u64, "dyn_id_str": "1100000000000000009", "dyn_type": 1}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let contents = [text("附言//"), at(3333, "测试用户"), text(":上一位")];
        let new_id = logged_in(&server)
            .await
            .dyn_repost(DYN, &contents)
            .await
            .expect("repost");
        assert_eq!(new_id, "1100000000000000009");
        let req = only_request(&server).await;
        assert_csrf_only(&req);
        let body = json_body(&req);
        assert_eq!(body["web_repost_src"], json!({"dyn_id_str": DYN}));
        let dyn_req = &body["dyn_req"];
        assert_eq!(dyn_req["scene"], json!(4));
        assert_eq!(
            dyn_req["meta"],
            json!({"app_meta": {"from": "create.dynamic.web", "mobi_app": "web"}})
        );
        assert_eq!(
            dyn_req["content"]["contents"],
            json!([
                {"raw_text": "附言//", "type": 1, "biz_id": ""},
                {"raw_text": "@测试用户", "type": 2, "biz_id": "3333"},
                {"raw_text": ":上一位", "type": 1, "biz_id": ""},
            ])
        );
        let upload_id = dyn_req["upload_id"].as_str().expect("upload_id string");
        let parts: Vec<&str> = upload_id.split('_').collect();
        assert_eq!(parts.len(), 3, "{upload_id}");
        assert_eq!(parts[0], "2222", "mid from DedeUserID");
        let secs: u64 = parts[1].parse().expect("unix seconds");
        assert!(secs > 1_700_000_000, "plausible unix seconds");
        let nonce: u32 = parts[2].parse().expect("nonce");
        assert!((1000..=9999).contains(&nonce), "{nonce}");
    }

    #[tokio::test]
    async fn dyn_repost_empty_contents_sends_default_text() {
        let server = MockServer::start().await;
        mount(
            &server,
            "/x/dynamic/feed/create/dyn",
            json!({"code": 0, "message": "0", "data": {"dyn_id_str": "9"}}),
        )
        .await;
        logged_in(&server)
            .await
            .dyn_repost(DYN, &[])
            .await
            .expect("repost");
        let body = json_body(&only_request(&server).await);
        assert_eq!(
            body["dyn_req"]["content"]["contents"],
            json!([{"raw_text": "转发动态", "type": 1, "biz_id": ""}])
        );
    }

    #[tokio::test]
    async fn dyn_repost_missing_new_id_is_still_success() {
        let server = MockServer::start().await;
        mount(
            &server,
            "/x/dynamic/feed/create/dyn",
            json!({"code": 0, "message": "0"}),
        )
        .await;
        let id = logged_in(&server)
            .await
            .dyn_repost(DYN, &[text("x")])
            .await
            .expect("repost");
        assert_eq!(id, "");
    }

    #[tokio::test]
    async fn dyn_repost_no_phone_is_api_error() {
        let server = MockServer::start().await;
        mount(
            &server,
            "/x/dynamic/feed/create/dyn",
            json!({"code": 4_126_021, "message": "测试错误"}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .dyn_repost(DYN, &[text("x")])
            .await
            .expect_err("no phone");
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "dyn_repost",
                    code: 4_126_021,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn dyn_repost_maps_csrf_and_login_codes() {
        for (code, csrf) in [(-101, false), (-111, true)] {
            let server = MockServer::start().await;
            mount(
                &server,
                "/x/dynamic/feed/create/dyn",
                json!({"code": code, "message": "测试错误"}),
            )
            .await;
            let err = logged_in(&server)
                .await
                .dyn_repost(DYN, &[text("x")])
                .await
                .expect_err("error");
            if csrf {
                assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
            } else {
                assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
            }
        }
    }

    #[tokio::test]
    async fn dyn_repost_without_login_sends_nothing() {
        let server = MockServer::start().await;
        let anon = mock_client(&server).await;
        let err = anon.dyn_repost(DYN, &[]).await.expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        // csrf present but no DedeUserID: upload_id cannot be built.
        anon.insert_cookie("bili_jct", "test-bili-jct");
        let err = anon.dyn_repost(DYN, &[]).await.expect_err("no mid");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let err = logged_in(&server)
            .await
            .dyn_repost("", &[])
            .await
            .expect_err("no id");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        let reqs = server.received_requests().await.expect("recorded");
        assert!(
            reqs.iter().all(|r| r.method.as_str() != "POST"),
            "no POST sent"
        );
    }

    // ---- repost_contents ----

    #[test]
    fn repost_contents_empty_comment_is_default_text() {
        assert_eq!(repost_contents("", None), vec![text("转发动态")]);
        assert_eq!(repost_contents("  \n ", None), vec![text("转发动态")]);
    }

    #[test]
    fn repost_contents_plain_comment_is_verbatim() {
        assert_eq!(
            repost_contents(" 说得好  呀 ", None),
            vec![text(" 说得好  呀 ")]
        );
    }

    #[test]
    fn repost_contents_appends_chain() {
        let prev = author(3333, "上一位");
        let nodes = [
            RichNode::Text("他的附言 ".into()),
            RichNode::Emoji {
                text: "[doge]".into(),
                url: String::new(),
                anim_url: None,
                large: false,
            },
            RichNode::Highlight {
                kind: RichKind::Topic,
                text: "#话题#".into(),
                orig: "#话题#".into(),
                target: None,
            },
        ];
        assert_eq!(
            repost_contents("我的附言", Some((&prev, &nodes))),
            vec![
                text("我的附言//"),
                at(3333, "上一位"),
                text(":他的附言 [doge]#话题#"),
            ]
        );
    }

    #[test]
    fn repost_contents_keeps_nested_mention_mid() {
        let prev = author(3333, "上一位");
        let nodes = [
            RichNode::Text("转给 ".into()),
            RichNode::Highlight {
                kind: RichKind::Mention(4444),
                text: "@更早的人".into(),
                orig: "@更早的人".into(),
                target: None,
            },
            RichNode::Text(" 看".into()),
        ];
        assert_eq!(
            repost_contents("", Some((&prev, &nodes))),
            vec![
                text("//"),
                at(3333, "上一位"),
                text(":转给 "),
                at(4444, "更早的人"),
                text(" 看"),
            ]
        );
    }

    #[test]
    fn repost_contents_zero_mid_falls_back_to_text() {
        let prev = author(0, "无名");
        let nodes = [RichNode::Highlight {
            kind: RichKind::Mention(0),
            text: "@某人".into(),
            orig: "@某人".into(),
            target: None,
        }];
        assert_eq!(
            repost_contents("嗯", Some((&prev, &nodes))),
            vec![text("嗯//@无名:@某人")]
        );
    }

    #[test]
    fn repost_contents_blank_comment_with_chain_has_no_default() {
        let prev = author(3333, "上一位");
        let out = repost_contents("   ", Some((&prev, &[])));
        assert_eq!(out, vec![text("//"), at(3333, "上一位"), text(":")]);
        assert!(!out.contains(&text("转发动态")));
    }

    #[test]
    fn repost_contents_drops_empty_and_merges_adjacent_text() {
        let prev = author(3333, "上一位");
        let nodes = [
            RichNode::Text(String::new()),
            RichNode::Text("a".into()),
            RichNode::Text("b".into()),
        ];
        assert_eq!(
            repost_contents("", Some((&prev, &nodes))),
            vec![text("//"), at(3333, "上一位"), text(":ab")]
        );
    }

    #[test]
    fn repost_node_debug_hides_text() {
        let dbg = format!("{:?}", [text("秘密附言"), at(3333, "名字")]);
        assert!(!dbg.contains("秘密") && !dbg.contains("名字"), "{dbg}");
    }
}
