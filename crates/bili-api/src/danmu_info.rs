//! Live danmaku access: `xlive/web-room/v1/index/getDanmuInfo` (WBI signed,
//! needs the `buvid3` cookie). Returns the websocket auth token and the
//! candidate broadcast hosts; the websocket protocol itself lives in the
//! `bili-live` crate.
//!
//! The token, `buvid3` and hosts never appear in `Debug`; only counts and
//! whether a value is present.

use std::fmt;

use serde::Deserialize;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::session::Secret;

/// One broadcast server candidate from `host_list`, in server order.
#[derive(Clone, PartialEq, Eq)]
pub struct DanmuHost {
    /// Bare host name (validated: letters, digits, `.` and `-` only).
    pub host: String,
    /// TLS websocket port (`wss_port`).
    pub wss_port: u16,
    /// Plain websocket port (`ws_port`); 0 if absent.
    pub ws_port: u16,
}

impl fmt::Debug for DanmuHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DanmuHost")
            .field("wss_port", &self.wss_port)
            .field("ws_port", &self.ws_port)
            .finish_non_exhaustive()
    }
}

/// Everything the websocket `auth` packet needs for one room.
#[derive(Clone)]
pub struct DanmuInfo {
    /// `data.token`, the `key` of the auth packet.
    pub token: Secret,
    /// Usable hosts in `host_list` order (never empty).
    pub hosts: Vec<DanmuHost>,
    /// Logged-in mid from the `DedeUserID` cookie, 0 when anonymous. The
    /// auth packet's `uid` must match the cookie's mid or the server drops
    /// the connection.
    pub uid: u64,
    /// `buvid3` cookie, sent as `buvid` in the auth packet.
    pub buvid: Option<Secret>,
}

impl fmt::Debug for DanmuInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DanmuInfo")
            .field("token", &"<redacted>")
            .field("hosts", &self.hosts.len())
            .field("uid", &self.uid)
            .field("buvid", &self.buvid.is_some())
            .finish()
    }
}

const OP: &str = "live_danmu_info";

impl Client {
    /// `GET xlive/web-room/v1/index/getDanmuInfo` with WBI (`-352` refreshes
    /// the keys and retries once, see `get_signed`). `room_id` should be the
    /// long id from [`Client::live_room`].
    pub async fn live_danmu_info(&self, room_id: u64) -> Result<DanmuInfo> {
        let url = format!(
            "{}/xlive/web-room/v1/index/getDanmuInfo",
            self.config().live_api_base
        );
        let params = [
            ("id", room_id.to_string()),
            ("type", "0".to_owned()),
            ("web_location", "444.8".to_owned()),
        ];
        let raw: RawDanmuInfo = self.get_signed(&url, &params).await?;
        let logged_in = self.has_cookie("SESSDATA");
        let uid = if logged_in {
            self.cookie_value("DedeUserID")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0)
        } else {
            0
        };
        let buvid = self.cookie_value("buvid3").map(Secret::new);
        danmu_info_from_raw(raw, uid, buvid)
    }
}

fn danmu_info_from_raw(raw: RawDanmuInfo, uid: u64, buvid: Option<Secret>) -> Result<DanmuInfo> {
    if raw.token.is_empty() {
        return Err(Error::decode(OP, "missing token"));
    }
    let hosts: Vec<DanmuHost> = raw
        .host_list
        .into_iter()
        .filter(|h| valid_host(&h.host) && h.wss_port != 0)
        .map(|h| DanmuHost {
            host: h.host,
            wss_port: h.wss_port,
            ws_port: h.ws_port,
        })
        .collect();
    if hosts.is_empty() {
        return Err(Error::decode(OP, "no usable danmaku host"));
    }
    Ok(DanmuInfo {
        token: Secret::new(raw.token),
        hosts,
        uid,
        buvid,
    })
}

/// A bare DNS name: the host is spliced into `wss://{host}:{port}/sub`, so
/// anything that could change the URL's authority or path is rejected.
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['.', '-'])
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

#[derive(Deserialize)]
struct RawDanmuInfo {
    #[serde(default)]
    token: String,
    #[serde(default)]
    host_list: Vec<RawHost>,
}

#[derive(Deserialize)]
struct RawHost {
    #[serde(default)]
    host: String,
    #[serde(default)]
    wss_port: u16,
    #[serde(default)]
    ws_port: u16,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const FAKE_TOKEN: &str = "fixture-token-not-real";

    fn ok(data: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0", "data": data}))
    }

    fn info_body() -> Value {
        json!({
            "group": "live",
            "business_id": 0,
            "token": FAKE_TOKEN,
            "host_list": [
                {"host": "a.chat.example.test", "port": 2243, "wss_port": 443, "ws_port": 2244},
                {"host": "bad host/x", "port": 2243, "wss_port": 443, "ws_port": 2244},
                {"host": "b.chat.example.test", "port": 2243, "wss_port": 0, "ws_port": 2244},
                {"host": "c.chat.example.test", "port": 2243, "wss_port": 8443},
            ]
        })
    }

    fn has_w_rid(req: &Request) -> bool {
        req.url
            .query_pairs()
            .any(|(k, v)| k == "w_rid" && v.len() == 32)
    }

    #[tokio::test]
    async fn signed_request_and_host_filtering() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .and(query_param("id", "23929781"))
            .and(query_param("type", "0"))
            .and(query_param("web_location", "444.8"))
            .and(has_w_rid)
            .respond_with(ok(info_body()))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let info = client.live_danmu_info(23929781).await.expect("info");
        assert_eq!(info.token.expose(), FAKE_TOKEN);
        assert_eq!(
            info.hosts
                .iter()
                .map(|h| (h.host.as_str(), h.wss_port))
                .collect::<Vec<_>>(),
            vec![("a.chat.example.test", 443), ("c.chat.example.test", 8443)]
        );
        assert_eq!(info.uid, 0);
        let debug = format!("{info:?}");
        assert!(!debug.contains(FAKE_TOKEN), "{debug}");
        assert!(!debug.contains("example.test"), "{debug}");
        assert!(debug.contains("hosts: 2"), "{debug}");
    }

    #[tokio::test]
    async fn uid_and_buvid_come_from_cookies() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ok(info_body()))
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        client.insert_cookie("buvid3", "fixture-buvid");
        client.insert_cookie("DedeUserID", "1000");
        // DedeUserID without SESSDATA is not a login.
        let info = client.live_danmu_info(1).await.expect("anon");
        assert_eq!(info.uid, 0);
        assert_eq!(
            info.buvid.as_ref().map(Secret::expose),
            Some("fixture-buvid")
        );
        client.insert_cookie("SESSDATA", "fixture-sessdata");
        let info = client.live_danmu_info(1).await.expect("logged in");
        assert_eq!(info.uid, 1000);
        let debug = format!("{info:?}");
        assert!(!debug.contains("fixture-"), "{debug}");
    }

    #[tokio::test]
    async fn minus_352_retries_once() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -352, "message": "-352", "data": {}
            })))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ok(info_body()))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let info = client.live_danmu_info(1).await.expect("retried");
        assert_eq!(info.hosts.len(), 2);
    }

    #[tokio::test]
    async fn persistent_minus_352_is_api_error() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -352, "message": "-352", "data": {}
            })))
            .expect(2)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let err = client.live_danmu_info(1).await.expect_err("-352");
        assert!(matches!(err, Error::Api { code: -352, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn missing_fields_are_redacted_decode_errors() {
        for data in [
            json!({"host_list": [{"host": "a.example.test", "wss_port": 443}]}),
            json!({"token": FAKE_TOKEN, "host_list": []}),
            json!({"token": FAKE_TOKEN}),
            json!({"token": FAKE_TOKEN, "host_list": [{"host": "x.example.test/evil", "wss_port": 443}]}),
        ] {
            let server = MockServer::start().await;
            mount_nav(&server).await;
            Mock::given(method("GET"))
                .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
                .respond_with(ok(data))
                .mount(&server)
                .await;
            let client = mock_client(&server).await;
            let err = client.live_danmu_info(1).await.expect_err("decode");
            assert!(matches!(err, Error::Decode { op: OP, .. }), "{err:?}");
            for out in [err.to_string(), format!("{err:?}")] {
                assert!(!out.contains(FAKE_TOKEN), "{out}");
                assert!(!out.contains("example.test"), "{out}");
            }
        }
    }

    #[tokio::test]
    async fn wrong_token_type_does_not_leak_value() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ok(
                json!({"token": 5, "host_list": "fixture-token-not-real"}),
            ))
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let err = client.live_danmu_info(1).await.expect_err("decode");
        for out in [err.to_string(), format!("{err:?}")] {
            assert!(!out.contains(FAKE_TOKEN), "{out}");
        }
    }

    #[test]
    fn host_validation() {
        for ok in ["broadcastlv.chat.bilibili.com", "a-1.example.test"] {
            assert!(valid_host(ok), "{ok}");
        }
        for bad in [
            "", "-a", ".a", "a b", "a/b", "a:1", "user@a", "a?b", "[::1]",
        ] {
            assert!(!valid_host(bad), "{bad}");
        }
    }
}
