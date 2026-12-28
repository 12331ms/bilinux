//! Web search endpoints.
//!
//! - `video`: `search/type?search_type=video` (sort / duration / date /
//!   zone filters; past-the-end pages are clamped back to the last page).
//! - `all`: `search/all/v2` (combined: best-match UP + video group).
//! - `user`: `search/type?search_type=bili_user`.
//! - `live`: `search/type?search_type=live_room` and `live_user`.
//! - `article`: `search/type?search_type=article`.
//! - `words`: suggestions, trending words and the default word (unsigned,
//!   anonymous-friendly).
//!
//! Every `search/type` / `all/v2` request is WBI-signed: an unsigned request
//! to the wbi path answers `code 0` with an empty `result` (silent
//! degradation). Anonymous bursts trip gaia-vgate (`data.v_voucher`), which
//! the shared envelope path maps to [`crate::Error::RiskVerification`].
//!
//! The endpoints number many fields as JSON strings and switch between
//! string and number across endpoints; the helpers here accept both and
//! fall back to 0 / empty instead of failing the whole page.

mod all;
mod article;
mod live;
mod pgc;
mod user;
mod video;
mod words;

pub use all::AllSearchPage;
pub use article::{ArticleItem, ArticleOrder, ArticlePage};
pub use live::{LiveRoomItem, LiveRoomPage, LiveUserItem, LiveUserPage};
pub use pgc::{PgcSearchItem, PgcSearchPage};
pub use user::{UpVideo, UserOrder, UserSearchItem, UserSearchPage, UserType};
pub use video::{SearchDuration, SearchItem, SearchOrder, SearchPage, VideoFilter};
pub use words::{DefaultWord, HotWord, Suggestion};

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::Result;

/// `data` of a `search/type` response. Every field is optional: past-the-end
/// article pages omit `result`, and `data` itself may be `null`.
#[derive(Deserialize, Default)]
struct TypeDataRaw {
    #[serde(default)]
    result: Value,
    #[serde(default)]
    page: Value,
    #[serde(rename = "numPages", default)]
    num_pages: Value,
}

impl Client {
    /// Signed `GET /x/web-interface/wbi/search/type` for one `search_type`.
    /// `extra` carries the type's filter parameters.
    async fn search_type(
        &self,
        search_type: &str,
        keyword: &str,
        page: u32,
        extra: Vec<(&'static str, String)>,
    ) -> Result<TypeDataRaw> {
        let url = format!("{}/x/web-interface/wbi/search/type", self.config().api_base);
        let mut params = vec![
            ("search_type", search_type.to_owned()),
            ("keyword", keyword.to_owned()),
            ("page", page.to_string()),
        ];
        params.extend(extra);
        let data: Option<TypeDataRaw> = self.get_signed(&url, &params).await?;
        Ok(data.unwrap_or_default())
    }
}

/// Parse every entry of `result` with `parse`, logging how many were
/// dropped. A non-array `result` (absent / null) is an empty page.
fn parse_entries<T>(op: &'static str, result: &Value, parse: fn(&Value) -> Option<T>) -> Vec<T> {
    let Some(entries) = result.as_array() else {
        return Vec::new();
    };
    let mut items = Vec::with_capacity(entries.len());
    let mut dropped = 0u32;
    for value in entries {
        match parse(value) {
            Some(item) => items.push(item),
            None => dropped += 1,
        }
    }
    if dropped > 0 {
        tracing::debug!(target: "bili_api", op, dropped, "dropped malformed search items");
    }
    items
}

/// True when `v.type` is present and differs from `expected` (the all/v2
/// groups and some `search/type` pages mix entry types).
fn wrong_type(v: &Value, expected: &str) -> bool {
    v.get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t != expected)
}

pub(crate) fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn i64_field(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

pub(crate) fn u64_field(v: &Value, key: &str) -> u64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => parse_count(s),
        _ => 0,
    }
}

/// Like [`u64_field`] but `None` when the key is absent or null, so the
/// card can omit the item instead of showing a fake 0.
fn opt_u64_field(v: &Value, key: &str) -> Option<u64> {
    match v.get(key) {
        None | Some(Value::Null) => None,
        Some(_) => Some(u64_field(v, key)),
    }
}

/// `true` / `1` / `"1"` are true; anything else (absent included) is false.
fn bool_field(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(_) => i64_field(v, key) != 0,
        None => false,
    }
}

fn page_u32(v: &Value) -> u32 {
    match v {
        Value::Number(n) => u32::try_from(n.as_u64().unwrap_or(0)).unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Strip the exact highlight tags the endpoint embeds in titles. No generic
/// HTML parsing: only these two literal strings were ever observed.
fn strip_highlight(title: &str) -> String {
    title
        .replace("<em class=\"keyword\">", "")
        .replace("</em>", "")
}

/// Play/danmaku counts arrive as strings: plain digits (`"89478"`) or a
/// 万/亿 shorthand (`"8.9万"`). Unparseable input is 0, not an error.
fn parse_count(raw: &str) -> u64 {
    let s = raw.trim();
    if let Some(num) = s.strip_suffix('万') {
        return (num.parse::<f64>().unwrap_or(0.0) * 1e4).round() as u64;
    }
    if let Some(num) = s.strip_suffix('亿') {
        return (num.parse::<f64>().unwrap_or(0.0) * 1e8).round() as u64;
    }
    s.parse().unwrap_or(0)
}

/// `"59:25"` / `"1:02:03"` / unpadded `"19:0"` → seconds. Anything else
/// (including `"12"` and the empty string) is 0.
fn parse_duration_secs(raw: &str) -> u32 {
    let parts: Vec<u32> = raw
        .split(':')
        .map(|p| p.parse::<u32>().ok())
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    match parts.as_slice() {
        [m, s] => m.saturating_mul(60).saturating_add(*s),
        [h, m, s] => h
            .saturating_mul(3600)
            .saturating_add(m.saturating_mul(60))
            .saturating_add(*s),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_count_plain_wan_yi_and_garbage() {
        assert_eq!(parse_count("89478"), 89_478);
        assert_eq!(parse_count("8.9万"), 89_000);
        assert_eq!(parse_count("70.5万"), 705_000);
        assert_eq!(parse_count("1.2亿"), 120_000_000);
        assert_eq!(parse_count("万"), 0);
        assert_eq!(parse_count(""), 0);
        assert_eq!(parse_count("--"), 0);
    }

    #[test]
    fn parse_duration_mmss_and_hmmss() {
        assert_eq!(parse_duration_secs("59:25"), 3565);
        assert_eq!(parse_duration_secs("0:00"), 0);
        assert_eq!(parse_duration_secs("19:0"), 1140);
        assert_eq!(parse_duration_secs("7:3"), 423);
        assert_eq!(parse_duration_secs("1:02:03"), 3723);
        assert_eq!(parse_duration_secs("12:34:56:78"), 0);
        assert_eq!(parse_duration_secs("ab:cd"), 0);
        assert_eq!(parse_duration_secs("725"), 0);
        assert_eq!(parse_duration_secs(""), 0);
    }

    #[test]
    fn strip_highlight_removes_exact_tags_only() {
        assert_eq!(
            strip_highlight("<em class=\"keyword\">mpv</em> 弹幕"),
            "mpv 弹幕"
        );
        assert_eq!(strip_highlight("no tags"), "no tags");
        // Only the exact opening tag is matched; any `</em>` closes a
        // keyword highlight as far as the endpoint is concerned.
        assert_eq!(
            strip_highlight("<em class=\"other\">x</em>"),
            "<em class=\"other\">x"
        );
    }

    #[test]
    fn bool_field_accepts_bool_int_and_string() {
        let v = json!({"a": true, "b": 1, "c": "1", "d": 0, "e": false});
        assert!(bool_field(&v, "a"));
        assert!(bool_field(&v, "b"));
        assert!(bool_field(&v, "c"));
        assert!(!bool_field(&v, "d"));
        assert!(!bool_field(&v, "e"));
        assert!(!bool_field(&v, "missing"));
    }
}
