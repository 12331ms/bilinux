//! Rich-text link targets shared by comments and dynamics: URL
//! normalisation and classification, bare-URL and timestamp scanning.
//! Pure functions: no network, no logging (targets may carry `mid` etc.).

use url::Url;

use crate::video_ref::{ParsedInput, parse_input};

/// Where a clickable rich-text run leads. Named `RichTarget` because
/// [`crate::LinkTarget`] is the article page's own (video / article) target.
#[derive(Clone, PartialEq, Eq)]
pub enum RichTarget {
    /// A user's space; always `mid > 0`.
    User(i64),
    /// In-app search; the keyword has its surrounding `#` removed.
    Search(String),
    /// Absolute `https://` / `http://` / `mailto:` address
    /// (see [`normalize_url`]); routed with [`classify_url`].
    Url(String),
    /// Inline pictures attached to a `RICH_TEXT_NODE_TYPE_VIEW_PICTURE` node;
    /// always non-empty. Handled directly by the host page's image viewer.
    Pictures(Vec<crate::dynamics::DynPic>),
}

/// What an address opens, for the app's router. Short links are only
/// recognised here, never followed.
#[derive(Clone, PartialEq, Eq)]
pub enum UrlKind {
    /// [`parse_input`] understands it (video, live room, cv / opus article,
    /// b23 short link): hand the address to the existing input path.
    Input(String),
    /// `space.bilibili.com/<mid>` or `…bilibili.com/space/<mid>`.
    Space(i64),
    /// `t.bilibili.com/<id>` or `…bilibili.com/dynamic/<id>`.
    Dynamic(String),
    /// `search.bilibili.com/…?keyword=…` (decoded keyword).
    Search(String),
    /// Anything else: open in the system browser.
    External(String),
}

/// URL diagnostics retain only scheme and host, never userinfo or a port.
pub(crate) struct RedactedUrl<'a>(pub(crate) &'a str);

impl std::fmt::Debug for RedactedUrl<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match Url::parse(self.0) {
            Ok(url) if url.host_str().is_some() => {
                write!(
                    f,
                    "{}://{}/…",
                    url.scheme(),
                    url.host_str().unwrap_or_default()
                )
            }
            _ => f.write_str("<redacted-url>"),
        }
    }
}

impl std::fmt::Debug for RichTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User(mid) => f.debug_tuple("User").field(mid).finish(),
            Self::Search(keyword) => f.debug_tuple("Search").field(keyword).finish(),
            Self::Url(url) => f.debug_tuple("Url").field(&RedactedUrl(url)).finish(),
            Self::Pictures(pictures) => f
                .debug_struct("Pictures")
                .field("count", &pictures.len())
                .finish(),
        }
    }
}

impl std::fmt::Debug for UrlKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(url) => f.debug_tuple("Input").field(&RedactedUrl(url)).finish(),
            Self::External(url) => f.debug_tuple("External").field(&RedactedUrl(url)).finish(),
            Self::Space(mid) => f.debug_tuple("Space").field(mid).finish(),
            Self::Dynamic(id) => f.debug_tuple("Dynamic").field(id).finish(),
            Self::Search(keyword) => f.debug_tuple("Search").field(keyword).finish(),
        }
    }
}

/// Trim, complete `//host/…` to `https://host/…`, and accept only
/// `http`, `https` (with a host) and `mailto`. `None` for anything else,
/// including text with whitespace or control characters inside.
pub fn normalize_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let full = match s.strip_prefix("//") {
        Some(rest) => format!("https://{rest}"),
        None => s.to_owned(),
    };
    let parsed = Url::parse(&full).ok()?;
    match parsed.scheme() {
        "http" | "https" => parsed.host_str().filter(|h| !h.is_empty()).map(|_| full),
        "mailto" => (!parsed.path().is_empty()).then_some(full),
        _ => None,
    }
}

/// Classify an address (normalised first). `None` when it is not an
/// acceptable URL at all (see [`normalize_url`]).
pub fn classify_url(url: &str) -> Option<UrlKind> {
    let url = normalize_url(url)?;
    let parsed = Url::parse(&url).ok()?;
    if parsed.scheme() == "mailto" {
        return Some(UrlKind::External(url));
    }
    if parse_input(&url).is_some_and(|p| {
        matches!(
            p,
            ParsedInput::Video(_)
                | ParsedInput::Pgc(_)
                | ParsedInput::Live(_)
                | ParsedInput::Article(_)
                | ParsedInput::ShortLink(_)
        )
    }) {
        return Some(UrlKind::Input(url));
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let on_bilibili = host == "bilibili.com" || host.ends_with(".bilibili.com");
    if on_bilibili {
        let segs: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        match (host.as_str(), segs.as_slice()) {
            ("space.bilibili.com", [mid, ..]) | (_, ["space", mid, ..]) => {
                if let Some(mid) = positive_id(mid).and_then(|m| i64::try_from(m).ok()) {
                    return Some(UrlKind::Space(mid));
                }
            }
            ("t.bilibili.com", [id]) | (_, ["dynamic", id]) => {
                if positive_id(id).is_some() {
                    return Some(UrlKind::Dynamic((*id).to_owned()));
                }
            }
            ("search.bilibili.com", _) => {
                let keyword = parsed
                    .query_pairs()
                    .find(|(k, _)| k == "keyword")
                    .map(|(_, v)| v.trim().to_owned())
                    .filter(|k| !k.is_empty());
                if let Some(keyword) = keyword {
                    return Some(UrlKind::Search(keyword));
                }
            }
            _ => {}
        }
    }
    Some(UrlKind::External(url))
}

/// All-digit, non-zero id.
fn positive_id(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|n| *n != 0)
}

/// Byte ranges of bare `http://` / `https://` URLs. A URL starts at the
/// scheme (not glued to a preceding ASCII letter or digit) and runs until
/// whitespace, a control character, any non-ASCII character (CJK text,
/// full-width punctuation) or one of `()[]{}<>"'`; trailing `.,;:!?` are
/// dropped. Scheme-only matches are ignored.
pub fn find_bare_urls(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let scheme_len = scheme_at(bytes, i);
        if scheme_len == 0 || (i > 0 && bytes[i - 1].is_ascii_alphanumeric()) {
            i += 1;
            continue;
        }
        let mut end = i + scheme_len;
        while end < bytes.len() && url_byte(bytes[end]) {
            end += 1;
        }
        let mut trimmed = end;
        while trimmed > i + scheme_len && b".,;:!?".contains(&bytes[trimmed - 1]) {
            trimmed -= 1;
        }
        if trimmed > i + scheme_len {
            out.push((i, trimmed));
        }
        i = end.max(i + 1);
    }
    out
}

/// Length of `http://` / `https://` (ASCII case-insensitive) at `i`, or 0.
fn scheme_at(bytes: &[u8], i: usize) -> usize {
    for scheme in [&b"https://"[..], &b"http://"[..]] {
        if bytes.len() >= i + scheme.len()
            && bytes[i..i + scheme.len()].eq_ignore_ascii_case(scheme)
        {
            return scheme.len();
        }
    }
    0
}

fn url_byte(b: u8) -> bool {
    b.is_ascii_graphic() && !b"()[]{}<>\"'".contains(&b)
}

/// Timestamps `m:ss` / `mm:ss` / `h:mm:ss` / `hh:mm:ss` with minutes and
/// seconds below 60: `(start, end, seconds)` byte ranges. Neither side may
/// touch an ASCII letter, digit, `_` or `:` (so `12:345`, `1:02:` and
/// digits inside longer runs are not timestamps).
pub fn find_timestamps(text: &str) -> Vec<(usize, usize, u32)> {
    let bytes = text.as_bytes();
    let glued = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b':';
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() || (i > 0 && glued(bytes[i - 1])) {
            i += 1;
            continue;
        }
        match timestamp_at(bytes, i) {
            Some((end, secs)) if bytes.get(end).is_none_or(|b| !glued(*b)) => {
                out.push((i, end, secs));
                i = end;
            }
            _ => i += 1,
        }
    }
    out
}

/// Parse `d{1,2}:dd(:dd)?` at `i`: end offset and total seconds.
fn timestamp_at(bytes: &[u8], i: usize) -> Option<(usize, u32)> {
    let digits = |from: usize, max: usize| {
        let mut n = 0;
        while n < max && bytes.get(from + n).is_some_and(u8::is_ascii_digit) {
            n += 1;
        }
        n
    };
    let value = |from: usize, len: usize| -> u32 {
        bytes[from..from + len]
            .iter()
            .fold(0, |acc, b| acc * 10 + u32::from(b - b'0'))
    };
    let first_len = digits(i, 2);
    if first_len == 0 || bytes.get(i + first_len) != Some(&b':') {
        return None;
    }
    let second = i + first_len + 1;
    if digits(second, 2) != 2 {
        return None;
    }
    let first = value(i, first_len);
    let mid = value(second, 2);
    let after = second + 2;
    if bytes.get(after) == Some(&b':') && digits(after + 1, 2) == 2 {
        let secs = value(after + 1, 2);
        if mid >= 60 || secs >= 60 {
            return None;
        }
        return Some((after + 3, first * 3600 + mid * 60 + secs));
    }
    if first >= 60 || mid >= 60 {
        return None;
    }
    Some((after, first * 60 + mid))
}

#[cfg(test)]
mod tests {
    #[test]
    fn url_debug_hides_paths_queries_and_userinfo() {
        let pictures = super::RichTarget::Pictures(vec![crate::dynamics::DynPic {
            url: "https://host.invalid/private?token=fixture-token".into(),
            width: 1,
            height: 1,
        }]);
        assert_eq!(format!("{pictures:?}"), "Pictures { count: 1 }");
        for (url, expected) in [
            (
                "https://fixture-user:fixture-password@host.invalid/private?mid=fixture-mid&token=fixture-token&sign=fixture-sign#fragment",
                "https://host.invalid/…",
            ),
            ("not a URL?token=fixture-token", "<redacted-url>"),
            (
                "mailto:fixture-user@host.invalid?token=fixture-token",
                "<redacted-url>",
            ),
        ] {
            for formatted in [
                format!("{:?}", super::RichTarget::Url(url.into())),
                format!("{:?}", super::UrlKind::Input(url.into())),
                format!("{:?}", super::UrlKind::External(url.into())),
            ] {
                assert!(formatted.contains(expected));
                for sensitive in [
                    "private",
                    "mid=",
                    "token=",
                    "sign=",
                    "fixture-user",
                    "fixture-password",
                    "fragment",
                ] {
                    assert!(!formatted.contains(sensitive));
                }
            }
        }
    }

    use super::*;

    #[test]
    fn normalize_completes_protocol_relative_and_filters_schemes() {
        assert_eq!(
            normalize_url("//www.bilibili.com/read/cv1/").as_deref(),
            Some("https://www.bilibili.com/read/cv1/")
        );
        assert_eq!(
            normalize_url("  https://b23.tv/abc ").as_deref(),
            Some("https://b23.tv/abc")
        );
        assert_eq!(
            normalize_url("http://example.com").as_deref(),
            Some("http://example.com")
        );
        assert_eq!(
            normalize_url("mailto:a@b.c").as_deref(),
            Some("mailto:a@b.c")
        );
        for bad in [
            "",
            "关键词",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "bilibili://search?keyword=x",
            "https://",
            "https://a b.com",
            "ftp://x.com",
        ] {
            assert_eq!(normalize_url(bad), None, "{bad}");
        }
    }

    fn kind(url: &str) -> Option<UrlKind> {
        classify_url(url)
    }

    fn input(url: &str) -> Option<UrlKind> {
        Some(UrlKind::Input(url.to_owned()))
    }

    #[test]
    fn classify_routes_bilibili_targets_in_app() {
        let cases: &[(&str, Option<UrlKind>)] = &[
            (
                "https://www.bilibili.com/video/BV1GJ411x7h7/",
                input("https://www.bilibili.com/video/BV1GJ411x7h7/"),
            ),
            (
                "//www.bilibili.com/video/av1",
                input("https://www.bilibili.com/video/av1"),
            ),
            (
                "https://live.bilibili.com/23929781",
                input("https://live.bilibili.com/23929781"),
            ),
            (
                "//www.bilibili.com/read/cv41358718/",
                input("https://www.bilibili.com/read/cv41358718/"),
            ),
            (
                "https://www.bilibili.com/opus/1056353752004427792",
                input("https://www.bilibili.com/opus/1056353752004427792"),
            ),
            ("https://b23.tv/7riEpaM", input("https://b23.tv/7riEpaM")),
            (
                "https://space.bilibili.com/2/dynamic",
                Some(UrlKind::Space(2)),
            ),
            (
                "https://m.bilibili.com/space/12345",
                Some(UrlKind::Space(12345)),
            ),
            (
                "https://t.bilibili.com/1056353752004427792?tab=2",
                Some(UrlKind::Dynamic("1056353752004427792".into())),
            ),
            (
                "https://m.bilibili.com/dynamic/99",
                Some(UrlKind::Dynamic("99".into())),
            ),
            (
                "//search.bilibili.com/all?keyword=%23%E8%AF%9D%E9%A2%98%23&from_source=x",
                Some(UrlKind::Search("#话题#".into())),
            ),
        ];
        for (url, want) in cases {
            assert_eq!(&kind(url), want, "{url}");
        }
    }

    #[test]
    fn classify_sends_the_rest_to_the_browser() {
        let ext = |u: &str| Some(UrlKind::External(u.to_owned()));
        let cases: &[(&str, Option<UrlKind>)] = &[
            (
                "https://example.com/a?b=1",
                ext("https://example.com/a?b=1"),
            ),
            (
                "https://www.bilibili.com/bangumi/play/ep0",
                ext("https://www.bilibili.com/bangumi/play/ep0"),
            ),
            (
                "https://www.bilibili.com/h5/lottery/result?business_id=1",
                ext("https://www.bilibili.com/h5/lottery/result?business_id=1"),
            ),
            (
                "https://space.bilibili.com/abc",
                ext("https://space.bilibili.com/abc"),
            ),
            ("https://t.bilibili.com/0", ext("https://t.bilibili.com/0")),
            (
                "https://search.bilibili.com/all",
                ext("https://search.bilibili.com/all"),
            ),
            (
                "https://live.bilibili.com/p/eden/area-tags",
                ext("https://live.bilibili.com/p/eden/area-tags"),
            ),
            ("mailto:a@b.c", ext("mailto:a@b.c")),
            ("javascript:x", None),
            ("关键词", None),
        ];
        for (url, want) in cases {
            assert_eq!(&kind(url), want, "{url}");
        }
    }

    fn urls(text: &str) -> Vec<&str> {
        find_bare_urls(text)
            .into_iter()
            .map(|(s, e)| &text[s..e])
            .collect()
    }

    #[test]
    fn bare_urls_stop_at_cjk_space_brackets_and_trailing_punctuation() {
        assert_eq!(
            urls("看这个https://example.com/a?b=1&c=2，很好"),
            vec!["https://example.com/a?b=1&c=2"]
        );
        assert_eq!(
            urls("(http://a.cn/x). 还有 HTTPS://B.cn/y!"),
            vec!["http://a.cn/x", "HTTPS://B.cn/y"]
        );
        assert_eq!(
            urls("链接：https://b23.tv/abc。"),
            vec!["https://b23.tv/abc"]
        );
        assert_eq!(urls("\"https://x.y/z\""), vec!["https://x.y/z"]);
        assert!(urls("https:// 不是").is_empty());
        assert!(urls("https://.").is_empty());
        assert!(urls("xhttps://glued.com").is_empty());
        assert!(urls("没有链接 http:").is_empty());
    }

    fn stamps(text: &str) -> Vec<(&str, u32)> {
        find_timestamps(text)
            .into_iter()
            .map(|(s, e, secs)| (&text[s..e], secs))
            .collect()
    }

    #[test]
    fn timestamps_accept_mm_ss_and_h_mm_ss() {
        assert_eq!(stamps("03:25"), vec![("03:25", 205)]);
        assert_eq!(stamps("在3:25看"), vec![("3:25", 205)]);
        assert_eq!(stamps("1:02:03"), vec![("1:02:03", 3723)]);
        assert_eq!(
            stamps("00:10 和 12:34:56。"),
            vec![("00:10", 10), ("12:34:56", 45296)]
        );
        assert_eq!(stamps("59:59"), vec![("59:59", 3599)]);
    }

    #[test]
    fn timestamps_reject_out_of_range_and_glued_digits() {
        for bad in [
            "99:99",
            "12:345",
            "1234:56",
            "60:00",
            "1:60:00",
            "1:02:",
            "1:02:3",
            ":12:34",
            "a12:34",
            "12:34b",
            "1:2",
            "12:34:56:78",
            "2026-11-26 1:02:03:04",
        ] {
            assert!(stamps(bad).is_empty(), "{bad}: {:?}", stamps(bad));
        }
    }
}
