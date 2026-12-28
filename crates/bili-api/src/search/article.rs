//! Article (专栏) search (`search/type`, `search_type=article`).
//!
//! 20 per page, `numPages` at most 50. Past-the-end pages echo the page
//! number with `numPages: 0` and an empty or missing `result`.

use serde_json::Value;

use super::{
    i64_field, page_u32, parse_entries, str_field, strip_highlight, u64_field, wrong_type,
};
use crate::client::Client;
use crate::error::Result;
use crate::feed::https_cover;

/// Article result ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArticleOrder {
    #[default]
    TotalRank,
    /// Newest first.
    Pubdate,
    /// Most read.
    Click,
}

impl ArticleOrder {
    fn as_str(self) -> &'static str {
        match self {
            ArticleOrder::TotalRank => "totalrank",
            ArticleOrder::Pubdate => "pubdate",
            ArticleOrder::Click => "click",
        }
    }
}

/// One article result.
#[derive(Debug, Clone)]
pub struct ArticleItem {
    /// cv number (`id`); open with [`crate::ArticleRef::Cv`].
    pub cv: u64,
    /// Highlight tags stripped.
    pub title: String,
    pub author: String,
    pub mid: i64,
    /// First of `image_urls`, `https`; empty when the entry has none.
    pub cover: String,
    pub view: u64,
    pub reply: u64,
    /// Unix seconds (`pub_time`).
    pub pubdate: i64,
}

/// One page of articles plus the server's page count.
#[derive(Debug, Clone)]
pub struct ArticlePage {
    pub items: Vec<ArticleItem>,
    /// `numPages`; 0 past the end or when absent.
    pub num_pages: u32,
}

impl Client {
    /// Search articles by keyword (1-based `page`). End detection is the
    /// caller's: an empty page is the end, `num_pages` a precheck.
    pub async fn search_articles(
        &self,
        keyword: &str,
        page: u32,
        order: ArticleOrder,
    ) -> Result<ArticlePage> {
        let extra = vec![("order", order.as_str().to_owned())];
        let data = self.search_type("article", keyword, page, extra).await?;
        let items = parse_entries("search_articles", &data.result, article_from_value);
        let num_pages = page_u32(&data.num_pages);
        tracing::debug!(
            target: "bili_api",
            op = "search_articles",
            page,
            num_pages,
            n = items.len(),
            "article search"
        );
        Ok(ArticlePage { items, num_pages })
    }
}

fn article_from_value(v: &Value) -> Option<ArticleItem> {
    if wrong_type(v, "article") {
        return None;
    }
    let cv = u64_field(v, "id");
    if cv == 0 {
        return None;
    }
    let cover = v
        .get("image_urls")
        .and_then(Value::as_array)
        .and_then(|urls| {
            urls.iter()
                .filter_map(Value::as_str)
                .find(|s| !s.is_empty())
        })
        .map(https_cover)
        .unwrap_or_default();
    let pubdate = match i64_field(v, "pub_time") {
        0 => i64_field(v, "pubdate"),
        t => t,
    };
    Some(ArticleItem {
        cv,
        title: strip_highlight(str_field(v, "title")),
        author: str_field(v, "author").to_owned(),
        mid: i64_field(v, "mid"),
        cover,
        view: u64_field(v, "view"),
        reply: u64_field(v, "reply"),
        pubdate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn article(id: serde_json::Value) -> serde_json::Value {
        json!({
            "type": "article",
            "id": id,
            "mid": 381100162,
            "author": "作者",
            "title": "<em class=\"keyword\">影视飓风</em>专栏",
            "desc": "摘要",
            "image_urls": [
                "//i0.hdslb.com/bfs/article/a.png",
                "//i0.hdslb.com/bfs/new_dyn/b.png"
            ],
            "view": 32611,
            "like": 47,
            "reply": 23,
            "pub_time": 1730775060,
            "pubdate": 1730775060,
            "category_name": "日常",
            "template_id": 3
        })
    }

    #[tokio::test]
    async fn search_articles_parses_and_drops_bad_entries() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        let mut no_image = article(json!("39698212"));
        no_image["image_urls"] = json!([]);
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "article"))
            .and(query_param("keyword", "影视飓风"))
            .and(query_param("order", "pubdate"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"page": 1, "pagesize": 20, "numPages": 50, "result": [
                    article(json!(39698211)),
                    {"type": "article", "title": "无 id"},
                    no_image
                ]}
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_articles("影视飓风", 1, ArticleOrder::Pubdate)
            .await
            .expect("articles");
        assert_eq!(page.num_pages, 50);
        assert_eq!(page.items.len(), 2);
        let a = &page.items[0];
        assert_eq!(a.cv, 39_698_211);
        assert_eq!(a.title, "影视飓风专栏");
        assert_eq!(a.author, "作者");
        assert_eq!(a.mid, 381_100_162);
        assert_eq!(a.cover, "https://i0.hdslb.com/bfs/article/a.png");
        assert_eq!(a.view, 32_611);
        assert_eq!(a.reply, 23);
        assert_eq!(a.pubdate, 1_730_775_060);
        assert_eq!(page.items[1].cv, 39_698_212, "string id accepted");
        assert!(page.items[1].cover.is_empty());
    }

    #[tokio::test]
    async fn search_articles_past_the_end_without_result_key() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("page", "60"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"page": 60, "pagesize": 20, "numResults": 0, "numPages": 0}
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_articles("影视飓风", 60, ArticleOrder::TotalRank)
            .await
            .expect("articles");
        assert!(page.items.is_empty());
        assert_eq!(page.num_pages, 0);
    }

    #[tokio::test]
    async fn search_articles_v_voucher_maps_to_risk_verification() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"v_voucher": "voucher-1"}
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .search_articles("x", 1, ArticleOrder::Click)
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }
}
