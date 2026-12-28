//! UP space article list (`GET /x/space/article`).
//!
//! Accepts unsigned GET requests with a desktop browser UA and a
//! `space.bilibili.com` per-request `Referer` (2026-11-27 probe).

use serde_json::Value;

use crate::client::Client;
use crate::error::Result;
use crate::feed::https_cover;
use crate::space::{i64_field, page_u32, str_field, u64_field};

/// Items per `space/article` request.
pub const SPACE_ARTICLE_PS: u32 = 30;

/// Sort order for a UP's space article list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpaceArticleOrder {
    #[default]
    PublishTime,
    View,
    Fav,
}

impl SpaceArticleOrder {
    pub const ALL: [Self; 3] = [Self::PublishTime, Self::View, Self::Fav];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PublishTime => "publish_time",
            Self::View => "view",
            Self::Fav => "fav",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PublishTime => "最新发布",
            Self::View => "最多阅读",
            Self::Fav => "最多收藏",
        }
    }
}

/// One article entry in `/x/space/article`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceArticleItem {
    pub cv: u64,
    pub title: String,
    pub category: String,
    /// `https` cover URL without a size suffix, or empty when missing.
    pub cover: String,
    pub view: u64,
    pub reply: u64,
    pub like: u64,
    pub favorite: u64,
    /// Unix seconds (`publish_time` → `ctime` → `mtime`).
    pub pubdate: i64,
}

/// One page of space articles plus the server's paging echo and total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceArticlesPage {
    pub items: Vec<SpaceArticleItem>,
    pub page: u32,
    pub count: u64,
}

impl SpaceArticlesPage {
    /// True when the server pulled `req_page` back to an earlier page.
    pub fn clamped(&self, req_page: u32) -> bool {
        self.page != 0 && self.page != req_page
    }
}

impl Client {
    /// Fetch one page of a UP's published articles (`page` is 1-based).
    pub async fn space_articles(
        &self,
        mid: i64,
        page: u32,
        order: SpaceArticleOrder,
    ) -> Result<SpaceArticlesPage> {
        let url = format!("{}/x/space/article", self.config().api_base);
        let referer = format!("https://space.bilibili.com/{mid}/article");
        let params = [
            ("mid", mid.to_string()),
            ("pn", page.to_string()),
            ("ps", SPACE_ARTICLE_PS.to_string()),
            ("sort", order.as_str().to_owned()),
        ];
        let data: Value = self.get_json_with(&url, &params, Some(&referer)).await?;
        let parsed = parse_space_articles(&data);
        tracing::debug!(
            target: "bili_api",
            op = "space_articles",
            mid,
            sort = order.as_str(),
            page = parsed.page,
            count = parsed.count,
            n = parsed.items.len(),
            "fetched space articles"
        );
        Ok(parsed)
    }
}

fn first_non_empty_url<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_array).and_then(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|s| !s.is_empty())
    })
}

fn article_cover(v: &Value) -> String {
    let raw = first_non_empty_url(v, "image_urls")
        .or_else(|| {
            let banner = str_field(v, "banner_url").trim();
            (!banner.is_empty()).then_some(banner)
        })
        .or_else(|| first_non_empty_url(v, "origin_image_urls"))
        .unwrap_or("");
    if raw.is_empty() {
        String::new()
    } else {
        https_cover(raw)
    }
}

fn article_pubdate(v: &Value) -> i64 {
    [
        i64_field(v, "publish_time"),
        i64_field(v, "ctime"),
        i64_field(v, "mtime"),
    ]
    .into_iter()
    .find(|&ts| ts > 0)
    .unwrap_or(0)
}

fn parse_article_entry(v: &Value) -> Option<SpaceArticleItem> {
    let cv = u64_field(v, "id");
    let title = str_field(v, "title").trim();
    if cv == 0 || title.is_empty() {
        return None;
    }
    let category = v
        .get("category")
        .map(|c| str_field(c, "name").trim().to_owned())
        .unwrap_or_default();
    let stats = v.get("stats").unwrap_or(&Value::Null);
    Some(SpaceArticleItem {
        cv,
        title: title.to_owned(),
        category,
        cover: article_cover(v),
        view: u64_field(stats, "view"),
        reply: u64_field(stats, "reply"),
        like: u64_field(stats, "like"),
        favorite: u64_field(stats, "favorite"),
        pubdate: article_pubdate(v),
    })
}

fn parse_space_articles(data: &Value) -> SpaceArticlesPage {
    let page = data.get("pn").map(page_u32).unwrap_or(0);
    let count = u64_field(data, "count");
    let mut items = Vec::new();
    let mut dropped = 0u32;
    if let Some(arr) = data.get("articles").and_then(Value::as_array) {
        for entry in arr {
            match parse_article_entry(entry) {
                Some(item) => items.push(item),
                None => dropped += 1,
            }
        }
    }
    if dropped > 0 {
        tracing::debug!(
            target: "bili_api",
            op = "space_articles",
            dropped,
            "dropped malformed space article entries"
        );
    }
    SpaceArticlesPage { items, page, count }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn space_articles_parses_entries_fallbacks_and_drops_malformed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/space/article"))
            .and(query_param("mid", "946974"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "30"))
            .and(query_param("sort", "publish_time"))
            .and(query_param_is_missing("w_rid"))
            .and(header(
                "referer",
                "https://space.bilibili.com/946974/article",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "pn": "1",
                    "ps": 30,
                    "count": "126",
                    "articles": [
                        {
                            "id": 45123193,
                            "title": "  Apple Creator Studio 上手体验 ",
                            "category": { "id": 15, "name": " 日常 " },
                            "banner_url": "http://i0.hdslb.com/bfs/article/banner.jpg",
                            "image_urls": ["", "//i0.hdslb.com/bfs/new_dyn/cover.png"],
                            "origin_image_urls": ["http://i0.hdslb.com/bfs/article/orig.png"],
                            "publish_time": 1769748398,
                            "ctime": 1769751649,
                            "mtime": 1769751910,
                            "stats": {
                                "view": "1935968",
                                "favorite": "496",
                                "like": 9792,
                                "reply": "392"
                            }
                        },
                        {
                            "id": "5748663",
                            "title": "Banner 回退",
                            "category": null,
                            "banner_url": "http://i0.hdslb.com/bfs/article/banner2.jpg",
                            "image_urls": [],
                            "origin_image_urls": ["http://i0.hdslb.com/bfs/article/orig2.jpg"],
                            "publish_time": 0,
                            "ctime": 1587643765,
                            "mtime": 1587651321,
                            "stats": { "view": 917518, "favorite": 71, "like": 2024, "reply": 215 }
                        },
                        {
                            "id": 4311406,
                            "title": "Origin 回退",
                            "banner_url": "",
                            "image_urls": null,
                            "origin_image_urls": ["//i0.hdslb.com/bfs/article/orig3.jpg"],
                            "publish_time": 0,
                            "ctime": 0,
                            "mtime": 1578469666,
                            "stats": { "view": 512995, "favorite": 82, "like": 1116, "reply": 171 }
                        },
                        {
                            "id": 999,
                            "title": "无封面无时间",
                            "banner_url": "",
                            "image_urls": [],
                            "origin_image_urls": [],
                            "stats": {}
                        },
                        { "id": 0, "title": "zero id" },
                        { "id": 1000, "title": "   " }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .space_articles(946974, 1, SpaceArticleOrder::PublishTime)
            .await
            .expect("space articles");
        assert_eq!(page.page, 1);
        assert_eq!(page.count, 126);
        assert!(!page.clamped(1));
        assert_eq!(page.items.len(), 4);

        let a = &page.items[0];
        assert_eq!(a.cv, 45_123_193);
        assert_eq!(a.title, "Apple Creator Studio 上手体验");
        assert_eq!(a.category, "日常");
        assert_eq!(a.cover, "https://i0.hdslb.com/bfs/new_dyn/cover.png");
        assert_eq!(a.pubdate, 1_769_748_398);
        assert_eq!(a.view, 1_935_968);
        assert_eq!(a.reply, 392);
        assert_eq!(a.like, 9792);
        assert_eq!(a.favorite, 496);

        let b = &page.items[1];
        assert_eq!(b.cv, 5_748_663);
        assert!(b.category.is_empty());
        assert_eq!(b.cover, "https://i0.hdslb.com/bfs/article/banner2.jpg");
        assert_eq!(b.pubdate, 1_587_643_765);

        let c = &page.items[2];
        assert_eq!(c.cover, "https://i0.hdslb.com/bfs/article/orig3.jpg");
        assert_eq!(c.pubdate, 1_578_469_666);

        let d = &page.items[3];
        assert!(d.cover.is_empty());
        assert_eq!(d.pubdate, 0);
        assert_eq!(d.view, 0);
    }

    #[tokio::test]
    async fn space_articles_sends_view_and_fav_sort_params() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/space/article"))
            .and(query_param("sort", "view"))
            .and(query_param("pn", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": { "pn": 1, "ps": 30, "count": 10, "articles": [] }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/space/article"))
            .and(query_param("sort", "fav"))
            .and(query_param("pn", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": { "pn": 1, "ps": 30, "count": 10, "articles": [] }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let p_view = client
            .space_articles(946974, 2, SpaceArticleOrder::View)
            .await
            .expect("view sort");
        assert!(p_view.clamped(2));
        let p_fav = client
            .space_articles(946974, 1, SpaceArticleOrder::Fav)
            .await
            .expect("fav sort");
        assert!(!p_fav.clamped(1));
    }

    #[tokio::test]
    async fn space_articles_handles_empty_user_and_past_end_omitted_keys() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/space/article"))
            .and(query_param("mid", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": { "pn": 1, "ps": 30 }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/space/article"))
            .and(query_param("mid", "946974"))
            .and(query_param("pn", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": { "pn": 20, "ps": 30, "count": 126 }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let empty = client
            .space_articles(1, 1, SpaceArticleOrder::PublishTime)
            .await
            .expect("empty user");
        assert_eq!(empty.count, 0);
        assert!(empty.items.is_empty());

        let past_end = client
            .space_articles(946974, 20, SpaceArticleOrder::PublishTime)
            .await
            .expect("past end");
        assert_eq!(past_end.count, 126);
        assert!(past_end.items.is_empty());
        assert!(!past_end.clamped(20));
    }

    #[tokio::test]
    async fn space_articles_maps_rate_limit_and_v_voucher() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/space/article"))
            .and(query_param("mid", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -799,
                "message": "请求过于频繁",
                "data": {}
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/space/article"))
            .and(query_param("mid", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": { "v_voucher": "v-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let err1 = client
            .space_articles(1, 1, SpaceArticleOrder::PublishTime)
            .await
            .expect_err("rate limit");
        assert!(matches!(err1, Error::RateLimited { .. }), "{err1:?}");

        let err2 = client
            .space_articles(2, 1, SpaceArticleOrder::PublishTime)
            .await
            .expect_err("v_voucher");
        assert!(matches!(err2, Error::RiskVerification { .. }), "{err2:?}");
    }
}
