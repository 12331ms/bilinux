//! Device identifiers: `finger/spi`, homepage Set-Cookie, local buvid3 fallback.

use rand::Rng;
use serde::Deserialize;

use crate::client::Client;
use crate::error::Result;

#[derive(Deserialize)]
struct SpiData {
    b_3: String,
    b_4: String,
}

impl Client {
    /// Best-effort buvid bootstrap. Always succeeds: last resort is a local buvid3.
    pub(crate) async fn init_buvid(&self) {
        if self.try_spi().await.is_ok() {
            return;
        }
        tracing::warn!(target: "bili_api", "finger/spi failed, trying homepage cookies");
        if self.try_homepage().await.is_ok() {
            return;
        }
        tracing::warn!(target: "bili_api", "homepage buvid failed, generating locally");
        let buvid3 = generate_buvid3();
        self.insert_cookie("buvid3", &buvid3);
        self.insert_cookie("b_nut", &crate::client::unix_secs().to_string());
    }

    async fn try_spi(&self) -> Result<()> {
        let url = format!("{}/x/frontend/finger/spi", self.config().api_base);
        let data: SpiData = self.get_envelope("spi", &url).await?;
        if data.b_3.is_empty() {
            return Err(crate::error::Error::decode("spi", "empty b_3"));
        }
        self.insert_cookie("buvid3", &data.b_3);
        if !data.b_4.is_empty() {
            self.insert_cookie("buvid4", &data.b_4);
        }
        self.insert_cookie("b_nut", &crate::client::unix_secs().to_string());
        Ok(())
    }

    async fn try_homepage(&self) -> Result<()> {
        let url = self.config().www_base.clone();
        let resp = self
            .send_raw("homepage", reqwest::Method::GET, url, None)
            .await?;
        // Only cookies from response headers are needed; drop without buffering HTML.
        drop(resp);
        if self.has_cookie("buvid3") {
            Ok(())
        } else {
            Err(crate::error::Error::decode("homepage", "no buvid3 cookie"))
        }
    }
}

/// Uppercase UUIDv4 + 5 zero-padded digits + `infoc` (46 chars).
fn generate_buvid3() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let uuid = format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    );
    let n: u32 = rand::thread_rng().gen_range(0..100_000);
    format!("{uuid}{n:05}infoc")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_buvid3_has_expected_shape() {
        let b = generate_buvid3();
        assert_eq!(b.len(), 46, "{b}");
        assert!(b.ends_with("infoc"), "{b}");
        let rest = &b[..41];
        assert_eq!(rest.len(), 41);
        // UUID (36) + 5 digits.
        assert!(rest[36..].chars().all(|c| c.is_ascii_digit()), "{b}");
        assert!(
            rest[..36]
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == '-'),
            "{b}"
        );
    }
}
