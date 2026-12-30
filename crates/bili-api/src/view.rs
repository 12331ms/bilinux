//! `GET /x/web-interface/view` — title, owner, pages, cid.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::Result;
use crate::space::value_i64;
use crate::video_ref::VideoId;

/// One part of a video.
#[derive(Debug, Clone)]
pub struct VideoPage {
    pub page: u32,
    pub cid: u64,
    pub part: String,
    pub duration: u32,
    pub width: u32,
    pub height: u32,
}

/// Play / interaction counts from `view.stat`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoStat {
    pub view: u64,
    pub danmaku: u64,
    pub reply: u64,
    pub favorite: u64,
    pub coin: u64,
    pub share: u64,
    pub like: u64,
}

/// One episode inside a UGC season section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonEpisode {
    pub bvid: String,
    pub aid: u64,
    pub cid: u64,
    pub title: String,
    /// Seconds, from `arc.duration`.
    pub duration: u32,
}

/// One section of a UGC season.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonSection {
    pub id: i64,
    pub title: String,
    pub episodes: Vec<SeasonEpisode>,
}

/// UGC collection (`ugc_season`). Absent when the archive is not in one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Season {
    /// `season_id` (the id season subscription uses). 0 when the payload
    /// has no usable one (missing, null, or not a number); callers must
    /// treat a non-positive id as "no season id".
    pub id: i64,
    pub title: String,
    pub mid: i64,
    pub sections: Vec<SeasonSection>,
}

/// Metadata from `view`.
#[derive(Debug, Clone)]
pub struct VideoInfo {
    pub bvid: String,
    pub aid: u64,
    pub title: String,
    /// Cover URL; empty when omitted.
    pub pic: String,
    pub owner_name: String,
    pub owner_mid: i64,
    /// `https` avatar URL (empty when the payload has none).
    pub owner_face: String,
    pub pages: Vec<VideoPage>,
    /// Description text; empty when the payload omits it.
    pub desc: String,
    /// Unix seconds; 0 when omitted.
    pub pubdate: i64,
    pub stat: VideoStat,
    pub season: Option<Season>,
    /// `1` original, `2` repost, `3` unset; 0 when omitted.
    pub copyright: u8,
    pub no_reprint: bool,
    /// Trimmed platform or author declaration, empty when absent.
    pub argue_msg: String,
}

#[derive(Deserialize)]
struct ViewData {
    bvid: String,
    aid: u64,
    title: String,
    #[serde(default)]
    pic: Option<String>,
    #[serde(default)]
    owner: OwnerRaw,
    #[serde(default)]
    pages: Vec<PageRaw>,
    #[serde(default)]
    desc: String,
    #[serde(default)]
    pubdate: i64,
    #[serde(default)]
    stat: StatRaw,
    #[serde(default)]
    ugc_season: Option<UgcSeasonRaw>,
    #[serde(default)]
    copyright: u8,
    #[serde(default)]
    rights: Option<RightsRaw>,
    #[serde(default)]
    argue_info: Option<ArgueInfoRaw>,
}

// Only expose the display text. Never forward links to the UI or diagnostics.
#[derive(Deserialize)]
struct ArgueInfoRaw {
    #[serde(default)]
    argue_msg: Option<String>,
    #[serde(default, rename = "argue_type")]
    _kind: Option<i64>,
    #[serde(default, rename = "argue_link")]
    _link: Option<String>,
}

#[derive(Deserialize)]
struct RightsRaw {
    #[serde(default)]
    no_reprint: u8,
}

#[derive(Deserialize, Default)]
struct OwnerRaw {
    #[serde(default)]
    mid: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    face: String,
}

#[derive(Deserialize)]
struct PageRaw {
    page: u32,
    cid: u64,
    #[serde(default)]
    part: String,
    #[serde(default)]
    duration: u32,
    #[serde(default)]
    dimension: DimensionRaw,
}

#[derive(Deserialize, Default)]
struct DimensionRaw {
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    #[serde(default)]
    rotate: i32,
}

impl DimensionRaw {
    fn display_size(self) -> (u32, u32) {
        // The view endpoint uses quarter turns. Also accept rotations in degrees.
        if matches!(self.rotate, -3 | -1 | 1 | 3) || self.rotate.rem_euclid(180) == 90 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

#[derive(Deserialize, Default)]
struct StatRaw {
    #[serde(default)]
    argue_msg: Option<String>,
    #[serde(default)]
    view: u64,
    #[serde(default)]
    danmaku: u64,
    #[serde(default)]
    reply: u64,
    #[serde(default)]
    favorite: u64,
    #[serde(default)]
    coin: u64,
    #[serde(default)]
    share: u64,
    #[serde(default)]
    like: u64,
}

#[derive(Deserialize, Default)]
struct UgcSeasonRaw {
    /// Kept as a raw value and converted with [`value_i64`]: a strictly
    /// typed field would turn a string or null `id` into a decode failure
    /// of the whole `view` response, which playback depends on.
    #[serde(default)]
    id: Value,
    #[serde(default)]
    title: String,
    #[serde(default)]
    mid: i64,
    #[serde(default)]
    sections: Vec<SectionRaw>,
}

#[derive(Deserialize, Default)]
struct SectionRaw {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    episodes: Vec<EpisodeRaw>,
}

#[derive(Deserialize, Default)]
struct EpisodeRaw {
    #[serde(default)]
    bvid: String,
    #[serde(default)]
    aid: u64,
    #[serde(default)]
    cid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    arc: EpisodeArcRaw,
}

#[derive(Deserialize, Default)]
struct EpisodeArcRaw {
    #[serde(default)]
    duration: u32,
}

impl Client {
    pub async fn view(&self, id: &VideoId) -> Result<VideoInfo> {
        let url = format!("{}/x/web-interface/view", self.config().api_base);
        let param = match id {
            VideoId::Bvid(bvid) => ("bvid", bvid.clone()),
            VideoId::Aid(aid) => ("aid", aid.to_string()),
        };
        let data: ViewData = self.get_json(&url, &[param]).await?;
        Ok(VideoInfo {
            bvid: data.bvid,
            aid: data.aid,
            title: data.title,
            pic: data.pic.unwrap_or_default(),
            owner_name: data.owner.name,
            owner_mid: data.owner.mid,
            owner_face: data.owner.face,
            pages: data
                .pages
                .into_iter()
                .map(|p| {
                    let (width, height) = p.dimension.display_size();
                    VideoPage {
                        page: p.page,
                        cid: p.cid,
                        part: p.part,
                        duration: p.duration,
                        width,
                        height,
                    }
                })
                .collect(),
            desc: data.desc,
            pubdate: data.pubdate,
            copyright: data.copyright,
            no_reprint: data.rights.is_some_and(|rights| rights.no_reprint == 1),
            argue_msg: data
                .argue_info
                .as_ref()
                .and_then(|info| info.argue_msg.as_deref())
                .map(str::trim)
                .filter(|msg| !msg.is_empty())
                .or_else(|| data.stat.argue_msg.as_deref().map(str::trim))
                .unwrap_or_default()
                .to_owned(),
            stat: VideoStat {
                view: data.stat.view,
                danmaku: data.stat.danmaku,
                reply: data.stat.reply,
                favorite: data.stat.favorite,
                coin: data.stat.coin,
                share: data.stat.share,
                like: data.stat.like,
            },
            season: data.ugc_season.map(|s| Season {
                id: value_i64(&s.id),
                title: s.title,
                mid: s.mid,
                sections: s
                    .sections
                    .into_iter()
                    .map(|sec| SeasonSection {
                        id: sec.id,
                        title: sec.title,
                        episodes: sec
                            .episodes
                            .into_iter()
                            .map(|ep| SeasonEpisode {
                                bvid: ep.bvid,
                                aid: ep.aid,
                                cid: ep.cid,
                                title: ep.title,
                                duration: ep.arc.duration,
                            })
                            .collect(),
                    })
                    .collect(),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn view_dimensions_follow_display_rotation() {
        for rotate in [-270, -90, -1, 0, 1, 2, 3, 90, 180, 270, 360] {
            let dim: DimensionRaw =
                serde_json::from_value(json!({"width":1920,"height":1080,"rotate":rotate}))
                    .unwrap();
            let expected = if matches!(rotate, 0 | 2 | 180 | 360) {
                (1920, 1080)
            } else {
                (1080, 1920)
            };
            assert_eq!(dim.display_size(), expected, "rotation {rotate}");
        }
        let dim: DimensionRaw = serde_json::from_value(json!({"width":640,"height":360})).unwrap();
        assert_eq!(dim.display_size(), (640, 360));
    }

    #[tokio::test]
    async fn view_prefers_current_declaration_and_trims_legacy_fallback() {
        for (argue, legacy, expected) in [
            (
                Some(json!({"argue_msg":" 官方声明 ", "argue_type":1, "argue_link":""})),
                "旧声明",
                "官方声明",
            ),
            (Some(json!(null)), " 旧声明 ", "旧声明"),
            (Some(json!({})), "旧声明", "旧声明"),
            (Some(json!({"argue_msg":"   "})), "旧声明", "旧声明"),
            (Some(json!({"argue_msg":null})), " ", ""),
            (None, " 旧声明 ", "旧声明"),
            (None, " ", ""),
        ] {
            let server = MockServer::start().await;
            let mut data = json!({"bvid":"BV1","aid":1,"title":"test","stat":{"argue_msg":legacy}});
            if let Some(info) = argue {
                data["argue_info"] = info;
            }
            Mock::given(method("GET"))
                .and(path("/x/web-interface/view"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":data})),
                )
                .mount(&server)
                .await;
            let info = mock_client(&server)
                .await
                .view(&VideoId::Aid(1))
                .await
                .unwrap();
            assert_eq!(info.argue_msg, expected);
        }
    }

    #[tokio::test]
    async fn view_no_reprint_requires_explicit_flag() {
        for (rights, expected) in [
            (json!({"no_reprint":1}), true),
            (json!({"no_reprint":0}), false),
            (json!({}), false),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/web-interface/view"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code":0, "data":{"bvid":"BV1", "aid":1, "title":"test", "rights":rights}
                })))
                .mount(&server)
                .await;
            let info = mock_client(&server)
                .await
                .view(&VideoId::Aid(1))
                .await
                .unwrap();
            assert_eq!(info.no_reprint, expected);
        }
    }

    #[tokio::test]
    async fn view_pages_from_bvid() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .and(query_param("bvid", "BV1GJ411x7h7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "bvid": "BV1GJ411x7h7",
                    "aid": 80433022,
                    "title": "Never Gonna Give You Up",
                    "pic": "https://i0.hdslb.com/bfs/archive/rick.jpg",
                    "owner": {"mid": 1, "name": "Rick", "face": "https://i0.hdslb.com/bfs/space/rick.jpg"},
                    "pages": [
                        {"cid": 137649199, "page": 1, "part": "A", "duration": 213,
                         "dimension": {"width": 1920, "height": 1080, "rotate": 0}}
                    ]
                }
            })))
            .mount(&server)
            .await;
        let info = mock_client(&server)
            .await
            .view(&VideoId::Bvid("BV1GJ411x7h7".into()))
            .await
            .expect("view");
        assert_eq!(info.bvid, "BV1GJ411x7h7");
        assert_eq!(info.pic, "https://i0.hdslb.com/bfs/archive/rick.jpg");
        assert_eq!(info.owner_mid, 1);
        assert_eq!(info.owner_face, "https://i0.hdslb.com/bfs/space/rick.jpg");
        assert_eq!(info.pages.len(), 1);
        assert_eq!(info.pages[0].cid, 137649199);
        assert_eq!(info.desc, "");
        assert!(!info.no_reprint);
        assert!(info.argue_msg.is_empty());
        assert_eq!(info.pubdate, 0);
        assert_eq!(info.stat, VideoStat::default());
        assert!(info.season.is_none());
    }

    #[tokio::test]
    async fn view_ext_parses_stat_and_season() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .and(query_param("bvid", "BV1GJ411x7h7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "bvid": "BV1GJ411x7h7",
                    "aid": 80433022,
                    "title": "合集稿",
                    "copyright": 2,
                    "desc": "简介文字",
                    "pubdate": 1577836800,
                    "owner": {"mid": 1, "name": "Rick", "face": ""},
                    "pages": [{"cid": 1, "page": 1, "part": "A", "duration": 10}],
                    "stat": {
                        "view": 100,
                        "danmaku": 2,
                        "reply": 3,
                        "favorite": 4,
                        "coin": 5,
                        "share": 6,
                        "like": 7
                    },
                    "ugc_season": {
                        "id": 4477,
                        "title": "合集名",
                        "mid": 42,
                        "sections": [{
                            "id": 9,
                            "title": "第一节",
                            "episodes": [{
                                "bvid": "BV1ep0000001",
                                "aid": 11,
                                "cid": 22,
                                "title": "第一集",
                                "arc": {"duration": 90}
                            }]
                        }]
                    }
                }
            })))
            .mount(&server)
            .await;
        let info = mock_client(&server)
            .await
            .view(&VideoId::Bvid("BV1GJ411x7h7".into()))
            .await
            .expect("view");
        assert_eq!(info.desc, "简介文字");
        assert_eq!(info.copyright, 2);
        assert_eq!(info.pubdate, 1_577_836_800);
        assert_eq!(
            info.stat,
            VideoStat {
                view: 100,
                danmaku: 2,
                reply: 3,
                favorite: 4,
                coin: 5,
                share: 6,
                like: 7,
            }
        );
        let season = info.season.expect("season");
        assert_eq!(season.id, 4477);
        assert_eq!(season.title, "合集名");
        assert_eq!(season.mid, 42);
        assert_eq!(season.sections.len(), 1);
        assert_eq!(season.sections[0].id, 9);
        assert_eq!(season.sections[0].title, "第一节");
        assert_eq!(season.sections[0].episodes.len(), 1);
        let ep = &season.sections[0].episodes[0];
        assert_eq!(ep.bvid, "BV1ep0000001");
        assert_eq!(ep.aid, 11);
        assert_eq!(ep.cid, 22);
        assert_eq!(ep.title, "第一集");
        assert_eq!(ep.duration, 90);
    }

    #[tokio::test]
    async fn view_ext_season_null_is_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "bvid": "BV1GJ411x7h7",
                    "aid": 80433022,
                    "title": "t",
                    "ugc_season": null
                }
            })))
            .mount(&server)
            .await;
        let info = mock_client(&server)
            .await
            .view(&VideoId::Bvid("BV1GJ411x7h7".into()))
            .await
            .expect("view");
        assert!(info.season.is_none());
        assert_eq!(info.pic, "");
        assert_eq!(info.stat.view, 0);
        assert_eq!(info.copyright, 0);
    }

    #[tokio::test]
    async fn view_null_pic_deserializes_to_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "bvid": "BV1GJ411x7h7",
                    "aid": 80433022,
                    "title": "t",
                    "pic": null
                }
            })))
            .mount(&server)
            .await;
        let info = mock_client(&server)
            .await
            .view(&VideoId::Bvid("BV1GJ411x7h7".into()))
            .await
            .expect("view");
        assert_eq!(info.pic, "");
    }

    #[tokio::test]
    async fn view_ext_season_without_id_is_zero() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "bvid": "BV1GJ411x7h7",
                    "aid": 80433022,
                    "title": "t",
                    "ugc_season": {"title": "合集名", "mid": 42, "sections": []}
                }
            })))
            .mount(&server)
            .await;
        let info = mock_client(&server)
            .await
            .view(&VideoId::Bvid("BV1GJ411x7h7".into()))
            .await
            .expect("view");
        let season = info.season.expect("season");
        assert_eq!(season.id, 0);
        assert_eq!(season.mid, 42);
    }

    /// `view` is on the playback path: whatever shape `ugc_season.id` has,
    /// the response must still decode with the rest of the season intact.
    #[tokio::test]
    async fn view_ext_season_id_never_fails_the_decode() {
        for (raw, expected) in [
            (json!(4477), 4477),
            (json!("4477"), 4477),
            (json!(" 4477 "), 4477),
            (json!(4477.0), 4477),
            (Value::Null, 0),
            (json!(""), 0),
            (json!("not-a-number"), 0),
            (json!(true), 0),
            (json!({"nested": 4477}), 0),
            (json!([4477]), 0),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/web-interface/view"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0,
                    "message": "OK",
                    "data": {
                        "bvid": "BV1GJ411x7h7",
                        "aid": 80433022,
                        "title": "t",
                        "pages": [{"cid": 1, "page": 1, "part": "A", "duration": 10}],
                        "ugc_season": {
                            "id": raw.clone(),
                            "title": "合集名",
                            "mid": 42,
                            "sections": [{
                                "id": 9,
                                "title": "第一节",
                                "episodes": [{"bvid": "BV1ep0000001", "aid": 11, "cid": 22}]
                            }]
                        }
                    }
                })))
                .mount(&server)
                .await;
            let info = mock_client(&server)
                .await
                .view(&VideoId::Bvid("BV1GJ411x7h7".into()))
                .await
                .unwrap_or_else(|e| panic!("ugc_season.id {raw:?} failed the view decode: {e}"));
            assert_eq!(info.aid, 80_433_022);
            assert_eq!(info.pages.len(), 1);
            let season = info.season.expect("season");
            assert_eq!(season.id, expected, "ugc_season.id {raw:?}");
            assert_eq!(season.title, "合集名");
            assert_eq!(season.mid, 42);
            assert_eq!(season.sections.len(), 1);
            assert_eq!(season.sections[0].episodes[0].bvid, "BV1ep0000001");
        }
    }

    #[tokio::test]
    async fn view_not_found_is_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -404,
                "message": "啥都木有",
                "data": null
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .view(&VideoId::Bvid("BV1aa411a7aa".into()))
            .await
            .expect_err("404");
        match err {
            Error::Api { code: -404, .. } => {}
            other => panic!("unexpected {other}"),
        }
    }

    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn view_ext_live() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        let info = client
            .view(&VideoId::Bvid("BV1GJ411x7h7".into()))
            .await
            .expect("live view");
        assert_eq!(info.bvid, "BV1GJ411x7h7");
        assert!(info.aid > 0);
        assert!(!info.title.is_empty());
        assert!(info.pubdate > 0);
        assert!(info.stat.view > 0);
    }
}
