//! PGC follow / unfollow writes and space follow list (bangumi / cinema).

use std::fmt;

use serde_json::Value;

use super::PgcChannel;
use super::decode::{clean_text, media_url, object, optional_number, positive_id};
use crate::feed::https_cover;
use crate::{Client, Error, Result};

const OP_ADD: &str = "pgc_follow_add";
const OP_DEL: &str = "pgc_follow_del";
const OP_LIST: &str = "pgc_follow_list";
const OP_STATUS: &str = "pgc_season_user_status";

/// Max safe page size verified against `/x/space/bangumi/follow/list`
/// (`ps=50` returns `-400`).
pub const PGC_FOLLOW_PS: u32 = 30;
/// Returned when the target user's bangumi/cinema follow list is private.
pub const PGC_FOLLOW_PRIVATE_CODE: i64 = 53013;

#[derive(Clone, PartialEq, Eq)]
pub struct PgcFollowItem {
    pub season_id: u64,
    pub media_id: u64,
    pub season_type: u32,
    pub season_type_name: String,
    pub title: String,
    pub cover: String,
    pub badge: String,
    pub index_show: String,
    pub progress: String,
    pub areas: String,
    pub summary: String,
    pub is_finish: bool,
    pub total_count: u64,
}

impl fmt::Debug for PgcFollowItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcFollowItem")
            .field("season_id", &self.season_id)
            .field("season_type", &self.season_type)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgcFollowPage {
    pub items: Vec<PgcFollowItem>,
    pub page: u32,
    pub page_size: u32,
    pub total: u64,
}

impl Client {
    /// Follow a PGC season (`POST /pgc/web/follow/add`, unsigned, no retry).
    pub async fn pgc_follow_add(&self, season_id: u64) -> Result<()> {
        self.pgc_follow_write(OP_ADD, "add", season_id).await
    }

    /// Unfollow a PGC season (`POST /pgc/web/follow/del`, unsigned, no retry).
    pub async fn pgc_follow_del(&self, season_id: u64) -> Result<()> {
        self.pgc_follow_write(OP_DEL, "del", season_id).await
    }

    async fn pgc_follow_write(&self, op: &'static str, action: &str, season_id: u64) -> Result<()> {
        if season_id == 0 {
            return Err(Error::decode(op, ".request.season_id"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/pgc/web/follow/{action}", self.config().api_base);
        let referer = format!("https://www.bilibili.com/bangumi/play/ss{season_id}");
        let form = [("season_id", season_id.to_string()), ("csrf", csrf)];
        self.post_form_with(
            op,
            &url,
            &form,
            Some(&referer),
            Some("https://www.bilibili.com"),
        )
        .await
        .map_err(super::read_error)?;
        tracing::debug!(target: "bili_api", op, season_id, "ok");
        Ok(())
    }

    /// Fetch one page of a user's bangumi (`1`) or cinema (`2`) follow list.
    /// Preserves `Error::Api { code: 53013, .. }` for private lists.
    pub async fn pgc_follow_list(
        &self,
        vmid: i64,
        channel: PgcChannel,
        page: u32,
    ) -> Result<PgcFollowPage> {
        if vmid <= 0 {
            return Err(Error::decode(OP_LIST, ".request.vmid"));
        }
        if page == 0 {
            return Err(Error::decode(OP_LIST, ".request.pn"));
        }
        let url = format!("{}/x/space/bangumi/follow/list", self.config().api_base);
        let referer = format!("https://space.bilibili.com/{vmid}/bangumi");
        let params = [
            ("vmid", vmid.to_string()),
            ("type", channel.follow_list_type().to_string()),
            ("pn", page.to_string()),
            ("ps", PGC_FOLLOW_PS.to_string()),
        ];
        let data: Value = self
            .get_json_with(&url, &params, Some(&referer))
            .await
            .map_err(super::read_error)?;
        decode_follow_page(&data, page)
    }

    /// Fallback follow status read (`GET /pgc/view/web/season/user/status`).
    /// Requires `login == 1`; ignores `follow_status`.
    pub async fn pgc_season_user_followed(&self, season_id: u64) -> Result<Option<bool>> {
        if season_id == 0 {
            return Err(Error::decode(OP_STATUS, ".request.season_id"));
        }
        let url = format!("{}/pgc/view/web/season/user/status", self.config().api_base);
        let referer = format!("https://www.bilibili.com/bangumi/play/ss{season_id}");
        let value: Value = self
            .get_json_result_with(
                OP_STATUS,
                &url,
                &[("season_id", season_id.to_string())],
                Some(&referer),
            )
            .await
            .map_err(super::read_error)?;
        object(&value, OP_STATUS, ".result")?;
        let login = optional_number(value.get("login"), OP_STATUS, ".result.login")?;
        let follow = optional_number(value.get("follow"), OP_STATUS, ".result.follow")?;
        if login != Some(1) {
            return Ok(None);
        }
        let followed = match follow {
            None => None,
            Some(1) => Some(true),
            Some(0) => Some(false),
            Some(_) => return Err(Error::decode(OP_STATUS, ".result.follow")),
        };
        tracing::debug!(target: "bili_api", op = OP_STATUS, season_id, followed = ?followed, "ok");
        Ok(followed)
    }
}

fn decode_follow_page(data: &Value, requested_page: u32) -> Result<PgcFollowPage> {
    let Some(obj) = data.as_object() else {
        return Err(Error::decode(OP_LIST, ".data"));
    };
    let page = obj
        .get("pn")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or(requested_page);
    let page_size = obj
        .get("ps")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or(PGC_FOLLOW_PS);
    let total = obj.get("total").and_then(Value::as_u64).unwrap_or(0);
    let entries: &[Value] = match obj.get("list") {
        None | Some(Value::Null) => &[],
        Some(Value::Array(list)) => list.as_slice(),
        Some(_) => return Err(Error::decode(OP_LIST, ".data.list")),
    };
    let mut items = Vec::with_capacity(entries.len());
    let mut dropped = 0u32;
    for raw in entries {
        match parse_follow_item(raw) {
            Some(item) => items.push(item),
            None => dropped += 1,
        }
    }
    if dropped > 0 {
        tracing::debug!(
            target: "bili_api",
            op = OP_LIST,
            dropped,
            "dropped malformed pgc follow items"
        );
    }
    tracing::debug!(
        target: "bili_api",
        op = OP_LIST,
        page,
        n = items.len(),
        total,
        "pgc follow list"
    );
    Ok(PgcFollowPage {
        items,
        page,
        page_size,
        total,
    })
}

fn parse_follow_item(raw: &Value) -> Option<PgcFollowItem> {
    let obj = raw.as_object()?;
    let season_id = obj.get("season_id").and_then(positive_id)?;
    let title = clean_text(obj.get("title"));
    if title.is_empty() {
        return None;
    }
    let media_id = obj.get("media_id").and_then(positive_id).unwrap_or(0);
    let season_type = obj
        .get("season_type")
        .and_then(positive_id)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let season_type_name = clean_text(obj.get("season_type_name"));
    let cover = obj
        .get("cover")
        .and_then(|v| media_url(v, OP_LIST, ".data.list[].cover").ok())
        .map(|u| https_cover(&u))
        .unwrap_or_default();
    let badge = {
        let b = clean_text(obj.get("badge"));
        if b.is_empty() {
            clean_text(obj.get("badge_info").and_then(|i| i.get("text")))
        } else {
            b
        }
    };
    let index_show = clean_text(obj.get("new_ep").and_then(|e| e.get("index_show")));
    let progress = clean_text(obj.get("progress"));
    let areas = obj
        .get("areas")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| clean_text(a.get("name")))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();
    let summary = {
        let s = clean_text(obj.get("summary"));
        if s.is_empty() {
            clean_text(obj.get("evaluate"))
        } else {
            s
        }
    };
    let is_finish = obj.get("is_finish").and_then(Value::as_u64) == Some(1);
    let total_count = obj.get("total_count").and_then(Value::as_u64).unwrap_or(0);
    Some(PgcFollowItem {
        season_id,
        media_id,
        season_type,
        season_type_name,
        title,
        cover,
        badge,
        index_show,
        progress,
        areas,
        summary,
        is_finish,
        total_count,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::client::tests::mock_client;
    use crate::pgc::tests::logged_in_client;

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

    #[test]
    fn channel_mapping_matches_verified_season_types() {
        assert_eq!(PgcChannel::from_season_type(1), PgcChannel::Bangumi);
        assert_eq!(PgcChannel::from_season_type(4), PgcChannel::Bangumi);
        for st in [2, 3, 5, 7, 99] {
            assert_eq!(PgcChannel::from_season_type(st), PgcChannel::Cinema);
        }
        assert_eq!(PgcChannel::Bangumi.follow_list_type(), 1);
        assert_eq!(PgcChannel::Cinema.follow_list_type(), 2);
    }

    #[tokio::test]
    async fn pgc_follow_add_and_del_validate_headers_form_errors_and_no_retry() {
        let server = MockServer::start().await;
        let anon = mock_client(&server).await;

        assert!(matches!(
            anon.pgc_follow_add(0).await,
            Err(Error::Decode { detail, .. }) if detail == ".request.season_id"
        ));
        assert!(matches!(
            anon.pgc_follow_del(0).await,
            Err(Error::Decode { detail, .. }) if detail == ".request.season_id"
        ));
        assert!(matches!(
            anon.pgc_follow_add(42290).await,
            Err(Error::NotLoggedIn)
        ));
        assert!(matches!(
            anon.pgc_follow_del(42290).await,
            Err(Error::NotLoggedIn)
        ));
        assert!(server.received_requests().await.expect("reqs").is_empty());

        let client = logged_in_client(&server).await;
        for (subpath, is_add) in [
            ("/pgc/web/follow/add", true),
            ("/pgc/web/follow/del", false),
        ] {
            server.reset().await;
            Mock::given(method("POST"))
                .and(path(subpath))
                .and(header("Origin", "https://www.bilibili.com"))
                .and(header(
                    "Referer",
                    "https://www.bilibili.com/bangumi/play/ss42290",
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0,
                    "message": "success",
                    "result": {"fmid": 0, "relation": is_add, "status": 2, "toast": "ok"}
                })))
                .expect(1)
                .mount(&server)
                .await;
            if is_add {
                client.pgc_follow_add(42290).await.expect("follow add");
            } else {
                client.pgc_follow_del(42290).await.expect("follow del");
            }
            let req = server.received_requests().await.expect("reqs").remove(0);
            let form = form_pairs(&req);
            assert_eq!(form_field(&form, "season_id"), Some("42290"));
            assert_eq!(form_field(&form, "csrf"), Some("test-bili-jct"));
            assert!(req.url.query().is_none());
        }

        // Error codes & HTTP 500 never retry, and message text is redacted.
        for (status, body, check) in [
            (
                200,
                json!({"code": -101, "message": "raw"}),
                "not_logged_in",
            ),
            (200, json!({"code": -111, "message": "raw"}), "csrf"),
            (200, json!({"code": -799, "message": "raw"}), "rate_limited"),
            (
                200,
                json!({"code": 0, "data": {"v_voucher": "voucher-x"}}),
                "risk",
            ),
            (
                200,
                json!({"code": 1001, "message": "secret-server-text"}),
                "api_redacted",
            ),
            (500, json!({}), "http"),
        ] {
            server.reset().await;
            Mock::given(method("POST"))
                .and(path("/pgc/web/follow/add"))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
            let err = client.pgc_follow_add(42290).await.expect_err("err");
            match check {
                "not_logged_in" => assert!(matches!(err, Error::NotLoggedIn)),
                "csrf" => assert!(matches!(err, Error::CsrfInvalid { .. })),
                "rate_limited" => assert!(matches!(err, Error::RateLimited { .. })),
                "risk" => assert!(matches!(err, Error::RiskVerification { .. })),
                "api_redacted" => {
                    assert!(matches!(err, Error::Api { code: 1001, .. }));
                    assert!(!err.to_string().contains("secret-server-text"));
                }
                "http" => assert!(matches!(err, Error::Http { status: 500, .. })),
                _ => unreachable!(),
            }
            assert_eq!(server.received_requests().await.expect("reqs").len(), 1);
        }
    }

    #[tokio::test]
    async fn pgc_follow_list_decodes_items_null_list_privacy_and_redacts_debug() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;

        assert!(matches!(
            client.pgc_follow_list(0, PgcChannel::Bangumi, 1).await,
            Err(Error::Decode { detail, .. }) if detail == ".request.vmid"
        ));
        assert!(matches!(
            client.pgc_follow_list(2, PgcChannel::Bangumi, 0).await,
            Err(Error::Decode { detail, .. }) if detail == ".request.pn"
        ));
        assert!(server.received_requests().await.expect("reqs").is_empty());

        Mock::given(method("GET"))
            .and(path("/x/space/bangumi/follow/list"))
            .and(query_param("vmid", "2"))
            .and(query_param("type", "1"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "30"))
            .and(header("Referer", "https://space.bilibili.com/2/bangumi"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {
                    "pn": 1,
                    "ps": 30,
                    "total": 2,
                    "list": [
                        {
                            "season_id": 40551,
                            "media_id": 28236256,
                            "season_type": 4,
                            "season_type_name": "国创",
                            "title": "测试番剧标题",
                            "cover": "http://i0.hdslb.com/bfs/bangumi/poster.png",
                            "badge": "",
                            "badge_info": {"text": "大会员", "bg_color": "#FB7299"},
                            "new_ep": {"index_show": "更新至第12话"},
                            "progress": "看到第3话 05:20",
                            "areas": [{"id": 1, "name": "中国大陆"}],
                            "summary": "秘密简介正文",
                            "is_finish": 0,
                            "total_count": 150
                        },
                        {
                            "season_id": 40552,
                            "media_id": 28236257,
                            "season_type": 1,
                            "season_type_name": "番剧",
                            "title": "进度非字符串兼容",
                            "cover": "https://i0.hdslb.com/bfs/bangumi/poster2.png",
                            "progress": {"unexpected": 1},
                            "is_finish": 1,
                            "total_count": 12
                        },
                        {"season_id": 0, "title": "坏id"},
                        {"season_id": 40553.5, "title": "浮点id"},
                        {"season_id": 40554, "title": "  "}
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let page = client
            .pgc_follow_list(2, PgcChannel::Bangumi, 1)
            .await
            .expect("list");
        assert_eq!(page.page, 1);
        assert_eq!(page.page_size, 30);
        assert_eq!(page.total, 2);
        assert_eq!(page.items.len(), 2);
        let first = &page.items[0];
        assert_eq!(first.season_id, 40551);
        assert_eq!(first.media_id, 28236256);
        assert_eq!(first.season_type, 4);
        assert_eq!(first.season_type_name, "国创");
        assert_eq!(first.cover, "https://i0.hdslb.com/bfs/bangumi/poster.png");
        assert_eq!(first.badge, "大会员");
        assert_eq!(first.index_show, "更新至第12话");
        assert_eq!(first.progress, "看到第3话 05:20");
        assert_eq!(first.areas, "中国大陆");
        assert_eq!(first.summary, "秘密简介正文");
        assert!(!first.is_finish);
        assert_eq!(first.total_count, 150);
        assert_eq!(page.items[1].progress, "");
        assert!(page.items[1].is_finish);

        let dbg = format!("{first:?}");
        assert!(dbg.contains("40551") && dbg.contains("season_type: 4"));
        for hidden in ["测试番剧标题", "hdslb.com", "看到第3话", "秘密简介正文"] {
            assert!(!dbg.contains(hidden), "{hidden} leaked in debug: {dbg}");
        }

        // Null list / empty list -> empty items without error.
        for list_val in [json!(null), json!([])] {
            server.reset().await;
            Mock::given(method("GET"))
                .and(path("/x/space/bangumi/follow/list"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0,
                    "data": {"pn": 9999, "ps": 30, "total": 0, "list": list_val}
                })))
                .mount(&server)
                .await;
            let empty = client
                .pgc_follow_list(5, PgcChannel::Cinema, 9999)
                .await
                .expect("empty");
            assert!(empty.items.is_empty());
            assert_eq!(empty.total, 0);
        }

        // Privacy 53013 preserved and message redacted.
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/x/space/bangumi/follow/list"))
            .and(query_param("type", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 53013,
                "message": "用户隐私设置未公开-secret"
            })))
            .mount(&server)
            .await;
        let err = client
            .pgc_follow_list(928123, PgcChannel::Cinema, 1)
            .await
            .expect_err("privacy");
        assert!(matches!(
            err,
            Error::Api {
                code: PGC_FOLLOW_PRIVATE_CODE,
                ..
            }
        ));
        assert!(!err.to_string().contains("secret"));
    }

    #[tokio::test]
    async fn pgc_season_user_followed_requires_login_one_and_ignores_follow_status() {
        let server = MockServer::start().await;
        let client = logged_in_client(&server).await;

        assert!(matches!(
            client.pgc_season_user_followed(0).await,
            Err(Error::Decode { detail, .. }) if detail == ".request.season_id"
        ));
        assert!(server.received_requests().await.expect("reqs").is_empty());

        for (body, expected) in [
            (json!({"login": 0, "follow": 0, "follow_status": 2}), None),
            (json!({"login": 0, "follow": 1, "follow_status": 2}), None),
            (json!({"login": 1, "follow_status": 2}), None),
            (
                json!({"login": 1, "follow": 0, "follow_status": 2}),
                Some(false),
            ),
            (
                json!({"login": 1, "follow": 1, "follow_status": 0}),
                Some(true),
            ),
        ] {
            server.reset().await;
            Mock::given(method("GET"))
                .and(path("/pgc/view/web/season/user/status"))
                .and(query_param("season_id", "42290"))
                .and(header(
                    "Referer",
                    "https://www.bilibili.com/bangumi/play/ss42290",
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0,
                    "message": "success",
                    "result": body
                })))
                .expect(1)
                .mount(&server)
                .await;
            assert_eq!(
                client.pgc_season_user_followed(42290).await.expect("ok"),
                expected
            );
        }

        for (body, wanted) in [
            (json!({"login": "1", "follow": 1}), ".result.login"),
            (json!({"login": 1, "follow": true}), ".result.follow"),
            (json!({"login": 1, "follow": 2}), ".result.follow"),
        ] {
            server.reset().await;
            Mock::given(method("GET"))
                .and(path("/pgc/view/web/season/user/status"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0,
                    "result": body
                })))
                .mount(&server)
                .await;
            let err = client
                .pgc_season_user_followed(42290)
                .await
                .expect_err("bad user status");
            assert!(
                matches!(err, Error::Decode { ref detail, .. } if detail == wanted),
                "expected Decode({wanted}), got {err:?}"
            );
        }
    }
}
