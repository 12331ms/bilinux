//! @-mention suggestions for the comment composer:
//! `GET /x/polymer/web-dynamic/v1/mention/search?keyword=` (what PiliPlus
//! uses). Cookie auth, not WBI-signed, no paging. Logged out (no
//! `SESSDATA`) is [`Error::NotLoggedIn`] without a request. Users without
//! a usable uid / name are dropped, as are groups left empty; avatars are
//! upgraded to https. Only the keyword length and counts are logged.

use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::wbi::encode_uri_component;

/// `group_type` of 「我的关注」.
pub const MENTION_GROUP_FOLLOWING: i64 = 2;

/// One suggested user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionUser {
    /// `uid` (string or number on the wire; may have 16 digits).
    pub mid: i64,
    pub name: String,
    /// https avatar URL (may be empty).
    pub face: String,
}

/// A group of suggestions in response order (seen: 「我的关注」 = 2,
/// 「其他」 = 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionGroup {
    pub name: String,
    pub kind: i64,
    pub users: Vec<MentionUser>,
}

impl Client {
    /// Users matching `keyword` (sent as typed; empty lists followed
    /// users).
    pub async fn mention_search(&self, keyword: &str) -> Result<Vec<MentionGroup>> {
        const OP: &str = "mention_search";
        if !self.has_cookie("SESSDATA") {
            return Err(Error::NotLoggedIn);
        }
        let url = format!(
            "{}/x/polymer/web-dynamic/v1/mention/search?keyword={}&web_location=333.1365",
            self.config().api_base,
            encode_uri_component(keyword)
        );
        let data: Value = self.get_envelope(OP, &url).await?;
        let groups = parse_groups(&data);
        tracing::debug!(
            target: "bili_api",
            op = OP,
            chars = keyword.chars().count(),
            groups = groups.len(),
            users = groups.iter().map(|g| g.users.len()).sum::<usize>(),
            "ok"
        );
        Ok(groups)
    }
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Integer or decimal string; anything else is 0. No float on the way.
fn int_field(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn https_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{rest}")
    } else if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else if url.starts_with("https://") {
        url.to_owned()
    } else {
        String::new()
    }
}

/// `data` of `mention/search`; `groups` null / missing is no groups.
fn parse_groups(data: &Value) -> Vec<MentionGroup> {
    data.get("groups")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(parse_group).collect())
        .unwrap_or_default()
}

fn parse_group(v: &Value) -> Option<MentionGroup> {
    let users: Vec<MentionUser> = v
        .get("items")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(parse_user).collect())
        .unwrap_or_default();
    if users.is_empty() {
        return None;
    }
    Some(MentionGroup {
        name: str_field(v, "group_name").to_owned(),
        kind: int_field(v, "group_type"),
        users,
    })
}

fn parse_user(v: &Value) -> Option<MentionUser> {
    let mid = int_field(v, "uid");
    let name = str_field(v, "name");
    if mid <= 0 || name.is_empty() {
        return None;
    }
    Some(MentionUser {
        mid,
        name: name.to_owned(),
        face: https_url(str_field(v, "face")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FIXTURE: &str = include_str!("../tests/fixtures/mention_search.json");
    const PATH: &str = "/x/polymer/web-dynamic/v1/mention/search";

    async fn logged_in(server: &MockServer) -> Client {
        let client = mock_client(server).await;
        client.insert_cookie("SESSDATA", "test-sessdata");
        client
    }

    async fn mount(server: &MockServer, body: Value) {
        Mock::given(method("GET"))
            .and(path(PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    fn query_pairs(url: &url::Url) -> Vec<(String, String)> {
        url.query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    #[tokio::test]
    async fn search_parses_groups_and_drops_bad_users() {
        let server = MockServer::start().await;
        mount(&server, serde_json::from_str(FIXTURE).expect("fixture")).await;
        let groups = logged_in(&server)
            .await
            .mention_search("测试 a&b")
            .await
            .expect("search");

        let reqs = server.received_requests().await.expect("recorded");
        assert_eq!(reqs.len(), 1);
        let q = reqs[0].url.query().unwrap_or("");
        assert!(
            !q.contains("w_rid=") && !q.contains("wts="),
            "must not be WBI-signed: {q}"
        );
        assert!(!q.contains('+'), "space encoded as %20: {q}");
        let pairs = query_pairs(&reqs[0].url);
        assert_eq!(
            pairs,
            [
                ("keyword".to_owned(), "测试 a&b".to_owned()),
                ("web_location".to_owned(), "333.1365".to_owned()),
            ]
        );

        // The all-bad / null group is gone; order kept.
        let names: Vec<(&str, i64)> = groups.iter().map(|g| (g.name.as_str(), g.kind)).collect();
        assert_eq!(names, [("我的关注", 2), ("其他", 4)]);
        assert_eq!(groups[0].kind, MENTION_GROUP_FOLLOWING);
        assert_eq!(
            groups[0].users,
            [
                MentionUser {
                    mid: 1000,
                    name: "测试关注甲".into(),
                    face: "https://i0.hdslb.com/bfs/face/fixture-a.jpg".into(),
                },
                MentionUser {
                    mid: 3_546_589_855_484_501,
                    name: "测试关注乙".into(),
                    face: "https://i0.hdslb.com/bfs/face/fixture-b.jpg".into(),
                },
            ],
            "string uid (16 digits), http → https, missing / 0 uid dropped"
        );
        assert_eq!(
            groups[1].users,
            [MentionUser {
                mid: 2222,
                name: "测试路人丙".into(),
                face: "https://i0.hdslb.com/bfs/face/fixture-d.jpg".into(),
            }],
            "numeric uid, protocol-relative face, nameless user dropped"
        );
    }

    #[tokio::test]
    async fn empty_keyword_is_sent_empty() {
        let server = MockServer::start().await;
        mount(
            &server,
            json!({"code": 0, "message": "0", "data": {"groups": null}}),
        )
        .await;
        let groups = logged_in(&server)
            .await
            .mention_search("")
            .await
            .expect("search");
        assert!(groups.is_empty());
        let reqs = server.received_requests().await.expect("recorded");
        let pairs = query_pairs(&reqs[0].url);
        assert_eq!(pairs[0], ("keyword".to_owned(), String::new()));
    }

    #[tokio::test]
    async fn logged_out_sends_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0})))
            .expect(0)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .mention_search("a")
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(server.received_requests().await.expect("rec").is_empty());
    }

    #[tokio::test]
    async fn not_logged_in_code_maps() {
        let server = MockServer::start().await;
        mount(&server, json!({"code": -101, "message": "账号未登录"})).await;
        let err = logged_in(&server)
            .await
            .mention_search("a")
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }
}
