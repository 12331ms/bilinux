//! Home-feed recommendations (`GET /x/web-interface/wbi/index/top/feed/rcmd`)
//! and cover image download.

use reqwest::Method;
use serde::Deserialize;

use crate::client::Client;
use crate::error::Result;

/// One home-feed video card. Only `goto == "av"` items with a non-empty
/// `bvid` are kept; other cards (ads, live, ogv) are dropped.
#[derive(Debug, Clone)]
pub struct FeedItem {
    pub bvid: String,
    pub cid: u64,
    pub title: String,
    pub owner_name: String,
    /// 0 when the source payload carries no owner id.
    pub owner_mid: i64,
    /// `https` cover URL without a size suffix; see [`cover_url`].
    pub cover: String,
    pub duration: u32,
    pub view: u64,
    /// Danmaku count; `None` when the source list does not carry it.
    pub danmaku: Option<u64>,
    /// Like count; `None` when the source list does not carry it.
    pub like: Option<u64>,
    /// Unix seconds; `<= 0` means missing (cards show no publish time).
    pub pubdate: i64,
    /// 1-based leaderboard position; only ranking lists fill it.
    pub rank: Option<u32>,
    /// "Not interested" feedback target; only the home recommendation feed
    /// fills it (other lists carry no `track_id`). Boxed: rarely present,
    /// and `FeedItem` is embedded in every list item and `DynBody::Video`.
    pub dislike: Option<Box<DislikeTarget>>,
}

/// What `feedback/dislike` needs to identify one home-feed card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DislikeTarget {
    pub aid: i64,
    pub goto: String,
    pub track_id: String,
    /// UP mid; 0 when the card carries no owner.
    pub mid: i64,
}

/// Replace an hdslb size suffix with a square or rectangular crop.
/// Common video and avatar sizes are served from warm WebP variants.
/// Keep JPEG for other crops where WebP conversion can add latency.
pub fn cover_url(base: &str, w: u32, h: u32) -> String {
    let base = match base.split_once('@') {
        Some((stem, _)) => stem,
        None => base,
    };
    let ext = match (w, h) {
        (96, 96) | (320, 180) | (480, 270) | (672, 378) => "webp",
        _ => "jpg",
    };
    format!("{base}@{w}w_{h}h_1c.{ext}")
}

/// Append a width-only hdslb suffix (`@{w}w.jpg`: aspect-preserving resize
/// to width `w`), replacing any suffix the URL already carries. `w == 0`
/// returns the bare URL (original image).
pub fn image_url_width(base: &str, w: u32) -> String {
    let base = match base.split_once('@') {
        Some((stem, _)) => stem,
        None => base,
    };
    if w == 0 {
        base.to_owned()
    } else {
        format!("{base}@{w}w.jpg")
    }
}

fn has_image_ext(url: &str, expected: &str) -> bool {
    let without_query = url.split(['?', '#']).next().unwrap_or("");
    let path = if let Some((_, rest)) = without_query.split_once("://") {
        rest.split_once('/').map_or("", |(_, p)| p)
    } else if let Some(rest) = without_query.strip_prefix("//") {
        rest.split_once('/').map_or("", |(_, p)| p)
    } else {
        without_query
    };
    let clean_path = path.split_once('@').map_or(path, |(stem, _)| stem);
    let seg = clean_path.rsplit('/').next().unwrap_or("");
    matches!(
        seg.rsplit_once('.'),
        Some((stem, ext)) if !stem.is_empty() && ext.eq_ignore_ascii_case(expected)
    )
}

/// Whether `url` points to a `.gif` image, ignoring ASCII case, hdslb `@...`
/// resize suffixes, `?query` parameters, and `#fragment` anchors.
pub fn is_gif_url(url: &str) -> bool {
    has_image_ext(url, "gif")
}

/// Whether `url` points to a `.webp` image, ignoring ASCII case, hdslb `@...`
/// resize suffixes, `?query` parameters, and `#fragment` anchors.
pub fn is_webp_url(url: &str) -> bool {
    has_image_ext(url, "webp")
}

fn normalize_emote_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return String::new();
    }
    let upgraded = if let Some(rest) = trimmed.strip_prefix("//") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        trimmed.to_owned()
    };
    if upgraded.starts_with("https://") {
        upgraded
    } else {
        String::new()
    }
}

/// Resolve an emote's `(static_url, anim_url)` pair with `https://` upgrades.
///
/// `static_url` prefers the explicit static image and falls back to `gif_raw` /
/// `webp_raw`. `anim_url` prefers `webp_raw` over `gif_raw`; when both are
/// absent it promotes `static_url` if it already points to a `.gif` or `.webp`.
pub(crate) fn resolve_emote_urls(
    static_raw: &str,
    webp_raw: &str,
    gif_raw: &str,
) -> (String, Option<String>) {
    let static_n = normalize_emote_url(static_raw);
    let webp_n = normalize_emote_url(webp_raw);
    let gif_n = normalize_emote_url(gif_raw);

    let url = if !static_n.is_empty() {
        static_n
    } else if !gif_n.is_empty() {
        gif_n.clone()
    } else {
        webp_n.clone()
    };

    let anim_url = if !webp_n.is_empty() {
        Some(webp_n)
    } else if !gif_n.is_empty() {
        Some(gif_n)
    } else if !url.is_empty() && (is_gif_url(&url) || is_webp_url(&url)) {
        Some(url.clone())
    } else {
        None
    };

    (url, anim_url)
}

pub(crate) fn https_cover(pic: &str) -> String {
    // Search covers arrive protocol-relative (`//host/…`); rcmd uses http://.
    if let Some(rest) = pic.strip_prefix("//") {
        return format!("https://{rest}");
    }
    match pic.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => pic.to_owned(),
    }
}

// Items are parsed one by one so a malformed entry is dropped instead of
// failing the whole batch.
#[derive(Deserialize)]
struct FeedData {
    #[serde(default)]
    item: Vec<serde_json::Value>,
}

#[derive(Deserialize, Default)]
struct FeedItemRaw {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    goto: String,
    #[serde(default)]
    track_id: String,
    #[serde(default)]
    bvid: String,
    #[serde(default)]
    cid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    duration: u32,
    #[serde(default)]
    pubdate: i64,
    #[serde(default)]
    pic: String,
    #[serde(default)]
    owner: OwnerRaw,
    #[serde(default)]
    stat: StatRaw,
}

#[derive(Deserialize, Default)]
struct OwnerRaw {
    #[serde(default)]
    name: String,
    #[serde(default)]
    mid: i64,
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

impl FeedItemRaw {
    fn into_item(self) -> Option<FeedItem> {
        if self.goto != "av" || self.bvid.is_empty() {
            return None;
        }
        let dislike = (self.id > 0).then(|| {
            Box::new(DislikeTarget {
                aid: self.id,
                goto: self.goto.clone(),
                track_id: self.track_id.clone(),
                mid: self.owner.mid,
            })
        });
        Some(FeedItem {
            bvid: self.bvid,
            cid: self.cid,
            title: self.title,
            owner_name: self.owner.name,
            owner_mid: self.owner.mid,
            cover: https_cover(&self.pic),
            duration: self.duration,
            view: self.stat.view,
            danmaku: self.stat.danmaku,
            like: self.stat.like,
            pubdate: self.pubdate,
            rank: None,
            dislike,
        })
    }
}

impl Client {
    /// Fetch one batch of home-feed recommendations. Works logged out
    /// (generic feed) and logged in (personalized).
    pub async fn home_feed(&self, fresh_idx: u32, ps: u32) -> Result<Vec<FeedItem>> {
        let url = format!(
            "{}/x/web-interface/wbi/index/top/feed/rcmd",
            self.config().api_base
        );
        let params = [
            ("ps", ps.to_string()),
            ("fresh_idx", fresh_idx.to_string()),
            ("fresh_type", "4".to_owned()),
            ("feed_version", "V8".to_owned()),
        ];
        let data: FeedData = self.get_signed(&url, &params).await?;
        let mut items = Vec::with_capacity(data.item.len());
        let mut dropped = 0u32;
        for value in data.item {
            match serde_json::from_value::<FeedItemRaw>(value) {
                Ok(raw) => match raw.into_item() {
                    Some(item) => items.push(item),
                    None => dropped += 1,
                },
                Err(_) => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = "home_feed",
                dropped,
                "dropped non-video feed items"
            );
        }
        tracing::debug!(target: "bili_api", op = "home_feed", n = items.len(), "feed");
        Ok(items)
    }

    /// Download an image (e.g. a cover from hdslb). Cover hosts are outside
    /// bilibili.com, so the cookie jar attaches nothing. The body is returned
    /// raw without JSON envelope parsing.
    pub async fn fetch_image(&self, url: &str) -> Result<Vec<u8>> {
        let resp = self
            .send_raw("fetch_image", Method::GET, url.to_owned(), None)
            .await?;
        match self.response_bytes("fetch_image", resp).await? {
            Some(bytes) => Ok(bytes.into()),
            // 304 or an empty 2xx body; an empty image is not an error.
            None => Ok(Vec::new()),
        }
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

    const FIXTURE: &str = include_str!("../tests/fixtures/feed_rcmd.json");

    async fn mount_feed(server: &MockServer) {
        mount_nav(server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/index/top/feed/rcmd"))
            .and(query_param("ps", "12"))
            .and(query_param("fresh_idx", "1"))
            .and(query_param("fresh_type", "4"))
            .and(query_param("feed_version", "V8"))
            .respond_with(ResponseTemplate::new(200).set_body_string(FIXTURE))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn home_feed_keeps_av_items_and_upgrades_cover() {
        let server = MockServer::start().await;
        mount_feed(&server).await;
        let items = mock_client(&server)
            .await
            .home_feed(1, 12)
            .await
            .expect("feed");
        // 3 of 5 fixture items survive: ad and empty-bvid cards are dropped.
        assert_eq!(items.len(), 3);
        let first = &items[0];
        assert_eq!(first.bvid, "BV16Gnz6FENp");
        assert_eq!(first.cid, 42_924_966_526);
        assert_eq!(first.title, "iPhone Duo 首发评测：苹果的双屏奇谋");
        assert_eq!(first.owner_name, "钟文泽");
        assert_eq!(first.owner_mid, 25_910_292);
        assert_eq!(first.duration, 1595);
        assert_eq!(first.view, 705_221);
        assert_eq!(first.danmaku, Some(5477));
        assert_eq!(first.like, Some(22_261));
        assert_eq!(first.pubdate, 1_792_584_000);
        // The fixture carries http:// covers; missing numeric fields default 0.
        assert!(items.iter().all(|i| i.cover.starts_with("https://")));
        let partial = &items[2];
        assert_eq!(partial.bvid, "BV1Wknz6zEwk");
        assert_eq!(partial.duration, 0);
        assert_eq!(partial.view, 0);
        // No `stat` object: the optional counts stay missing, not zero.
        assert_eq!(partial.danmaku, None);
        assert_eq!(partial.like, None);
        assert_eq!(partial.pubdate, 0);
    }

    #[tokio::test]
    async fn home_feed_skips_malformed_items() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/index/top/feed/rcmd"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": { "item": [
                    {"goto": "av", "bvid": "BV1bad", "cid": "not-a-number"},
                    {"goto": "av", "bvid": "BV1fine", "cid": 7}
                ]}
            })))
            .mount(&server)
            .await;
        let items = mock_client(&server)
            .await
            .home_feed(1, 12)
            .await
            .expect("feed");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].bvid, "BV1fine");
    }

    #[tokio::test]
    async fn home_feed_fills_dislike_target() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/index/top/feed/rcmd"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": { "item": [
                    {"id": 115, "goto": "av", "bvid": "BV1a", "track_id": "tk",
                     "owner": {"mid": 9, "name": "up"}},
                    {"goto": "av", "bvid": "BV1noid"}
                ]}
            })))
            .mount(&server)
            .await;
        let items = mock_client(&server)
            .await
            .home_feed(1, 12)
            .await
            .expect("feed");
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].dislike.as_deref(),
            Some(&DislikeTarget {
                aid: 115,
                goto: "av".into(),
                track_id: "tk".into(),
                mid: 9,
            })
        );
        assert_eq!(items[0].rank, None);
        // No `id`: nothing to report, so no dislike target.
        assert_eq!(items[1].dislike, None);
    }

    #[test]
    fn cover_url_appends_suffix() {
        assert_eq!(cover_url("cover", 480, 270), "cover@480w_270h_1c.webp");
        assert_eq!(cover_url("cover", 672, 378), "cover@672w_378h_1c.webp");
        assert_eq!(cover_url("face", 96, 96), "face@96w_96h_1c.webp");
        assert_eq!(cover_url("grid", 320, 320), "grid@320w_320h_1c.jpg");
    }

    #[test]
    fn cover_url_replaces_existing_suffix() {
        assert_eq!(
            cover_url(
                "https://i0.hdslb.com/bfs/archive/abc.jpg@480w_270h_1c.jpg",
                960,
                540
            ),
            "https://i0.hdslb.com/bfs/archive/abc.jpg@960w_540h_1c.jpg"
        );
    }

    #[test]
    fn image_url_width_appends_width_suffix() {
        assert_eq!(
            image_url_width("https://i0.hdslb.com/bfs/new_dyn/p.jpg", 1440),
            "https://i0.hdslb.com/bfs/new_dyn/p.jpg@1440w.jpg"
        );
    }

    #[test]
    fn image_url_width_replaces_existing_suffix() {
        assert_eq!(
            image_url_width(
                "https://i0.hdslb.com/bfs/new_dyn/p.jpg@400w_400h_1c.webp",
                960
            ),
            "https://i0.hdslb.com/bfs/new_dyn/p.jpg@960w.jpg"
        );
    }

    #[test]
    fn image_url_width_zero_is_bare_url() {
        assert_eq!(
            image_url_width("https://i0.hdslb.com/bfs/new_dyn/p.jpg@960w.jpg", 0),
            "https://i0.hdslb.com/bfs/new_dyn/p.jpg"
        );
        assert_eq!(
            image_url_width("https://i0.hdslb.com/bfs/new_dyn/p.jpg", 0),
            "https://i0.hdslb.com/bfs/new_dyn/p.jpg"
        );
    }

    #[test]
    fn is_gif_url_handles_case_suffix_query_and_non_gif() {
        assert!(is_gif_url("https://i0.hdslb.com/bfs/new_dyn/a.gif"));
        assert!(is_gif_url("https://i0.hdslb.com/bfs/new_dyn/a.GIF"));
        assert!(is_gif_url("https://i0.hdslb.com/bfs/new_dyn/a.GiF"));
        assert!(is_gif_url(
            "https://i0.hdslb.com/bfs/new_dyn/a.gif@360w.jpg"
        ));
        assert!(is_gif_url(
            "https://i0.hdslb.com/bfs/new_dyn/a.gif@480w_480h_1c.webp"
        ));
        assert!(is_gif_url(
            "https://i0.hdslb.com/bfs/new_dyn/a.gif?foo=1&bar=2#frag"
        ));
        assert!(is_gif_url(
            "https://i0.hdslb.com/bfs/new_dyn/a.GIF@960w.jpg?x=1#top"
        ));
        assert!(is_gif_url("//i0.hdslb.com/bfs/new_dyn/a.gif@120w.jpg"));
        assert!(is_gif_url("/bfs/new_dyn/a.gif"));

        assert!(!is_gif_url("https://i0.hdslb.com/bfs/new_dyn/a.jpg"));
        assert!(!is_gif_url("https://i0.hdslb.com/bfs/new_dyn/a.png"));
        assert!(!is_gif_url("https://i0.hdslb.com/bfs/new_dyn/a.webp"));
        assert!(!is_gif_url("https://i0.hdslb.com/bfs/new_dyn/a.gifv"));
        assert!(!is_gif_url(
            "https://i0.hdslb.com/bfs/new_dyn/a.jpg@360w.gif"
        ));
        assert!(!is_gif_url(
            "https://i0.hdslb.com/bfs/new_dyn/a.jpg?ext=.gif"
        ));
        assert!(!is_gif_url("https://i0.hdslb.com/bfs/new_dyn/.gif"));
        assert!(!is_gif_url("https://example.gif"));
        assert!(!is_gif_url("//example.gif"));
        assert!(!is_gif_url("https://i0.hdslb.com"));
        assert!(!is_gif_url("https://i0.hdslb.com/"));
        assert!(!is_gif_url(""));
    }

    #[test]
    fn is_webp_url_handles_case_suffix_query_and_non_webp() {
        assert!(is_webp_url("https://i0.hdslb.com/bfs/emote/a.webp"));
        assert!(is_webp_url("https://i0.hdslb.com/bfs/emote/a.WEBP"));
        assert!(is_webp_url("https://i0.hdslb.com/bfs/emote/a.WeBp"));
        assert!(is_webp_url(
            "https://i0.hdslb.com/bfs/emote/a.webp@40w_40h.png"
        ));
        assert!(is_webp_url(
            "https://i0.hdslb.com/bfs/emote/a.webp?foo=1#frag"
        ));
        assert!(is_webp_url("//i0.hdslb.com/bfs/emote/a.webp@96w.webp"));
        assert!(is_webp_url("/bfs/emote/a.webp"));

        assert!(!is_webp_url(
            "https://i0.hdslb.com/bfs/emote/a.png@40w.webp"
        ));
        assert!(!is_webp_url("https://i0.hdslb.com/bfs/emote/a.gif"));
        assert!(!is_webp_url("https://i0.hdslb.com/bfs/emote/a.png"));
        assert!(!is_webp_url("https://i0.hdslb.com/bfs/emote/.webp"));
        assert!(!is_webp_url(
            "https://i0.hdslb.com/bfs/emote/a.jpg?ext=.webp"
        ));
        assert!(!is_webp_url("https://example.webp"));
        assert!(!is_webp_url(""));
    }

    #[test]
    fn resolve_emote_urls_priority_and_fallbacks() {
        // webp_url takes priority over gif_url; http/protocol-relative upgraded.
        let (url, anim) = resolve_emote_urls(
            "http://i0.hdslb.com/bfs/emote/a.png",
            "//i0.hdslb.com/bfs/emote/a.webp",
            "http://i0.hdslb.com/bfs/emote/a.gif",
        );
        assert_eq!(url, "https://i0.hdslb.com/bfs/emote/a.png");
        assert_eq!(
            anim.as_deref(),
            Some("https://i0.hdslb.com/bfs/emote/a.webp")
        );

        // Falls back to gif_url when webp_url is absent or invalid.
        let (url, anim) = resolve_emote_urls(
            "https://i0.hdslb.com/bfs/emote/a.png",
            "not-a-url",
            "http://i0.hdslb.com/bfs/emote/a.gif",
        );
        assert_eq!(url, "https://i0.hdslb.com/bfs/emote/a.png");
        assert_eq!(
            anim.as_deref(),
            Some("https://i0.hdslb.com/bfs/emote/a.gif")
        );

        // Static-only gif/webp promotes itself as anim_url.
        let (url, anim) = resolve_emote_urls("http://i0.hdslb.com/bfs/emote/a.webp", "", "");
        assert_eq!(url, "https://i0.hdslb.com/bfs/emote/a.webp");
        assert_eq!(anim.as_deref(), Some(url.as_str()));

        // Static png stays static.
        let (url, anim) = resolve_emote_urls("https://i0.hdslb.com/bfs/emote/a.png", "", "");
        assert_eq!(url, "https://i0.hdslb.com/bfs/emote/a.png");
        assert_eq!(anim, None);

        // Empty static falls back to gif then webp.
        let (url, anim) = resolve_emote_urls(
            "",
            "https://i0.hdslb.com/bfs/emote/a.webp",
            "https://i0.hdslb.com/bfs/emote/a.gif",
        );
        assert_eq!(url, "https://i0.hdslb.com/bfs/emote/a.gif");
        assert_eq!(
            anim.as_deref(),
            Some("https://i0.hdslb.com/bfs/emote/a.webp")
        );

        // Kaomoji / NUL rejected.
        assert_eq!(resolve_emote_urls("(・ω・)", "", ""), (String::new(), None));
        assert_eq!(
            resolve_emote_urls("https://i0.hdslb.com/a\0.png", "", ""),
            (String::new(), None)
        );
    }

    #[test]
    fn https_cover_upgrades_protocol_relative() {
        assert_eq!(
            https_cover("//i2.hdslb.com/bfs/archive/abc.jpg"),
            "https://i2.hdslb.com/bfs/archive/abc.jpg"
        );
        assert_eq!(
            https_cover("http://i2.hdslb.com/bfs/archive/abc.jpg"),
            "https://i2.hdslb.com/bfs/archive/abc.jpg"
        );
        assert_eq!(
            https_cover("https://i2.hdslb.com/bfs/archive/abc.jpg"),
            "https://i2.hdslb.com/bfs/archive/abc.jpg"
        );
        assert_eq!(https_cover("i2.hdslb.com/x.jpg"), "i2.hdslb.com/x.jpg");
    }

    #[tokio::test]
    async fn fetch_image_returns_bytes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bfs/archive/cover.jpg"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(vec![0xFF, 0xD8, 0xFF, 0xE0], "image/jpeg"),
            )
            .mount(&server)
            .await;
        let url = format!("{}/bfs/archive/cover.jpg", server.uri());
        let bytes = mock_client(&server)
            .await
            .fetch_image(&url)
            .await
            .expect("image");
        assert_eq!(bytes, vec![0xFF, 0xD8, 0xFF, 0xE0]);
    }

    #[tokio::test]
    async fn fetch_image_non_2xx_is_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bfs/archive/missing.jpg"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let url = format!("{}/bfs/archive/missing.jpg", server.uri());
        let err = mock_client(&server)
            .await
            .fetch_image(&url)
            .await
            .expect_err("404");
        assert!(matches!(err, Error::Http { status: 404, .. }), "{err:?}");
    }

    /// Probe `ps` until the API returns fewer raw `item`s than requested
    /// or errors. Prints `ps=N raw=M` lines and a final `FEED_PS_CAP=…`
    /// (numbers only; no cookies or URLs). Run with `--ignored`.
    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn home_feed_ps_cap_live() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        let candidates = [12u32, 15, 16, 18, 20, 24, 30, 31, 40];
        let mut cap = 12u32;
        for ps in candidates {
            let url = format!(
                "{}/x/web-interface/wbi/index/top/feed/rcmd",
                client.config().api_base
            );
            let params = [
                ("ps", ps.to_string()),
                ("fresh_idx", "1".to_owned()),
                ("fresh_type", "4".to_owned()),
                ("feed_version", "V8".to_owned()),
            ];
            match client.get_signed::<FeedData>(&url, &params).await {
                Ok(data) => {
                    let n = data.item.len();
                    eprintln!("ps={ps} raw={n}");
                    if n < ps as usize {
                        if n > cap as usize {
                            cap = n as u32;
                        }
                        break;
                    }
                    cap = ps;
                }
                Err(e) => {
                    eprintln!("ps={ps} error_kind={e}");
                    break;
                }
            }
        }
        eprintln!("FEED_PS_CAP={cap}");
        assert!(
            cap >= 18,
            "6-column batches need ps=18; measured cap was {cap}"
        );
    }
}
