//! `GET /x/player/wbi/playurl` — DASH streams. `Debug` never prints URLs.

use std::fmt;

use serde::{Deserialize, Deserializer};

use crate::client::Client;
use crate::error::Result;

/// One DASH representation (video or audio).
#[derive(Clone, Deserialize)]
pub struct DashItem {
    pub id: u32,
    #[serde(default)]
    pub codecid: u32,
    #[serde(default)]
    pub bandwidth: u64,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub frame_rate: Option<String>,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub backup_url: Option<Vec<String>>,
}

impl fmt::Debug for DashItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DashItem")
            .field("id", &self.id)
            .field("codecid", &self.codecid)
            .field("bandwidth", &self.bandwidth)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("frame_rate", &self.frame_rate)
            .field(
                "urls",
                &url_count(&self.base_url, self.backup_url.as_deref()),
            )
            .finish()
    }
}

/// DASH container. `audio` is `None` when the video has no audio track.
#[derive(Clone, Deserialize)]
pub struct Dash {
    #[serde(default)]
    pub video: Vec<DashItem>,
    #[serde(default)]
    pub audio: Option<Vec<DashItem>>,
}

impl fmt::Debug for Dash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dash")
            .field("video", &self.video)
            .field("audio", &self.audio.as_ref().map(|a| a.len()))
            .finish()
    }
}

/// Playurl payload. Available qualities are `dash.video[].id`, not `quality`.
#[derive(Clone, Deserialize)]
pub struct PlayUrl {
    pub dash: Option<Dash>,
    /// Display-only metadata. This must never participate in stream selection.
    #[serde(default, deserialize_with = "deserialize_support_formats")]
    pub support_formats: Vec<SupportFormat>,
}

impl fmt::Debug for PlayUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlayUrl")
            .field("dash", &self.dash)
            .field("support_formats", &self.support_formats)
            .finish()
    }
}

/// Advertised quality, which is not necessarily playable by the current account.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SupportFormat {
    pub quality: u32,
    #[serde(default)]
    pub new_description: String,
    #[serde(default)]
    pub display_desc: String,
    #[serde(default, deserialize_with = "deserialize_flag")]
    pub need_vip: bool,
    #[serde(default, deserialize_with = "deserialize_flag")]
    pub need_login: bool,
}

fn deserialize_flag<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value
        .as_bool()
        .unwrap_or_else(|| value.as_u64().is_some_and(|n| n != 0)))
}

/// Optional advertising must not make a playable response fail to decode.
pub(crate) fn support_formats(value: &serde_json::Value) -> Vec<SupportFormat> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| serde_json::from_value::<SupportFormat>(v.clone()).ok())
        .filter(|v| v.quality > 0)
        .collect()
}

fn deserialize_support_formats<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<SupportFormat>, D::Error> {
    Ok(support_formats(&serde_json::Value::deserialize(d)?))
}

impl Client {
    pub async fn playurl(&self, bvid: &str, cid: u64) -> Result<PlayUrl> {
        let url = format!("{}/x/player/wbi/playurl", self.config().api_base);
        let params = [
            ("bvid", bvid.to_owned()),
            ("cid", cid.to_string()),
            ("qn", "127".into()),
            ("fnval", "4048".into()),
            ("fnver", "0".into()),
            ("fourk", "1".into()),
            ("web_location", "1315873".into()),
        ];
        self.get_signed(&url, &params).await
    }
}

fn url_count(base: &str, backup: Option<&[String]>) -> String {
    let n = usize::from(!base.is_empty()) + backup.map_or(0, <[String]>::len);
    format!("<{n} urls>")
}

#[cfg(test)]
mod tests {
    use super::PlayUrl;
    use crate::client::tests::{mock_client, mount_nav};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub(crate) fn fake_item(id: u32, codecid: u32, host: &str) -> serde_json::Value {
        json!({
            "id": id,
            "codecid": codecid,
            "bandwidth": 1000,
            "width": 852,
            "height": 480,
            "frame_rate": "30.000",
            "base_url": format!("https://{host}/test.m4s?e=test"),
            "backup_url": ["https://upos-sz-mirrorcos.bilivideo.com/test.m4s?e=test"]
        })
    }

    #[test]
    fn optional_support_formats_are_tolerant_and_display_only() {
        for data in [
            json!({"dash": null}),
            json!({"dash": null, "support_formats": null}),
        ] {
            let play: PlayUrl = serde_json::from_value(data).expect("optional metadata");
            assert!(play.support_formats.is_empty());
        }
        let play: PlayUrl = serde_json::from_value(json!({
            "dash": {"video": [fake_item(32, 7, "fixture.invalid")], "audio": null},
            "support_formats": [
                {"quality": 120, "new_description": "4K", "need_vip": true},
                {"quality": 64, "display_desc": "720P", "need_login": 1},
                {"quality": 0}, {"new_description": "missing quality"}, "invalid"
            ]
        }))
        .expect("metadata cannot break playback");
        assert_eq!(play.support_formats.len(), 2);
        assert!(play.support_formats[0].need_vip);
        assert!(play.support_formats[1].need_login);
        assert_eq!(
            crate::select(&play, &crate::Preference::default())
                .expect("actual stream")
                .qn,
            32
        );
        assert!(!format!("{play:?}").contains("fixture.invalid"));
    }

    #[tokio::test]
    async fn playurl_parses_dash_and_hides_urls_in_debug() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/player/wbi/playurl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "quality": 64,
                    "dash": {
                        "video": [fake_item(32, 7, "xy.mcdn.bilivideo.cn:8082")],
                        "audio": [fake_item(30280, 0, "upos-sz-mirrorcos.bilivideo.com")]
                    }
                }
            })))
            .mount(&server)
            .await;
        let play = mock_client(&server)
            .await
            .playurl("BV1GJ411x7h7", 1)
            .await
            .expect("playurl");
        let dash = play.dash.as_ref().expect("dash");
        assert_eq!(dash.video[0].id, 32);
        assert_eq!(dash.video[0].codecid, 7);
        let d = format!("{play:?}");
        assert!(!d.contains("e=test"), "{d}");
        assert!(d.contains("<"), "{d}");
    }
}
