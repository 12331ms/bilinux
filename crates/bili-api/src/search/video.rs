//! Video search (`search/type`, `search_type=video`).
//!
//! The endpoint never reports "no more results": a page request past the
//! last page is clamped back to it and answered with that page's content
//! again. [`SearchPage::clamped`] detects the clamp from the echoed page
//! number; drifting result sets also require cross-page bvid dedup at the
//! caller.

use serde_json::Value;

use super::{
    i64_field, opt_u64_field, page_u32, parse_duration_secs, parse_entries, str_field,
    strip_highlight, u64_field, wrong_type,
};
use crate::client::Client;
use crate::error::Result;
use crate::feed::{FeedItem, https_cover};

/// Sort order. `TotalRank` is the web default (comprehensive ranking).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchOrder {
    #[default]
    TotalRank,
    /// Most played.
    Click,
    /// Newest first.
    Pubdate,
    /// Most danmaku.
    Dm,
    /// Most favourited.
    Stow,
}

impl SearchOrder {
    fn as_str(self) -> &'static str {
        match self {
            SearchOrder::TotalRank => "totalrank",
            SearchOrder::Click => "click",
            SearchOrder::Pubdate => "pubdate",
            SearchOrder::Dm => "dm",
            SearchOrder::Stow => "stow",
        }
    }
}

/// Duration filter. Discriminants are the endpoint's `duration` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum SearchDuration {
    #[default]
    All = 0,
    Under10 = 1,
    Min10To30 = 2,
    Min30To60 = 3,
    Over60 = 4,
}

/// Every filter of the video search. `Default` is the unfiltered web
/// default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoFilter {
    pub order: SearchOrder,
    pub duration: SearchDuration,
    /// Inclusive publish-time window in Unix seconds
    /// (`pubtime_begin_s` / `pubtime_end_s`); `None` = any time.
    pub pubtime: Option<(i64, i64)>,
    /// Zone filter. Only the *old* zone ids work (`4` = 游戏, `17` = 单机游戏);
    /// new ids such as `1008` return nothing. 0 = all zones (not sent).
    pub tids: u32,
}

impl VideoFilter {
    fn params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("order", self.order.as_str().to_owned()),
            ("duration", (self.duration as u8).to_string()),
        ];
        if let Some((begin, end)) = self.pubtime {
            params.push(("pubtime_begin_s", begin.to_string()));
            params.push(("pubtime_end_s", end.to_string()));
        }
        if self.tids != 0 {
            params.push(("tids", self.tids.to_string()));
        }
        params
    }
}

/// One video result, with the endpoint's string fields parsed.
#[derive(Debug, Clone)]
pub struct SearchItem {
    pub bvid: String,
    /// Highlight tags (`<em class="keyword">…</em>`) stripped.
    pub title: String,
    pub author: String,
    pub mid: i64,
    /// `https` cover URL without a size suffix; see [`crate::cover_url`].
    pub cover: String,
    /// Seconds.
    pub duration: u32,
    pub view: u64,
    /// Danmaku count (`video_review`); `None` when the entry omits it.
    pub danmaku: Option<u64>,
    /// Like count (`like`, present on 2026-11-15); `None` when omitted.
    pub like: Option<u64>,
    /// Unix seconds.
    pub pubdate: i64,
}

impl SearchItem {
    /// Convert for the feed-card grid. `cid` is 0: the vod pipeline fetches
    /// the real cid from the view endpoint, so list entries never carry one.
    pub fn into_feed_item(self) -> FeedItem {
        FeedItem {
            bvid: self.bvid,
            cid: 0,
            title: self.title,
            owner_name: self.author,
            owner_mid: self.mid,
            cover: self.cover,
            duration: self.duration,
            view: self.view,
            danmaku: self.danmaku,
            like: self.like,
            pubdate: self.pubdate,
            rank: None,
            dislike: None,
        }
    }
}

/// One page of results plus the page number the server echoed.
#[derive(Debug, Clone)]
pub struct SearchPage {
    pub items: Vec<SearchItem>,
    /// Page number from the response. Requests past the last page are
    /// clamped back to it (with that page's content) instead of erroring.
    pub page: u32,
}

impl SearchPage {
    /// True when the server pulled `req_page` back to the last page, i.e.
    /// nothing exists beyond it. A missing/zero `page` field (never
    /// observed) counts as not clamped.
    pub fn clamped(&self, req_page: u32) -> bool {
        self.page != 0 && self.page != req_page
    }
}

impl Client {
    /// Search videos by keyword (1-based `page`). Works best logged in:
    /// anonymous bursts trigger `Error::RiskVerification`, which callers
    /// should surface without auto-retrying.
    pub async fn search_videos(
        &self,
        keyword: &str,
        page: u32,
        filter: &VideoFilter,
    ) -> Result<SearchPage> {
        let data = self
            .search_type("video", keyword, page, filter.params())
            .await?;
        let items = parse_entries("search_videos", &data.result, item_from_value);
        let resp_page = page_u32(&data.page);
        tracing::debug!(target: "bili_api", op = "search_videos", page = resp_page, n = items.len(), "search");
        Ok(SearchPage {
            items,
            page: resp_page,
        })
    }
}

/// One video entry (`search/type` and the all/v2 `video` group share the
/// shape). Entries without a `bvid` (课堂 `ketang` items) or of another
/// `type` are dropped.
pub(super) fn item_from_value(v: &Value) -> Option<SearchItem> {
    let bvid = str_field(v, "bvid");
    if bvid.is_empty() || wrong_type(v, "video") {
        return None;
    }
    Some(SearchItem {
        bvid: bvid.to_owned(),
        title: strip_highlight(str_field(v, "title")),
        author: str_field(v, "author").to_owned(),
        mid: i64_field(v, "mid"),
        cover: https_cover(str_field(v, "pic")),
        duration: parse_duration_secs(str_field(v, "duration")),
        view: u64_field(v, "play"),
        danmaku: opt_u64_field(v, "video_review"),
        like: opt_u64_field(v, "like"),
        pubdate: i64_field(v, "pubdate"),
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub(in crate::search) fn result_entry(bvid: &str, title: &str) -> serde_json::Value {
        json!({
            "type": "video",
            "bvid": bvid,
            "aid": 12345,
            "title": title,
            "author": "测试UP主",
            "mid": 42,
            "play": "8.9万",
            "video_review": "174",
            "like": 2388,
            "duration": "1:02:03",
            "pic": "//i2.hdslb.com/bfs/archive/abc.jpg",
            "pubdate": "1778211000",
            "arcurl": "http://www.bilibili.com/video/av12345"
        })
    }

    fn search_body(resp_page: u32, result: Vec<serde_json::Value>) -> serde_json::Value {
        json!({
            "code": 0,
            "message": "0",
            "data": {
                "page": resp_page,
                "numResults": 1000,
                "result": result
            }
        })
    }

    #[test]
    fn optional_counts_absent_or_null_are_none() {
        // Live entries (2026-11-15) send numbers; strings still parse.
        let mut v = result_entry("BV1n", "t");
        v["video_review"] = json!(154);
        v["like"] = json!("1.2万");
        let it = item_from_value(&v).expect("item");
        assert_eq!(it.danmaku, Some(154));
        assert_eq!(it.like, Some(12_000));
        let obj = v.as_object_mut().unwrap();
        obj.remove("like");
        obj.insert("video_review".into(), serde_json::Value::Null);
        let it = item_from_value(&v).expect("item");
        assert_eq!(it.danmaku, None);
        assert_eq!(it.like, None);
    }

    #[test]
    fn clamped_flags_mismatched_echo_and_ignores_missing_page() {
        let p = SearchPage {
            items: Vec::new(),
            page: 51,
        };
        assert!(p.clamped(52));
        assert!(!p.clamped(51));
        let missing = SearchPage {
            items: Vec::new(),
            page: 0,
        };
        assert!(!missing.clamped(52));
    }

    #[test]
    fn filter_params_omit_defaults() {
        let keys = |f: &VideoFilter| f.params().into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(keys(&VideoFilter::default()), ["order", "duration"]);
        let f = VideoFilter {
            order: SearchOrder::Stow,
            duration: SearchDuration::Over60,
            pubtime: Some((10, 20)),
            tids: 4,
        };
        assert_eq!(
            f.params(),
            [
                ("order", "stow".to_owned()),
                ("duration", "4".to_owned()),
                ("pubtime_begin_s", "10".to_owned()),
                ("pubtime_end_s", "20".to_owned()),
                ("tids", "4".to_owned()),
            ]
        );
        assert_eq!(SearchOrder::Dm.as_str(), "dm");
    }

    #[tokio::test]
    async fn search_videos_parses_string_fields() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "video"))
            .and(query_param("keyword", "mpv 弹幕"))
            .and(query_param("page", "1"))
            .and(query_param("order", "pubdate"))
            .and(query_param("duration", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(search_body(
                1,
                vec![
                    result_entry("BV1t1", "<em class=\"keyword\">mpv</em> 弹幕测试"),
                    result_entry("BV1t2", "plain title"),
                    json!({"type": "media_bangumi", "title": "番剧块"}),
                    json!({"type": "video", "title": "无 bvid 条目"}),
                    json!({"type": "ketang", "bvid": "", "title": "课堂", "duration": ""}),
                ],
            )))
            .mount(&server)
            .await;

        let filter = VideoFilter {
            order: SearchOrder::Pubdate,
            duration: SearchDuration::Under10,
            ..VideoFilter::default()
        };
        let page = mock_client(&server)
            .await
            .search_videos("mpv 弹幕", 1, &filter)
            .await
            .expect("search");
        assert_eq!(page.page, 1);
        assert!(!page.clamped(1));
        assert_eq!(
            page.items.len(),
            2,
            "non-video, ketang and bvid-less entries drop"
        );
        let it = &page.items[0];
        assert_eq!(it.bvid, "BV1t1");
        assert_eq!(it.title, "mpv 弹幕测试");
        assert_eq!(it.author, "测试UP主");
        assert_eq!(it.mid, 42);
        assert_eq!(it.view, 89_000);
        assert_eq!(it.danmaku, Some(174));
        assert_eq!(it.like, Some(2388));
        assert_eq!(it.duration, 3723);
        assert_eq!(it.pubdate, 1_778_211_000);
        assert_eq!(it.cover, "https://i2.hdslb.com/bfs/archive/abc.jpg");
        let feed = it.clone().into_feed_item();
        assert_eq!(feed.cid, 0);
        assert_eq!(feed.owner_name, "测试UP主");
        assert_eq!(feed.cover, it.cover);
        assert_eq!(feed.duration, 3723);
        assert_eq!(feed.view, 89_000);
        assert_eq!(feed.danmaku, Some(174));
        assert_eq!(feed.like, Some(2388));
    }

    #[tokio::test]
    async fn search_videos_sends_date_and_zone_filters() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "video"))
            .and(query_param("order", "dm"))
            .and(query_param("pubtime_begin_s", "1793548800"))
            .and(query_param("pubtime_end_s", "1795190400"))
            .and(query_param("tids", "17"))
            .and(query_param("duration", "0"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(search_body(1, vec![result_entry("BV1f", "筛选")])),
            )
            .mount(&server)
            .await;
        let filter = VideoFilter {
            order: SearchOrder::Dm,
            pubtime: Some((1_793_548_800, 1_795_190_400)),
            tids: 17,
            ..VideoFilter::default()
        };
        let page = mock_client(&server)
            .await
            .search_videos("游戏", 1, &filter)
            .await
            .expect("search");
        assert_eq!(page.items.len(), 1);
    }

    #[tokio::test]
    async fn search_videos_detects_clamped_page() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("page", "52"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(search_body(51, vec![result_entry("BV1last", "尽头内容")])),
            )
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_videos("mpv", 52, &VideoFilter::default())
            .await
            .expect("search");
        assert_eq!(page.page, 51);
        assert!(page.clamped(52));
    }

    #[tokio::test]
    async fn search_videos_v_voucher_maps_to_risk_verification() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"v_voucher": "voucher-1", "result": []}
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .search_videos("mpv", 1, &VideoFilter::default())
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }
}
