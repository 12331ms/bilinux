//! Optional timeline thumbnail metadata. Image locations stay private in memory.

use crate::{Client, Result};
use serde_json::Value;
use std::fmt;

const MAX_FRAMES: usize = 32_768;
const MAX_SHEETS: usize = 256;
// Current 10x10 JPEG grids use 480x270 tiles. This bounds source pixels,
// independently of the smaller texture budget enforced during decoding.
const MAX_SHEET_PIXELS: u64 = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct VideoStoryboard {
    columns: u32,
    rows: u32,
    width: u32,
    height: u32,
    times: Vec<f64>,
    images: Vec<String>,
}

impl fmt::Debug for VideoStoryboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoStoryboard")
            .field("tile", &(self.width, self.height))
            .field("frames", &self.times.len())
            .field("sheets", &self.images.len())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoryboardFrame {
    pub sheet: usize,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl VideoStoryboard {
    pub fn frame_at(&self, seconds: f64) -> Option<StoryboardFrame> {
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        let index = self
            .times
            .partition_point(|&t| t <= seconds)
            .saturating_sub(1);
        let capacity = (self.columns * self.rows) as usize;
        let local = index % capacity;
        Some(StoryboardFrame {
            sheet: index / capacity,
            x: (local as u32 % self.columns) * self.width,
            y: (local as u32 / self.columns) * self.height,
            width: self.width,
            height: self.height,
        })
    }

    pub fn sheet_size(&self) -> (u32, u32) {
        (self.columns * self.width, self.rows * self.height)
    }
    pub fn frame_count(&self) -> usize {
        self.times.len()
    }
    pub fn sheet_count(&self) -> usize {
        self.images.len()
    }
}

impl Client {
    /// Fetch the actual archive/part's platform-provided timeline sprite index.
    pub async fn video_storyboard(&self, aid: u64, cid: u64) -> Result<Option<VideoStoryboard>> {
        if aid == 0 || cid == 0 {
            return Ok(None);
        }
        let url = format!(
            "{}/x/player/videoshot?aid={aid}&cid={cid}&index=1",
            self.config().api_base
        );
        let body = self
            .optional_metadata_json("video_storyboard", &url)
            .await?;
        let local = reqwest::Url::parse(&self.config().api_base)
            .ok()
            .is_some_and(|u| is_loopback(&u));
        Ok(parse_storyboard(&body, local))
    }

    /// One bounded, optional sprite read. Never affects the playback API gate.
    pub async fn video_storyboard_image(
        &self,
        data: &VideoStoryboard,
        sheet: usize,
    ) -> Result<Vec<u8>> {
        let Some(url) = data.images.get(sheet) else {
            return Ok(Vec::new());
        };
        self.optional_metadata_bytes("video_storyboard_image", url)
            .await
    }
}

fn is_loopback(url: &reqwest::Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

fn image_url(value: &Value, local: bool) -> Option<String> {
    let text = value.as_str()?;
    if text.len() > 4096 {
        return None;
    }
    let normalized = if text.starts_with("//") {
        format!("https:{text}")
    } else {
        text.to_owned()
    };
    let url = reqwest::Url::parse(&normalized).ok()?;
    let host = url.host_str()?;
    let cdn = host == "hdslb.com" || host.ends_with(".hdslb.com");
    if !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" && cdn
            || local && is_loopback(&url) && matches!(url.scheme(), "http" | "https"))
    {
        return None;
    }
    Some(normalized)
}

fn parse_storyboard(body: &Value, local: bool) -> Option<VideoStoryboard> {
    if body.get("code")?.as_i64()? != 0 {
        return None;
    }
    let data = body.get("data")?;
    let number = |key| {
        u32::try_from(data.get(key)?.as_u64()?)
            .ok()
            .filter(|&v| v > 0 && v <= 4096)
    };
    let (columns, rows, width, height) = (
        number("img_x_len")?,
        number("img_y_len")?,
        number("img_x_size")?,
        number("img_y_size")?,
    );
    if columns * width > 8192
        || rows * height > 8192
        || u64::from(columns * width) * u64::from(rows * height) > MAX_SHEET_PIXELS
    {
        return None;
    }
    let urls = data.get("image")?.as_array()?;
    if urls.is_empty() || urls.len() > MAX_SHEETS {
        return None;
    }
    let images = urls
        .iter()
        .map(|v| image_url(v, local))
        .collect::<Option<Vec<_>>>()?;
    let index = data.get("index")?.as_array()?;
    if index.len() < 2 || index.len() > MAX_FRAMES + 1 || index.first()?.as_u64()? != 0 {
        return None;
    }
    // The first entry is the binary index's sentinel, not a thumbnail. The
    // following entry is frame zero's timestamp (normally another zero).
    let times = index[1..]
        .iter()
        .map(Value::as_f64)
        .collect::<Option<Vec<_>>>()?;
    if times[0] != 0.0
        || times
            .iter()
            .any(|t| !t.is_finite() || *t < 0.0 || *t > 604_800.0)
        || times.windows(2).any(|w| w[0] > w[1])
        || times.len() > columns as usize * rows as usize * images.len()
    {
        return None;
    }
    Some(VideoStoryboard {
        columns,
        rows,
        width,
        height,
        times,
        images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClientConfig;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn body(server: &MockServer) -> Value {
        json!({"code":0,"data":{"img_x_len":2,"img_y_len":2,"img_x_size":16,"img_y_size":9,
            "image":[format!("{}/sprite/0",server.uri()),format!("{}/sprite/1",server.uri())],"index":[0,0,4,10,14,20]}})
    }

    #[test]
    fn maps_real_timestamps_and_sheet_boundaries_without_counting_the_sentinel() {
        let data = VideoStoryboard {
            columns: 2,
            rows: 2,
            width: 16,
            height: 9,
            times: vec![0.0, 4.0, 10.0, 14.0, 20.0],
            images: vec![String::new(); 2],
        };
        for (time, sheet, x, y) in [
            (0.0, 0, 0, 0),
            (3.9, 0, 0, 0),
            (4.0, 0, 16, 0),
            (10.0, 0, 0, 9),
            (19.9, 0, 16, 9),
            (20.0, 1, 0, 0),
            (100.0, 1, 0, 0),
        ] {
            assert_eq!(
                data.frame_at(time),
                Some(StoryboardFrame {
                    sheet,
                    x,
                    y,
                    width: 16,
                    height: 9
                })
            );
        }
        assert!(data.frame_at(f64::NAN).is_none());
        assert!(data.frame_at(-1.0).is_none());
    }

    #[tokio::test]
    async fn large_grid_preserves_source_coordinates_and_rejects_excessive_sheets() {
        let server = MockServer::start().await;
        let mut input = body(&server);
        let data = &mut input["data"];
        data["img_x_len"] = json!(10);
        data["img_y_len"] = json!(10);
        data["img_x_size"] = json!(480);
        data["img_y_size"] = json!(270);
        data["index"] = json!(std::iter::once(0).chain(0..101).collect::<Vec<_>>());
        let grid = parse_storyboard(&input, true).unwrap();
        assert_eq!(grid.sheet_size(), (4800, 2700));
        let last = grid.frame_at(99.0).unwrap();
        assert_eq!((last.sheet, last.x, last.y), (0, 4320, 2430));
        assert_eq!(grid.frame_at(100.0).unwrap().sheet, 1);
        input["data"]["img_y_size"] = json!(480);
        assert!(parse_storyboard(&input, true).is_none());
    }

    #[tokio::test]
    async fn optional_contract_limits_privacy_and_cooldown_isolation() {
        let server = MockServer::start().await;
        let client = Client::new(ClientConfig {
            api_base: server.uri(),
            ..Default::default()
        })
        .unwrap();
        let good = body(&server);
        let mut invalid = vec![json!({"code":10008}), json!({"code":0,"data":{}})];
        for (key, value) in [
            ("index", json!([])),
            ("index", json!([0, 1, 2])),
            ("index", json!([0, 0, 4, 3])),
            ("index", json!([0, 0, null])),
            ("index", json!(vec![0; MAX_FRAMES + 2])),
            ("img_x_len", json!(0)),
            ("img_x_size", json!(4097)),
            ("image", json!([])),
            ("image", json!(["file:///tmp/denied"])),
        ] {
            let mut input = good.clone();
            input["data"][key] = value;
            invalid.push(input);
        }
        for response in std::iter::once(good.clone()).chain(invalid) {
            let valid = response == good;
            let mock = Mock::given(method("GET"))
                .and(path("/x/player/videoshot"))
                .and(query_param("aid", "170001"))
                .and(query_param("cid", "279786"))
                .and(query_param("index", "1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(response))
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let result = client.video_storyboard(170001, 279786).await.unwrap();
            assert_eq!(result.is_some(), valid);
            if let Some(data) = result {
                assert_eq!(data.frame_at(0.0).unwrap().x, 0);
                assert_eq!(data.frame_count(), 5);
                assert!(!format!("{data:?}").contains(&server.uri()));
            }
            drop(mock);
        }
        let data = parse_storyboard(&good, true).unwrap();
        Mock::given(path("/sprite/0"))
            .respond_with(ResponseTemplate::new(412))
            .expect(1)
            .mount(&server)
            .await;
        assert!(client.video_storyboard_image(&data, 0).await.is_err());
        Mock::given(path("/probe"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{}})))
            .mount(&server)
            .await;
        let _: Value = client
            .get_json(&format!("{}/probe", server.uri()), &[])
            .await
            .unwrap();
        assert!(client.video_storyboard(0, 1).await.unwrap().is_none());
        assert!(
            parse_storyboard(&good, false).is_none(),
            "production does not accept arbitrary local image endpoints"
        );
    }

    #[tokio::test]
    #[ignore = "requires public metadata and image CDN access"]
    async fn storyboard_live_contract() {
        let client = Client::new(Default::default()).unwrap();
        let data = client
            .video_storyboard(170001, 279786)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(data.frame_at(0.0).unwrap().x, 0);
        assert!(
            !client
                .video_storyboard_image(&data, 0)
                .await
                .unwrap()
                .is_empty()
        );
        println!(
            "Storyboard verified: frames={} sheets={} grid={:?}",
            data.frame_count(),
            data.sheet_count(),
            data.sheet_size()
        );
    }
}
