//! Follow-group management and followings search: create / rename /
//! delete a group (`x/relation/tag/{create,update,del}`), set the complete
//! group set of one followed user (`x/relation/tags/addUsers`), and search
//! the followings list by name (`x/relation/followings/search`).
//!
//! Writes are form POSTs with the csrf token (`bili_jct`) from the cookie
//! jar; without it nothing is sent ([`Error::NotLoggedIn`]). They are posted
//! from the own "my followings" space page, so `Origin` / `Referer` carry
//! the space domain. Only `tag/create` returns `data` (the new `tagid`);
//! the rest succeed with an envelope without `data`. POSTs never retry.
//!
//! Logs carry the op, ids and counts only: group names and search keywords
//! are user text and never logged.

use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::space::{
    FOLLOWINGS_PS, FollowingsDataRaw, FollowingsPage, followings_from_rows, value_i64,
};

/// Default group: followings without a custom group.
pub const FOLLOW_TAG_DEFAULT: i64 = 0;
/// Special-follow group (`/x/relation/tags` returns it; the web client and
/// PiliPlus hard-code the id). Putting it in a user's group set via
/// [`Client::follow_set_tags`] marks them special.
pub const FOLLOW_TAG_SPECIAL: i64 = -10;
/// Group-name limit in characters (not bytes); longer names are `22103`.
pub const FOLLOW_TAG_NAME_MAX: usize = 16;

/// User-created group: positive ids only. Default (0), special (-10) and
/// the web's synthetic "all" (-1) / "whisper" (-2) cannot be renamed or
/// deleted.
pub fn is_custom_follow_tag(id: i64) -> bool {
    id > 0
}

/// `tagids` form value for [`Client::follow_set_tags`]: comma-joined, and
/// `0` (move back to the default group) for an empty set.
pub fn tagids_param(tagids: &[i64]) -> String {
    if tagids.is_empty() {
        return FOLLOW_TAG_DEFAULT.to_string();
    }
    tagids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

impl Client {
    /// Create a follow group; returns the new `tagid`. Not idempotent: a
    /// duplicate name is `22106` (no tagid), so callers re-fetch the list.
    /// Empty names are not sent (`-400`-shaped local [`Error::Api`]).
    pub async fn follow_tag_create(&self, name: &str) -> Result<i64> {
        let name = name.trim();
        if name.is_empty() {
            return Err(empty_name("follow_tag_create"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/relation/tag/create", self.config().api_base);
        let form = [("tag", name.to_owned()), ("csrf", csrf)];
        let data = self
            .post_form_data(
                "follow_tag_create",
                &url,
                &form,
                Some(&self.follow_referer()),
                Some(SPACE_ORIGIN),
            )
            .await?;
        let tagid = data.get("tagid").map(value_i64).unwrap_or(0);
        if tagid == 0 {
            return Err(Error::Decode {
                op: "follow_tag_create",
                detail: "missing .data.tagid".to_owned(),
            });
        }
        tracing::debug!(target: "bili_api", op = "follow_tag_create", tagid, "created");
        Ok(tagid)
    }

    /// Rename a custom group. Non-custom ids and empty names are not sent.
    pub async fn follow_tag_rename(&self, tagid: i64, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(empty_name("follow_tag_rename"));
        }
        if !is_custom_follow_tag(tagid) {
            return Err(not_custom("follow_tag_rename"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/relation/tag/update", self.config().api_base);
        let form = [
            ("tagid", tagid.to_string()),
            ("name", name.to_owned()),
            ("csrf", csrf),
        ];
        self.post_form_with(
            "follow_tag_rename",
            &url,
            &form,
            Some(&self.follow_referer()),
            Some(SPACE_ORIGIN),
        )
        .await?;
        tracing::debug!(target: "bili_api", op = "follow_tag_rename", tagid, "renamed");
        Ok(())
    }

    /// Delete a custom group. Members stay followed and fall back to the
    /// default group when it was their only one. Non-custom ids are not sent.
    pub async fn follow_tag_delete(&self, tagid: i64) -> Result<()> {
        if !is_custom_follow_tag(tagid) {
            return Err(not_custom("follow_tag_delete"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/relation/tag/del", self.config().api_base);
        let form = [("tagid", tagid.to_string()), ("csrf", csrf)];
        self.post_form_with(
            "follow_tag_delete",
            &url,
            &form,
            Some(&self.follow_referer()),
            Some(SPACE_ORIGIN),
        )
        .await?;
        tracing::debug!(target: "bili_api", op = "follow_tag_delete", tagid, "deleted");
        Ok(())
    }

    /// Set the complete group set of one followed user (`addUsers` with a
    /// single fid, as the web "设置分组" dialog does). Including
    /// [`FOLLOW_TAG_SPECIAL`] marks the user special; an empty set moves
    /// them back to the default group (`tagids=0`) and does not unfollow.
    pub async fn follow_set_tags(&self, fid: i64, tagids: &[i64]) -> Result<()> {
        if fid <= 0 {
            return Err(Error::Api {
                op: "follow_set_tags",
                code: -400,
                message: "invalid fid".to_owned(),
            });
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/relation/tags/addUsers", self.config().api_base);
        let form = [
            ("fids", fid.to_string()),
            ("tagids", tagids_param(tagids)),
            ("csrf", csrf),
        ];
        self.post_form_with(
            "follow_set_tags",
            &url,
            &form,
            Some(&self.follow_referer()),
            Some(SPACE_ORIGIN),
        )
        .await?;
        tracing::debug!(
            target: "bili_api",
            op = "follow_set_tags",
            fid,
            n = tagids.len(),
            "groups set"
        );
        Ok(())
    }

    /// One page of `vmid`'s followings whose name matches `name`
    /// (`GET /x/relation/followings/search`, not WBI-signed, like the web
    /// client). `total` is the **match** count; paging rules are the same
    /// as [`Client::followings`]. Rows carry `tags` / `special`. An empty
    /// keyword is not sent.
    pub async fn followings_search(
        &self,
        vmid: i64,
        name: &str,
        page: u32,
    ) -> Result<FollowingsPage> {
        let name = name.trim();
        if name.is_empty() {
            return Err(empty_name("followings_search"));
        }
        let url = format!("{}/x/relation/followings/search", self.config().api_base);
        let params = [
            ("vmid", vmid.to_string()),
            ("name", name.to_owned()),
            ("pn", page.to_string()),
            ("ps", FOLLOWINGS_PS.to_string()),
            ("order", "desc".to_owned()),
        ];
        let data: FollowingsDataRaw = self.get_json(&url, &params).await?;
        let rows = match data.list {
            Value::Array(rows) => rows,
            _ => Vec::new(),
        };
        let page_data =
            followings_from_rows(&rows, value_i64(&data.total), "followings_search", true);
        tracing::debug!(
            target: "bili_api",
            op = "followings_search",
            page,
            total = page_data.total,
            n = page_data.users.len(),
            "followings search"
        );
        Ok(page_data)
    }

    /// The own "my followings" page the web client posts these writes from.
    fn follow_referer(&self) -> String {
        match self
            .cookie_value("DedeUserID")
            .and_then(|mid| mid.trim().parse::<i64>().ok())
        {
            Some(mid) if mid > 0 => format!("https://space.bilibili.com/{mid}/relation/follow"),
            _ => "https://space.bilibili.com/".to_owned(),
        }
    }
}

const SPACE_ORIGIN: &str = "https://space.bilibili.com";

fn empty_name(op: &'static str) -> Error {
    Error::Api {
        op,
        code: -400,
        message: "empty name".to_owned(),
    }
}

fn not_custom(op: &'static str) -> Error {
    Error::Api {
        op,
        code: -400,
        message: "not a custom group".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn logged_in_client(server: &MockServer) -> Client {
        let client = mock_client(server).await;
        client.load_session(&crate::session::Session::new(
            crate::session::Secret::new("test-sessdata"),
            crate::session::Secret::new("test-bili-jct"),
            "12345".into(),
            "test-ckmd5".into(),
            Some("test-sid".into()),
            crate::session::Secret::new("test-refresh-token"),
        ));
        client
    }

    fn ok_no_data() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0", "ttl": 1}))
    }

    async fn assert_nothing_sent(server: &MockServer) {
        let received = server.received_requests().await.unwrap_or_default();
        assert!(received.is_empty(), "no request may leave");
    }

    #[test]
    fn tagids_param_joins_and_empty_is_default_group() {
        assert_eq!(tagids_param(&[]), "0");
        assert_eq!(tagids_param(&[-10]), "-10");
        assert_eq!(tagids_param(&[-10, 194111, 7]), "-10,194111,7");
    }

    #[test]
    fn custom_tags_are_positive_only() {
        assert!(is_custom_follow_tag(194111));
        for id in [FOLLOW_TAG_DEFAULT, FOLLOW_TAG_SPECIAL, -1, -2, -20] {
            assert!(!is_custom_follow_tag(id), "{id}");
        }
    }

    #[tokio::test]
    async fn create_sends_form_and_space_headers_and_returns_tagid() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/tag/create"))
            .and(body_string_contains("tag=%E6%B5%8B%E8%AF%95A"))
            .and(body_string_contains("csrf=test-bili-jct"))
            .and(header("origin", "https://space.bilibili.com"))
            .and(header(
                "referer",
                "https://space.bilibili.com/12345/relation/follow",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "0", "ttl": 1, "data": {"tagid": "194111"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let id = logged_in_client(&server)
            .await
            .follow_tag_create("  测试A ")
            .await
            .expect("create");
        assert_eq!(id, 194111, "string tagid parses");
    }

    #[tokio::test]
    async fn create_without_tagid_is_decode_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/tag/create"))
            .respond_with(ok_no_data())
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .follow_tag_create("x")
            .await
            .expect_err("no tagid");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn group_error_codes_stay_api_errors() {
        for code in [22101_i64, 22102, 22103, 22104, 22105, 22106] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code, "message": "服务端原因"
                })))
                .mount(&server)
                .await;
            let client = logged_in_client(&server).await;
            let errs = [
                client.follow_tag_create("x").await.expect_err("create"),
                client.follow_tag_rename(7, "x").await.expect_err("rename"),
                client.follow_tag_delete(7).await.expect_err("delete"),
                client.follow_set_tags(42, &[7]).await.expect_err("set"),
            ];
            for err in errs {
                match err {
                    Error::Api {
                        code: c, message, ..
                    } => {
                        assert_eq!(c, code);
                        assert_eq!(message, "服务端原因");
                    }
                    other => panic!("code {code}: unexpected {other:?}"),
                }
            }
        }
    }

    #[tokio::test]
    async fn csrf_errors_map_like_other_writes() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/tag/del"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -111, "message": "csrf 校验失败"
            })))
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .follow_tag_delete(7)
            .await
            .expect_err("-111");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn rename_and_delete_send_tagid_with_empty_envelope() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/tag/update"))
            .and(body_string_contains("tagid=7"))
            .and(body_string_contains("name=B"))
            .and(body_string_contains("csrf=test-bili-jct"))
            .and(header("origin", "https://space.bilibili.com"))
            .respond_with(ok_no_data())
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/x/relation/tag/del"))
            .and(body_string_contains("tagid=7"))
            .and(body_string_contains("csrf=test-bili-jct"))
            .and(header(
                "referer",
                "https://space.bilibili.com/12345/relation/follow",
            ))
            .respond_with(ok_no_data())
            .expect(1)
            .mount(&server)
            .await;
        let client = logged_in_client(&server).await;
        client.follow_tag_rename(7, "B").await.expect("rename");
        client.follow_tag_delete(7).await.expect("delete");
    }

    #[tokio::test]
    async fn set_tags_sends_full_set_and_zero_for_empty() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/tags/addUsers"))
            .and(body_string_contains("fids=42"))
            .and(body_string_contains("tagids=-10%2C7"))
            .and(body_string_contains("csrf=test-bili-jct"))
            .and(header("origin", "https://space.bilibili.com"))
            .respond_with(ok_no_data())
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/x/relation/tags/addUsers"))
            .and(body_string_contains("fids=43"))
            .and(body_string_contains("tagids=0"))
            .respond_with(ok_no_data())
            .expect(1)
            .mount(&server)
            .await;
        let client = logged_in_client(&server).await;
        client.follow_set_tags(42, &[-10, 7]).await.expect("set");
        client.follow_set_tags(43, &[]).await.expect("default");
    }

    #[tokio::test]
    async fn writes_without_csrf_or_with_bad_input_send_nothing() {
        let server = MockServer::start().await;
        let anon = mock_client(&server).await;
        for err in [
            anon.follow_tag_create("x").await.expect_err("create"),
            anon.follow_tag_rename(7, "x").await.expect_err("rename"),
            anon.follow_tag_delete(7).await.expect_err("delete"),
            anon.follow_set_tags(42, &[]).await.expect_err("set"),
        ] {
            assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        }
        assert_nothing_sent(&server).await;

        let client = logged_in_client(&server).await;
        assert!(client.follow_tag_create("   ").await.is_err());
        assert!(client.follow_tag_rename(7, " ").await.is_err());
        for id in [FOLLOW_TAG_DEFAULT, FOLLOW_TAG_SPECIAL] {
            assert!(client.follow_tag_rename(id, "x").await.is_err());
            assert!(client.follow_tag_delete(id).await.is_err());
        }
        assert!(client.follow_set_tags(0, &[7]).await.is_err());
        assert!(client.followings_search(1, " ", 1).await.is_err());
        assert_nothing_sent(&server).await;
    }

    #[tokio::test]
    async fn search_sends_params_unsigned_and_parses_tags() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/followings/search"))
            .and(query_param("vmid", "12345"))
            .and(query_param("name", "测试"))
            .and(query_param("pn", "2"))
            .and(query_param("ps", "20"))
            .and(query_param("order", "desc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {
                    "list": [
                        {"mid": 7, "uname": "甲", "face": "//i0.hdslb.com/a.jpg",
                         "sign": "", "tag": [-10, "194111"], "special": 1},
                        {"mid": "8", "uname": "乙", "tag": null, "special": 0},
                        {"uname": "坏条目"}
                    ],
                    "total": "21",
                    "re_version": 0
                }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let page = logged_in_client(&server)
            .await
            .followings_search(12345, " 测试 ", 2)
            .await
            .expect("search");
        assert_eq!(page.total, 21, "string total = match count");
        assert_eq!(page.users.len(), 2, "mid-less row drops");
        assert_eq!(page.users[0].tags.as_deref(), Some(&[-10, 194111][..]));
        assert!(page.users[0].special);
        assert_eq!(page.users[0].face, "https://i0.hdslb.com/a.jpg");
        assert_eq!(page.users[1].mid, 8);
        assert_eq!(
            page.users[1].tags.as_deref(),
            Some(&[][..]),
            "null = default"
        );
        assert!(!page.users[1].special);

        let received = server.received_requests().await.unwrap_or_default();
        let query = received[0].url.query().unwrap_or("").to_owned();
        assert!(!query.contains("w_rid"), "not WBI-signed");
        assert!(!query.contains("order_type"), "no order_type");
    }

    #[tokio::test]
    async fn search_empty_and_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/followings/search"))
            .and(query_param("name", "无"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "0", "data": {"list": [], "total": 0}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/relation/followings/search"))
            .and(query_param("name", "登"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101, "message": "账号未登录"
            })))
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let page = client.followings_search(1, "无", 1).await.expect("empty");
        assert!(page.users.is_empty());
        assert_eq!(page.total, 0);
        let err = client
            .followings_search(1, "登", 1)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }
}
