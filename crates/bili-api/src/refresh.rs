//! Web cookie refresh: `cookie/info` → correspondPath → `refresh_csrf` → refresh → confirm.

use rand::rngs::OsRng;
use rsa::pkcs8::DecodePublicKey;
use rsa::{Oaep, RsaPublicKey};
use sha2::Sha256;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::session::{Secret, Session};
use crate::store::SessionStore;

/// Bilibili correspondPath RSA public key (1024-bit, e=65537). Ciphertext is
/// 128 bytes = 256 lowercase hex characters.
const CORRESPOND_PUBKEY_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDLgd2OAkcGVtoE3ThUREbio0Eg
Uc/prcajMKXvkCKFCWhJYJcLkcM2DKKcSeFpD/j6Boy538YXnR6VhcuUJOhH2x71
nzPjfdTcqMz7djHum0qSZA0AyCBDABUqCrfNgCiJ00Ra7GmRj+YCK1NJEuewlb40
JNrRuoEUXpabUzGB8QIDAQAB
-----END PUBLIC KEY-----";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    NotNeeded,
    Refreshed,
}

#[derive(serde::Deserialize)]
struct CookieInfo {
    refresh: bool,
    timestamp: i64,
}

#[derive(serde::Deserialize)]
struct RefreshData {
    #[serde(default)]
    refresh_token: String,
}

/// RSA-OAEP SHA-256 of `refresh_{ts_ms}` with Bilibili's correspond public key.
pub fn correspond_path(ts_ms: i64) -> Result<String> {
    let key = RsaPublicKey::from_public_key_pem(CORRESPOND_PUBKEY_PEM)
        .map_err(|e| Error::Crypto(format!("parse correspond public key: {e}")))?;
    correspond_path_with_key(ts_ms, &key)
}

pub(crate) fn correspond_path_with_key(ts_ms: i64, key: &RsaPublicKey) -> Result<String> {
    let mut rng = OsRng;
    let padding = Oaep::new::<Sha256>();
    let msg = format!("refresh_{ts_ms}");
    let encrypted = key
        .encrypt(&mut rng, padding, msg.as_bytes())
        .map_err(|e| Error::Crypto(format!("RSA-OAEP: {e}")))?;
    Ok(hex::encode(encrypted))
}

pub(crate) fn parse_refresh_csrf(html: &str) -> Result<String> {
    const OPEN: &str = "<div id=\"1-name\">";
    let start = html
        .find(OPEN)
        .ok_or_else(|| Error::decode("refresh_csrf", "missing #1-name"))?;
    let rest = &html[start + OPEN.len()..];
    let end = rest
        .find("</div>")
        .ok_or_else(|| Error::decode("refresh_csrf", "unterminated #1-name"))?;
    let val = rest[..end].trim();
    if val.len() != 32 || !val.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::decode("refresh_csrf", "invalid #1-name"));
    }
    Ok(val.to_owned())
}

impl Client {
    pub async fn refresh_cookie_if_needed(
        &self,
        s: &mut Session,
        force: bool,
    ) -> Result<RefreshOutcome> {
        self.load_session(s);
        let ts_ms = if force {
            crate::client::unix_millis()
        } else {
            let info = self.cookie_info(s.bili_jct().expose()).await?;
            if !info.refresh {
                return Ok(RefreshOutcome::NotNeeded);
            }
            info.timestamp
        };
        let path = correspond_path(ts_ms)?;
        let refresh_csrf = self.fetch_refresh_csrf(&path).await?;
        let old_token = s.refresh_token().expose().to_owned();
        let new_token = self
            .cookie_refresh(s.bili_jct().expose(), &refresh_csrf, &old_token)
            .await?;
        let new_session = self
            .take_session()
            .ok_or_else(|| Error::decode("cookie_refresh", "missing cookies after refresh"))?;
        if new_session.dede_user_id() != s.dede_user_id() {
            self.load_session(s);
            return Err(Error::decode(
                "cookie_refresh",
                "unexpected account identity",
            ));
        }
        // Prefer the body token; fall back to whatever take_session held.
        let new_session = Session::new(
            Secret::new(new_session.sessdata().expose()),
            Secret::new(new_session.bili_jct().expose()),
            new_session.dede_user_id().to_owned(),
            new_session.dede_user_id_ckmd5().to_owned(),
            new_session.sid().map(str::to_owned),
            Secret::new(new_token),
        );
        self.load_session(&new_session);
        // Confirm invalidates the old refresh_token. Persist first so a crash
        // cannot drop the only remaining usable credentials.
        if self.config().persist_session
            && let Err(e) = SessionStore::save(s, &new_session).await
        {
            self.load_session(s);
            return Err(e);
        }
        // The new session is live and persisted; confirm only retires the old
        // cookies. A failure here must not make the caller fall back to (or
        // re-save) the old session.
        let new_jct = new_session.bili_jct().expose().to_owned();
        *s = new_session;
        if let Err(e) = self.confirm_refresh(&new_jct, &old_token).await {
            tracing::warn!(
                target: "bili_api",
                op = "confirm_refresh",
                error = %e,
                "confirm failed; new session kept"
            );
        }
        Ok(RefreshOutcome::Refreshed)
    }

    async fn cookie_info(&self, csrf: &str) -> Result<CookieInfo> {
        let q = format!("csrf={}", crate::wbi::encode_uri_component(csrf));
        let url = format!(
            "{}/x/passport-login/web/cookie/info?{q}",
            self.config().passport_base
        );
        self.get_envelope("cookie_info", &url).await
    }

    async fn fetch_refresh_csrf(&self, path: &str) -> Result<String> {
        let url = format!("{}/correspond/1/{path}", self.config().www_base);
        let html = self.get_text("refresh_csrf", &url).await?;
        parse_refresh_csrf(&html)
    }

    async fn cookie_refresh(
        &self,
        csrf: &str,
        refresh_csrf: &str,
        refresh_token: &str,
    ) -> Result<String> {
        let url = format!(
            "{}/x/passport-login/web/cookie/refresh",
            self.config().passport_base
        );
        let form = [
            ("csrf", csrf.to_owned()),
            ("refresh_csrf", refresh_csrf.to_owned()),
            ("source", "main_web".to_owned()),
            ("refresh_token", refresh_token.to_owned()),
        ];
        let data: RefreshData = self
            .post_form_envelope("cookie_refresh", &url, &form)
            .await?;
        if data.refresh_token.is_empty() {
            return Err(Error::decode("cookie_refresh", "missing refresh_token"));
        }
        Ok(data.refresh_token)
    }

    async fn confirm_refresh(&self, new_csrf: &str, old_refresh_token: &str) -> Result<()> {
        let url = format!(
            "{}/x/passport-login/web/confirm/refresh",
            self.config().passport_base
        );
        let form = [
            ("csrf", new_csrf.to_owned()),
            ("refresh_token", old_refresh_token.to_owned()),
        ];
        let resp = self
            .send_raw("confirm_refresh", reqwest::Method::POST, url, Some(&form))
            .await?;
        let value = self.json_value("confirm_refresh", resp).await?;
        let code = value
            .get("code")
            .and_then(|c| c.as_i64())
            .ok_or_else(|| Error::decode("confirm_refresh", "missing .code"))?;
        match code {
            0 => Ok(()),
            -101 => Err(Error::NotLoggedIn),
            other => Err(Error::Api {
                op: "confirm_refresh",
                code: other,
                message: value
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use rsa::RsaPrivateKey;
    use rsa::pkcs8::EncodePublicKey;
    use serde_json::json;
    use wiremock::matchers::{method, path, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample_session() -> Session {
        Session::new(
            Secret::new("test-sessdata"),
            Secret::new("test-bili-jct"),
            "12345".into(),
            "test-ckmd5".into(),
            Some("test-sid".into()),
            Secret::new("test-refresh-token"),
        )
    }

    #[test]
    fn refresh_correspond_path_is_256_hex() {
        let hex = correspond_path(1_234_567_890_000).expect("encrypt");
        assert_eq!(hex.len(), 256, "1024-bit RSA ciphertext is 128 bytes");
        assert!(hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    }

    #[test]
    fn refresh_correspond_path_roundtrip() {
        let mut rng = rand::thread_rng();
        let priv_key = RsaPrivateKey::new(&mut rng, 1024).expect("keygen");
        let pub_key = RsaPublicKey::from(&priv_key);
        // Sanity: the generated PEM parses with the same decoder as production.
        let _ = RsaPublicKey::from_public_key_pem(
            &pub_key
                .to_public_key_pem(rsa::pkcs8::LineEnding::LF)
                .expect("pem"),
        )
        .expect("reparse");
        let ts = 1_712_345_678_000i64;
        let hex = correspond_path_with_key(ts, &pub_key).expect("encrypt");
        assert_eq!(hex.len(), 256);
        let ct = hex::decode(&hex).expect("hex");
        let pt = priv_key
            .decrypt(Oaep::new::<Sha256>(), &ct)
            .expect("decrypt");
        assert_eq!(pt, format!("refresh_{ts}").as_bytes());
    }

    #[test]
    fn refresh_csrf_parses_div() {
        let html = "<html><div id=\"1-name\">b0cc8411ded2f9db2cff2edb3123acac</div></html>";
        assert_eq!(
            parse_refresh_csrf(html).expect("parse"),
            "b0cc8411ded2f9db2cff2edb3123acac"
        );
    }

    #[tokio::test]
    async fn refresh_not_needed_when_cookie_info_says_so() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/passport-login/web/cookie/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": { "refresh": false, "timestamp": 1 }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let mut s = sample_session();
        let out = client
            .refresh_cookie_if_needed(&mut s, false)
            .await
            .expect("info");
        assert_eq!(out, RefreshOutcome::NotNeeded);
    }

    #[tokio::test]
    async fn refresh_success_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/passport-login/web/cookie/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": { "refresh": true, "timestamp": 1712345678000i64 }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/correspond/1/[0-9a-f]+$"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<div id=\"1-name\">aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</div>"),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/x/passport-login/web/cookie/refresh"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("Set-Cookie", "SESSDATA=test-sessdata-new; Path=/")
                    .append_header("Set-Cookie", "bili_jct=test-bili-jct-new; Path=/")
                    .append_header("Set-Cookie", "DedeUserID=12345; Path=/")
                    .append_header("Set-Cookie", "DedeUserID__ckMd5=test-ckmd5-new; Path=/")
                    .append_header("Set-Cookie", "sid=test-sid-new; Path=/")
                    .set_body_json(json!({
                        "code": 0,
                        "data": { "status": 0, "message": "", "refresh_token": "test-refresh-token-new" }
                    })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/x/passport-login/web/confirm/refresh"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let mut s = sample_session();
        let out = client
            .refresh_cookie_if_needed(&mut s, false)
            .await
            .expect("refresh");
        assert_eq!(out, RefreshOutcome::Refreshed);
        assert_eq!(s.sessdata().expose(), "test-sessdata-new");
        assert_eq!(s.refresh_token().expose(), "test-refresh-token-new");
        assert_eq!(s.bili_jct().expose(), "test-bili-jct-new");
    }
}
