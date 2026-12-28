//! PGC channel discovery (recommend, rank, index) for 番剧 and 影视 tabs.

use std::fmt;

use serde_json::Value;

use super::decode::{clean_text, media_url, positive_id};
use crate::feed::https_cover;
use crate::{Client, Result};

const OP_RECOMMEND: &str = "pgc_channel_recommend";
const OP_RANK: &str = "pgc_rank";
const OP_INDEX: &str = "pgc_index";

pub const PGC_INDEX_PS: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgcChannel {
    Bangumi,
    Cinema,
}

impl PgcChannel {
    pub fn from_season_type(season_type: u64) -> Self {
        match season_type {
            1 | 4 => Self::Bangumi,
            _ => Self::Cinema,
        }
    }

    pub fn follow_list_type(self) -> u8 {
        match self {
            Self::Bangumi => 1,
            Self::Cinema => 2,
        }
    }

    fn path_segment(self) -> &'static str {
        match self {
            Self::Bangumi => "bangumi",
            Self::Cinema => "cinema",
        }
    }

    pub fn categories(self) -> &'static [PgcCategory] {
        match self {
            Self::Bangumi => &BANGUMI_CATEGORIES,
            Self::Cinema => &CINEMA_CATEGORIES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgcCategory {
    Bangumi,
    Guochuang,
    Movie,
    Tv,
    Documentary,
    Variety,
}

pub const BANGUMI_CATEGORIES: [PgcCategory; 2] = [PgcCategory::Bangumi, PgcCategory::Guochuang];
pub const CINEMA_CATEGORIES: [PgcCategory; 4] = [
    PgcCategory::Movie,
    PgcCategory::Tv,
    PgcCategory::Documentary,
    PgcCategory::Variety,
];

impl PgcCategory {
    pub fn season_type(self) -> u32 {
        match self {
            Self::Bangumi => 1,
            Self::Guochuang => 4,
            Self::Movie => 2,
            Self::Tv => 5,
            Self::Documentary => 3,
            Self::Variety => 7,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bangumi => "番剧",
            Self::Guochuang => "国创",
            Self::Movie => "电影",
            Self::Tv => "电视剧",
            Self::Documentary => "纪录片",
            Self::Variety => "综艺",
        }
    }

    pub fn channel(self) -> PgcChannel {
        match self {
            Self::Bangumi | Self::Guochuang => PgcChannel::Bangumi,
            Self::Movie | Self::Tv | Self::Documentary | Self::Variety => PgcChannel::Cinema,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgcIndexOrder {
    Play,
    Update,
    Score,
}

impl PgcIndexOrder {
    pub fn as_param(self) -> &'static str {
        match self {
            Self::Play => "2",
            Self::Update => "0",
            Self::Score => "4",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PgcCardItem {
    pub season_id: u64,
    pub season_type: u32,
    pub title: String,
    pub cover: String,
    pub badge: String,
    pub index_show: String,
    pub subtitle: String,
    pub score: String,
    pub rank: Option<u32>,
}

impl fmt::Debug for PgcCardItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcCardItem")
            .field("season_id", &self.season_id)
            .field("season_type", &self.season_type)
            .field("rank", &self.rank)
            .field("has_cover", &(!self.cover.is_empty()))
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PgcRecommendPage {
    pub items: Vec<PgcCardItem>,
    pub next_cursor: Option<String>,
    pub has_next: bool,
}

impl fmt::Debug for PgcRecommendPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcRecommendPage")
            .field("count", &self.items.len())
            .field("has_next", &self.has_next)
            .field("has_cursor", &self.next_cursor.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PgcIndexPage {
    pub items: Vec<PgcCardItem>,
    pub has_next: bool,
}

impl fmt::Debug for PgcIndexPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcIndexPage")
            .field("count", &self.items.len())
            .field("has_next", &self.has_next)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub async fn pgc_channel_recommend(
        &self,
        channel: PgcChannel,
        cursor: Option<&str>,
    ) -> Result<PgcRecommendPage> {
        let url = format!(
            "{}/pgc/page/pc/{}/tab",
            self.config().api_base,
            channel.path_segment()
        );
        let req_cursor = cursor.map(str::trim).filter(|s| !s.is_empty());
        let params: Vec<(&str, String)> = match req_cursor {
            Some(c) => vec![("cursor", c.to_owned())],
            None => Vec::new(),
        };
        let data: Value = self
            .get_json(&url, &params)
            .await
            .map_err(super::read_error)?;
        if data.is_null() {
            return Ok(PgcRecommendPage {
                items: Vec::new(),
                next_cursor: None,
                has_next: false,
            });
        }
        let is_first = req_cursor.is_none();
        let mut items = Vec::new();
        let mut dropped = 0u32;
        if let Some(modules) = data.get("modules").and_then(Value::as_array) {
            for module in modules {
                let style = module.get("style").and_then(Value::as_str).unwrap_or("");
                let allowed = match style {
                    "follow" => false,
                    "v_card" => is_first,
                    "double_feed" => true,
                    _ => false,
                };
                if !allowed {
                    continue;
                }
                let Some(entries) = module.get("items").and_then(Value::as_array) else {
                    continue;
                };
                for raw in entries {
                    match parse_tab_item(raw) {
                        Some(card) => items.push(card),
                        None => dropped += 1,
                    }
                }
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = OP_RECOMMEND,
                dropped,
                "dropped malformed pgc channel items"
            );
        }
        let next_cursor =
            parse_cursor(data.get("next_cursor")).filter(|c| req_cursor.is_none_or(|req| req != c));
        let has_next = is_truthy(data.get("has_next")) && next_cursor.is_some();
        tracing::debug!(
            target: "bili_api",
            op = OP_RECOMMEND,
            channel = channel.path_segment(),
            n = items.len(),
            has_next,
            "pgc channel recommend"
        );
        Ok(PgcRecommendPage {
            items,
            next_cursor,
            has_next,
        })
    }

    pub async fn pgc_rank(&self, category: PgcCategory) -> Result<Vec<PgcCardItem>> {
        let url = format!("{}/pgc/season/rank/web/list", self.config().api_base);
        let st = category.season_type().to_string();
        let params = [("day", "3".to_owned()), ("season_type", st)];
        let data: Value = self
            .get_json(&url, &params)
            .await
            .map_err(super::read_error)?;
        let Some(entries) = data.get("list").and_then(Value::as_array) else {
            return Ok(Vec::new());
        };
        let mut items = Vec::with_capacity(entries.len());
        let mut dropped = 0u32;
        for (idx, raw) in entries.iter().enumerate() {
            let rank = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            match parse_rank_item(raw, rank, category.season_type()) {
                Some(card) => items.push(card),
                None => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = OP_RANK,
                dropped,
                "dropped malformed pgc rank items"
            );
        }
        tracing::debug!(
            target: "bili_api",
            op = OP_RANK,
            season_type = category.season_type(),
            n = items.len(),
            "pgc rank"
        );
        Ok(items)
    }

    pub async fn pgc_index(
        &self,
        category: PgcCategory,
        order: PgcIndexOrder,
        page: u32,
    ) -> Result<PgcIndexPage> {
        let url = format!("{}/pgc/season/index/result", self.config().api_base);
        let st = category.season_type().to_string();
        let params = [
            ("st", st.clone()),
            ("season_type", st),
            ("order", order.as_param().to_owned()),
            ("page", page.max(1).to_string()),
            ("pagesize", PGC_INDEX_PS.to_string()),
            ("type", "1".to_owned()),
        ];
        let data: Value = self
            .get_json(&url, &params)
            .await
            .map_err(super::read_error)?;
        let mut items = Vec::new();
        let mut dropped = 0u32;
        if let Some(entries) = data.get("list").and_then(Value::as_array) {
            items.reserve(entries.len());
            for raw in entries {
                match parse_index_item(raw, category.season_type()) {
                    Some(card) => items.push(card),
                    None => dropped += 1,
                }
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = OP_INDEX,
                dropped,
                "dropped malformed pgc index items"
            );
        }
        let has_next = is_truthy(data.get("has_next"));
        tracing::debug!(
            target: "bili_api",
            op = OP_INDEX,
            season_type = category.season_type(),
            page = page.max(1),
            n = items.len(),
            has_next,
            "pgc index"
        );
        Ok(PgcIndexPage { items, has_next })
    }
}

fn parse_cursor(v: Option<&Value>) -> Option<String> {
    let raw = match v? {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.as_u64()?.to_string(),
        _ => return None,
    };
    if raw.is_empty() || raw == "0" || raw.chars().any(char::is_control) {
        return None;
    }
    Some(raw)
}

fn is_truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|i| i != 0),
        Some(Value::String(s)) => {
            let t = s.trim();
            t == "1" || t.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

fn sanitize_cover(op: &'static str, raw: Option<&Value>) -> String {
    let s = clean_text(raw);
    if s.is_empty() {
        return String::new();
    }
    let https = https_cover(&s);
    if media_url(&Value::String(https.clone()), op, ".cover").is_ok() {
        https
    } else {
        String::new()
    }
}

fn badge_text(v: &Value) -> String {
    let from_info = clean_text(v.get("badge_info").and_then(|b| b.get("text")));
    if !from_info.is_empty() {
        return from_info;
    }
    clean_text(v.get("badge"))
}

fn season_type_of(v: &Value, default: u32) -> u32 {
    v.get("season_type")
        .and_then(positive_id)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(default)
}

fn looks_like_score(s: &str) -> bool {
    let t = s.trim();
    let num = t.strip_suffix('分').unwrap_or(t);
    !num.is_empty() && num.parse::<f64>().is_ok_and(|x| x.is_finite() && x > 0.0)
}

fn parse_tab_item(v: &Value) -> Option<PgcCardItem> {
    // Never read `episode_id` or `media_id`: channel items open as Season(season_id).
    let season_id = positive_id(v.get("season_id")?)?;
    let title = clean_text(v.get("title"));
    if title.is_empty() {
        return None;
    }
    let cover = sanitize_cover(OP_RECOMMEND, v.get("cover"));
    let badge = badge_text(v);
    let br_text = clean_text(v.get("bottom_right_badge").and_then(|b| b.get("text")));
    let (score, br_index) = if looks_like_score(&br_text) {
        let formatted = if br_text.ends_with('分') {
            br_text
        } else {
            format!("{br_text}分")
        };
        (formatted, String::new())
    } else {
        (String::new(), br_text)
    };
    let index_show = [
        br_index,
        clean_text(v.get("new_ep").and_then(|e| e.get("index_show"))),
        clean_text(v.get("stat").and_then(|s| s.get("follow_view"))),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();
    let subtitle = [clean_text(v.get("sub_title")), clean_text(v.get("desc"))]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    Some(PgcCardItem {
        season_id,
        season_type: season_type_of(v, 0),
        title,
        cover,
        badge,
        index_show,
        subtitle,
        score,
        rank: None,
    })
}

fn parse_rank_item(v: &Value, rank: u32, fallback_type: u32) -> Option<PgcCardItem> {
    let season_id = positive_id(v.get("season_id")?)?;
    let title = clean_text(v.get("title"));
    if title.is_empty() {
        return None;
    }
    let mut cover = sanitize_cover(OP_RANK, v.get("cover"));
    if cover.is_empty() {
        cover = sanitize_cover(OP_RANK, v.get("ss_horizontal_cover"));
    }
    let index_show = [
        clean_text(v.get("new_ep").and_then(|e| e.get("index_show"))),
        clean_text(v.get("desc")),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();
    let desc = clean_text(v.get("desc"));
    let subtitle = if desc != index_show {
        desc
    } else {
        String::new()
    };
    let raw_rating = clean_text(v.get("rating"));
    let score = if looks_like_score(&raw_rating) {
        raw_rating
    } else {
        String::new()
    };
    Some(PgcCardItem {
        season_id,
        season_type: season_type_of(v, fallback_type),
        title,
        cover,
        badge: badge_text(v),
        index_show,
        subtitle,
        score,
        rank: Some(rank),
    })
}

fn parse_index_item(v: &Value, fallback_type: u32) -> Option<PgcCardItem> {
    let season_id = positive_id(v.get("season_id")?)?;
    let title = clean_text(v.get("title"));
    if title.is_empty() {
        return None;
    }
    let raw_score = clean_text(v.get("score"));
    let score = if looks_like_score(&raw_score) {
        if raw_score.ends_with('分') {
            raw_score
        } else {
            format!("{raw_score}分")
        }
    } else {
        String::new()
    };
    let subtitle = [clean_text(v.get("order")), clean_text(v.get("subTitle"))]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    Some(PgcCardItem {
        season_id,
        season_type: season_type_of(v, fallback_type),
        title,
        cover: sanitize_cover(OP_INDEX, v.get("cover")),
        badge: badge_text(v),
        index_show: clean_text(v.get("index_show")),
        subtitle,
        score,
        rank: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn pgc_channel_recommend_first_page_reads_v_card_and_double_feed_skipping_follow() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pgc/page/pc/cinema/tab"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {
                    "has_next": 1,
                    "next_cursor": "30",
                    "modules": [
                        {
                            "style": "follow",
                            "items": [{"season_id": 999, "title": "我的追剧"}]
                        },
                        {
                            "style": "banner",
                            "items": [{"season_id": 888, "title": "运营横幅"}]
                        },
                        {
                            "style": "v_card",
                            "items": [
                                {
                                    "season_id": 317366,
                                    "season_type": 2,
                                    "title": "欢迎来龙餐馆",
                                    "cover": "http://i0.hdslb.com/bfs/bangumi/a.png",
                                    "badge_info": {"text": "大会员", "bg_color": "#FB7299"},
                                    "bottom_right_badge": {"text": "9.8"},
                                    "desc": "好好吃饭"
                                },
                                {
                                    "season_id": 0,
                                    "title": "坏条目"
                                }
                            ]
                        },
                        {
                            "style": "double_feed",
                            "items": [
                                {
                                    "season_id": 340526,
                                    "episode_id": 340526,
                                    "season_type": 5,
                                    "title": "洛基 第一季",
                                    "cover": "//i0.hdslb.com/bfs/bangumi/b.jpg",
                                    "new_ep": {"index_show": "全6集"},
                                    "sub_title": "诡计之神"
                                }
                            ]
                        }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .pgc_channel_recommend(PgcChannel::Cinema, None)
            .await
            .expect("first page");
        assert!(page.has_next);
        assert_eq!(page.next_cursor.as_deref(), Some("30"));
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].season_id, 317_366);
        assert_eq!(
            page.items[0].cover,
            "https://i0.hdslb.com/bfs/bangumi/a.png"
        );
        assert_eq!(page.items[0].score, "9.8分");
        assert_eq!(page.items[1].season_id, 340_526);
        assert_eq!(
            page.items[1].cover,
            "https://i0.hdslb.com/bfs/bangumi/b.jpg"
        );
        assert_eq!(page.items[1].index_show, "全6集");

        let dbg = format!("{page:?} {:?}", page.items[0]);
        assert!(!dbg.contains("欢迎来龙餐馆"));
        assert!(!dbg.contains("hdslb.com"));
    }

    #[tokio::test]
    async fn pgc_channel_recommend_cursor_page_uses_cursor_param_and_double_feed_only() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pgc/page/pc/bangumi/tab"))
            .and(query_param("cursor", "16"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {
                    "has_next": 1,
                    "next_cursor": "0",
                    "modules": [
                        {
                            "style": "v_card",
                            "items": [{"season_id": 111, "title": "首屏重复区"}]
                        },
                        {
                            "style": "double_feed",
                            "items": [{"season_id": 222, "episode_id": 733316, "title": "猜你喜欢"}]
                        }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .pgc_channel_recommend(PgcChannel::Bangumi, Some("16"))
            .await
            .expect("cursor page");
        assert_eq!(page.items.len(), 1, "v_card ignored on cursor pages");
        assert_eq!(page.items[0].season_id, 222);
        assert_eq!(page.next_cursor, None);
        assert!(!page.has_next, "next_cursor == '0' ends pagination");

        // Unchanged cursor also forces has_next = false.
        let server2 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pgc/page/pc/bangumi/tab"))
            .and(query_param("cursor", "32"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {"has_next": 1, "next_cursor": "32", "modules": []}
            })))
            .mount(&server2)
            .await;
        let same = mock_client(&server2)
            .await
            .pgc_channel_recommend(PgcChannel::Bangumi, Some("32"))
            .await
            .expect("same cursor");
        assert!(!same.has_next);
        assert!(same.next_cursor.is_none());
    }

    #[tokio::test]
    async fn pgc_rank_uses_season_rank_web_list_and_preserves_rank_slots_on_bad_items() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pgc/season/rank/web/list"))
            .and(query_param("day", "3"))
            .and(query_param("season_type", "7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {
                    "list": [
                        {
                            "season_id": 300163,
                            "title": "综艺一",
                            "cover": "http://i0.hdslb.com/bfs/bangumi/r1.png",
                            "badge_info": {"text": "大会员"},
                            "new_ep": {"index_show": "更新至第10期"},
                            "rating": "9.1分"
                        },
                        {
                            "season_id": 0,
                            "title": "坏条目占位"
                        },
                        {
                            "season_id": 300165,
                            "title": "综艺三",
                            "cover": "",
                            "ss_horizontal_cover": "https://i0.hdslb.com/bfs/bangumi/r3h.png",
                            "desc": "全12期"
                        }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let items = mock_client(&server)
            .await
            .pgc_rank(PgcCategory::Variety)
            .await
            .expect("variety rank");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].rank, Some(1));
        assert_eq!(items[0].season_type, 7);
        assert_eq!(items[1].rank, Some(3), "dropped entry keeps rank slot 2");
        assert_eq!(items[1].cover, "https://i0.hdslb.com/bfs/bangumi/r3h.png");
    }

    #[tokio::test]
    async fn pgc_index_paginates_handles_null_list_end_and_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pgc/season/index/result"))
            .and(query_param("st", "2"))
            .and(query_param("season_type", "2"))
            .and(query_param("order", "4"))
            .and(query_param("page", "1"))
            .and(query_param("pagesize", "20"))
            .and(query_param("type", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {
                    "has_next": 1,
                    "list": [
                        {
                            "season_id": 40001,
                            "season_type": 2,
                            "title": "电影一",
                            "cover": "http://i0.hdslb.com/bfs/bangumi/m1.png",
                            "badge_info": {"text": "独家"},
                            "index_show": "全1集",
                            "order": "1.2亿次播放",
                            "score": "9.4"
                        }
                    ]
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/pgc/season/index/result"))
            .and(query_param("page", "9999"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {"has_next": 0, "list": null}
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/pgc/season/index/result"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -400,
                "message": "bad"
            })))
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let p1 = client
            .pgc_index(PgcCategory::Movie, PgcIndexOrder::Score, 1)
            .await
            .expect("index page 1");
        assert!(p1.has_next);
        assert_eq!(p1.items.len(), 1);
        assert_eq!(p1.items[0].score, "9.4分");

        let p_end = client
            .pgc_index(PgcCategory::Movie, PgcIndexOrder::Score, 9999)
            .await
            .expect("null list end");
        assert!(!p_end.has_next);
        assert!(p_end.items.is_empty());

        let err = client
            .pgc_index(PgcCategory::Movie, PgcIndexOrder::Score, 2)
            .await
            .expect_err("api error");
        assert!(matches!(err, Error::Api { code: -400, .. }));
    }
}
