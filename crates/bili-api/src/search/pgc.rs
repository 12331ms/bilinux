//! Bangumi and film/TV search (`search/type`, `search_type=media_bangumi` and `media_ft`).

use std::fmt;

use serde_json::Value;

use super::{i64_field, page_u32, parse_entries, str_field, strip_highlight, wrong_type};
use crate::client::Client;
use crate::error::Result;
use crate::feed::https_cover;
use crate::pgc::positive_id;

/// One PGC search result (`media_bangumi` or `media_ft`).
#[derive(Clone, PartialEq)]
pub struct PgcSearchItem {
    pub season_id: u64,
    pub media_id: u64,
    pub season_type: u32,
    pub season_type_name: String,
    /// Highlight tags stripped.
    pub title: String,
    /// `https` cover URL; may be empty.
    pub cover: String,
    pub areas: String,
    pub styles: String,
    pub index_show: String,
    pub desc: String,
    pub pubtime: i64,
    pub fix_pubtime_str: String,
    pub badge: String,
    /// Only present when `media_score.score > 0.0`.
    pub score: Option<f64>,
    pub ep_size: u32,
}

impl fmt::Debug for PgcSearchItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcSearchItem")
            .field("season_id", &self.season_id)
            .field("season_type", &self.season_type)
            .field("ep_size", &self.ep_size)
            .field("has_score", &self.score.is_some())
            .finish_non_exhaustive()
    }
}

/// One page of PGC search results plus `numPages`.
#[derive(Debug, Clone)]
pub struct PgcSearchPage {
    pub items: Vec<PgcSearchItem>,
    pub num_pages: u32,
}

impl Client {
    pub async fn search_pgc_bangumi(&self, keyword: &str, page: u32) -> Result<PgcSearchPage> {
        self.search_pgc("media_bangumi", "search_pgc_bangumi", keyword, page)
            .await
    }

    pub async fn search_pgc_ft(&self, keyword: &str, page: u32) -> Result<PgcSearchPage> {
        self.search_pgc("media_ft", "search_pgc_ft", keyword, page)
            .await
    }

    async fn search_pgc(
        &self,
        search_type: &'static str,
        op: &'static str,
        keyword: &str,
        page: u32,
    ) -> Result<PgcSearchPage> {
        let data = self
            .search_type(search_type, keyword, page, Vec::new())
            .await?;
        let parser = if search_type == "media_bangumi" {
            bangumi_from_value
        } else {
            ft_from_value
        };
        let items = parse_entries(op, &data.result, parser);
        let num_pages = page_u32(&data.num_pages);
        tracing::debug!(
            target: "bili_api",
            op,
            page,
            num_pages,
            n = items.len(),
            "pgc search"
        );
        Ok(PgcSearchPage { items, num_pages })
    }
}

fn bangumi_from_value(v: &Value) -> Option<PgcSearchItem> {
    parse_pgc_search("media_bangumi", v)
}

fn ft_from_value(v: &Value) -> Option<PgcSearchItem> {
    parse_pgc_search("media_ft", v)
}

fn clean_str(v: &Value, key: &str) -> String {
    let raw = str_field(v, key).trim();
    if raw.chars().any(char::is_control) {
        String::new()
    } else {
        raw.to_owned()
    }
}

fn parse_pgc_search(expected_type: &str, v: &Value) -> Option<PgcSearchItem> {
    if wrong_type(v, expected_type) {
        return None;
    }
    // Never substitute `media_id` for `season_id`.
    let primary = v.get("season_id").and_then(positive_id);
    let alt = v.get("pgc_season_id").and_then(positive_id);
    if let (Some(a), Some(b)) = (primary, alt)
        && a != b
    {
        return None;
    }
    let season_id = primary.or(alt)?;
    let title = strip_highlight(str_field(v, "title")).trim().to_owned();
    if title.is_empty() || title.chars().any(char::is_control) {
        return None;
    }
    let raw_cover = str_field(v, "cover").trim();
    let cover = if raw_cover.is_empty() {
        String::new()
    } else {
        https_cover(raw_cover)
    };
    let score = v
        .get("media_score")
        .and_then(|m| m.get("score"))
        .and_then(Value::as_f64)
        .filter(|s| s.is_finite() && *s > 0.0);
    let badge = v
        .get("badges")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .map(|b| clean_str(b, "text"))
                .find(|s| !s.is_empty())
        })
        .unwrap_or_default();
    let media_id = v.get("media_id").and_then(positive_id).unwrap_or(0);
    let season_type = v
        .get("season_type")
        .and_then(positive_id)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    let ep_size = v
        .get("ep_size")
        .and_then(positive_id)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);

    Some(PgcSearchItem {
        season_id,
        media_id,
        season_type,
        season_type_name: clean_str(v, "season_type_name"),
        title,
        cover,
        areas: clean_str(v, "areas"),
        styles: clean_str(v, "styles"),
        index_show: clean_str(v, "index_show"),
        desc: clean_str(v, "desc"),
        pubtime: i64_field(v, "pubtime"),
        fix_pubtime_str: clean_str(v, "fix_pubtime_str"),
        badge,
        score,
        ep_size,
    })
}

#[cfg(test)]
mod tests {
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn search_pgc_bangumi_and_ft_parse_strip_highlight_and_keep_season_id() {
        let server = MockServer::start().await;
        mount_nav(&server).await;

        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "media_bangumi"))
            .and(query_param("keyword", "世界"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {
                    "page": 1,
                    "numPages": 4,
                    "result": [
                        {
                            "type": "media_bangumi",
                            "media_id": 4152,
                            "season_id": 4152,
                            "title": "尽管如此<em class=\"keyword\">世界</em>依然美丽",
                            "cover": "http://i0.hdslb.com/bfs/bangumi/a.jpg",
                            "season_type": 1,
                            "season_type_name": "番剧",
                            "areas": "日本",
                            "styles": "少女/治愈",
                            "index_show": "全12话",
                            "ep_size": 12,
                            "badges": null,
                            "media_score": {"score": 9.5, "user_count": 7459}
                        },
                        {
                            "type": "media_bangumi",
                            "media_id": 9999,
                            "season_id": 0,
                            "title": "无season_id应丢弃"
                        },
                        {
                            "type": "media_bangumi",
                            "media_id": 100,
                            "season_id": 101,
                            "pgc_season_id": 102,
                            "title": "冲突ID应丢弃"
                        },
                        {
                            "type": "media_ft",
                            "media_id": 200,
                            "season_id": 201,
                            "title": "类型不匹配应丢弃"
                        }
                    ]
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "media_ft"))
            .and(query_param("keyword", "世界"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {
                    "page": 1,
                    "numPages": 5,
                    "result": [
                        {
                            "type": "media_ft",
                            "media_id": 28337700,
                            "season_id": 41863,
                            "title": "<em class=\"keyword\">世界</em>历史",
                            "cover": "http://i0.hdslb.com/bfs/bangumi/ft.jpg",
                            "season_type": 3,
                            "season_type_name": "纪录片",
                            "areas": "中国大陆",
                            "styles": "历史/人文",
                            "index_show": "全100集",
                            "ep_size": 100,
                            "badges": [{"text": "大会员", "bg_color": "#FB7299"}],
                            "media_score": {"score": 0, "user_count": 0}
                        }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let b = client
            .search_pgc_bangumi("世界", 1)
            .await
            .expect("bangumi search");
        assert_eq!(b.num_pages, 4);
        assert_eq!(b.items.len(), 1);
        assert_eq!(b.items[0].season_id, 4152);
        assert_eq!(b.items[0].title, "尽管如此世界依然美丽");
        assert_eq!(b.items[0].score, Some(9.5));
        assert!(b.items[0].badge.is_empty());

        let ft = client.search_pgc_ft("世界", 1).await.expect("ft search");
        assert_eq!(ft.num_pages, 5);
        assert_eq!(ft.items.len(), 1);
        assert_eq!(ft.items[0].season_id, 41_863);
        assert_eq!(ft.items[0].media_id, 28_337_700);
        assert_eq!(ft.items[0].title, "世界历史");
        assert_eq!(ft.items[0].badge, "大会员");
        assert_eq!(ft.items[0].score, None, "0/0 score maps to None");
        let dbg = format!("{:?}", ft.items[0]);
        assert!(!dbg.contains("世界历史"));
        assert!(!dbg.contains("hdslb.com"));
    }

    #[tokio::test]
    async fn search_pgc_missing_result_key_is_empty_and_v_voucher_is_risk() {
        let server = MockServer::start().await;
        mount_nav(&server).await;

        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "media_bangumi"))
            .and(query_param("page", "60"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {"page": 60, "pagesize": 20, "numPages": 0, "numResults": 0}
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "media_ft"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {"v_voucher": "voucher_test"}
            })))
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let empty = client
            .search_pgc_bangumi("世界", 60)
            .await
            .expect("missing result key is empty");
        assert!(empty.items.is_empty());
        assert_eq!(empty.num_pages, 0);

        let err = client
            .search_pgc_ft("世界", 1)
            .await
            .expect_err("v_voucher maps to RiskVerification");
        assert!(matches!(err, Error::RiskVerification { .. }));
    }
}
