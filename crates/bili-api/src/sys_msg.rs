//! System notifications (`/x/sys-msg/*` on `https://message.bilibili.com`).
//!
//! All endpoints are login-only (`code -101` → [`crate::Error::NotLoggedIn`])
//! and unsigned (no WBI). First page and subsequent pages both hit
//! `GET /x/sys-msg/query_notify_list` (2026-12-22 logged-in probe confirmed it
//! covers `query_unified_notify` 10/10 while `query_user_notify` returns `{}`).
//!
//! **Pagination rule (from live probe)**: `page_size=20` can return fewer than
//! 20 items (e.g. 19) while more pages still exist. Never end paging on
//! `items.len() < SYS_MSG_PAGE_SIZE`; only end when `data` is null/empty,
//! `last_cursor == 0`, or the cursor stops strictly decreasing.
//!
//! Unlike reply/@/like feeds, reading the first page does NOT clear the server
//! `sys_msg` unread count — the caller must invoke
//! [`Client::sys_msg_update_cursor`] with the first item's cursor.
//!
//! Logs record the op, item count and `has_next` only — never cookies, csrf,
//! cursors, notification ids, titles, bodies or URLs.

use serde_json::Value;

use crate::client::Client;
use crate::dynamics::{str_field, u64_field};
use crate::error::Result;
use crate::reply::ReplySpan;
use crate::rich_link::{RichTarget, classify_url, find_bare_urls, normalize_url};

/// Requested page size for `query_notify_list`.
pub const SYS_MSG_PAGE_SIZE: u32 = 20;

const MESSAGE_REFERER: &str = "https://message.bilibili.com/";

/// One system notification entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysMsgItem {
    pub id: u64,
    pub cursor: u64,
    pub title: String,
    /// Extracted display text (unwrapped from JSON `.web` if wrapped, with
    /// `#{text}{url}` markup resolved to its display text).
    pub text: String,
    /// Parsed rich spans ready for `ReplyText` (plain text + `#{text}{url}` +
    /// bare URL / BV / av / cv + optional `card_link` fallback).
    pub spans: Vec<ReplySpan>,
    /// Raw `"YYYY-MM-DD HH:MM:SS"` timestamp string from Bilibili.
    pub time_at: String,
}

/// One page of system notifications.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SysMsgPage {
    pub items: Vec<SysMsgItem>,
    /// Strictly smaller than incoming cursor; `None` when empty / 0 / non-decreasing.
    pub next_cursor: Option<u64>,
}

impl Client {
    /// Fetch one page of system notifications
    /// (`GET {message_base}/x/sys-msg/query_notify_list`).
    pub async fn sys_msg_page(&self, cursor: Option<u64>) -> Result<SysMsgPage> {
        let url = format!("{}/x/sys-msg/query_notify_list", self.config().message_base);
        let mut params = vec![
            ("page_size", SYS_MSG_PAGE_SIZE.to_string()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
        ];
        if let Some(c) = cursor {
            params.push(("cursor", c.to_string()));
            params.push(("data_type", "1".to_owned()));
        }
        let data: Value = self
            .get_json_with(&url, &params, Some(MESSAGE_REFERER))
            .await?;
        let page = parse_sys_msg_page(&data, cursor);
        tracing::debug!(
            target: "bili_api",
            op = "sys_msg_page",
            items = page.items.len(),
            has_next = page.next_cursor.is_some(),
            "sys msg page"
        );
        Ok(page)
    }

    /// Explicitly advance the server's read cursor for system notifications
    /// (`GET {message_base}/x/sys-msg/update_cursor`).
    pub async fn sys_msg_update_cursor(&self, cursor: u64) -> Result<()> {
        let csrf = self.csrf()?;
        let url = format!("{}/x/sys-msg/update_cursor", self.config().message_base);
        let params = [
            ("cursor", cursor.to_string()),
            ("has_up", "0".to_owned()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
            ("csrf", csrf),
        ];
        self.get_write_with(
            "sys_msg_update_cursor",
            &url,
            &params,
            Some(MESSAGE_REFERER),
        )
        .await?;
        tracing::debug!(
            target: "bili_api",
            op = "sys_msg_update_cursor",
            "sys msg cursor updated"
        );
        Ok(())
    }
}

fn parse_sys_msg_page(data: &Value, incoming_cursor: Option<u64>) -> SysMsgPage {
    let Some(arr) = data.as_array() else {
        return SysMsgPage::default();
    };
    let items: Vec<SysMsgItem> = arr.iter().filter_map(parse_sys_msg_item).collect();
    let next_cursor = items
        .last()
        .map(|it| it.cursor)
        .filter(|&last| last > 0 && incoming_cursor.is_none_or(|prev| last < prev));
    SysMsgPage { items, next_cursor }
}

fn parse_sys_msg_item(v: &Value) -> Option<SysMsgItem> {
    let id = u64_field(v, "id");
    if id == 0 {
        return None;
    }
    let cursor = match u64_field(v, "cursor") {
        0 => u64_field(v, "cursor_str"),
        c => c,
    };
    let title = str_field(v, "title").to_owned();
    let time_at = str_field(v, "time_at").to_owned();
    let raw_content = str_field(v, "content");
    let card_link = str_field(v, "card_link");
    let (text, spans) = parse_sys_msg_content(raw_content, card_link);
    Some(SysMsgItem {
        id,
        cursor,
        title,
        text,
        spans,
        time_at,
    })
}

/// Extract display text and clickable [`ReplySpan`]s from a system notification
/// `content` (optionally JSON-wrapped as `{"web": "..."}`) and fallback
/// `card_link`.
///
/// Order of precedence:
/// 1. Unwrap JSON object `.web` when present and non-empty.
/// 2. Parse `#{display}{"url"}` / `#{display}{url}` inline links.
/// 3. Scan remaining plain-text segments for bare `http(s)://` URLs and
///    standalone `BV` / `av` / `cv` identifiers.
/// 4. If no clickable link was produced and `card_link` normalizes to a valid
///    URL, append a 「查看详情」 link span.
pub fn parse_sys_msg_content(raw_content: &str, card_link: &str) -> (String, Vec<ReplySpan>) {
    let source = unwrap_web_content(raw_content);
    let mut spans: Vec<ReplySpan> = Vec::new();
    let mut pos = 0usize;

    while let Some(rel_open) = source[pos..].find("#{") {
        let open = pos + rel_open;
        let after_open = open + 2;
        let Some(rel_first_close) = source[after_open..].find('}') else {
            break;
        };
        let first_close = after_open + rel_first_close;
        let display = &source[after_open..first_close];
        // A stray `#{` before a real `#{display}{url}`: treat the earlier `#{`
        // as plain text and resume scanning at the nested `#{`.
        if let Some(nested) = display.find("#{") {
            let next_pos = after_open + nested;
            scan_plain_segment(&source[pos..next_pos], &mut spans);
            pos = next_pos;
            continue;
        }
        // The first `}` must be immediately followed by `{` to form `#{display}{url}`.
        if !source[first_close..].starts_with("}{") {
            let next_pos = first_close + 1;
            scan_plain_segment(&source[pos..next_pos], &mut spans);
            pos = next_pos;
            continue;
        }
        let after_sep = first_close + 2;
        let Some(rel_close) = source[after_sep..].find('}') else {
            break;
        };
        let close = after_sep + rel_close;
        let raw_target_slice = &source[after_sep..close];
        // An unclosed `#{a}{...` before a real `#{b}{url}`: keep the malformed
        // prefix as plain text and resume at `#{b}`.
        if let Some(nested) = raw_target_slice.find("#{") {
            let next_pos = after_sep + nested;
            scan_plain_segment(&source[pos..next_pos], &mut spans);
            pos = next_pos;
            continue;
        }
        if open > pos {
            scan_plain_segment(&source[pos..open], &mut spans);
        }
        if display.is_empty() {
            scan_plain_segment(&source[open..close + 1], &mut spans);
        } else {
            let raw_target = strip_optional_quotes(raw_target_slice);
            if let Some(target) = validated_url_target(raw_target) {
                spans.push(ReplySpan::Link {
                    text: display.to_owned(),
                    target: Some(target),
                });
            } else {
                push_text(&mut spans, display);
            }
        }
        pos = close + 1;
    }

    if pos < source.len() {
        scan_plain_segment(&source[pos..], &mut spans);
    }

    let has_link = spans.iter().any(|s| {
        matches!(
            s,
            ReplySpan::Link {
                target: Some(_),
                ..
            }
        )
    });
    if !has_link && let Some(target) = validated_url_target(card_link) {
        let needs_space = match spans.last() {
            Some(ReplySpan::Text(t)) => {
                !t.is_empty() && !t.chars().last().is_some_and(char::is_whitespace)
            }
            Some(_) => true,
            None => false,
        };
        if needs_space {
            push_text(&mut spans, " ");
        }
        spans.push(ReplySpan::Link {
            text: "查看详情".to_owned(),
            target: Some(target),
        });
    }

    let mut plain = String::new();
    for span in &spans {
        match span {
            ReplySpan::Text(t) => plain.push_str(t),
            ReplySpan::Link { text, .. } => plain.push_str(text),
            ReplySpan::Mention { name, .. } => {
                plain.push('@');
                plain.push_str(name);
            }
            ReplySpan::Emote { name, .. } => plain.push_str(name),
            ReplySpan::Time { text, .. } => plain.push_str(text),
        }
    }
    (plain, spans)
}

fn unwrap_web_content(raw: &str) -> String {
    if raw.trim_start().starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw)
        && let Some(web) = map.get("web").and_then(Value::as_str)
        && !web.is_empty()
    {
        return web.to_owned();
    }
    raw.to_owned()
}

fn strip_optional_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(str::trim)
        .unwrap_or(trimmed)
}

fn validated_url_target(raw: &str) -> Option<RichTarget> {
    let url = normalize_url(raw)?;
    classify_url(&url)?;
    Some(RichTarget::Url(url))
}

fn push_text(spans: &mut Vec<ReplySpan>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(ReplySpan::Text(last)) = spans.last_mut() {
        last.push_str(text);
    } else {
        spans.push(ReplySpan::Text(text.to_owned()));
    }
}

/// Scan a plain-text segment for bare URLs and standalone BV / av / cv ids.
pub(crate) fn scan_plain_segment(seg: &str, out: &mut Vec<ReplySpan>) {
    if seg.is_empty() {
        return;
    }
    struct Hit {
        start: usize,
        end: usize,
        span: ReplySpan,
    }

    let mut hits: Vec<Hit> = Vec::new();
    for (start, end) in find_bare_urls(seg) {
        let raw = &seg[start..end];
        if let Some(target) = validated_url_target(raw) {
            hits.push(Hit {
                start,
                end,
                span: ReplySpan::Link {
                    text: raw.to_owned(),
                    target: Some(target),
                },
            });
        }
    }

    let overlaps = |hits: &[Hit], start: usize, end: usize| {
        hits.iter().any(|h| h.start < end && start < h.end)
    };
    for (start, end, url) in find_bili_ids(seg) {
        if overlaps(&hits, start, end) {
            continue;
        }
        hits.push(Hit {
            start,
            end,
            span: ReplySpan::Link {
                text: seg[start..end].to_owned(),
                target: Some(RichTarget::Url(url)),
            },
        });
    }

    if hits.is_empty() {
        push_text(out, seg);
        return;
    }

    hits.sort_by_key(|h| h.start);
    let mut cursor = 0usize;
    for hit in hits {
        if hit.start < cursor {
            continue;
        }
        if hit.start > cursor {
            push_text(out, &seg[cursor..hit.start]);
        }
        out.push(hit.span);
        cursor = hit.end;
    }
    if cursor < seg.len() {
        push_text(out, &seg[cursor..]);
    }
}

/// Find standalone `BV1[A-Za-z0-9]{9}`, `av<digits>` and `cv<digits>` tokens
/// (non-zero ids, bounded away from ASCII alphanumeric and `_`).
fn find_bili_ids(text: &str) -> Vec<(usize, usize, String)> {
    let bytes = text.as_bytes();
    let glued = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if i > 0 && glued(bytes[i - 1]) {
            i += 1;
            continue;
        }
        // BV1 + 9 ASCII alphanumerics (12 bytes total)
        if i + 12 <= bytes.len()
            && bytes[i].eq_ignore_ascii_case(&b'b')
            && bytes[i + 1].eq_ignore_ascii_case(&b'v')
            && bytes[i + 2] == b'1'
            && bytes[i + 3..i + 12].iter().all(u8::is_ascii_alphanumeric)
            && bytes.get(i + 12).is_none_or(|b| !glued(*b))
        {
            let bvid = &text[i..i + 12];
            out.push((i, i + 12, format!("https://www.bilibili.com/video/{bvid}")));
            i += 12;
            continue;
        }
        // av<digits> or cv<digits>
        if i + 3 <= bytes.len()
            && (bytes[i].eq_ignore_ascii_case(&b'a') || bytes[i].eq_ignore_ascii_case(&b'c'))
            && bytes[i + 1].eq_ignore_ascii_case(&b'v')
            && bytes[i + 2].is_ascii_digit()
        {
            let mut end = i + 2;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if bytes.get(end).is_none_or(|b| !glued(*b))
                && let Ok(num) = text[i + 2..end].parse::<u64>()
                && num > 0
            {
                let url = if bytes[i].eq_ignore_ascii_case(&b'a') {
                    format!("https://www.bilibili.com/video/av{num}")
                } else {
                    format!("https://www.bilibili.com/read/cv{num}")
                };
                out.push((i, end, url));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use crate::session::{Secret, Session};
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn ok(data: Value) -> Value {
        json!({"code": 0, "message": "0", "data": data})
    }

    fn sample_item(id: u64, cursor: Value, title: &str, content: &str) -> Value {
        json!({
            "id": id,
            "cursor": cursor,
            "title": title,
            "content": content,
            "time_at": "2026-12-22 10:00:00",
            "card_link": ""
        })
    }

    async fn query_of(server: &MockServer, route: &str) -> Vec<String> {
        let requests = server.received_requests().await.expect("requests");
        let req = requests
            .iter()
            .find(|r| r.url.path() == route)
            .expect("request sent");
        req.url
            .query()
            .unwrap_or("")
            .split('&')
            .map(str::to_owned)
            .collect()
    }

    fn load_test_session(client: &Client) {
        client.load_session(&Session::new(
            Secret::new("fixture-sess"),
            Secret::new("fixture-jct"),
            "10001".into(),
            "fixture-ck".into(),
            None,
            Secret::new("fixture-refresh"),
        ));
    }

    #[tokio::test]
    async fn sys_msg_page_first_and_next_do_not_end_early_when_under_page_size() {
        let server = MockServer::start().await;
        mount_nav(&server).await;

        // 19 items (< SYS_MSG_PAGE_SIZE=20) must STILL return next_cursor!
        let page1_items: Vec<Value> = (0..19u64)
            .map(|i| {
                let c = 1_705_288_500_000_000_000u64 - i * 1_000;
                sample_item(
                    100 + i,
                    json!(c),
                    "系统通知",
                    r#"{"web":"查看 https://www.bilibili.com/video/BV1GJ411x7h7"}"#,
                )
            })
            .collect();
        let expected_last_cursor = 1_705_288_500_000_000_000u64 - 18 * 1_000;

        Mock::given(method("GET"))
            .and(path("/x/sys-msg/query_notify_list"))
            .and(header("referer", "https://message.bilibili.com/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!(page1_items))))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page1 = client.sys_msg_page(None).await.expect("page 1");
        assert_eq!(page1.items.len(), 19);
        assert_eq!(page1.next_cursor, Some(expected_last_cursor));
        assert_eq!(page1.items[0].time_at, "2026-12-22 10:00:00");
        assert_eq!(
            page1.items[0].text,
            "查看 https://www.bilibili.com/video/BV1GJ411x7h7"
        );
        let q1 = query_of(&server, "/x/sys-msg/query_notify_list").await;
        assert!(q1.iter().any(|p| p == "page_size=20"), "{q1:?}");
        assert!(q1.iter().any(|p| p == "build=0"), "{q1:?}");
        assert!(q1.iter().any(|p| p == "mobi_app=web"), "{q1:?}");
        assert!(!q1.iter().any(|p| p.starts_with("cursor=")), "{q1:?}");
        assert!(!q1.iter().any(|p| p.starts_with("data_type=")), "{q1:?}");
        assert!(!q1.iter().any(|p| p.starts_with("w_rid")), "{q1:?}");

        // Page 2 with 13 items, using cursor_str fallback when cursor is 0/absent.
        let page2_last = expected_last_cursor - 50_000;
        let page2_items: Vec<Value> = (0..13u64)
            .map(|i| {
                let c = if i == 12 {
                    page2_last
                } else {
                    expected_last_cursor - (i + 1) * 1_000
                };
                json!({
                    "id": 200 + i,
                    "cursor": 0,
                    "cursor_str": c.to_string(),
                    "title": "第二页",
                    "content": "普通文本",
                    "time_at": "2026-12-21 09:00:00"
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path("/x/sys-msg/query_notify_list"))
            .and(header("referer", "https://message.bilibili.com/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!(page2_items))))
            .mount(&server)
            .await;

        let page2 = client
            .sys_msg_page(Some(expected_last_cursor))
            .await
            .expect("page 2");
        assert_eq!(page2.items.len(), 13);
        assert_eq!(page2.next_cursor, Some(page2_last));
        let reqs = server.received_requests().await.unwrap();
        let req2 = reqs
            .iter()
            .filter(|r| r.url.path() == "/x/sys-msg/query_notify_list")
            .nth(1)
            .unwrap();
        let q2: Vec<&str> = req2.url.query().unwrap_or("").split('&').collect();
        let want_cursor = format!("cursor={expected_last_cursor}");
        assert!(q2.contains(&want_cursor.as_str()), "{q2:?}");
        assert!(q2.contains(&"data_type=1"), "{q2:?}");
    }

    #[tokio::test]
    async fn sys_msg_page_stops_on_empty_null_zero_or_non_decreasing_cursor() {
        for (incoming, data) in [
            (None, Value::Null),
            (None, json!([])),
            (None, json!([sample_item(1, json!(0), "t", "c")])),
            (Some(500), json!([sample_item(2, json!(500), "same", "c")])),
            (
                Some(500),
                json!([sample_item(3, json!(600), "larger", "c")]),
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/sys-msg/query_notify_list"))
                .respond_with(ResponseTemplate::new(200).set_body_json(ok(data)))
                .mount(&server)
                .await;
            let page = mock_client(&server)
                .await
                .sys_msg_page(incoming)
                .await
                .expect("page");
            assert_eq!(page.next_cursor, None);
        }
    }

    #[tokio::test]
    async fn sys_msg_page_minus_101_maps_to_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/sys-msg/query_notify_list"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": -101, "message": "账号未登录", "data": null})),
            )
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .sys_msg_page(None)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn sys_msg_update_cursor_sends_params_referer_and_maps_errors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/sys-msg/update_cursor"))
            .and(header("referer", "https://message.bilibili.com/"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        // Without session cookie, returns NotLoggedIn without hitting network.
        let err = client
            .sys_msg_update_cursor(1_705_288_500_000_000_000)
            .await
            .expect_err("missing csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        load_test_session(&client);
        client
            .sys_msg_update_cursor(1_705_288_500_000_000_000)
            .await
            .expect("ok");
        let q = query_of(&server, "/x/sys-msg/update_cursor").await;
        for want in [
            "cursor=1705288500000000000",
            "has_up=0",
            "build=0",
            "mobi_app=web",
            "csrf=fixture-jct",
        ] {
            assert!(q.iter().any(|p| p == want), "{want} missing in {q:?}");
        }
        assert!(!q.iter().any(|p| p.starts_with("w_rid")), "{q:?}");

        // -111 -> CsrfInvalid
        let server_csrf = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/sys-msg/update_cursor"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": -111, "message": "csrf error"})),
            )
            .mount(&server_csrf)
            .await;
        let client = mock_client(&server_csrf).await;
        load_test_session(&client);
        let err = client.sys_msg_update_cursor(123).await.expect_err("-111");
        assert!(
            matches!(
                err,
                Error::CsrfInvalid {
                    op: "sys_msg_update_cursor"
                }
            ),
            "{err:?}"
        );

        // -101 -> NotLoggedIn
        let server_login = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/sys-msg/update_cursor"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": -101, "message": "账号未登录"})),
            )
            .mount(&server_login)
            .await;
        let client = mock_client(&server_login).await;
        load_test_session(&client);
        let err = client.sys_msg_update_cursor(123).await.expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[test]
    fn parse_content_unwraps_json_web_and_inline_links() {
        let raw = r#"{"web":"您的投稿#{《测试视频》}{\"https://www.bilibili.com/video/BV1GJ411x7h7\"}已通过，点#{这里}{//www.bilibili.com/read/cv41358718}查看"}"#;
        let (text, spans) = parse_sys_msg_content(raw, "");
        assert_eq!(text, "您的投稿《测试视频》已通过，点这里查看");
        assert_eq!(
            spans,
            vec![
                ReplySpan::Text("您的投稿".into()),
                ReplySpan::Link {
                    text: "《测试视频》".into(),
                    target: Some(RichTarget::Url(
                        "https://www.bilibili.com/video/BV1GJ411x7h7".into()
                    )),
                },
                ReplySpan::Text("已通过，点".into()),
                ReplySpan::Link {
                    text: "这里".into(),
                    target: Some(RichTarget::Url(
                        "https://www.bilibili.com/read/cv41358718".into()
                    )),
                },
                ReplySpan::Text("查看".into()),
            ]
        );
    }

    #[test]
    fn parse_content_scans_bare_urls_and_bili_ids_without_splitting_urls() {
        let raw = "直链 https://www.bilibili.com/video/BV1GJ411x7h7 和 BV1xx411c7mD、av170001、cv12345 以及无效 av0 fooBV1xx411c7mD";
        let (text, spans) = parse_sys_msg_content(raw, "");
        assert_eq!(text, raw);
        assert_eq!(
            spans,
            vec![
                ReplySpan::Text("直链 ".into()),
                ReplySpan::Link {
                    text: "https://www.bilibili.com/video/BV1GJ411x7h7".into(),
                    target: Some(RichTarget::Url(
                        "https://www.bilibili.com/video/BV1GJ411x7h7".into()
                    )),
                },
                ReplySpan::Text(" 和 ".into()),
                ReplySpan::Link {
                    text: "BV1xx411c7mD".into(),
                    target: Some(RichTarget::Url(
                        "https://www.bilibili.com/video/BV1xx411c7mD".into()
                    )),
                },
                ReplySpan::Text("、".into()),
                ReplySpan::Link {
                    text: "av170001".into(),
                    target: Some(RichTarget::Url(
                        "https://www.bilibili.com/video/av170001".into()
                    )),
                },
                ReplySpan::Text("、".into()),
                ReplySpan::Link {
                    text: "cv12345".into(),
                    target: Some(RichTarget::Url(
                        "https://www.bilibili.com/read/cv12345".into()
                    )),
                },
                ReplySpan::Text(" 以及无效 av0 fooBV1xx411c7mD".into()),
            ]
        );
    }

    #[test]
    fn parse_content_falls_back_on_invalid_inline_url_and_appends_card_link_only_when_needed() {
        // Invalid javascript: inline link degrades to plain text; card_link is appended.
        let (text, spans) = parse_sys_msg_content(
            r#"请查看#{链接}{"javascript:alert(1)"}"#,
            "https://www.bilibili.com/h5/notice",
        );
        assert_eq!(text, "请查看链接 查看详情");
        assert_eq!(
            spans,
            vec![
                ReplySpan::Text("请查看链接 ".into()),
                ReplySpan::Link {
                    text: "查看详情".into(),
                    target: Some(RichTarget::Url("https://www.bilibili.com/h5/notice".into())),
                },
            ]
        );

        // When body already has a link, card_link is NOT appended.
        let (text2, spans2) = parse_sys_msg_content(
            "点 https://example.com/a",
            "https://www.bilibili.com/h5/notice",
        );
        assert_eq!(text2, "点 https://example.com/a");
        assert_eq!(spans2.len(), 2);

        // Stray `#{` before a real `#{text}{url}` is preserved as plain text.
        let (text3, spans3) = parse_sys_msg_content("前缀 #{残缺 #{有效}{https://example.com}", "");
        assert_eq!(text3, "前缀 #{残缺 有效");
        assert_eq!(
            spans3,
            vec![
                ReplySpan::Text("前缀 #{残缺 ".into()),
                ReplySpan::Link {
                    text: "有效".into(),
                    target: Some(RichTarget::Url("https://example.com".into())),
                },
            ]
        );

        // Stray `#{foo}` followed by `{bar}{url}` must not swallow text across `}`.
        let (text4, spans4) = parse_sys_msg_content("#{甲} 中文 {乙}{https://example.com/a}", "");
        assert_eq!(text4, "#{甲} 中文 {乙}{https://example.com/a}");
        assert_eq!(
            spans4,
            vec![
                ReplySpan::Text("#{甲} 中文 {乙}{".into()),
                ReplySpan::Link {
                    text: "https://example.com/a".into(),
                    target: Some(RichTarget::Url("https://example.com/a".into())),
                },
                ReplySpan::Text("}".into()),
            ]
        );

        // Unclosed `#{a}{...` before a valid `#{b}{url}` preserves the prefix and parses `#{b}`.
        let (text5, spans5) =
            parse_sys_msg_content("#{甲}{未闭合 #{乙}{\"https://example.com/b\"}", "");
        assert_eq!(text5, "#{甲}{未闭合 乙");
        assert_eq!(
            spans5,
            vec![
                ReplySpan::Text("#{甲}{未闭合 ".into()),
                ReplySpan::Link {
                    text: "乙".into(),
                    target: Some(RichTarget::Url("https://example.com/b".into())),
                },
            ]
        );

        // Unclosed `#{` / `#{a}{` with CJK never panics or loops.
        let (text6, spans6) = parse_sys_msg_content("头部 #{无闭合", "");
        assert_eq!(text6, "头部 #{无闭合");
        assert_eq!(spans6, vec![ReplySpan::Text("头部 #{无闭合".into())]);
        let (text7, spans7) = parse_sys_msg_content("#{有头}{无尾 BV1GJ411x7h7", "");
        assert_eq!(text7, "#{有头}{无尾 BV1GJ411x7h7");
        assert_eq!(
            spans7,
            vec![
                ReplySpan::Text("#{有头}{无尾 ".into()),
                ReplySpan::Link {
                    text: "BV1GJ411x7h7".into(),
                    target: Some(RichTarget::Url(
                        "https://www.bilibili.com/video/BV1GJ411x7h7".into()
                    )),
                },
            ]
        );
    }
}
