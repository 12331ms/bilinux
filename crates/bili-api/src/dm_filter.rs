//! The logged-in user's cloud danmaku block list (`/x/dm/filter/user*`).
//! None of these endpoints are WBI-signed. Writes read `bili_jct` from the
//! cookie jar as `csrf` and are never retried. Rule contents (keywords,
//! sender hashes) are never logged; only `op`, counts and ids.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};

/// Rule `type` on the wire: 0 keyword, 1 regex, 2 user (sender `midHash`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DmFilterKind {
    Keyword,
    Regex,
    User,
}

impl DmFilterKind {
    pub fn code(self) -> i64 {
        match self {
            DmFilterKind::Keyword => 0,
            DmFilterKind::Regex => 1,
            DmFilterKind::User => 2,
        }
    }

    pub fn from_code(code: i64) -> Option<Self> {
        match code {
            0 => Some(DmFilterKind::Keyword),
            1 => Some(DmFilterKind::Regex),
            2 => Some(DmFilterKind::User),
            _ => None,
        }
    }
}

/// One cloud rule. `filter` is stored as the web player stores it (a regex
/// may be `/body/flags` or a bare pattern; a user rule is the `midHash`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmFilterRule {
    pub id: i64,
    pub kind: DmFilterKind,
    pub filter: String,
}

#[derive(Deserialize, Default)]
struct ListRaw {
    #[serde(default)]
    rule: Option<Vec<Value>>,
}

fn rule_from_value(v: &Value) -> Option<DmFilterRule> {
    let id = value_i64(v.get("id")?)?;
    let kind = DmFilterKind::from_code(value_i64(v.get("type")?)?)?;
    let filter = v.get("filter")?.as_str()?.to_owned();
    if filter.is_empty() {
        return None;
    }
    Some(DmFilterRule { id, kind, filter })
}

fn value_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

impl Client {
    /// `GET /x/dm/filter/user`: the cloud rule list. No session cookie →
    /// [`Error::NotLoggedIn`] without a request. Entries with an unknown
    /// `type`, an empty `filter` or a missing id are dropped (counted).
    pub async fn dm_filter_list(&self) -> Result<Vec<DmFilterRule>> {
        const OP: &str = "dm_filter_list";
        if self.cookie_value("SESSDATA").is_none() {
            return Err(Error::NotLoggedIn);
        }
        let url = format!("{}/x/dm/filter/user", self.config().api_base);
        let data: Option<ListRaw> = self.get_envelope(OP, &url).await?;
        let raw = data.unwrap_or_default().rule.unwrap_or_default();
        let total = raw.len();
        let rules: Vec<DmFilterRule> = raw.iter().filter_map(rule_from_value).collect();
        tracing::debug!(
            target: "bili_api",
            op = OP,
            n = rules.len(),
            dropped = total - rules.len(),
            "ok"
        );
        Ok(rules)
    }

    /// `POST /x/dm/filter/user/add` (`type`, `filter`, `csrf`). Returns the
    /// new rule's cloud id (`0` when the reply carries none). An empty
    /// `filter` is [`Error::Decode`] without a request.
    pub async fn dm_filter_add(&self, kind: DmFilterKind, filter: &str) -> Result<i64> {
        const OP: &str = "dm_filter_add";
        if filter.is_empty() {
            return Err(Error::decode(OP, "empty filter"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/dm/filter/user/add", self.config().api_base);
        let form = [
            ("type", kind.code().to_string()),
            ("filter", filter.to_owned()),
            ("csrf", csrf),
        ];
        let data = self.post_form_data(OP, &url, &form, None, None).await?;
        let id = data.get("id").and_then(value_i64).unwrap_or(0).max(0);
        tracing::debug!(target: "bili_api", op = OP, kind = kind.code(), id, "ok");
        Ok(id)
    }

    /// `POST /x/dm/filter/user/del` (`ids`, `csrf`) for one cloud id.
    /// `id <= 0` (never uploaded) is [`Error::Decode`] without a request.
    pub async fn dm_filter_del(&self, id: i64) -> Result<()> {
        const OP: &str = "dm_filter_del";
        if id <= 0 {
            return Err(Error::decode(OP, "missing id"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/dm/filter/user/del", self.config().api_base);
        let form = [("ids", id.to_string()), ("csrf", csrf)];
        self.post_form_data(OP, &url, &form, None, None).await?;
        tracing::debug!(target: "bili_api", op = OP, id, "ok");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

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

    async fn mount(server: &MockServer, m: &str, p: &str, body: Value) {
        Mock::given(method(m))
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

    fn form(req: &Request) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn field(form: &[(String, String)], key: &str) -> Option<String> {
        form.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn assert_unsigned(req: &Request) {
        let q = req.url.query().unwrap_or("");
        assert!(!q.contains("w_rid=") && !q.contains("wts="));
    }

    #[tokio::test]
    async fn list_parses_rules_and_drops_bad_entries() {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            "/x/dm/filter/user",
            json!({"code": 0, "message": "0", "data": {
                "rule": [
                    {"id": 11, "type": 0, "filter": "abc", "mid": 2222},
                    {"id": "12", "type": 1, "filter": "/a+b/i"},
                    {"id": 13, "type": 2, "filter": "d2b24dbe"},
                    {"id": 14, "type": 9, "filter": "x"},
                    {"id": 15, "type": 0, "filter": ""},
                    {"type": 0, "filter": "no-id"}
                ],
                "toast": "", "valid": true, "ver": 3
            }}),
        )
        .await;
        let rules = logged_in(&server)
            .await
            .dm_filter_list()
            .await
            .expect("list");
        assert_eq!(
            rules,
            [
                DmFilterRule {
                    id: 11,
                    kind: DmFilterKind::Keyword,
                    filter: "abc".into()
                },
                DmFilterRule {
                    id: 12,
                    kind: DmFilterKind::Regex,
                    filter: "/a+b/i".into()
                },
                DmFilterRule {
                    id: 13,
                    kind: DmFilterKind::User,
                    filter: "d2b24dbe".into()
                },
            ]
        );
        assert_unsigned(&only_request(&server).await);
    }

    #[tokio::test]
    async fn list_null_rule_is_empty() {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            "/x/dm/filter/user",
            json!({"code": 0, "message": "0", "data": {"rule": null}}),
        )
        .await;
        let rules = logged_in(&server)
            .await
            .dm_filter_list()
            .await
            .expect("list");
        assert!(rules.is_empty());
    }

    #[tokio::test]
    async fn list_minus_101_is_not_logged_in() {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            "/x/dm/filter/user",
            json!({"code": -101, "message": "账号未登录", "ttl": 1}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .dm_filter_list()
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn list_without_session_sends_nothing() {
        let server = MockServer::start().await;
        let err = mock_client(&server)
            .await
            .dm_filter_list()
            .await
            .expect_err("no session");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(
            server
                .received_requests()
                .await
                .expect("recorded")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn add_posts_form_and_returns_id() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            "/x/dm/filter/user/add",
            json!({"code": 0, "message": "0", "data": {"id": 77, "type": 2, "filter": "d2b24dbe"}}),
        )
        .await;
        let id = logged_in(&server)
            .await
            .dm_filter_add(DmFilterKind::User, "d2b24dbe")
            .await
            .expect("add");
        assert_eq!(id, 77);
        let req = only_request(&server).await;
        assert_unsigned(&req);
        let f = form(&req);
        assert_eq!(field(&f, "type").as_deref(), Some("2"));
        assert_eq!(field(&f, "filter").as_deref(), Some("d2b24dbe"));
        assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));
    }

    #[tokio::test]
    async fn add_without_id_returns_zero() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            "/x/dm/filter/user/add",
            json!({"code": 0, "message": "0"}),
        )
        .await;
        let id = logged_in(&server)
            .await
            .dm_filter_add(DmFilterKind::Keyword, "k")
            .await
            .expect("add");
        assert_eq!(id, 0);
    }

    #[tokio::test]
    async fn add_without_csrf_sends_nothing() {
        let server = MockServer::start().await;
        let err = mock_client(&server)
            .await
            .dm_filter_add(DmFilterKind::Keyword, "k")
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(
            server
                .received_requests()
                .await
                .expect("recorded")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn add_empty_filter_sends_nothing() {
        let server = MockServer::start().await;
        let err = logged_in(&server)
            .await
            .dm_filter_add(DmFilterKind::Keyword, "")
            .await
            .expect_err("empty");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        assert!(
            server
                .received_requests()
                .await
                .expect("recorded")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn add_error_codes_map() {
        for (code, want) in [(-101, "nl"), (-111, "csrf"), (36000, "api")] {
            let server = MockServer::start().await;
            mount(
                &server,
                "POST",
                "/x/dm/filter/user/add",
                json!({"code": code, "message": "测试错误", "ttl": 1}),
            )
            .await;
            let err = logged_in(&server)
                .await
                .dm_filter_add(DmFilterKind::Keyword, "k")
                .await
                .expect_err("error");
            let ok = match want {
                "nl" => matches!(err, Error::NotLoggedIn),
                "csrf" => matches!(
                    err,
                    Error::CsrfInvalid {
                        op: "dm_filter_add"
                    }
                ),
                _ => matches!(
                    err,
                    Error::Api {
                        op: "dm_filter_add",
                        code: 36000,
                        ..
                    }
                ),
            };
            assert!(ok, "code {code}: {err:?}");
            // Never retried.
            assert_eq!(server.received_requests().await.expect("recorded").len(), 1);
        }
    }

    #[tokio::test]
    async fn del_posts_ids() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            "/x/dm/filter/user/del",
            json!({"code": 0, "message": "0"}),
        )
        .await;
        logged_in(&server)
            .await
            .dm_filter_del(77)
            .await
            .expect("del");
        let req = only_request(&server).await;
        assert_unsigned(&req);
        let f = form(&req);
        assert_eq!(field(&f, "ids").as_deref(), Some("77"));
        assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));
    }

    #[tokio::test]
    async fn del_zero_id_sends_nothing() {
        let server = MockServer::start().await;
        let err = logged_in(&server)
            .await
            .dm_filter_del(0)
            .await
            .expect_err("zero id");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        assert!(
            server
                .received_requests()
                .await
                .expect("recorded")
                .is_empty()
        );
    }

    /// Read-only: anonymous `GET` must be refused with `-101`. Never sends
    /// a write request.
    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn dm_filter_list_live_anonymous() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        // No session cookie: the client refuses before sending, so go
        // through the raw envelope to see the server's answer.
        let url = format!("{}/x/dm/filter/user", client.config().api_base);
        let res: Result<Option<ListRaw>> = client.get_envelope("dm_filter_list", &url).await;
        assert!(matches!(res, Err(Error::NotLoggedIn)), "{:?}", res.err());
    }
}
