//! Comment emote panel of the logged-in user:
//! `GET /x/emote/user/panel/web?business=reply`. Cookie auth, not
//! WBI-signed (neither the web client nor PiliPlus signs it). Locked
//! packages / emotes (`flags.no_access`) are dropped, as are packages left
//! empty; image URLs are upgraded to https. Only counts are logged.

use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};

/// `type` of a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    Normal,
    Vip,
    /// Bought or event package.
    Bought,
    /// Text emoticons: inserted as their own text, no image.
    Kaomoji,
}

impl PackageKind {
    fn from_code(code: i64) -> Self {
        match code {
            2 => Self::Vip,
            3 => Self::Bought,
            4 => Self::Kaomoji,
            _ => Self::Normal,
        }
    }
}

/// One emote of a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emote {
    /// Text to insert: `[名字]`, or the emoticon itself for kaomoji.
    pub text: String,
    /// https static image URL; empty for kaomoji.
    pub url: String,
    /// Optional https animated image URL (`webp_url` preferred over `gif_url`).
    pub anim_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmotePackage {
    pub id: i64,
    pub name: String,
    /// https icon URL (may be empty).
    pub icon: String,
    pub kind: PackageKind,
    /// `meta.size == 2`: large emotes.
    pub large: bool,
    pub emotes: Vec<Emote>,
}

/// Usable packages in display (array) order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmotePanel {
    pub packages: Vec<EmotePackage>,
}

impl EmotePanel {
    pub fn emote_count(&self) -> usize {
        self.packages.iter().map(|p| p.emotes.len()).sum()
    }
}

impl Client {
    /// The emote panel for comments. Logged out (no `SESSDATA`) is
    /// [`Error::NotLoggedIn`] without a request: the panel is empty then
    /// anyway.
    pub async fn emote_panel(&self) -> Result<EmotePanel> {
        const OP: &str = "emote_panel";
        if !self.has_cookie("SESSDATA") {
            return Err(Error::NotLoggedIn);
        }
        let url = format!(
            "{}/x/emote/user/panel/web?business=reply",
            self.config().api_base
        );
        let data: Value = self.get_envelope(OP, &url).await?;
        let panel = parse_panel(&data);
        tracing::debug!(
            target: "bili_api",
            op = OP,
            packages = panel.packages.len(),
            emotes = panel.emote_count(),
            "ok"
        );
        Ok(panel)
    }
}

fn no_access(v: &Value) -> bool {
    v.get("flags")
        .and_then(|f| f.get("no_access"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn int_field(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// `http(s)://` URLs as https; anything else (a kaomoji's text) is empty.
fn https_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{rest}")
    } else if url.starts_with("https://") {
        url.to_owned()
    } else if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        String::new()
    }
}

/// `data` of `panel/web`; `packages` null / missing is an empty panel.
pub(crate) fn parse_panel(data: &Value) -> EmotePanel {
    let packages = data
        .get("packages")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(parse_package).collect())
        .unwrap_or_default();
    EmotePanel { packages }
}

fn parse_package(v: &Value) -> Option<EmotePackage> {
    if !v.is_object() || no_access(v) {
        return None;
    }
    let kind = PackageKind::from_code(int_field(v, "type"));
    let large = v.get("meta").is_some_and(|m| int_field(m, "size") == 2);
    let emotes: Vec<Emote> = v
        .get("emote")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|e| e.is_object() && !no_access(e))
                .filter_map(|e| parse_emote(e, kind))
                .collect()
        })
        .unwrap_or_default();
    if emotes.is_empty() {
        return None;
    }
    Some(EmotePackage {
        id: int_field(v, "id"),
        name: str_field(v, "text").to_owned(),
        icon: https_url(str_field(v, "url")),
        kind,
        large,
        emotes,
    })
}

fn parse_emote(v: &Value, kind: PackageKind) -> Option<Emote> {
    let text = str_field(v, "text");
    if text.is_empty() {
        return None;
    }
    let (url, anim_url) = if kind == PackageKind::Kaomoji || int_field(v, "type") == 4 {
        (String::new(), None)
    } else {
        crate::feed::resolve_emote_urls(
            str_field(v, "url"),
            str_field(v, "webp_url"),
            str_field(v, "gif_url"),
        )
    };
    // An image emote without an image cannot be shown in the grid.
    if url.is_empty() && kind != PackageKind::Kaomoji {
        return None;
    }
    Some(Emote {
        text: text.to_owned(),
        url,
        anim_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FIXTURE: &str = include_str!("../tests/fixtures/emote_panel.json");

    async fn logged_in(server: &MockServer) -> Client {
        let client = mock_client(server).await;
        client.insert_cookie("SESSDATA", "test-sessdata");
        client
    }

    async fn mount(server: &MockServer, body: Value) {
        Mock::given(method("GET"))
            .and(path("/x/emote/user/panel/web"))
            .and(query_param("business", "reply"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn panel_parses_and_drops_locked() {
        let server = MockServer::start().await;
        mount(&server, serde_json::from_str(FIXTURE).expect("fixture")).await;
        let panel = logged_in(&server).await.emote_panel().await.expect("panel");

        let reqs = server.received_requests().await.expect("recorded");
        assert_eq!(reqs.len(), 1);
        let q = reqs[0].url.query().unwrap_or("");
        assert!(q.contains("business=reply"), "{q}");
        assert!(
            !q.contains("w_rid=") && !q.contains("wts="),
            "must not be WBI-signed"
        );

        let names: Vec<&str> = panel.packages.iter().map(|p| p.name.as_str()).collect();
        // Locked package (测试大会员) and the all-locked one dropped; order kept.
        assert_eq!(names, ["测试小黄脸", "测试大表情", "测试颜文字"]);

        let small = &panel.packages[0];
        assert_eq!(small.id, 1);
        assert_eq!(small.kind, PackageKind::Normal);
        assert!(!small.large);
        assert_eq!(
            small.icon,
            "https://i0.hdslb.com/bfs/emote/fixture-pkg-1.png"
        );
        let texts: Vec<&str> = small.emotes.iter().map(|e| e.text.as_str()).collect();
        // `[测试锁定]` (no_access) and the url-less one dropped.
        assert_eq!(texts, ["[测试微笑]", "[测试doge]"]);
        assert_eq!(
            small.emotes[0].anim_url, None,
            "static emote has no anim_url"
        );
        assert_eq!(
            small.emotes[1].url, "https://i0.hdslb.com/bfs/emote/fixture-doge.png",
            "http upgraded to https"
        );
        assert_eq!(
            small.emotes[1].anim_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/emote/fixture-doge.gif"),
            "gif_url upgraded to https"
        );

        let large = &panel.packages[1];
        assert!(large.large);
        assert_eq!(large.kind, PackageKind::Bought);
        assert_eq!(
            large.icon,
            "https://i0.hdslb.com/bfs/emote/fixture-pkg-100.png"
        );
        assert_eq!(
            large.emotes[0].anim_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/emote/fixture-big-1.webp"),
            "webp_url takes priority over gif_url"
        );

        let kao = &panel.packages[2];
        assert_eq!(kao.kind, PackageKind::Kaomoji);
        assert_eq!(kao.emotes[0].text, "(⌒▽⌒)");
        assert!(
            kao.emotes
                .iter()
                .all(|e| e.url.is_empty() && e.anim_url.is_none())
        );
        assert_eq!(panel.emote_count(), 2 + 1 + 2);
    }

    #[tokio::test]
    async fn null_or_missing_packages_are_empty() {
        for data in [
            json!({"setting": {"recent_limit": 150}, "packages": null}),
            json!({}),
            Value::Null,
        ] {
            let server = MockServer::start().await;
            mount(&server, json!({"code": 0, "message": "0", "data": data})).await;
            let panel = logged_in(&server).await.emote_panel().await.expect("panel");
            assert!(panel.packages.is_empty());
        }
    }

    #[tokio::test]
    async fn logged_out_sends_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0})))
            .expect(0)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .emote_panel()
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(server.received_requests().await.expect("rec").is_empty());
    }

    #[tokio::test]
    async fn error_codes_map_like_other_reads() {
        let server = MockServer::start().await;
        mount(&server, json!({"code": -101, "message": "账号未登录"})).await;
        let err = logged_in(&server)
            .await
            .emote_panel()
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        mount(&server, json!({"code": -400, "message": "请求错误"})).await;
        let err = logged_in(&server)
            .await
            .emote_panel()
            .await
            .expect_err("-400");
        assert!(
            matches!(
                err,
                Error::Api {
                    code: -400,
                    op: "emote_panel",
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn https_rewrite() {
        assert_eq!(https_url("http://a/b.png"), "https://a/b.png");
        assert_eq!(https_url("https://a/b.png"), "https://a/b.png");
        assert_eq!(https_url("//a/b.png"), "https://a/b.png");
        assert_eq!(https_url("(・ω・)"), "");
        assert_eq!(https_url(""), "");
    }
}
