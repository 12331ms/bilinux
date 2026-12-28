//! `bili_ticket` (GenWebTicket) HMAC helper and refresh.

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::wbi;

/// HMAC-SHA256 key for `hexsign`, verified 2026-10-21 (see task research).
const HMAC_KEY: &[u8] = b"XgwSnGZ1p";
const KEY_ID: &str = "ec02";
const TICKET_PATH: &str = "/bapis/bilibili.api.ticket.v1.Ticket/GenWebTicket";
const REFRESH_REMAINING_SECS: i64 = 24 * 60 * 60;

type HmacSha256 = Hmac<Sha256>;

/// `hex(HMAC-SHA256(key, "ts" || unix_seconds))`, lowercase.
pub fn hexsign(ts: i64) -> Result<String> {
    let mut mac = HmacSha256::new_from_slice(HMAC_KEY)
        .map_err(|e| Error::Crypto(format!("HMAC key: {e}")))?;
    mac.update(format!("ts{ts}").as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

#[derive(serde::Deserialize)]
struct TicketEnvelope {
    code: i64,
    #[serde(default)]
    message: String,
    data: Option<TicketData>,
}

#[derive(serde::Deserialize)]
struct TicketData {
    ticket: String,
    created_at: i64,
    ttl: i64,
    nav: Option<TicketNav>,
}

#[derive(serde::Deserialize)]
struct TicketNav {
    img: String,
    sub: String,
}

impl Client {
    pub(crate) fn ticket_needs_refresh(&self) -> bool {
        match self.cookie_value("bili_ticket_expires") {
            Some(s) => match s.parse::<i64>() {
                Ok(exp) => exp.saturating_sub(crate::client::unix_secs()) < REFRESH_REMAINING_SECS,
                Err(_) => true,
            },
            None => true,
        }
    }

    /// Fetch a web ticket, store it on the cookie jar, and cache WBI keys from `data.nav`.
    pub async fn refresh_ticket(&self) -> Result<()> {
        let ts = crate::client::unix_secs();
        let sign = hexsign(ts)?;
        let csrf = self.cookie_value("bili_jct").unwrap_or_default();
        let query = [
            ("key_id", KEY_ID),
            ("hexsign", sign.as_str()),
            ("context[ts]", &ts.to_string()),
            ("csrf", csrf.as_str()),
        ];
        let encoded = query
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    wbi::encode_uri_component(k),
                    wbi::encode_uri_component(v)
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        let url = format!("{}{TICKET_PATH}?{encoded}", self.config().api_base);
        let resp = self
            .send_raw("ticket", reqwest::Method::POST, url, None)
            .await?;
        let value = self.json_value("ticket", resp).await?;
        let env: TicketEnvelope = serde_json::from_value(value)
            .map_err(|e| Error::decode_json("ticket", "envelope", &e))?;
        if env.code != 0 {
            return Err(Error::Api {
                op: "ticket",
                code: env.code,
                message: env.message,
            });
        }
        let data = env
            .data
            .ok_or_else(|| Error::decode("ticket", "missing .data"))?;
        let expires = data.created_at.saturating_add(data.ttl);
        self.insert_cookie("bili_ticket", &data.ticket);
        self.insert_cookie("bili_ticket_expires", &expires.to_string());
        if let Some(nav) = data.nav {
            let mixin = crate::wbi::mixin_key(
                &crate::wbi::key_from_url(&nav.img),
                &crate::wbi::key_from_url(&nav.sub),
            );
            self.set_wbi(mixin);
        }
        tracing::debug!(target: "bili_api", op = "ticket", code = 0, "ok");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_hexsign_ts1700000000() {
        assert_eq!(
            hexsign(1700000000).expect("hexsign"),
            "bb79f0d980ffbb51597aa1a3e8b55603025cc1322ac766f4c1a98852e6182514"
        );
    }

    #[test]
    fn ticket_hexsign_ts1234567890() {
        assert_eq!(
            hexsign(1234567890).expect("hexsign"),
            "a7da9d971f117aa2b439c4b6cc46c7afbba8ade9f3ca959578af1bcfb37ebd2f"
        );
    }
}
