//! Web QR login: generate + poll. Status lives in `data.code`, not the outer `code`.

use std::fmt;

use serde::Deserialize;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::session::{Secret, Session};
use crate::wbi;

/// Opaque QR polling key. `Debug`/`Display` are redacted.
#[derive(Clone)]
pub struct QrKey(Secret);

impl QrKey {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Secret::new(value))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl fmt::Debug for QrKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for QrKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Fresh QR payload. `url` is encoded as-is; do not rewrite the host.
pub struct QrCode {
    pub url: String,
    pub key: QrKey,
}

impl fmt::Debug for QrCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QrCode")
            .field("url", &"<redacted>")
            .field("key", &self.key)
            .finish()
    }
}

/// QR poll outcome. Success carries a [`Session`] built from Set-Cookie + body.
#[derive(Debug)]
pub enum PollStatus {
    Waiting,
    Scanned,
    Expired,
    Success(Session),
}

#[derive(Deserialize)]
struct GenerateData {
    url: String,
    qrcode_key: String,
}

#[derive(Deserialize)]
struct PollData {
    #[serde(default)]
    url: String,
    #[serde(default)]
    refresh_token: String,
    code: i64,
}

impl Client {
    pub async fn qr_generate(&self) -> Result<QrCode> {
        let url = format!(
            "{}/x/passport-login/web/qrcode/generate",
            self.config().passport_base
        );
        let data: GenerateData = self.get_envelope("qr_generate", &url).await?;
        if data.url.is_empty() || data.qrcode_key.is_empty() {
            return Err(Error::decode("qr_generate", "missing url or qrcode_key"));
        }
        tracing::debug!(target: "bili_api", op = "qr_generate", code = 0, "ok");
        Ok(QrCode {
            url: data.url,
            key: QrKey::new(data.qrcode_key),
        })
    }

    pub async fn qr_poll(&self, key: &QrKey) -> Result<PollStatus> {
        let encoded = format!("qrcode_key={}", wbi::encode_uri_component(key.expose()));
        let url = format!(
            "{}/x/passport-login/web/qrcode/poll?{encoded}",
            self.config().passport_base
        );
        let resp = self
            .send_raw("qr_poll", reqwest::Method::GET, url, None)
            .await?;
        let value = self.json_value("qr_poll", resp).await?;
        let outer = value
            .get("code")
            .and_then(|c| c.as_i64())
            .ok_or_else(|| Error::decode("qr_poll", "missing .code"))?;
        if outer != 0 {
            let message = value
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_owned();
            return Err(Error::Api {
                op: "qr_poll",
                code: outer,
                message,
            });
        }
        let data: PollData = serde_json::from_value(
            value
                .get("data")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
        .map_err(|e| Error::decode_json("qr_poll", ".data", &e))?;
        tracing::debug!(target: "bili_api", op = "qr_poll", code = data.code, "poll");
        match data.code {
            86101 => Ok(PollStatus::Waiting),
            86090 => Ok(PollStatus::Scanned),
            86038 => Ok(PollStatus::Expired),
            0 => {
                let session = self.session_from_poll(&data)?;
                self.load_session(&session);
                Ok(PollStatus::Success(session))
            }
            other => Err(Error::decode(
                "qr_poll",
                format!("unknown data.code {other}"),
            )),
        }
    }

    fn session_from_poll(&self, data: &PollData) -> Result<Session> {
        let from_url = parse_cross_domain(&data.url);
        let sessdata = self
            .cookie_value("SESSDATA")
            .or_else(|| from_url.sessdata.clone())
            .ok_or_else(|| Error::decode("qr_poll", "missing SESSDATA"))?;
        let bili_jct = self
            .cookie_value("bili_jct")
            .or_else(|| from_url.bili_jct.clone())
            .ok_or_else(|| Error::decode("qr_poll", "missing bili_jct"))?;
        let dede_user_id = self
            .cookie_value("DedeUserID")
            .or_else(|| from_url.dede_user_id.clone())
            .ok_or_else(|| Error::decode("qr_poll", "missing DedeUserID"))?;
        let dede_user_id_ckmd5 = self
            .cookie_value("DedeUserID__ckMd5")
            .or_else(|| from_url.dede_user_id_ckmd5.clone())
            .unwrap_or_default();
        let sid = self.cookie_value("sid");
        if data.refresh_token.is_empty() {
            return Err(Error::decode("qr_poll", "missing refresh_token"));
        }
        Ok(Session::new(
            Secret::new(sessdata),
            Secret::new(bili_jct),
            dede_user_id,
            dede_user_id_ckmd5,
            sid,
            Secret::new(data.refresh_token.clone()),
        ))
    }
}

struct CrossDomain {
    sessdata: Option<String>,
    bili_jct: Option<String>,
    dede_user_id: Option<String>,
    dede_user_id_ckmd5: Option<String>,
}

fn parse_cross_domain(raw: &str) -> CrossDomain {
    let mut out = CrossDomain {
        sessdata: None,
        bili_jct: None,
        dede_user_id: None,
        dede_user_id_ckmd5: None,
    };
    if raw.is_empty() {
        return out;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return out;
    };
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "SESSDATA" => out.sessdata = Some(v.into_owned()),
            "bili_jct" => out.bili_jct = Some(v.into_owned()),
            "DedeUserID" => out.dede_user_id = Some(v.into_owned()),
            "DedeUserID__ckMd5" => out.dede_user_id_ckmd5 = Some(v.into_owned()),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn poll_body(code: i64) -> serde_json::Value {
        json!({
            "code": 0,
            "message": "OK",
            "data": {
                "url": "",
                "refresh_token": "",
                "timestamp": 0,
                "code": code,
                "message": ""
            }
        })
    }

    async fn poll(
        server: &MockServer,
        body: serde_json::Value,
        cookies: &[(&str, &str)],
    ) -> PollStatus {
        let mut tmpl = ResponseTemplate::new(200).set_body_json(body);
        for (name, value) in cookies {
            tmpl = tmpl.append_header("Set-Cookie", format!("{name}={value}; Path=/"));
        }
        Mock::given(method("GET"))
            .and(path("/x/passport-login/web/qrcode/poll"))
            .respond_with(tmpl)
            .mount(server)
            .await;
        let client = mock_client(server).await;
        client
            .qr_poll(&QrKey::new("test-qrcode-key"))
            .await
            .expect("poll")
    }

    #[tokio::test]
    async fn qr_poll_waiting() {
        let server = MockServer::start().await;
        assert!(matches!(
            poll(&server, poll_body(86101), &[]).await,
            PollStatus::Waiting
        ));
    }

    #[tokio::test]
    async fn qr_poll_scanned() {
        let server = MockServer::start().await;
        assert!(matches!(
            poll(&server, poll_body(86090), &[]).await,
            PollStatus::Scanned
        ));
    }

    #[tokio::test]
    async fn qr_poll_expired() {
        let server = MockServer::start().await;
        assert!(matches!(
            poll(&server, poll_body(86038), &[]).await,
            PollStatus::Expired
        ));
    }

    #[tokio::test]
    async fn qr_poll_success_builds_session() {
        let server = MockServer::start().await;
        let body = json!({
            "code": 0,
            "message": "0",
            "data": {
                "url": "",
                "refresh_token": "test-refresh-token",
                "timestamp": 1,
                "code": 0,
                "message": ""
            }
        });
        let status = poll(
            &server,
            body,
            &[
                ("SESSDATA", "test-sessdata"),
                ("bili_jct", "test-bili-jct"),
                ("DedeUserID", "12345"),
                ("DedeUserID__ckMd5", "test-ckmd5"),
                ("sid", "test-sid"),
            ],
        )
        .await;
        let PollStatus::Success(s) = status else {
            panic!("expected success, got {status:?}");
        };
        assert_eq!(s.dede_user_id(), "12345");
        assert_eq!(s.sessdata().expose(), "test-sessdata");
        assert_eq!(s.refresh_token().expose(), "test-refresh-token");
        assert_eq!(s.sid(), Some("test-sid"));
    }
}
