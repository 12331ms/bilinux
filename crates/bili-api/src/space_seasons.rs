//! UP space collections and series (`seasons_series_list`,
//! `seasons_archives_list`, `series/archives`).
//!
//! All three endpoints accept unsigned GET requests with a desktop browser UA
//! and a `space.bilibili.com` per-request `Referer` (2026-11-27 probe).

use serde_json::Value;

use crate::client::Client;
use crate::error::Result;
use crate::feed::{FeedItem, https_cover};
use crate::space::{i64_field, opt_u64_field, page_u32, str_field, u64_field};

/// Items per `seasons_series_list` request (web & PiliPlus use 20).
pub const SPACE_SEASONS_PS: u32 = 20;

/// Items per `seasons_archives_list` / `series/archives` request.
pub const SEASON_ARCHIVES_PS: u32 = 30;

const SEASON_NAME_PREFIX: &str = "合集·";

/// Whether a UP space collection is a season (合集) or a series (系列).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CollectionKind {
    Season,
    Series,
}

impl CollectionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Season => "合集",
            Self::Series => "系列",
        }
    }
}

/// Unified sort order across seasons (`sort_reverse`) and series (`sort`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollectionSort {
    #[default]
    Default,
    Reverse,
}

impl CollectionSort {
    pub const ALL: [Self; 2] = [Self::Default, Self::Reverse];

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "默认排序",
            Self::Reverse => "倒序排序",
        }
    }
}

/// One season or series entry in `seasons_series_list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceCollection {
    pub id: i64,
    pub mid: i64,
    pub kind: CollectionKind,
    pub title: String,
    pub description: String,
    /// `https` cover URL without size suffix, or empty when missing.
    pub cover: String,
    pub total: u64,
    /// Unix seconds (`ptime` for seasons; `last_update_ts` / `mtime` / `ctime` for series).
    pub updated_at: i64,
}

/// One page of `seasons_series_list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceCollectionsPage {
    pub items: Vec<SpaceCollection>,
    pub page: u32,
    pub total: u64,
}

impl SpaceCollectionsPage {
    /// True when the server pulled `req_page` back to an earlier page.
    pub fn clamped(&self, req_page: u32) -> bool {
        self.page != 0 && self.page != req_page
    }
}

/// Metadata returned on `seasons_archives_list` (`None` on `series/archives`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionMeta {
    pub title: String,
    pub description: String,
    pub cover: String,
    pub total: u64,
    pub updated_at: i64,
}

/// One archive entry inside a season or series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionArchive {
    pub aid: i64,
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub duration: u32,
    pub view: u64,
    /// Present on seasons; `None` on series.
    pub danmaku: Option<u64>,
    pub pubdate: i64,
}

impl CollectionArchive {
    /// Convert into [`FeedItem`] for the shared feed grid.
    pub fn into_feed_item(self, owner_name: &str, owner_mid: i64) -> FeedItem {
        FeedItem {
            bvid: self.bvid,
            cid: 0,
            title: self.title,
            owner_name: owner_name.to_owned(),
            owner_mid,
            cover: self.cover,
            duration: self.duration,
            view: self.view,
            danmaku: self.danmaku,
            like: None,
            pubdate: self.pubdate,
            rank: None,
            dislike: None,
        }
    }
}

/// One page of archives from `seasons_archives_list` or `series/archives`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionArchivesPage {
    pub meta: Option<CollectionMeta>,
    pub items: Vec<CollectionArchive>,
    pub page: u32,
    pub total: u64,
}

impl CollectionArchivesPage {
    /// True when the server pulled `req_page` back to an earlier page.
    pub fn clamped(&self, req_page: u32) -> bool {
        self.page != 0 && self.page != req_page
    }
}

impl Client {
    /// Fetch one page of a UP's seasons and series (`page` is 1-based).
    pub async fn space_seasons_series(&self, mid: i64, page: u32) -> Result<SpaceCollectionsPage> {
        let url = format!(
            "{}/x/polymer/web-space/seasons_series_list",
            self.config().api_base
        );
        let referer = format!("https://space.bilibili.com/{mid}/lists");
        let params = [
            ("mid", mid.to_string()),
            ("page_num", page.to_string()),
            ("page_size", SPACE_SEASONS_PS.to_string()),
        ];
        let data: Value = self.get_json_with(&url, &params, Some(&referer)).await?;
        let parsed = parse_space_collections(&data, mid);
        tracing::debug!(
            target: "bili_api",
            op = "space_seasons_series",
            mid,
            page = parsed.page,
            total = parsed.total,
            n = parsed.items.len(),
            "fetched space collections"
        );
        Ok(parsed)
    }

    /// Fetch one page of videos in a season (`page` is 1-based).
    pub async fn season_archives(
        &self,
        mid: i64,
        season_id: i64,
        page: u32,
        sort: CollectionSort,
    ) -> Result<CollectionArchivesPage> {
        let url = format!(
            "{}/x/polymer/web-space/seasons_archives_list",
            self.config().api_base
        );
        let referer = format!("https://space.bilibili.com/{mid}/lists/{season_id}?type=season");
        let sort_reverse = match sort {
            CollectionSort::Default => "false",
            CollectionSort::Reverse => "true",
        };
        let params = [
            ("mid", mid.to_string()),
            ("season_id", season_id.to_string()),
            ("sort_reverse", sort_reverse.to_owned()),
            ("page_num", page.to_string()),
            ("page_size", SEASON_ARCHIVES_PS.to_string()),
        ];
        let data: Value = self.get_json_with(&url, &params, Some(&referer)).await?;
        let parsed = parse_season_archives(&data);
        tracing::debug!(
            target: "bili_api",
            op = "season_archives",
            mid,
            id = season_id,
            page = parsed.page,
            total = parsed.total,
            n = parsed.items.len(),
            "fetched season archives"
        );
        Ok(parsed)
    }

    /// Fetch one page of videos in a series (`page` is 1-based).
    pub async fn series_archives(
        &self,
        mid: i64,
        series_id: i64,
        page: u32,
        sort: CollectionSort,
    ) -> Result<CollectionArchivesPage> {
        let url = format!("{}/x/series/archives", self.config().api_base);
        let referer = format!("https://space.bilibili.com/{mid}/lists/{series_id}?type=series");
        let sort_str = match sort {
            CollectionSort::Default => "desc",
            CollectionSort::Reverse => "asc",
        };
        let params = [
            ("mid", mid.to_string()),
            ("series_id", series_id.to_string()),
            ("only_normal", "true".to_owned()),
            ("sort", sort_str.to_owned()),
            ("pn", page.to_string()),
            ("ps", SEASON_ARCHIVES_PS.to_string()),
        ];
        let data: Value = self.get_json_with(&url, &params, Some(&referer)).await?;
        let parsed = parse_series_archives(&data);
        tracing::debug!(
            target: "bili_api",
            op = "series_archives",
            mid,
            id = series_id,
            page = parsed.page,
            total = parsed.total,
            n = parsed.items.len(),
            "fetched series archives"
        );
        Ok(parsed)
    }

    /// Unified dispatch for [`CollectionKind`].
    pub async fn collection_archives(
        &self,
        mid: i64,
        kind: CollectionKind,
        id: i64,
        page: u32,
        sort: CollectionSort,
    ) -> Result<CollectionArchivesPage> {
        match kind {
            CollectionKind::Season => self.season_archives(mid, id, page, sort).await,
            CollectionKind::Series => self.series_archives(mid, id, page, sort).await,
        }
    }
}

fn season_title(meta: &Value) -> String {
    let title = str_field(meta, "title").trim();
    if !title.is_empty() {
        return title.to_owned();
    }
    let name = str_field(meta, "name").trim();
    name.strip_prefix(SEASON_NAME_PREFIX)
        .unwrap_or(name)
        .trim()
        .to_owned()
}

fn first_archive_pic(entry: &Value) -> &str {
    entry
        .get("archives")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .map(|a| str_field(a, "pic"))
        .unwrap_or("")
}

fn collection_cover(meta: &Value, entry: &Value) -> String {
    let raw = str_field(meta, "cover").trim();
    let chosen = if !raw.is_empty() {
        raw
    } else {
        first_archive_pic(entry).trim()
    };
    if chosen.is_empty() {
        String::new()
    } else {
        https_cover(chosen)
    }
}

fn series_updated_at(meta: &Value) -> i64 {
    [
        i64_field(meta, "last_update_ts"),
        i64_field(meta, "mtime"),
        i64_field(meta, "ctime"),
    ]
    .into_iter()
    .find(|&ts| ts > 0)
    .unwrap_or(0)
}

fn parse_collection_entry(
    entry: &Value,
    kind: CollectionKind,
    fallback_mid: i64,
) -> Option<SpaceCollection> {
    let meta = entry.get("meta")?;
    let (id, title, updated_at) = match kind {
        CollectionKind::Season => (
            i64_field(meta, "season_id"),
            season_title(meta),
            i64_field(meta, "ptime"),
        ),
        CollectionKind::Series => (
            i64_field(meta, "series_id"),
            str_field(meta, "name").trim().to_owned(),
            series_updated_at(meta),
        ),
    };
    if id <= 0 || title.is_empty() {
        return None;
    }
    let mid = i64_field(meta, "mid");
    Some(SpaceCollection {
        id,
        mid: if mid > 0 { mid } else { fallback_mid },
        kind,
        title,
        description: str_field(meta, "description").trim().to_owned(),
        cover: collection_cover(meta, entry),
        total: u64_field(meta, "total"),
        updated_at,
    })
}

fn parse_space_collections(data: &Value, fallback_mid: i64) -> SpaceCollectionsPage {
    let lists = data.get("items_lists").unwrap_or(&Value::Null);
    let page_val = lists.get("page").unwrap_or(&Value::Null);
    let page = page_val.get("page_num").map(page_u32).unwrap_or(0);
    let total = u64_field(page_val, "total");

    let mut items = Vec::new();
    let mut dropped = 0u32;
    for (key, kind) in [
        ("seasons_list", CollectionKind::Season),
        ("series_list", CollectionKind::Series),
    ] {
        if let Some(arr) = lists.get(key).and_then(Value::as_array) {
            for entry in arr {
                match parse_collection_entry(entry, kind, fallback_mid) {
                    Some(col) => items.push(col),
                    None => dropped += 1,
                }
            }
        }
    }
    if dropped > 0 {
        tracing::debug!(
            target: "bili_api",
            op = "space_seasons_series",
            dropped,
            "dropped malformed collection entries"
        );
    }
    SpaceCollectionsPage { items, page, total }
}

fn parse_season_meta(meta: &Value) -> Option<CollectionMeta> {
    if !meta.is_object() {
        return None;
    }
    let cover_raw = str_field(meta, "cover").trim();
    Some(CollectionMeta {
        title: season_title(meta),
        description: str_field(meta, "description").trim().to_owned(),
        cover: if cover_raw.is_empty() {
            String::new()
        } else {
            https_cover(cover_raw)
        },
        total: u64_field(meta, "total"),
        updated_at: i64_field(meta, "ptime"),
    })
}

fn parse_archive_entry(v: &Value) -> Option<CollectionArchive> {
    let bvid = str_field(v, "bvid").trim();
    if bvid.is_empty() {
        return None;
    }
    let stat = v.get("stat").unwrap_or(&Value::Null);
    let pic = str_field(v, "pic").trim();
    Some(CollectionArchive {
        aid: i64_field(v, "aid"),
        bvid: bvid.to_owned(),
        title: str_field(v, "title").to_owned(),
        cover: if pic.is_empty() {
            String::new()
        } else {
            https_cover(pic)
        },
        duration: u32::try_from(u64_field(v, "duration")).unwrap_or(u32::MAX),
        view: u64_field(stat, "view"),
        danmaku: opt_u64_field(stat, "danmaku"),
        pubdate: i64_field(v, "pubdate"),
    })
}

fn parse_archives_page(
    data: &Value,
    page_key: &str,
    op: &'static str,
    meta: Option<CollectionMeta>,
) -> CollectionArchivesPage {
    let page_val = data.get("page").unwrap_or(&Value::Null);
    let page = page_val.get(page_key).map(page_u32).unwrap_or(0);
    let total = u64_field(page_val, "total");
    let mut items = Vec::new();
    let mut dropped = 0u32;
    if let Some(arr) = data.get("archives").and_then(Value::as_array) {
        for entry in arr {
            match parse_archive_entry(entry) {
                Some(arc) => items.push(arc),
                None => dropped += 1,
            }
        }
    }
    if dropped > 0 {
        tracing::debug!(target: "bili_api", op, dropped, "dropped malformed archive entries");
    }
    CollectionArchivesPage {
        meta,
        items,
        page,
        total,
    }
}

fn parse_season_archives(data: &Value) -> CollectionArchivesPage {
    let meta = data.get("meta").and_then(parse_season_meta);
    parse_archives_page(data, "page_num", "season_archives", meta)
}

fn parse_series_archives(data: &Value) -> CollectionArchivesPage {
    parse_archives_page(data, "num", "series_archives", None)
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
    async fn seasons_series_list_parses_mixed_page_and_fallbacks() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/polymer/web-space/seasons_series_list"))
            .and(query_param("mid", "946974"))
            .and(query_param("page_num", "2"))
            .and(query_param("page_size", "20"))
            .and(query_param_is_missing("w_rid"))
            .and(header("referer", "https://space.bilibili.com/946974/lists"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "items_lists": {
                        "page": { "page_num": "2", "page_size": 20, "total": "32" },
                        "seasons_list": [
                            {
                                "meta": {
                                    "season_id": 100,
                                    "mid": 946974,
                                    "name": "合集·样片日记",
                                    "title": "样片日记",
                                    "description": "简介",
                                    "cover": "//i0.hdslb.com/bfs/a.jpg",
                                    "total": "26",
                                    "ptime": 1785488487
                                },
                                "archives": []
                            },
                            {
                                "meta": {
                                    "season_id": 101,
                                    "name": "合集·无title回退",
                                    "title": "",
                                    "cover": "",
                                    "total": 3,
                                    "ptime": 1700000000
                                },
                                "archives": [
                                    { "pic": "http://i1.hdslb.com/bfs/fallback.jpg" }
                                ]
                            },
                            {
                                "meta": { "season_id": 0, "title": "bad" }
                            }
                        ],
                        "series_list": [
                            {
                                "meta": {
                                    "series_id": "214297",
                                    "mid": "946974",
                                    "name": "视频基础知识科普",
                                    "description": "高质量视频相关知识",
                                    "cover": "http://i1.hdslb.com/bfs/s.jpg",
                                    "total": 13,
                                    "last_update_ts": 0,
                                    "mtime": 1629452540,
                                    "ctime": 1627524176
                                },
                                "archives": []
                            }
                        ]
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .space_seasons_series(946974, 2)
            .await
            .expect("seasons series page");
        assert_eq!(page.page, 2);
        assert_eq!(page.total, 32);
        assert!(!page.clamped(2));
        assert!(page.clamped(3));
        assert_eq!(page.items.len(), 3);

        assert_eq!(page.items[0].kind, CollectionKind::Season);
        assert_eq!(page.items[0].id, 100);
        assert_eq!(page.items[0].title, "样片日记");
        assert_eq!(page.items[0].cover, "https://i0.hdslb.com/bfs/a.jpg");
        assert_eq!(page.items[0].total, 26);

        assert_eq!(page.items[1].id, 101);
        assert_eq!(page.items[1].mid, 946974);
        assert_eq!(page.items[1].title, "无title回退");
        assert_eq!(page.items[1].cover, "https://i1.hdslb.com/bfs/fallback.jpg");

        assert_eq!(page.items[2].kind, CollectionKind::Series);
        assert_eq!(page.items[2].id, 214297);
        assert_eq!(page.items[2].title, "视频基础知识科普");
        assert_eq!(page.items[2].cover, "https://i1.hdslb.com/bfs/s.jpg");
        assert_eq!(page.items[2].updated_at, 1629452540);
    }

    #[tokio::test]
    async fn seasons_series_list_handles_null_arrays_and_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/polymer/web-space/seasons_series_list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "items_lists": {
                        "page": { "page_num": 1, "page_size": 20, "total": 0 },
                        "seasons_list": null,
                        "series_list": []
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client.space_seasons_series(1, 1).await.expect("empty page");
        assert_eq!(page.total, 0);
        assert!(page.items.is_empty());
    }

    #[tokio::test]
    async fn season_archives_parses_meta_sort_and_clamp() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/polymer/web-space/seasons_archives_list"))
            .and(query_param("mid", "946974"))
            .and(query_param("season_id", "2046621"))
            .and(query_param("sort_reverse", "true"))
            .and(query_param("page_num", "2"))
            .and(query_param("page_size", "30"))
            .and(query_param_is_missing("w_rid"))
            .and(header(
                "referer",
                "https://space.bilibili.com/946974/lists/2046621?type=season",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "meta": {
                        "title": "样片日记",
                        "name": "合集·样片日记",
                        "description": "描述",
                        "cover": "http://i0.hdslb.com/c.jpg",
                        "total": 26,
                        "ptime": 1785488487
                    },
                    "page": { "page_num": 1, "page_size": 30, "total": 26 },
                    "archives": [
                        {
                            "aid": "123",
                            "bvid": "BV1c7GA6kEqN",
                            "title": "水下风暴",
                            "pic": "http://i2.hdslb.com/p.jpg",
                            "duration": "1488",
                            "pubdate": 1785488487,
                            "stat": { "view": "10677199", "danmaku": 36996 }
                        },
                        {
                            "aid": 999,
                            "bvid": "",
                            "title": "bad"
                        }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .collection_archives(
                946974,
                CollectionKind::Season,
                2046621,
                2,
                CollectionSort::Reverse,
            )
            .await
            .expect("season archives");
        assert!(page.clamped(2), "echoed page_num 1 != req 2");
        assert_eq!(page.total, 26);
        let meta = page.meta.expect("season meta");
        assert_eq!(meta.title, "样片日记");
        assert_eq!(meta.cover, "https://i0.hdslb.com/c.jpg");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].danmaku, Some(36996));
        assert_eq!(page.items[0].duration, 1488);
        let feed = page.items[0].clone().into_feed_item("影视飓风", 946974);
        assert_eq!(feed.owner_name, "影视飓风");
        assert_eq!(feed.owner_mid, 946974);
        assert_eq!(feed.view, 10_677_199);
    }

    #[tokio::test]
    async fn series_archives_parses_num_page_and_no_danmaku() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/series/archives"))
            .and(query_param("mid", "946974"))
            .and(query_param("series_id", "214297"))
            .and(query_param("only_normal", "true"))
            .and(query_param("sort", "asc"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "30"))
            .and(query_param_is_missing("w_rid"))
            .and(header(
                "referer",
                "https://space.bilibili.com/946974/lists/214297?type=series",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {
                    "page": { "num": 1, "size": 30, "total": 13 },
                    "archives": [
                        {
                            "aid": 12589812,
                            "bvid": "BV1ox411p7JB",
                            "title": "电影镜头",
                            "pic": "http://i1.hdslb.com/s.png",
                            "duration": 413,
                            "pubdate": 1501025748,
                            "stat": { "view": 290991 }
                        }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .collection_archives(
                946974,
                CollectionKind::Series,
                214297,
                1,
                CollectionSort::Reverse,
            )
            .await
            .expect("series archives");
        assert!(page.meta.is_none());
        assert_eq!(page.page, 1);
        assert_eq!(page.total, 13);
        assert!(!page.clamped(1));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].danmaku, None);
        assert_eq!(page.items[0].cover, "https://i1.hdslb.com/s.png");
    }

    #[tokio::test]
    async fn collection_endpoints_map_rate_limit_and_v_voucher() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/polymer/web-space/seasons_series_list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -799,
                "message": "请求过于频繁",
                "data": {}
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/series/archives"))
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
            .space_seasons_series(1, 1)
            .await
            .expect_err("rate limit");
        assert!(matches!(err1, Error::RateLimited { .. }), "{err1:?}");

        let err2 = client
            .series_archives(1, 2, 1, CollectionSort::Default)
            .await
            .expect_err("v_voucher");
        assert!(matches!(err2, Error::RiskVerification { .. }), "{err2:?}");
    }
}
