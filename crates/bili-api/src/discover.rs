//! Discovery lists: popular (综合热门), weekly picks (每周必看), precious
//! (入站必刷), leaderboards (排行榜) and region recommendation feeds.
//!
//! Every list item is an archive object mapped into [`FeedItem`]. Only the
//! weekly single-issue endpoint is WBI-signed (unsigned it returns -352);
//! the others must not be signed. Items are parsed one by one so a malformed
//! entry is dropped instead of failing the whole list.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::Result;
use crate::feed::{FeedItem, https_cover};

/// Page size of [`Client::popular`].
pub const POPULAR_PS: u32 = 20;
/// Batch size of [`Client::region_feed`].
pub const REGION_FEED_CNT: u32 = 15;

/// One main video region (tidv2, the numbering the web channel pages use).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub tid: u32,
    pub name: &'static str,
}

const fn region(tid: u32, name: &'static str) -> Region {
    Region { tid, name }
}

/// Main video regions in the web channel-bar order. Source: the channel
/// config in the www.bilibili.com home bundle, captured 2026-11-23. Only
/// main regions: sub-regions return -400 on both `region/feed/rcmd` and
/// `ranking/v2`. PGC channels (番剧, 国创, …) are not video regions. tid 1028
/// is not in the captured channel config and is left out.
pub const REGIONS: &[Region] = &[
    region(1005, "动画"),
    region(1008, "游戏"),
    region(1007, "鬼畜"),
    region(1003, "音乐"),
    region(1004, "舞蹈"),
    region(1001, "影视"),
    region(1002, "娱乐"),
    region(1010, "知识"),
    region(1012, "科技数码"),
    region(1009, "资讯"),
    region(1020, "美食"),
    region(1021, "小剧场"),
    region(1013, "汽车"),
    region(1014, "时尚美妆"),
    region(1018, "体育运动"),
    region(1024, "动物"),
    region(1029, "vlog"),
    region(1006, "绘画"),
    region(1011, "人工智能"),
    region(1015, "家装房产"),
    region(1016, "户外"),
    region(1017, "健身"),
    region(1019, "手工"),
    region(1022, "旅游出行"),
    region(1023, "三农"),
    region(1025, "亲子"),
    region(1026, "健康"),
    region(1027, "情感"),
    region(1030, "生活兴趣"),
    region(1031, "生活经验"),
];

/// `rid` for the all-site leaderboard.
pub const RANKING_ALL: u32 = 0;

/// One page of 综合热门.
#[derive(Debug, Clone)]
pub struct PopularPage {
    pub items: Vec<FeedItem>,
    /// The server says there is no next page.
    pub no_more: bool,
}

/// One issue in the 每周必看 issue list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklySeries {
    pub number: u32,
    pub subject: String,
    /// Display name, e.g. 「2026第400期 11.13 - 11.19」.
    pub name: String,
}

/// One 每周必看 issue with its full list.
#[derive(Debug, Clone)]
pub struct WeeklyIssue {
    pub number: u32,
    pub subject: String,
    pub label: String,
    pub name: String,
    pub items: Vec<FeedItem>,
}

#[derive(Deserialize)]
struct ListData {
    #[serde(default)]
    list: Vec<Value>,
    #[serde(default)]
    no_more: bool,
}

#[derive(Deserialize)]
struct SeriesListData {
    #[serde(default)]
    list: Vec<Value>,
}

#[derive(Deserialize, Default)]
struct SeriesRaw {
    #[serde(default)]
    number: u32,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct SeriesOneData {
    #[serde(default)]
    config: SeriesConfigRaw,
    #[serde(default)]
    list: Vec<Value>,
}

#[derive(Deserialize, Default)]
struct SeriesConfigRaw {
    #[serde(default)]
    number: u32,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct RegionFeedData {
    #[serde(default)]
    archives: Vec<Value>,
}

/// Archive object shared by every discovery list. The region feed uses
/// `cover` / `author` where the others use `pic` / `owner`; both spellings
/// are read as separate fields (an alias would fail on payloads carrying both).
#[derive(Deserialize, Default)]
struct ArchiveRaw {
    #[serde(default)]
    goto: String,
    #[serde(default)]
    bvid: String,
    #[serde(default)]
    cid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    pic: String,
    #[serde(default)]
    cover: String,
    #[serde(default)]
    duration: u32,
    #[serde(default)]
    pubdate: i64,
    #[serde(default)]
    owner: Option<OwnerRaw>,
    #[serde(default)]
    author: Option<OwnerRaw>,
    #[serde(default)]
    stat: StatRaw,
}

#[derive(Deserialize, Default)]
struct OwnerRaw {
    #[serde(default)]
    mid: i64,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize, Default)]
struct StatRaw {
    #[serde(default)]
    view: u64,
    #[serde(default)]
    danmaku: Option<u64>,
    #[serde(default)]
    like: Option<u64>,
}

impl ArchiveRaw {
    fn into_item(self) -> Option<FeedItem> {
        // Region feeds may mix in non-archive cards; other lists omit `goto`.
        if self.bvid.is_empty() || !(self.goto.is_empty() || self.goto == "av") {
            return None;
        }
        let owner = self.owner.or(self.author).unwrap_or_default();
        let pic = if self.pic.is_empty() {
            self.cover
        } else {
            self.pic
        };
        Some(FeedItem {
            bvid: self.bvid,
            cid: self.cid,
            title: self.title,
            owner_name: owner.name,
            owner_mid: owner.mid,
            cover: https_cover(&pic),
            duration: self.duration,
            view: self.stat.view,
            danmaku: self.stat.danmaku,
            like: self.stat.like,
            pubdate: self.pubdate,
            rank: None,
            dislike: None,
        })
    }
}

fn parse_archives(op: &'static str, values: Vec<Value>) -> Vec<FeedItem> {
    parse_archives_with(op, values, |_, _| {})
}

/// [`parse_archives`] that lets the caller stamp each surviving item with its
/// 0-based position in the server list (dropped entries still take a slot).
fn parse_archives_with(
    op: &'static str,
    values: Vec<Value>,
    mut stamp: impl FnMut(&mut FeedItem, usize),
) -> Vec<FeedItem> {
    let mut items = Vec::with_capacity(values.len());
    let mut dropped = 0u32;
    for (pos, value) in values.into_iter().enumerate() {
        match serde_json::from_value::<ArchiveRaw>(value)
            .ok()
            .and_then(ArchiveRaw::into_item)
        {
            Some(mut item) => {
                stamp(&mut item, pos);
                items.push(item);
            }
            None => dropped += 1,
        }
    }
    if dropped > 0 {
        tracing::debug!(target: "bili_api", op, dropped, "dropped list items");
    }
    tracing::debug!(target: "bili_api", op, n = items.len(), "list");
    items
}

impl Client {
    /// One page of 综合热门 (`pn` starts at 1, [`POPULAR_PS`] per page).
    /// Unsigned.
    pub async fn popular(&self, pn: u32) -> Result<PopularPage> {
        let url = format!(
            "{}/x/web-interface/popular?ps={POPULAR_PS}&pn={pn}",
            self.config().api_base
        );
        let data: ListData = self.get_envelope("popular", &url).await?;
        Ok(PopularPage {
            items: parse_archives("popular", data.list),
            no_more: data.no_more,
        })
    }

    /// Every 每周必看 issue, newest first (server order). Entries without a
    /// positive `number` are dropped. Unsigned.
    pub async fn series_list(&self) -> Result<Vec<WeeklySeries>> {
        let url = format!(
            "{}/x/web-interface/popular/series/list",
            self.config().api_base
        );
        let data: SeriesListData = self.get_envelope("series_list", &url).await?;
        Ok(data
            .list
            .into_iter()
            .filter_map(|v| serde_json::from_value::<SeriesRaw>(v).ok())
            .filter(|s| s.number > 0)
            .map(|s| WeeklySeries {
                number: s.number,
                subject: s.subject,
                name: s.name,
            })
            .collect())
    }

    /// One 每周必看 issue with its whole list. WBI-signed (unsigned is -352).
    pub async fn series_one(&self, number: u32) -> Result<WeeklyIssue> {
        let url = format!(
            "{}/x/web-interface/popular/series/one",
            self.config().api_base
        );
        let data: SeriesOneData = self
            .get_signed(&url, &[("number", number.to_string())])
            .await?;
        let cfg = data.config;
        Ok(WeeklyIssue {
            number: if cfg.number > 0 { cfg.number } else { number },
            subject: cfg.subject,
            label: cfg.label,
            name: cfg.name,
            items: parse_archives("series_one", data.list),
        })
    }

    /// The whole 入站必刷 list (one page holds it all). Unsigned.
    pub async fn precious(&self) -> Result<Vec<FeedItem>> {
        let url = format!(
            "{}/x/web-interface/popular/precious?page_size=100&page=1",
            self.config().api_base
        );
        let data: ListData = self.get_envelope("precious", &url).await?;
        Ok(parse_archives("precious", data.list))
    }

    /// Leaderboard for main region `rid` ([`RANKING_ALL`] = all site), up to
    /// 100 items. `rank` is the 1-based position in the server list, so a
    /// dropped malformed entry leaves a gap instead of shifting everyone
    /// below it up. Unsigned.
    pub async fn ranking(&self, rid: u32) -> Result<Vec<FeedItem>> {
        let url = format!(
            "{}/x/web-interface/ranking/v2?rid={rid}&type=all",
            self.config().api_base
        );
        let data: ListData = self.get_envelope("ranking", &url).await?;
        Ok(parse_archives_with("ranking", data.list, |item, pos| {
            item.rank = u32::try_from(pos + 1).ok();
        }))
    }

    /// One batch ([`REGION_FEED_CNT`]) of the recommendation feed of main
    /// region `rid`. `display_id` starts at 1 and increments per batch.
    /// Unsigned.
    pub async fn region_feed(&self, rid: u32, display_id: u32) -> Result<Vec<FeedItem>> {
        let url = format!(
            "{}/x/web-interface/region/feed/rcmd?display_id={display_id}&request_cnt={REGION_FEED_CNT}&from_region={rid}",
            self.config().api_base
        );
        let data: RegionFeedData = self.get_envelope("region_feed", &url).await?;
        Ok(parse_archives("region_feed", data.archives))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn archive(bvid: &str) -> Value {
        json!({
            "bvid": bvid,
            "cid": 11,
            "title": format!("t-{bvid}"),
            "pic": "http://i0.hdslb.com/bfs/archive/a.jpg",
            "duration": 120,
            "pubdate": 1_792_000_000,
            "owner": {"mid": 7, "name": "up"},
            "stat": {"view": 1000, "danmaku": 20, "like": 30},
            "rcmd_reason": {"content": "百万播放"}
        })
    }

    fn ok(data: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0", "data": data}))
    }

    async fn only_request(server: &MockServer, p: &str) -> wiremock::Request {
        let reqs = server.received_requests().await.expect("recorded");
        reqs.into_iter()
            .find(|r| r.url.path() == p)
            .expect("request")
    }

    fn assert_unsigned(req: &wiremock::Request) {
        let q = req.url.query().unwrap_or("");
        assert!(!q.contains("w_rid="), "must not be signed: {q}");
        assert!(!q.contains("wts="), "must not be signed: {q}");
    }

    #[tokio::test]
    async fn popular_parses_page_and_drops_malformed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/popular"))
            .and(query_param("ps", "20"))
            .and(query_param("pn", "3"))
            .respond_with(ok(json!({
                "list": [archive("BV1a"), {"bvid": "BV1bad", "cid": "x"}, {"bvid": ""}, archive("BV1b")],
                "no_more": true
            })))
            .expect(1)
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .popular(3)
            .await
            .expect("popular");
        assert!(page.no_more);
        let bvids: Vec<_> = page.items.iter().map(|i| i.bvid.as_str()).collect();
        assert_eq!(bvids, ["BV1a", "BV1b"]);
        let a = &page.items[0];
        assert_eq!(a.cid, 11);
        assert_eq!(a.title, "t-BV1a");
        assert_eq!(a.owner_mid, 7);
        assert_eq!(a.owner_name, "up");
        assert_eq!(a.cover, "https://i0.hdslb.com/bfs/archive/a.jpg");
        assert_eq!(a.duration, 120);
        assert_eq!(a.view, 1000);
        assert_eq!(a.danmaku, Some(20));
        assert_eq!(a.like, Some(30));
        assert_eq!(a.pubdate, 1_792_000_000);
        assert_eq!(a.rank, None);
        assert!(a.dislike.is_none());
        assert_unsigned(&only_request(&server, "/x/web-interface/popular").await);
    }

    #[tokio::test]
    async fn popular_no_more_defaults_false() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/popular"))
            .respond_with(ok(json!({"list": [archive("BV1a")]})))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .popular(1)
            .await
            .expect("popular");
        assert!(!page.no_more);
        assert_eq!(page.items.len(), 1);
    }

    #[tokio::test]
    async fn popular_maps_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/popular"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -400, "message": "bad", "data": null
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .popular(1)
            .await
            .expect_err("api error");
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "popular",
                    code: -400,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn series_list_keeps_order_and_drops_bad_entries() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/popular/series/list"))
            .respond_with(ok(json!({"list": [
                {"number": 400, "subject": "s400", "name": "2026第400期 11.13 - 11.19", "status": 2},
                {"number": "bad"},
                {"number": 0, "name": "zero"},
                {"number": 399, "subject": "s399", "name": "2026第399期"}
            ]})))
            .mount(&server)
            .await;
        let list = mock_client(&server)
            .await
            .series_list()
            .await
            .expect("list");
        assert_eq!(
            list,
            [
                WeeklySeries {
                    number: 400,
                    subject: "s400".into(),
                    name: "2026第400期 11.13 - 11.19".into()
                },
                WeeklySeries {
                    number: 399,
                    subject: "s399".into(),
                    name: "2026第399期".into()
                },
            ]
        );
        assert_unsigned(&only_request(&server, "/x/web-interface/popular/series/list").await);
    }

    #[tokio::test]
    async fn series_one_is_signed_and_parses_config() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/popular/series/one"))
            .and(query_param("number", "400"))
            .respond_with(ok(json!({
                "config": {"number": 400, "subject": "s", "label": "第400期", "name": "2026第400期"},
                "list": [archive("BV1a"), 5, archive("BV1b")]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let issue = mock_client(&server)
            .await
            .series_one(400)
            .await
            .expect("issue");
        assert_eq!(issue.number, 400);
        assert_eq!(issue.subject, "s");
        assert_eq!(issue.label, "第400期");
        assert_eq!(issue.name, "2026第400期");
        assert_eq!(issue.items.len(), 2);
        let req = only_request(&server, "/x/web-interface/popular/series/one").await;
        let q = req.url.query().unwrap_or("");
        assert!(q.contains("w_rid="), "series_one must be signed: {q}");
        assert!(q.contains("wts="), "series_one must be signed: {q}");
    }

    #[tokio::test]
    async fn precious_parses_whole_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/popular/precious"))
            .and(query_param("page_size", "100"))
            .and(query_param("page", "1"))
            .respond_with(ok(json!({
                "title": "入站必刷",
                "explain": "e",
                "list": [archive("BV1a"), {"bvid": []}, archive("BV1b"), archive("BV1c")]
            })))
            .mount(&server)
            .await;
        let items = mock_client(&server)
            .await
            .precious()
            .await
            .expect("precious");
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|i| i.rank.is_none()));
        assert_unsigned(&only_request(&server, "/x/web-interface/popular/precious").await);
    }

    #[tokio::test]
    async fn ranking_fills_ranks_in_order() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/ranking/v2"))
            .and(query_param("rid", "1010"))
            .and(query_param("type", "all"))
            .respond_with(ok(json!({"list": [
                archive("BV1a"), {"bvid": "BV1bad", "duration": "x"}, archive("BV1b"), archive("BV1c")
            ]})))
            .mount(&server)
            .await;
        let items = mock_client(&server)
            .await
            .ranking(1010)
            .await
            .expect("ranking");
        let got: Vec<_> = items.iter().map(|i| (i.bvid.as_str(), i.rank)).collect();
        assert_eq!(
            got,
            [("BV1a", Some(1)), ("BV1b", Some(3)), ("BV1c", Some(4))]
        );
        assert_unsigned(&only_request(&server, "/x/web-interface/ranking/v2").await);
    }

    #[tokio::test]
    async fn ranking_all_site_uses_rid_zero() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/ranking/v2"))
            .and(query_param("rid", "0"))
            .respond_with(ok(json!({"list": []})))
            .expect(1)
            .mount(&server)
            .await;
        let items = mock_client(&server)
            .await
            .ranking(RANKING_ALL)
            .await
            .expect("ranking");
        assert!(items.is_empty());
    }

    #[tokio::test]
    async fn region_feed_reads_cover_and_author() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/region/feed/rcmd"))
            .and(query_param("display_id", "2"))
            .and(query_param("request_cnt", "15"))
            .and(query_param("from_region", "1005"))
            .respond_with(ok(json!({"archives": [
                {
                    "bvid": "BV1r",
                    "cid": 9,
                    "title": "r",
                    "cover": "//i1.hdslb.com/bfs/archive/r.jpg",
                    "duration": 61,
                    "pubdate": 1_792_000_001,
                    "author": {"mid": 42, "name": "author"},
                    "stat": {"view": 5, "like": 6, "danmaku": 7},
                    "goto": "av"
                },
                {"bvid": "BV1live", "goto": "live"},
                {"bvid": "BV1bad", "stat": {"view": -1}}
            ]})))
            .mount(&server)
            .await;
        let items = mock_client(&server)
            .await
            .region_feed(1005, 2)
            .await
            .expect("region");
        assert_eq!(items.len(), 1);
        let r = &items[0];
        assert_eq!(r.bvid, "BV1r");
        assert_eq!(r.cid, 9);
        assert_eq!(r.cover, "https://i1.hdslb.com/bfs/archive/r.jpg");
        assert_eq!(r.owner_mid, 42);
        assert_eq!(r.owner_name, "author");
        assert_eq!(r.view, 5);
        assert_eq!(r.like, Some(6));
        assert_eq!(r.danmaku, Some(7));
        assert_eq!(r.duration, 61);
        assert_unsigned(&only_request(&server, "/x/web-interface/region/feed/rcmd").await);
    }

    #[test]
    fn regions_are_unique_main_regions() {
        // Web channel-bar order (research/api-probe-summary.md, 2026-11-23).
        let order: Vec<u32> = REGIONS.iter().map(|r| r.tid).collect();
        assert_eq!(
            order,
            [
                1005, 1008, 1007, 1003, 1004, 1001, 1002, 1010, 1012, 1009, 1020, 1021, 1013, 1014,
                1018, 1024, 1029, 1006, 1011, 1015, 1016, 1017, 1019, 1022, 1023, 1025, 1026, 1027,
                1030, 1031
            ]
        );
        assert_eq!(REGIONS[0], region(1005, "动画"));
        assert_eq!(REGIONS[1], region(1008, "游戏"));
        assert!(REGIONS.iter().all(|r| r.tid != 1028));
        let mut tids: Vec<u32> = REGIONS.iter().map(|r| r.tid).collect();
        tids.sort_unstable();
        tids.dedup();
        assert_eq!(tids.len(), REGIONS.len());
        assert!(tids.iter().all(|t| (1001..=1031).contains(t)));
        assert!(REGIONS.iter().all(|r| !r.name.is_empty()));
    }
}
