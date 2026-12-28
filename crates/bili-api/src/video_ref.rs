//! Parse BV / av / watch-page / live-room / article / short-link input into
//! a video id, a live room or an article.

use reqwest::redirect::Policy;
use url::Url;

use crate::article::ArticleRef;
use crate::client::Client;
use crate::error::{Error, Result};
use crate::live::LiveRoomRef;
use crate::pgc::{PgcId, PgcRef};

const MAX_SHORT_HOPS: u32 = 3;

/// A Bilibili video identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoId {
    Bvid(String),
    Aid(u64),
}

/// Parsed watch target. `page` is 1-based; `start` is seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoRef {
    pub id: VideoId,
    pub page: u32,
    pub start: Option<f64>,
}

/// Result of a pure parse pass. Short links still need HTTP.
#[derive(Clone, PartialEq)]
pub enum ParsedInput {
    Video(VideoRef),
    Pgc(PgcRef),
    /// `live.bilibili.com/<room>` or an explicit `live:<room>` / `直播间<room>`.
    Live(LiveRoomRef),
    /// `cvN`, `read/cvN`, `read/mobile?id=N`, `read/mobile/N` → `Cv`;
    /// `opus/N` → `Opus` (may be a plain dynamic, see
    /// [`Error::NotArticle`]).
    Article(ArticleRef),
    ShortLink(String),
}

impl std::fmt::Debug for ParsedInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Video(value) => f.debug_tuple("Video").field(value).finish(),
            Self::Pgc(value) => f.debug_tuple("Pgc").field(value).finish(),
            Self::Live(value) => f.debug_tuple("Live").field(value).finish(),
            Self::Article(value) => f.debug_tuple("Article").field(value).finish(),
            Self::ShortLink(url) => f
                .debug_tuple("ShortLink")
                .field(&crate::rich_link::RedactedUrl(url))
                .finish(),
        }
    }
}

/// What [`Client::resolve`] found after following short links.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    Video(VideoRef),
    Pgc(PgcRef),
    Live(LiveRoomRef),
    Article(ArticleRef),
}

/// Parse a BV id, av id, watch URL, live room, article (`cvN` or link), or
/// short link. Returns `None` for garbage. Bare digits are not a room: they
/// stay search terms.
pub fn parse_input(raw: &str) -> Option<ParsedInput> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(bvid) = exact_bvid(s) {
        return Some(ParsedInput::Video(VideoRef {
            id: VideoId::Bvid(bvid),
            page: 1,
            start: None,
        }));
    }
    if let Some(aid) = exact_aid(s) {
        return Some(ParsedInput::Video(VideoRef {
            id: VideoId::Aid(aid),
            page: 1,
            start: None,
        }));
    }
    if let Some(id) = exact_pgc_id(s) {
        return Some(ParsedInput::Pgc(PgcRef { id, start: None }));
    }
    if let Some(cv) = exact_cv(s) {
        return Some(ParsedInput::Article(ArticleRef::Cv(cv)));
    }
    if let Some(room) = prefixed_room(s) {
        return Some(ParsedInput::Live(room));
    }
    let url = normalize_url(s)?;
    let parsed = Url::parse(&url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if is_short_host(&host) {
        return Some(ParsedInput::ShortLink(url));
    }
    if host == LIVE_HOST {
        // A watch path on the live host kept its pre-live routing.
        return parse_live_url(&parsed)
            .map(ParsedInput::Live)
            .or_else(|| parse_watch_url(&parsed));
    }
    if is_bilibili_host(&host) {
        return parse_pgc_url(&parsed, &url)
            .or_else(|| parse_watch_url(&parsed))
            .or_else(|| parse_article_url(&parsed).map(ParsedInput::Article));
    }
    None
}

impl Client {
    /// Resolve BV/av/URL/live room/short-link into a [`Resolved`]. Short-link
    /// Location query strings (which may contain encrypted `mid`) are never
    /// logged.
    pub async fn resolve(&self, raw: &str) -> Result<Resolved> {
        let mut current = raw.trim().to_owned();
        for _ in 0..MAX_SHORT_HOPS {
            match parse_input(&current) {
                Some(ParsedInput::Video(v)) => return Ok(Resolved::Video(v)),
                Some(ParsedInput::Pgc(pgc)) => return Ok(Resolved::Pgc(pgc)),
                Some(ParsedInput::Live(room)) => return Ok(Resolved::Live(room)),
                Some(ParsedInput::Article(a)) => return Ok(Resolved::Article(a)),
                Some(ParsedInput::ShortLink(url)) => {
                    current = self.follow_short_link(&url).await?;
                }
                None => {
                    return Err(Error::decode("parse", "unrecognized video input"));
                }
            }
        }
        // The loop follows at most 3 times. Parse the last Location here so
        // the third hop can still be a watch URL; another short link is over
        // the limit. Neither branch includes the URL (it may carry `mid`).
        match parse_input(&current) {
            Some(ParsedInput::Video(v)) => Ok(Resolved::Video(v)),
            Some(ParsedInput::Pgc(pgc)) => Ok(Resolved::Pgc(pgc)),
            Some(ParsedInput::Live(room)) => Ok(Resolved::Live(room)),
            Some(ParsedInput::Article(a)) => Ok(Resolved::Article(a)),
            Some(ParsedInput::ShortLink(_)) => Err(Error::decode(
                "parse",
                "short link redirected too many times",
            )),
            None => Err(Error::decode("parse", "unrecognized video input")),
        }
    }

    async fn follow_short_link(&self, url: &str) -> Result<String> {
        let fetch = self.rewrite_short_url(url);
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .user_agent(&self.config().user_agent)
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|e| Error::network("short_link", e))?;
        let resp = http
            .get(&fetch)
            .header(reqwest::header::REFERER, "https://www.bilibili.com/")
            .send()
            .await
            .map_err(|e| Error::network("short_link", e.without_url()))?;
        let status = resp.status();
        if status.is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Error::decode("parse", "short link missing Location"))?;
            let joined = resp
                .url()
                .join(loc)
                .map_err(|_| Error::decode("parse", "short link Location is not a URL"))?;
            if !location_host_allowed(joined.host_str().unwrap_or("")) {
                return Err(Error::decode(
                    "parse",
                    "short link pointed at an unknown host",
                ));
            }
            return Ok(joined.to_string());
        }
        if status.is_success() {
            return Err(Error::decode("parse", "short link did not redirect"));
        }
        Err(Error::Http {
            op: "short_link",
            status: status.as_u16(),
        })
    }

    fn rewrite_short_url(&self, url: &str) -> String {
        let Some(base) = self.config().short_link_base.as_deref() else {
            return url.to_owned();
        };
        let Ok(parsed) = Url::parse(url) else {
            return url.to_owned();
        };
        if !is_short_host(parsed.host_str().unwrap_or("")) {
            return url.to_owned();
        }
        format!("{}{}", base.trim_end_matches('/'), parsed.path())
    }
}

fn normalize_url(s: &str) -> Option<String> {
    if s.contains("://") {
        return Some(s.to_owned());
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("bilibili.com/")
        || lower.starts_with("www.bilibili.com/")
        || lower.starts_with("m.bilibili.com/")
        || lower.starts_with("live.bilibili.com/")
        || lower.starts_with("b23.tv/")
        || lower.starts_with("bili2233.cn/")
    {
        return Some(format!("https://{s}"));
    }
    None
}

const LIVE_HOST: &str = "live.bilibili.com";

/// `live.bilibili.com/<room>`, also `/h5/<room>` (mobile) and
/// `/blanc/<room>` (no-chrome player). Query and fragment are ignored.
fn parse_live_url(url: &Url) -> Option<LiveRoomRef> {
    let mut segs = url.path_segments()?.filter(|s| !s.is_empty());
    let first = segs.next()?;
    let id = if first == "h5" || first == "blanc" {
        segs.next()?
    } else {
        first
    };
    if segs.next().is_some() {
        return None;
    }
    room_id(id)
}

/// `live:<room>` (any ASCII case) or `直播间<room>`, optionally with a colon
/// and spaces before the number.
fn prefixed_room(s: &str) -> Option<LiveRoomRef> {
    let rest = match s.get(..5) {
        Some(head) if head.eq_ignore_ascii_case("live:") => &s[5..],
        _ => {
            let rest = s.strip_prefix("直播间")?.trim_start();
            rest.strip_prefix(':')
                .or_else(|| rest.strip_prefix('：'))
                .unwrap_or(rest)
        }
    };
    room_id(rest.trim())
}

fn room_id(s: &str) -> Option<LiveRoomRef> {
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse()
        .ok()
        .filter(|id| *id != 0)
        .map(|room_id| LiveRoomRef { room_id })
}

fn is_short_host(host: &str) -> bool {
    host == "b23.tv" || host == "bili2233.cn"
}

fn is_bilibili_host(host: &str) -> bool {
    host == "bilibili.com" || host.ends_with(".bilibili.com")
}

fn location_host_allowed(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    is_short_host(&h) || is_bilibili_host(&h)
}

fn exact_pgc_id(s: &str) -> Option<PgcId> {
    let (prefix, number) = (s.get(..2)?, s.get(2..)?);
    match prefix {
        "ss" => digits_id(number).map(PgcId::Season),
        "ep" => digits_id(number).map(PgcId::Episode),
        _ => None,
    }
}

fn parse_pgc_url(url: &Url, raw: &str) -> Option<ParsedInput> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    // Validate the original spelling too: normalization must not turn extra
    // dot segments or an empty authority into an explicit PGC target.
    let (authority, raw_path) = raw.split_once("://")?.1.split_once('/')?;
    if authority.is_empty() {
        return None;
    }
    let raw_path = raw_path.split(['?', '#']).next()?;
    if url.path().strip_prefix('/')? != raw_path {
        return None;
    }
    let path = raw_path.strip_prefix("bangumi/play/")?;
    let id = exact_pgc_id(path)?;
    let start = url
        .query_pairs()
        .find(|(k, _)| k == "t")
        .and_then(|(_, v)| v.parse::<f64>().ok())
        .filter(|t| t.is_finite() && *t >= 0.0);
    Some(ParsedInput::Pgc(PgcRef { id, start }))
}

fn parse_watch_url(url: &Url) -> Option<ParsedInput> {
    let mut segs = url.path_segments()?.filter(|s| !s.is_empty());
    if segs.next()? != "video" {
        return None;
    }
    let id_seg = segs.next()?;
    let id = exact_bvid(id_seg)
        .map(VideoId::Bvid)
        .or_else(|| exact_aid(id_seg).map(VideoId::Aid))?;
    let page = url
        .query_pairs()
        .find(|(k, _)| k == "p")
        .and_then(|(_, v)| v.parse::<u32>().ok())
        .filter(|n| *n >= 1)
        .unwrap_or(1);
    let start = url
        .query_pairs()
        .find(|(k, _)| k == "t")
        .and_then(|(_, v)| v.parse::<f64>().ok())
        .filter(|t| t.is_finite() && *t >= 0.0);
    Some(ParsedInput::Video(VideoRef { id, page, start }))
}

/// `read/cvN` (optionally `/`), `read/mobile?id=N` and `read/mobile/N` on
/// any bilibili host → cv; `opus/N` → opus id.
fn parse_article_url(url: &Url) -> Option<ArticleRef> {
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match segs.as_slice() {
        ["read", "mobile"] => url
            .query_pairs()
            .find(|(k, _)| k == "id")
            .and_then(|(_, v)| digits_id(&v))
            .map(ArticleRef::Cv),
        ["read", "mobile", id] => digits_id(id).map(ArticleRef::Cv),
        ["read", seg] => exact_cv(seg).map(ArticleRef::Cv),
        ["opus", id] => digits_id(id).map(|n| ArticleRef::Opus(n.to_string())),
        _ => None,
    }
}

/// `cvN` / `CVN` (any ASCII case, optional trailing `/`), N > 0.
fn exact_cv(s: &str) -> Option<u64> {
    let t = s.trim_end_matches('/');
    let head = t.get(..2)?;
    if !head.eq_ignore_ascii_case("cv") {
        return None;
    }
    digits_id(&t[2..])
}

/// All-digit, non-zero id.
fn digits_id(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|n| *n != 0)
}

pub(crate) fn exact_bvid(s: &str) -> Option<String> {
    let t = s.trim_end_matches('/');
    if t.len() != 12 {
        return None;
    }
    let b = t.as_bytes();
    if !b[0].eq_ignore_ascii_case(&b'b') || !b[1].eq_ignore_ascii_case(&b'v') || b[2] != b'1' {
        return None;
    }
    if !b[3..].iter().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(t.to_owned())
}

pub(crate) fn exact_aid(s: &str) -> Option<u64> {
    let t = s.trim_end_matches('/');
    let rest = t
        .strip_prefix("av")
        .or_else(|| t.strip_prefix("AV"))
        .or_else(|| t.strip_prefix("Av"))
        .or_else(|| t.strip_prefix("aV"))?;
    if rest.is_empty() || !rest.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn short_link_debug_hides_url_secrets() {
        for url in [
            "https://user:password@b23.tv/private?mid=fixture&token=fixture&sign=fixture",
            "invalid?token=fixture",
        ] {
            let formatted = format!("{:?}", super::ParsedInput::ShortLink(url.into()));
            assert!(formatted.contains(if url.starts_with("https:") {
                "https://b23.tv/…"
            } else {
                "<redacted-url>"
            }));
            for sensitive in ["private", "mid=", "token=", "sign=", "user", "password"] {
                assert!(!formatted.contains(sensitive));
            }
        }
    }

    use super::*;
    use crate::client::ClientConfig;
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn video(id: VideoId, page: u32, start: Option<f64>) -> ParsedInput {
        ParsedInput::Video(VideoRef { id, page, start })
    }

    #[test]
    fn parse_bare_bvid_and_lowercase() {
        assert_eq!(
            parse_input("BV1GJ411x7h7"),
            Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 1, None))
        );
        assert_eq!(
            parse_input("bv1gj411x7h7"),
            Some(video(VideoId::Bvid("bv1gj411x7h7".into()), 1, None))
        );
    }

    #[test]
    fn parse_aid_forms() {
        assert_eq!(
            parse_input("av170001"),
            Some(video(VideoId::Aid(170001), 1, None))
        );
        assert_eq!(
            parse_input("AV170001"),
            Some(video(VideoId::Aid(170001), 1, None))
        );
    }

    #[test]
    fn parse_watch_urls() {
        assert_eq!(
            parse_input("https://www.bilibili.com/video/BV1GJ411x7h7?p=2&t=30"),
            Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 2, Some(30.0)))
        );
        assert_eq!(
            parse_input("https://m.bilibili.com/video/BV1GJ411x7h7"),
            Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 1, None))
        );
        assert_eq!(
            parse_input("bilibili.com/video/av170001"),
            Some(video(VideoId::Aid(170001), 1, None))
        );
        assert_eq!(
            parse_input("https://www.bilibili.com/video/BV1GJ411x7h7/?t=12.5"),
            Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 1, Some(12.5)))
        );
    }

    #[test]
    fn parse_short_link_and_invalid() {
        assert!(matches!(
            parse_input("https://b23.tv/7riEpaM"),
            Some(ParsedInput::ShortLink(_))
        ));
        assert!(matches!(
            parse_input("http://bili2233.cn/abc"),
            Some(ParsedInput::ShortLink(_))
        ));
        assert_eq!(parse_input(""), None);
        assert_eq!(parse_input("not-a-video"), None);
        assert_eq!(parse_input("https://youtube.com/watch?v=x"), None);
        assert_eq!(
            parse_input("https://www.bilibili.com/bangumi/play/ss0"),
            None
        );
    }

    fn live(room_id: u64) -> Option<ParsedInput> {
        Some(ParsedInput::Live(LiveRoomRef { room_id }))
    }

    #[test]
    fn classification_table() {
        let cases: &[(&str, Option<ParsedInput>)] = &[
            // Live rooms.
            ("https://live.bilibili.com/23929781", live(23929781)),
            (
                "https://live.bilibili.com/23929781?broadcast_type=0&spm_id_from=x",
                live(23929781),
            ),
            ("http://LIVE.bilibili.com/23929781/", live(23929781)),
            ("live.bilibili.com/23929781", live(23929781)),
            ("https://live.bilibili.com/h5/23929781", live(23929781)),
            ("https://live.bilibili.com/blanc/6", live(6)),
            ("live:23929781", live(23929781)),
            ("LIVE: 23929781", live(23929781)),
            ("直播间23929781", live(23929781)),
            ("直播间 23929781", live(23929781)),
            ("直播间：23929781", live(23929781)),
            ("  live:6  ", live(6)),
            // Not live rooms.
            ("23929781", None),
            ("live:", None),
            ("live:0", None),
            ("live:12a", None),
            ("直播间", None),
            ("直播间abc", None),
            ("https://live.bilibili.com/", None),
            ("https://live.bilibili.com/p/eden/area-tags", None),
            ("https://live.bilibili.com/23929781/extra", None),
            ("https://www.bilibili.com/23929781", None),
            ("搜索词", None),
            // Videos keep their routing.
            (
                "BV1GJ411x7h7",
                Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 1, None)),
            ),
            ("av170001", Some(video(VideoId::Aid(170001), 1, None))),
            (
                "https://live.bilibili.com/video/BV1GJ411x7h7",
                Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 1, None)),
            ),
            (
                "https://www.bilibili.com/video/BV1GJ411x7h7?p=2&t=30",
                Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 2, Some(30.0))),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(&parse_input(input), want, "{input}");
        }
        assert!(matches!(
            parse_input("https://b23.tv/abcdefg"),
            Some(ParsedInput::ShortLink(_))
        ));
    }

    fn cv(n: u64) -> Option<ParsedInput> {
        Some(ParsedInput::Article(ArticleRef::Cv(n)))
    }

    fn opus(id: &str) -> Option<ParsedInput> {
        Some(ParsedInput::Article(ArticleRef::Opus(id.into())))
    }

    #[test]
    fn article_forms() {
        let cases: &[(&str, Option<ParsedInput>)] = &[
            ("cv2", cv(2)),
            ("CV41358718", cv(41358718)),
            ("Cv41358718/", cv(41358718)),
            ("  cv7  ", cv(7)),
            ("https://www.bilibili.com/read/cv41358718", cv(41358718)),
            ("https://www.bilibili.com/read/cv41358718/", cv(41358718)),
            (
                "https://www.bilibili.com/read/cv41358718/?opus_fallback=1&spm_id_from=x",
                cv(41358718),
            ),
            ("www.bilibili.com/read/CV2", cv(2)),
            ("bilibili.com/read/cv2", cv(2)),
            (
                "https://www.bilibili.com/read/mobile?id=41358718",
                cv(41358718),
            ),
            ("https://m.bilibili.com/read/mobile?id=2&x=1", cv(2)),
            (
                "https://www.bilibili.com/read/mobile/41358718",
                cv(41358718),
            ),
            (
                "https://www.bilibili.com/opus/1056353752004427792",
                opus("1056353752004427792"),
            ),
            (
                "https://m.bilibili.com/opus/1056353752004427792/?spm_id_from=x",
                opus("1056353752004427792"),
            ),
            (
                "bilibili.com/opus/20105742642030106",
                opus("20105742642030106"),
            ),
            // Not articles.
            ("cv", None),
            ("cv0", None),
            ("cv12a", None),
            ("cv 12", None),
            ("acv12", None),
            ("41358718", None),
            ("https://www.bilibili.com/read/cv0", None),
            ("https://www.bilibili.com/read/home", None),
            ("https://www.bilibili.com/read/mobile", None),
            ("https://www.bilibili.com/read/mobile?id=abc", None),
            ("https://www.bilibili.com/read/cv2/extra", None),
            ("https://www.bilibili.com/opus/", None),
            ("https://www.bilibili.com/opus/abc", None),
            ("https://www.bilibili.com/opus/1/2", None),
            ("https://live.bilibili.com/opus/1", None),
            ("https://example.com/read/cv2", None),
            ("https://example.com/opus/1", None),
            // Existing forms keep their routing.
            (
                "BV1GJ411x7h7",
                Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 1, None)),
            ),
            ("av170001", Some(video(VideoId::Aid(170001), 1, None))),
            (
                "https://www.bilibili.com/video/BV1GJ411x7h7?p=2&t=30",
                Some(video(VideoId::Bvid("BV1GJ411x7h7".into()), 2, Some(30.0))),
            ),
            ("https://live.bilibili.com/23929781", live(23929781)),
            ("live:6", live(6)),
        ];
        for (input, want) in cases {
            assert_eq!(&parse_input(input), want, "{input}");
        }
    }

    async fn short_link_to(location: &str) -> Resolved {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/artxyz"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", location))
            .mount(&server)
            .await;
        let client = Client::new(ClientConfig {
            short_link_base: Some(server.uri()),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        client
            .resolve("https://b23.tv/artxyz")
            .await
            .expect("resolve")
    }

    #[tokio::test]
    async fn b23_to_article() {
        assert_eq!(
            short_link_to("https://www.bilibili.com/read/cv41358718?share_source=x&mid=fake-mid")
                .await,
            Resolved::Article(ArticleRef::Cv(41358718))
        );
        assert_eq!(
            short_link_to("https://m.bilibili.com/opus/1056353752004427792?mid=fake-mid").await,
            Resolved::Article(ArticleRef::Opus("1056353752004427792".into()))
        );
        assert_eq!(
            short_link_to("https://www.bilibili.com/read/mobile?id=2&mid=fake-mid").await,
            Resolved::Article(ArticleRef::Cv(2))
        );
    }

    #[tokio::test]
    async fn resolve_article_without_short_link() {
        let client = Client::new(ClientConfig {
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        assert_eq!(
            client.resolve("cv2").await.expect("resolve"),
            Resolved::Article(ArticleRef::Cv(2))
        );
    }

    #[tokio::test]
    async fn b23_to_live_room() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/livexyz"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "Location",
                "https://live.bilibili.com/23929781?broadcast_type=0&share_source_id=fake-mid",
            ))
            .mount(&server)
            .await;
        let client = Client::new(ClientConfig {
            short_link_base: Some(server.uri()),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        let got = client
            .resolve("https://b23.tv/livexyz")
            .await
            .expect("resolve");
        assert_eq!(got, Resolved::Live(LiveRoomRef { room_id: 23929781 }));
    }

    #[tokio::test]
    async fn b23_follow_preserves_page_and_start() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/7riEpaM"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "Location",
                "https://www.bilibili.com/video/BV1GJ411x7h7?p=2&t=30&mid=encrypted-mid",
            ))
            .mount(&server)
            .await;
        let client = Client::new(ClientConfig {
            short_link_base: Some(server.uri()),
            persist_session: false,
            block_cooldown: Duration::from_secs(1),
            ..ClientConfig::default()
        })
        .expect("client");
        let Resolved::Video(got) = client
            .resolve("https://b23.tv/7riEpaM")
            .await
            .expect("resolve")
        else {
            panic!("expected video");
        };
        assert_eq!(got.id, VideoId::Bvid("BV1GJ411x7h7".into()));
        assert_eq!(got.page, 2);
        assert_eq!(got.start, Some(30.0));
    }

    #[tokio::test]
    async fn b23_html_is_invalid() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xxxxxxx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>nope</html>"))
            .mount(&server)
            .await;
        let client = Client::new(ClientConfig {
            short_link_base: Some(server.uri()),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        let err = client
            .resolve("https://b23.tv/xxxxxxx")
            .await
            .expect_err("html");
        let text = err.to_string();
        assert!(!text.contains("encrypted"), "{text}");
        assert!(text.contains("did not redirect"), "{text}");
    }

    #[tokio::test]
    async fn b23_third_hop_is_still_parsed() {
        let server = MockServer::start().await;
        for (from, to) in [
            ("/a", "https://b23.tv/b"),
            ("/b", "https://b23.tv/c"),
            (
                "/c",
                "https://www.bilibili.com/video/BV1GJ411x7h7?p=2&t=4&mid=fake-mid",
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(from))
                .respond_with(ResponseTemplate::new(302).insert_header("Location", to))
                .mount(&server)
                .await;
        }
        let client = Client::new(ClientConfig {
            short_link_base: Some(server.uri()),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        let Resolved::Video(got) = client.resolve("https://b23.tv/a").await.expect("resolve")
        else {
            panic!("expected video");
        };
        assert_eq!(got.id, VideoId::Bvid("BV1GJ411x7h7".into()));
        assert_eq!(got.page, 2);
        assert_eq!(got.start, Some(4.0));
    }

    #[tokio::test]
    async fn b23_fourth_hop_is_rejected_without_the_location() {
        let server = MockServer::start().await;
        for (from, to) in [
            ("/a", "https://b23.tv/b"),
            ("/b", "https://b23.tv/c"),
            ("/c", "https://b23.tv/d?mid=fake-mid"),
            (
                "/d",
                "https://www.bilibili.com/video/BV1GJ411x7h7?mid=fake-mid",
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(from))
                .respond_with(ResponseTemplate::new(302).insert_header("Location", to))
                .mount(&server)
                .await;
        }
        let client = Client::new(ClientConfig {
            short_link_base: Some(server.uri()),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        let err = client
            .resolve("https://b23.tv/a")
            .await
            .expect_err("fourth hop");
        let text = err.to_string();
        assert!(text.contains("too many"), "{text}");
        assert!(!text.contains("fake-mid"), "{text}");
        assert!(!text.contains("b23.tv/d"), "{text}");
    }
}
