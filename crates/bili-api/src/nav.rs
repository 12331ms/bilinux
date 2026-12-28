//! `GET /x/web-interface/nav` — login probe and WBI image URLs.

use serde::Deserialize;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::wbi;

/// Logged-in (or anonymous) account snapshot from `nav`.
#[derive(Clone)]
pub struct NavInfo {
    pub is_login: bool,
    pub uname: String,
    pub mid: i64,
    pub face: String,
    /// Coin balance. Missing or unparsable values are 0.
    pub money: f64,
    pub level: LevelInfo,
    pub is_senior_member: bool,
    pub wbi_img: WbiImg,
}

impl std::fmt::Debug for NavInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NavInfo")
            .field("is_login", &self.is_login)
            .finish_non_exhaustive()
    }
}

/// Experience block from `data.level_info`. At Lv6, `next_exp` is forced to
/// `current_exp` so a progress bar cannot exceed 1.
#[derive(Debug, Clone)]
pub struct LevelInfo {
    pub current_level: i64,
    pub current_exp: i64,
    pub next_exp: i64,
}

/// WBI mixin-key source URLs.
#[derive(Debug, Clone)]
pub struct WbiImg {
    pub img_url: String,
    pub sub_url: String,
}

impl WbiImg {
    pub fn img_key(&self) -> String {
        wbi::key_from_url(&self.img_url)
    }

    pub fn sub_key(&self) -> String {
        wbi::key_from_url(&self.sub_url)
    }
}

#[derive(Deserialize)]
struct NavData {
    #[serde(rename = "isLogin", default)]
    is_login: bool,
    #[serde(default)]
    uname: String,
    #[serde(default)]
    mid: i64,
    #[serde(default)]
    face: String,
    #[serde(default)]
    money: serde_json::Value,
    #[serde(default)]
    level_info: LevelInfoRaw,
    #[serde(default)]
    is_senior_member: serde_json::Value,
    wbi_img: WbiImgRaw,
}

#[derive(Deserialize, Default)]
struct LevelInfoRaw {
    #[serde(default)]
    current_level: serde_json::Value,
    #[serde(default)]
    current_exp: serde_json::Value,
    #[serde(default)]
    next_exp: serde_json::Value,
}

#[derive(Deserialize)]
struct WbiImgRaw {
    img_url: String,
    sub_url: String,
}

impl Client {
    /// Fetch nav. Outer `code == -101` is not an error: `is_login` is false and
    /// `wbi_img` is still populated.
    pub async fn nav(&self) -> Result<NavInfo> {
        let url = format!("{}/x/web-interface/nav", self.config().api_base);
        let resp = self
            .send_raw("nav", reqwest::Method::GET, url, None)
            .await?;
        let value = self.json_value("nav", resp).await?;
        let code = value
            .get("code")
            .and_then(|c| c.as_i64())
            .ok_or_else(|| Error::decode("nav", "missing .code"))?;
        if code != 0 && code != -101 {
            let message = value
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_owned();
            return Err(Error::Api {
                op: "nav",
                code,
                message,
            });
        }
        let data: NavData = serde_json::from_value(
            value
                .get("data")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
        .map_err(|e| Error::decode_json("nav", ".data", &e))?;
        let money = value_f64(&data.money);
        let level = parse_level(&data.level_info);
        tracing::debug!(
            target: "bili_api",
            op = "nav",
            code,
            login = data.is_login,
            "ok"
        );
        Ok(NavInfo {
            is_login: data.is_login && code == 0,
            uname: data.uname,
            mid: data.mid,
            face: data.face,
            money,
            level,
            is_senior_member: crate::space::badge_code(&data.is_senior_member) == Some(1),
            wbi_img: WbiImg {
                img_url: data.wbi_img.img_url,
                sub_url: data.wbi_img.sub_url,
            },
        })
    }
}

fn parse_level(raw: &LevelInfoRaw) -> LevelInfo {
    let current_level = value_i64(&raw.current_level);
    let current_exp = value_i64(&raw.current_exp);
    // PiliPlus: at Lv6 `next_exp` is often `"--"`; treat it as current so
    // the bar cannot exceed 1.
    let next_exp = if current_level >= 6 {
        current_exp
    } else {
        value_i64(&raw.next_exp)
    };
    LevelInfo {
        current_level,
        current_exp,
        next_exp,
    }
}

fn value_i64(v: &serde_json::Value) -> i64 {
    match v {
        serde_json::Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        serde_json::Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn value_f64(v: &serde_json::Value) -> f64 {
    match v {
        serde_json::Value::Number(n) => n.as_f64().unwrap_or(0.0),
        serde_json::Value::String(s) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use crate::client::tests::{mock_client, nav_body};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn nav_not_logged_in_returns_wbi_img() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav"))
            .respond_with(ResponseTemplate::new(200).set_body_json(nav_body(-101, false)))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let nav = client.nav().await.expect("nav");
        assert!(!nav.is_login);
        assert!(!nav.is_senior_member);
        assert_eq!(nav.money, 0.0);
        assert_eq!(nav.level.current_level, 0);
        assert_eq!(nav.level.current_exp, 0);
        assert_eq!(nav.level.next_exp, 0);
        assert_eq!(nav.wbi_img.img_key(), "7cd084941338484aae1ad9425b84077c");
        assert_eq!(nav.wbi_img.sub_key(), "4932caff0ff746eab6f01bf08b70ac45");
    }

    #[tokio::test]
    async fn nav_parses_money_and_level() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "isLogin": true,
                    "uname": "tester",
                    "mid": 42,
                    "face": "http://i0.hdslb.com/bfs/face/a.jpg",
                    "money": 12,
                    "is_senior_member": 0,
                    "level_info": {
                        "current_level": 3,
                        "current_exp": 1200,
                        "next_exp": 1500
                    },
                    "wbi_img": {
                        "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                        "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let nav = mock_client(&server).await.nav().await.expect("nav");
        assert!(nav.is_login);
        assert!(!nav.is_senior_member);
        assert!(!format!("{nav:?}").contains("hdslb.com"));
        assert_eq!(nav.money, 12.0);
        assert_eq!(nav.level.current_level, 3);
        assert_eq!(nav.level.current_exp, 1200);
        assert_eq!(nav.level.next_exp, 1500);
    }

    #[tokio::test]
    async fn nav_lv6_next_exp_clamps_to_current() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "code": 0,
                "message": "OK",
                "data": {
                    "isLogin": true,
                    "uname": "max",
                    "mid": 1,
                    "face": "",
                    "money": 3.5,
                    "is_senior_member": "1",
                    "level_info": {
                        "current_level": 6,
                        "current_exp": 28800,
                        "next_exp": "--"
                    },
                    "wbi_img": {
                        "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                        "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let nav = mock_client(&server).await.nav().await.expect("nav");
        assert_eq!(nav.money, 3.5);
        assert!(nav.is_senior_member);
        assert_eq!(nav.level.current_level, 6);
        assert_eq!(nav.level.current_exp, 28800);
        assert_eq!(nav.level.next_exp, 28800);
    }
}
