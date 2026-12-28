//! Combined search (`GET /x/web-interface/wbi/search/all/v2`).
//!
//! `result[]` is a fixed list of typed groups (`tips`, `activity`,
//! `bili_user`, `video`, …). Only two are used: `bili_user` (at most one
//! server-picked best match, repeated on every page) and `video` (20 per
//! page). Pages past 50 answer `data: null`.

use serde::Deserialize;
use serde_json::Value;

use super::user::user_from_value;
use super::video::item_from_value;
use super::{SearchItem, UserSearchItem, page_u32, parse_entries};
use crate::client::Client;
use crate::error::Result;

/// One page of the combined search.
#[derive(Debug, Clone)]
pub struct AllSearchPage {
    /// First entry of the `bili_user` group. Every page repeats it; callers
    /// use it from page 1 only.
    pub top_user: Option<UserSearchItem>,
    /// The `video` group.
    pub videos: Vec<SearchItem>,
    /// No page follows: `data: null`, an empty `video` group, or the
    /// requested page reached `numPages`.
    pub end: bool,
}

#[derive(Deserialize, Default)]
struct AllDataRaw {
    #[serde(default)]
    result: Vec<Value>,
    #[serde(rename = "numPages", default)]
    num_pages: Value,
}

impl Client {
    /// Combined search for `keyword` (1-based `page`). Signed; anonymous
    /// bursts map to `Error::RiskVerification` like the other search
    /// endpoints. The best-match user is trusted as-is (no client-side
    /// name matching).
    pub async fn search_all(&self, keyword: &str, page: u32) -> Result<AllSearchPage> {
        let url = format!(
            "{}/x/web-interface/wbi/search/all/v2",
            self.config().api_base
        );
        let params = [("keyword", keyword.to_owned()), ("page", page.to_string())];
        let data: Option<AllDataRaw> = self.get_signed(&url, &params).await?;
        let Some(data) = data else {
            tracing::debug!(target: "bili_api", op = "search_all", page, "null data: end");
            return Ok(AllSearchPage {
                top_user: None,
                videos: Vec::new(),
                end: true,
            });
        };
        let group = |name: &str| {
            data.result
                .iter()
                .find(|g| g.get("result_type").and_then(Value::as_str) == Some(name))
                .and_then(|g| g.get("data"))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let top_user = group("bili_user")
            .as_array()
            .and_then(|entries| entries.first())
            .and_then(user_from_value);
        let videos = parse_entries("search_all", &group("video"), item_from_value);
        let num_pages = page_u32(&data.num_pages);
        let end = videos.is_empty() || (num_pages > 0 && page >= num_pages);
        tracing::debug!(
            target: "bili_api",
            op = "search_all",
            page,
            num_pages,
            n = videos.len(),
            top_user = top_user.is_some(),
            end,
            "all search"
        );
        Ok(AllSearchPage {
            top_user,
            videos,
            end,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use crate::search::user::tests::user_entry;
    use crate::search::video::tests::result_entry;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn all_body(num_pages: u32, groups: serde_json::Value) -> serde_json::Value {
        json!({
            "code": 0,
            "message": "0",
            "data": {"page": 1, "pagesize": 20, "numPages": num_pages, "result": groups}
        })
    }

    #[tokio::test]
    async fn search_all_takes_user_and_video_groups() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/all/v2"))
            .and(query_param("keyword", "测试"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(all_body(
                50,
                json!([
                    {"result_type": "activity", "data": [{"title": "推广"}]},
                    {"result_type": "bili_user", "data": [user_entry(42, "测试UP主")]},
                    {"result_type": "video", "data": [
                        result_entry("BV1a", "<em class=\"keyword\">测试</em>"),
                        {"type": "video", "title": "无 bvid"},
                        result_entry("BV1b", "b")
                    ]}
                ]),
            )))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_all("测试", 1)
            .await
            .expect("all");
        let top = page.top_user.expect("bili_user group present");
        assert_eq!(top.mid, 42);
        assert_eq!(top.recent.len(), 2);
        assert_eq!(page.videos.len(), 2, "bvid-less entry dropped");
        assert_eq!(page.videos[0].title, "测试");
        assert!(!page.end);
    }

    #[tokio::test]
    async fn search_all_without_user_group_and_last_page() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/all/v2"))
            .and(query_param("page", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(all_body(
                50,
                json!([
                    {"result_type": "bili_user", "data": []},
                    {"result_type": "video", "data": [result_entry("BV1z", "z")]}
                ]),
            )))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_all("测试", 50)
            .await
            .expect("all");
        assert!(page.top_user.is_none());
        assert_eq!(page.videos.len(), 1);
        assert!(page.end, "page == numPages is the last page");
    }

    #[tokio::test]
    async fn search_all_null_data_or_empty_videos_is_the_end() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/all/v2"))
            .and(query_param("page", "60"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "OK", "ttl": 1, "data": null
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/all/v2"))
            .and(query_param("page", "2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(all_body(50, json!([{"result_type": "video", "data": []}]))),
            )
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let page = client.search_all("测试", 60).await.expect("all");
        assert!(page.end);
        assert!(page.videos.is_empty() && page.top_user.is_none());
        let page = client.search_all("测试", 2).await.expect("all");
        assert!(page.end, "empty video group ends");
    }

    #[tokio::test]
    async fn search_all_v_voucher_maps_to_risk_verification() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/all/v2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"v_voucher": "voucher-1", "result": []}
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .search_all("测试", 1)
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }
}
