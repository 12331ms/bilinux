//! Comments: main-thread cursor (`GET /x/v2/reply/wbi/main`, WBI) and
//! child-thread pages (`GET /x/v2/reply/reply`, unsigned). The comment
//! subject is a [`ReplyTarget`] (`oid` + `type`): archives are `type=1`
//! with `oid=aid`; dynamics carry their own pair in
//! `basic.comment_type` / `basic.comment_id_str`.
//!
//! Offset strings are opaque: the next page sends the previous
//! `next_offset` verbatim inside `pagination_str={"offset":…}`. End of the
//! main thread is `cursor.is_end` or an empty/missing `next_offset` — never
//! `all_count`. Codes 12002 and 12061 (article whose UP closed comments)
//! are mapped to [`Error::CommentsClosed`]; 12009 (illegal `type`) stays
//! [`Error::Api`].

use serde_json::{Map, Value};

use crate::client::Client;
use crate::dynamics::{DynPic, value_bool};
use crate::error::{Error, Result};
use crate::feed::https_cover;
use crate::rich_link::{RichTarget, find_bare_urls, find_timestamps, normalize_url};
use crate::video_ref::{ParsedInput, exact_aid, exact_bvid, parse_input};

/// 评论区已关闭.
const COMMENTS_CLOSED: i64 = 12002;
/// UP主已关闭评论区 (articles, 2026-11-21 probe).
const ARTICLE_COMMENTS_CLOSED: i64 = 12061;

/// Child-thread page size sent as `ps`.
pub const REPLY_CHILDREN_PS: u32 = 20;

/// Comment subject: `oid` + `type` as sent to both reply endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplyTarget {
    pub oid: u64,
    /// The endpoints' `type` parameter (1 = archive, 11 = picture dynamic,
    /// 17 = text / forward dynamic, …).
    pub kind: u32,
}

impl ReplyTarget {
    /// Video archive comments: `type=1`, `oid=aid`.
    pub fn archive(aid: u64) -> Self {
        Self { oid: aid, kind: 1 }
    }
}

/// Main-thread sort. Mapped to `mode` on `wbi/main`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplySort {
    /// `mode=3` (hot).
    Hot,
    /// `mode=2` (time).
    Time,
}

impl ReplySort {
    fn mode(self) -> &'static str {
        match self {
            ReplySort::Hot => "3",
            ReplySort::Time => "2",
        }
    }
}

/// One run of the comment body: plain text, an emote, an @ mention, a link
/// (`content.jump_url` key or bare URL), or a timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplySpan {
    Text(String),
    /// `large` is `meta.size == 2` (40 px); otherwise small (20 px).
    /// `anim_url` prefers `webp_url` over `gif_url` (or `url` if `.gif`/`.webp`).
    Emote {
        name: String,
        url: String,
        anim_url: Option<String>,
        large: bool,
    },
    /// `mid == 0` (unknown) is shown but not followable.
    Mention {
        name: String,
        mid: i64,
    },
    /// `text` is what to show: `▶ <title>` for video keys, otherwise the
    /// message text. `target == None` is highlighted but not followable.
    Link {
        text: String,
        target: Option<RichTarget>,
    },
    /// `m:ss` / `h:mm:ss` in the message; `secs` is the offset in seconds.
    Time {
        text: String,
        secs: u32,
    },
}

/// The logged-in viewer's vote on one comment (item `action`: 0 / 1 / 2).
/// Only non-zero when the request carried the login cookie.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReplyAction {
    #[default]
    None,
    Liked,
    Disliked,
}

impl ReplyAction {
    /// `1` → liked, `2` → disliked, anything else → none.
    fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Liked,
            2 => Self::Disliked,
            _ => Self::None,
        }
    }
}

/// Comment author. `mid` comes from `member.mid` (a string in the payload).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ReplyAuthor {
    pub mid: i64,
    pub name: String,
    pub face: String,
    pub level: u8,
    pub is_senior_member: bool,
    /// `member.vip.nickname_color`, only when `vipStatus == 1` and the value
    /// is a `#RRGGBB` string.
    pub vip_color: Option<String>,
}

impl std::fmt::Debug for ReplyAuthor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplyAuthor")
            .field("mid", &self.mid)
            .field("level", &self.level)
            .finish_non_exhaustive()
    }
}

/// One comment (root or child). `preview` is the server's nested preview
/// of child replies (at most 3) and is not a pagination cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub rpid: i64,
    pub author: ReplyAuthor,
    /// `content.message` verbatim.
    pub text: String,
    pub spans: Vec<ReplySpan>,
    pub like: u64,
    pub ctime: i64,
    pub reply_count: u32,
    pub location: Option<String>,
    pub preview: Vec<Reply>,
    /// Root comment rpid; 0 for a root comment itself.
    pub root: u64,
    /// Direct parent rpid; equals `root` when replying to the root.
    pub parent: u64,
    /// First child reply of this conversation chain; 0 when absent.
    pub dialog: u64,
    /// `card_label[].text_content` (e.g. "UP主觉得很赞"), empty ones dropped.
    pub labels: Vec<String>,
    /// `up_action.reply`: the uploader replied in this thread.
    pub up_replied: bool,
    /// `content.pictures[]` (`img_src` / `img_width` / `img_height`).
    pub pictures: Vec<DynPic>,
    /// The viewer's vote (`action`).
    pub action: ReplyAction,
}

/// One page of the main comment thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplyPage {
    pub top: Vec<Reply>,
    pub items: Vec<Reply>,
    /// Opaque cursor for the next request; `None` when the thread is done.
    pub next_offset: Option<String>,
    pub is_end: bool,
    pub total: Option<u64>,
    /// `data.upper.mid` (uploader of the subject); 0 when missing.
    pub upper_mid: u64,
    /// `data.control.input_disable`: new comments are not accepted.
    pub input_disabled: bool,
    /// `data.control.upload_picture_icon_state == 3` (HIDE): the web hides
    /// the image button. 0 / 1 / 2 and missing are false.
    pub pictures_hidden: bool,
}

/// One page of a child thread (`pn`/`ps`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplyChildPage {
    pub items: Vec<Reply>,
    /// Requested 1-based page number.
    pub page: u32,
    pub total: u32,
    pub is_end: bool,
    /// `data.upper.mid` (uploader of the subject); 0 when missing.
    pub upper_mid: u64,
    /// `data.root`: the thread's root comment (no preview children);
    /// `None` when missing or unparseable (e.g. deleted).
    pub root: Option<Reply>,
}

impl Client {
    /// Main comment thread of `target`. `offset` is the previous page's
    /// `next_offset` verbatim; `None` or `""` requests the first page and
    /// omits `pagination_str`.
    pub async fn replies(
        &self,
        target: ReplyTarget,
        sort: ReplySort,
        offset: Option<&str>,
    ) -> Result<ReplyPage> {
        const OP: &str = "reply_main";
        let url = format!("{}/x/v2/reply/wbi/main", self.config().api_base);
        let mut params = vec![
            ("oid", target.oid.to_string()),
            ("type", target.kind.to_string()),
            ("mode", sort.mode().to_owned()),
        ];
        if let Some(off) = offset.filter(|s| !s.is_empty()) {
            let pagination_str = serde_json::json!({ "offset": off }).to_string();
            params.push(("pagination_str", pagination_str));
        }
        match self.get_signed::<Value>(&url, &params).await {
            Ok(data) => Ok(parse_main_page(&data)),
            Err(Error::Api {
                code: COMMENTS_CLOSED | ARTICLE_COMMENTS_CLOSED,
                ..
            }) => Err(Error::CommentsClosed { op: OP }),
            Err(e) => Err(e),
        }
    }

    /// Child comments under `root_rpid`. `page` is 1-based; values below 1
    /// are sent as 1. `ps` is always [`REPLY_CHILDREN_PS`].
    pub async fn reply_children(
        &self,
        target: ReplyTarget,
        root_rpid: i64,
        page: u32,
    ) -> Result<ReplyChildPage> {
        const OP: &str = "reply_children";
        let pn = page.max(1);
        let url = format!("{}/x/v2/reply/reply", self.config().api_base);
        let params = [
            ("oid", target.oid.to_string()),
            ("type", target.kind.to_string()),
            ("root", root_rpid.to_string()),
            ("pn", pn.to_string()),
            ("ps", REPLY_CHILDREN_PS.to_string()),
        ];
        match self.get_json::<Value>(&url, &params).await {
            Ok(data) => Ok(parse_child_page(&data, pn)),
            Err(Error::Api {
                code: COMMENTS_CLOSED | ARTICLE_COMMENTS_CLOSED,
                ..
            }) => Err(Error::CommentsClosed { op: OP }),
            Err(e) => Err(e),
        }
    }
}

/// `upload_picture_icon_state` value hiding the image button.
const PICTURE_ICON_HIDE: i64 = 3;

fn parse_main_page(data: &Value) -> ReplyPage {
    let top = parse_reply_list(data.get("top_replies"), true);
    let items = parse_reply_list(data.get("replies"), true);
    let cursor = data.get("cursor");
    let next_offset = cursor
        .and_then(|c| c.get("pagination_reply"))
        .and_then(|p| p.get("next_offset"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let cursor_end = cursor
        .and_then(|c| c.get("is_end"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_end = cursor_end || next_offset.is_none();
    let total = cursor.and_then(|c| opt_u64(c.get("all_count")));
    ReplyPage {
        top,
        items,
        next_offset: if is_end { None } else { next_offset },
        is_end,
        total,
        upper_mid: upper_mid(data),
        input_disabled: data
            .get("control")
            .and_then(|c| c.get("input_disable"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        pictures_hidden: data
            .get("control")
            .is_some_and(|c| i64_field(c, "upload_picture_icon_state") == PICTURE_ICON_HIDE),
    }
}

fn upper_mid(data: &Value) -> u64 {
    data.get("upper").map(|u| u64_field(u, "mid")).unwrap_or(0)
}

fn parse_child_page(data: &Value, pn: u32) -> ReplyChildPage {
    let items = parse_reply_list(data.get("replies"), false);
    let page_obj = data.get("page");
    let num = page_obj.and_then(|p| as_u32(p.get("num"))).unwrap_or(0);
    let count = page_obj.and_then(|p| as_u32(p.get("count"))).unwrap_or(0);
    let is_end = items.is_empty() || num == 0 || pn.saturating_mul(REPLY_CHILDREN_PS) >= count;
    ReplyChildPage {
        items,
        page: pn,
        total: count,
        is_end,
        upper_mid: upper_mid(data),
        root: data.get("root").and_then(|r| parse_reply(r, false)),
    }
}

fn parse_reply_list(value: Option<&Value>, include_preview: bool) -> Vec<Reply> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| parse_reply(v, include_preview))
        .collect()
}

/// One comment item as returned by the list endpoints (and `reply/add`'s
/// `data.reply`). `None` when it has no rpid.
pub(crate) fn parse_reply(value: &Value, include_preview: bool) -> Option<Reply> {
    let rpid = i64_field(value, "rpid");
    if rpid == 0 {
        return None;
    }
    let member = value.get("member");
    let member_mid = member
        .map(|m| i64_field(m, "mid"))
        .filter(|m| *m != 0)
        .unwrap_or_else(|| i64_field(value, "mid"));
    let author = ReplyAuthor {
        mid: member_mid,
        name: member
            .map(|m| str_field(m, "uname"))
            .unwrap_or("")
            .to_owned(),
        face: member
            .map(|m| https_cover(str_field(m, "avatar")))
            .unwrap_or_default(),
        level: member
            .and_then(|m| m.get("level_info"))
            .and_then(|l| l.get("current_level"))
            .and_then(as_u8)
            .unwrap_or(0),
        is_senior_member: member.and_then(|m| crate::space::badge_code(&m["is_senior_member"]))
            == Some(1),
        vip_color: member.and_then(vip_color),
    };
    let content = value.get("content");
    let text = content
        .map(|c| str_field(c, "message"))
        .unwrap_or("")
        .to_owned();
    let spans = match content {
        Some(c) => parse_spans(
            &text,
            c.get("emote").and_then(Value::as_object),
            c.get("members").and_then(Value::as_array),
            c.get("at_name_to_mid").and_then(Value::as_object),
            c.get("jump_url").and_then(Value::as_object),
        ),
        None => vec![ReplySpan::Text(text.clone())],
    };
    let location = value
        .get("reply_control")
        .and_then(|c| c.get("location"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let preview = if include_preview {
        let mut nested = parse_reply_list(value.get("replies"), false);
        nested.truncate(3);
        nested
    } else {
        Vec::new()
    };
    Some(Reply {
        rpid,
        author,
        text,
        spans,
        like: u64_field(value, "like"),
        ctime: i64_field(value, "ctime"),
        reply_count: u32_field(value, "rcount"),
        location,
        preview,
        root: u64_field(value, "root"),
        parent: u64_field(value, "parent"),
        dialog: u64_field(value, "dialog"),
        labels: card_labels(value.get("card_label")),
        up_replied: value
            .get("up_action")
            .and_then(|a| a.get("reply"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        pictures: content
            .map(|c| reply_pictures(c.get("pictures")))
            .unwrap_or_default(),
        action: ReplyAction::from_code(i64_field(value, "action")),
    })
}

/// `member.vip.nickname_color` when the vip is active (`vipStatus == 1`) and
/// the color is a plain `#RRGGBB`.
fn vip_color(member: &Value) -> Option<String> {
    let vip = member.get("vip")?;
    if i64_field(vip, "vipStatus") != 1 {
        return None;
    }
    let color = str_field(vip, "nickname_color");
    let hex = color.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| color.to_owned())
}

fn card_labels(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|l| str_field(l, "text_content").trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn reply_pictures(value: Option<&Value>) -> Vec<DynPic> {
    let dim = |p: &Value, key: &str| u32::try_from(i64_field(p, key).max(0)).unwrap_or(0);
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let url = str_field(p, "img_src");
            if url.is_empty() {
                return None;
            }
            Some(DynPic {
                url: https_cover(url),
                width: dim(p, "img_width"),
                height: dim(p, "img_height"),
            })
        })
        .collect()
}

fn parse_spans(
    message: &str,
    emote: Option<&Map<String, Value>>,
    members: Option<&Vec<Value>>,
    at_name_to_mid: Option<&Map<String, Value>>,
    jump_url: Option<&Map<String, Value>>,
) -> Vec<ReplySpan> {
    struct Mark {
        start: usize,
        end: usize,
        span: ReplySpan,
        /// `match_once` key index: only its first accepted occurrence counts.
        once: Option<usize>,
    }

    let mut marks = Vec::new();
    if let Some(emote) = emote {
        for (key, val) in emote {
            if key.is_empty() {
                continue;
            }
            let (url, anim_url) = crate::feed::resolve_emote_urls(
                str_field(val, "url"),
                str_field(val, "webp_url"),
                str_field(val, "gif_url"),
            );
            let large = val
                .get("meta")
                .map(|m| i64_field(m, "size") == 2)
                .unwrap_or(false);
            let mut from = 0;
            while let Some(pos) = message[from..].find(key.as_str()) {
                let start = from + pos;
                let end = start + key.len();
                marks.push(Mark {
                    start,
                    end,
                    span: ReplySpan::Emote {
                        name: key.clone(),
                        url: url.clone(),
                        anim_url: anim_url.clone(),
                        large,
                    },
                    once: None,
                });
                from = end;
            }
        }
    }

    let mut mentions: Vec<(String, i64)> = Vec::new();
    if let Some(members) = members {
        for m in members {
            let name = str_field(m, "uname");
            if name.is_empty() {
                continue;
            }
            mentions.push((name.to_owned(), i64_field(m, "mid")));
        }
    }
    if let Some(map) = at_name_to_mid {
        for (name, mid_val) in map {
            if name.is_empty() {
                continue;
            }
            let mid = value_i64(mid_val);
            if let Some(existing) = mentions.iter_mut().find(|(n, _)| n == name) {
                if existing.1 == 0 {
                    existing.1 = mid;
                }
            } else {
                mentions.push((name.clone(), mid));
            }
        }
    }
    mentions.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    for (name, mid) in &mentions {
        let needle = format!("@{name}");
        let mut from = 0;
        while let Some(pos) = message[from..].find(&needle) {
            let start = from + pos;
            let end = start + needle.len();
            marks.push(Mark {
                start,
                end,
                span: ReplySpan::Mention {
                    name: name.clone(),
                    mid: *mid,
                },
                once: None,
            });
            from = end;
        }
    }

    // Keys sorted longest first so equal-start ties already prefer them;
    // search words (`extra.is_word_search`) are plain text (not marked).
    let mut keywords: Vec<(&str, &Value)> = jump_url
        .into_iter()
        .flatten()
        .filter(|(k, v)| !k.is_empty() && !is_word_search(v))
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    keywords.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    for (index, (keyword, value)) in keywords.into_iter().enumerate() {
        let span = jump_span(keyword, value);
        let once = value.get("match_once").is_some_and(value_bool);
        let mut from = 0;
        while let Some(pos) = message[from..].find(keyword) {
            let start = from + pos;
            let end = start + keyword.len();
            marks.push(Mark {
                start,
                end,
                span: span.clone(),
                once: once.then_some(index),
            });
            from = end;
        }
    }

    // Bare URLs and timestamps never overlap anything found above (nor
    // each other: timestamps inside a URL belong to the URL).
    let overlaps = |marks: &[Mark], start: usize, end: usize| {
        marks.iter().any(|m| m.start < end && start < m.end)
    };
    for (start, end) in find_bare_urls(message) {
        if overlaps(&marks, start, end) {
            continue;
        }
        let raw = &message[start..end];
        marks.push(Mark {
            start,
            end,
            span: ReplySpan::Link {
                text: raw.to_owned(),
                target: normalize_url(raw).map(RichTarget::Url),
            },
            once: None,
        });
    }
    for (start, end, secs) in find_timestamps(message) {
        if overlaps(&marks, start, end) {
            continue;
        }
        marks.push(Mark {
            start,
            end,
            span: ReplySpan::Time {
                text: message[start..end].to_owned(),
                secs,
            },
            once: None,
        });
    }

    if marks.is_empty() {
        return vec![ReplySpan::Text(message.to_owned())];
    }

    marks.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    let mut accepted = Vec::new();
    let mut used_once = Vec::new();
    let mut cursor = 0usize;
    for mark in marks {
        if mark.start < cursor {
            continue;
        }
        if let Some(key) = mark.once {
            if used_once.contains(&key) {
                continue;
            }
            used_once.push(key);
        }
        cursor = mark.end;
        accepted.push(mark);
    }

    let mut spans = Vec::new();
    let mut pos = 0usize;
    for mark in accepted {
        if mark.start > pos {
            spans.push(ReplySpan::Text(message[pos..mark.start].to_owned()));
        }
        pos = mark.end;
        spans.push(mark.span);
    }
    if pos < message.len() {
        spans.push(ReplySpan::Text(message[pos..].to_owned()));
    }
    if spans.is_empty() {
        vec![ReplySpan::Text(message.to_owned())]
    } else {
        spans
    }
}

/// `jump_url[k].extra.is_word_search`: a search keyword, shown as text.
fn is_word_search(value: &Value) -> bool {
    value
        .get("extra")
        .and_then(|e| e.get("is_word_search"))
        .is_some_and(value_bool)
}

/// Link span of one `jump_url` key. Video keys (BV / av / video URL) show
/// `▶ <title>` (the key when the title is empty) and open the video; other
/// keys open `pc_url`, else the key itself when it is a URL.
fn jump_span(key: &str, value: &Value) -> ReplySpan {
    if let Some(url) = video_key_url(key) {
        let title = str_field(value, "title").trim();
        let shown = if title.is_empty() { key } else { title };
        return ReplySpan::Link {
            text: format!("▶ {shown}"),
            target: Some(RichTarget::Url(url)),
        };
    }
    let target = normalize_url(str_field(value, "pc_url"))
        .or_else(|| normalize_url(key))
        .map(RichTarget::Url);
    ReplySpan::Link {
        text: key.to_owned(),
        target,
    }
}

/// Watch URL for a BV / av key or a video URL key.
fn video_key_url(key: &str) -> Option<String> {
    if let Some(bvid) = exact_bvid(key) {
        return Some(format!("https://www.bilibili.com/video/{bvid}"));
    }
    if let Some(aid) = exact_aid(key) {
        return Some(format!("https://www.bilibili.com/video/av{aid}"));
    }
    let url = normalize_url(key)?;
    matches!(parse_input(&url), Some(ParsedInput::Video(_))).then_some(url)
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    match v.get(key) {
        Some(Value::String(s)) => s,
        _ => "",
    }
}

fn value_i64(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|u| i64::try_from(u).unwrap_or(0)))
            .unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

pub(crate) fn i64_field(v: &Value, key: &str) -> i64 {
    v.get(key).map(value_i64).unwrap_or(0)
}

fn u64_field(v: &Value, key: &str) -> u64 {
    match v.get(key) {
        Some(Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_i64().map(|i| i.max(0) as u64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn u32_field(v: &Value, key: &str) -> u32 {
    u32::try_from(u64_field(v, key)).unwrap_or(u32::MAX)
}

fn as_u32(v: Option<&Value>) -> Option<u32> {
    v.map(value_i64).and_then(|n| u32::try_from(n.max(0)).ok())
}

fn as_u8(v: &Value) -> Option<u8> {
    u8::try_from(value_i64(v).max(0)).ok()
}

fn opt_u64(v: Option<&Value>) -> Option<u64> {
    match v {
        Some(Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_i64().and_then(|i| u64::try_from(i).ok())),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const AID: u64 = 80_433_022;
    const OFFSET: &str = "opaque-off-42";

    fn envelope(data: Value) -> Value {
        json!({"code": 0, "message": "0", "data": data})
    }

    fn reply_item(rpid: i64, message: &str) -> Value {
        json!({
            "rpid": rpid,
            "mid": 11,
            "like": 4,
            "ctime": 1_700_000_000,
            "rcount": 2,
            "member": {
                "mid": "11",
                "uname": "评论者",
                "avatar": "http://i0.hdslb.com/bfs/face/a.jpg",
                "level_info": {"current_level": 5}
            },
            "content": {"message": message},
            "replies": [],
            "reply_control": {}
        })
    }

    #[test]
    fn reply_senior_member_requires_one_and_hides_avatar_in_debug() {
        let mut item = reply_item(42, "test");
        let author = parse_reply(&item, false).expect("reply").author;
        assert!(!author.is_senior_member);
        assert!(!format!("{author:?}").contains("hdslb.com"));
        for (flag, expected) in [
            (json!(1), true),
            (json!("1"), true),
            (json!(0), false),
            (json!(2), false),
            (json!(true), false),
            (json!(1.5), false),
        ] {
            item["member"]["is_senior_member"] = flag;
            let author = parse_reply(&item, false).expect("reply").author;
            assert_eq!(author.is_senior_member, expected);
        }
    }

    async fn mount_main(server: &MockServer, body: Value) {
        mount_nav(server).await;
        Mock::given(method("GET"))
            .and(path("/x/v2/reply/wbi/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn mount_children(server: &MockServer, body: Value) {
        Mock::given(method("GET"))
            .and(path("/x/v2/reply/reply"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn main_queries(server: &MockServer) -> Vec<String> {
        let reqs = server.received_requests().await.expect("recorded");
        reqs.iter()
            .filter(|r| r.url.path() == "/x/v2/reply/wbi/main")
            .map(|r| r.url.query().unwrap_or("").to_owned())
            .collect()
    }

    async fn child_queries(server: &MockServer) -> Vec<String> {
        let reqs = server.received_requests().await.expect("recorded");
        reqs.iter()
            .filter(|r| r.url.path() == "/x/v2/reply/reply")
            .map(|r| r.url.query().unwrap_or("").to_owned())
            .collect()
    }

    #[test]
    fn parse_spans_plain_text() {
        let spans = parse_spans("hello", None, None, None, None);
        assert_eq!(spans, vec![ReplySpan::Text("hello".into())]);
    }

    #[test]
    fn parse_spans_emote_and_mention() {
        let emote = serde_json::from_value::<Map<String, Value>>(json!({
            "[doge]": {"url": "http://i0.hdslb.com/bfs/emote/doge.png", "text": "[doge]"}
        }))
        .unwrap();
        let members = vec![json!({"uname": "Alice", "mid": "99"})];
        let at = serde_json::from_value::<Map<String, Value>>(json!({"Alice": 99})).unwrap();
        let spans = parse_spans(
            "hi [doge] @Alice !",
            Some(&emote),
            Some(&members),
            Some(&at),
            None,
        );
        assert_eq!(
            spans,
            vec![
                ReplySpan::Text("hi ".into()),
                ReplySpan::Emote {
                    name: "[doge]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/doge.png".into(),
                    anim_url: None,
                    large: false,
                },
                ReplySpan::Text(" ".into()),
                ReplySpan::Mention {
                    name: "Alice".into(),
                    mid: 99,
                },
                ReplySpan::Text(" !".into()),
            ]
        );
    }

    #[tokio::test]
    async fn replies_hot_first_page() {
        let server = MockServer::start().await;
        let mut item = reply_item(1, "正文 [doge]");
        item["content"]["emote"] = json!({
            "[doge]": {"url": "http://i0.hdslb.com/bfs/emote/doge.png"}
        });
        item["replies"] = json!([reply_item(11, "预览")]);
        item["reply_control"] = json!({"location": "IP属地：上海"});
        mount_main(
            &server,
            envelope(json!({
                "replies": [item],
                "top_replies": [reply_item(9, "置顶")],
                "cursor": {
                    "is_end": false,
                    "all_count": 239000,
                    "pagination_reply": {"next_offset": OFFSET}
                }
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect("page");
        assert_eq!(page.top.len(), 1);
        assert_eq!(page.top[0].rpid, 9);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].rpid, 1);
        assert_eq!(page.items[0].author.mid, 11);
        assert_eq!(page.items[0].author.name, "评论者");
        assert_eq!(
            page.items[0].author.face,
            "https://i0.hdslb.com/bfs/face/a.jpg"
        );
        assert_eq!(page.items[0].author.level, 5);
        assert_eq!(page.items[0].text, "正文 [doge]");
        assert_eq!(page.items[0].like, 4);
        assert_eq!(page.items[0].ctime, 1_700_000_000);
        assert_eq!(page.items[0].reply_count, 2);
        assert_eq!(page.items[0].location.as_deref(), Some("IP属地：上海"));
        assert_eq!(page.items[0].preview.len(), 1);
        assert_eq!(page.items[0].preview[0].rpid, 11);
        assert!(page.items[0].preview[0].preview.is_empty());
        assert_eq!(page.next_offset.as_deref(), Some(OFFSET));
        assert!(!page.is_end);
        assert_eq!(page.total, Some(239_000));
        match &page.items[0].spans[..] {
            [ReplySpan::Text(t), ReplySpan::Emote { name, .. }] => {
                assert_eq!(t, "正文 ");
                assert_eq!(name, "[doge]");
            }
            other => panic!("spans {other:?}"),
        }

        let queries = main_queries(&server).await;
        assert_eq!(queries.len(), 1);
        let q = &queries[0];
        assert!(q.contains("oid=80433022"), "{q}");
        assert!(q.split('&').any(|p| p == "type=1"), "{q}");
        assert!(q.contains("mode=3"), "{q}");
        assert!(q.contains("w_rid="), "replies must be WBI-signed, got {q}");
        assert!(
            !q.contains("pagination_str"),
            "first page must omit pagination_str, got {q}"
        );
    }

    #[tokio::test]
    async fn replies_passes_offset_verbatim() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            envelope(json!({
                "replies": [reply_item(1, "a"), reply_item(2, "b")],
                "top_replies": [],
                "cursor": {
                    "is_end": false,
                    "all_count": 40,
                    "pagination_reply": {"next_offset": OFFSET}
                }
            })),
        )
        .await;
        let client = mock_client(&server).await;
        let first = client
            .replies(ReplyTarget::archive(AID), ReplySort::Time, None)
            .await
            .expect("page1");
        assert_eq!(first.next_offset.as_deref(), Some(OFFSET));
        client
            .replies(
                ReplyTarget::archive(AID),
                ReplySort::Time,
                first.next_offset.as_deref(),
            )
            .await
            .expect("page2");
        let queries = main_queries(&server).await;
        assert_eq!(queries.len(), 2);
        assert!(
            !queries[0].contains("pagination_str"),
            "first page must omit pagination_str, got {}",
            queries[0]
        );
        assert!(
            queries[0].contains("mode=2"),
            "time sort, got {}",
            queries[0]
        );
        assert!(
            queries[1].contains(OFFSET),
            "page2 must carry the first page offset, got {}",
            queries[1]
        );
        assert!(queries[1].contains("pagination_str"), "{}", queries[1]);
        assert!(queries[1].contains("w_rid="), "{}", queries[1]);
    }

    #[tokio::test]
    async fn replies_empty_offset_omits_pagination_str() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            envelope(json!({
                "replies": [],
                "cursor": {"is_end": true, "pagination_reply": {}}
            })),
        )
        .await;
        mock_client(&server)
            .await
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, Some(""))
            .await
            .expect("empty offset");
        let queries = main_queries(&server).await;
        assert!(
            !queries[0].contains("pagination_str"),
            "empty offset is first page, got {}",
            queries[0]
        );
    }

    #[tokio::test]
    async fn replies_is_end_when_offset_empty() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            envelope(json!({
                "replies": [reply_item(1, "a"), reply_item(2, "b"), reply_item(3, "c")],
                "top_replies": [],
                "cursor": {
                    "is_end": true,
                    "all_count": 239000,
                    "pagination_reply": {"next_offset": null}
                }
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect("end");
        assert!(page.is_end);
        assert!(page.next_offset.is_none());
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.total, Some(239_000));
        assert!(page.top.is_empty());
    }

    #[tokio::test]
    async fn replies_empty_page_and_null_tops() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            envelope(json!({
                "replies": [],
                "top_replies": null,
                "cursor": {"is_end": true}
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect("empty");
        assert!(page.items.is_empty());
        assert!(page.top.is_empty());
        assert!(page.is_end);
        assert!(page.next_offset.is_none());
        assert!(page.total.is_none());
        assert!(!page.input_disabled);
    }

    #[tokio::test]
    async fn replies_missing_optional_fields() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            envelope(json!({
                "replies": [{
                    "rpid": 5,
                    "mid": 8,
                    "member": {"mid": "8", "uname": "裸"},
                    "content": {"message": "纯文本"}
                }],
                "cursor": {"is_end": false, "pagination_reply": {"next_offset": ""}}
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect("sparse");
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(item.rpid, 5);
        assert_eq!(item.author.mid, 8);
        assert_eq!(item.author.face, "");
        assert_eq!(item.author.level, 0);
        assert_eq!(item.text, "纯文本");
        assert_eq!(item.spans, vec![ReplySpan::Text("纯文本".into())]);
        assert!(item.location.is_none());
        assert!(item.preview.is_empty());
        assert!(page.is_end, "empty next_offset means end");
        assert!(page.next_offset.is_none());
    }

    #[tokio::test]
    async fn replies_minus_403_is_api() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            json!({"code": -403, "message": "访问权限不足", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect_err("403");
        match err {
            Error::Api { code: -403, .. } => {}
            other => panic!("unexpected {other}"),
        }
    }

    #[tokio::test]
    async fn replies_12002_is_comments_closed() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            json!({"code": 12002, "message": "该动态评论已关闭", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect_err("closed");
        match err {
            Error::CommentsClosed { op: "reply_main" } => {}
            other => panic!("unexpected {other}"),
        }
        let text = err.to_string();
        assert!(text.contains("reply_main"), "{text}");
        assert!(!text.contains("oid="), "{text}");
    }

    #[tokio::test]
    async fn replies_12061_is_comments_closed() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            json!({"code": 12061, "message": "UP主已关闭评论区", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .replies(
                ReplyTarget {
                    oid: 41358718,
                    kind: 12,
                },
                ReplySort::Hot,
                None,
            )
            .await
            .expect_err("closed");
        match err {
            Error::CommentsClosed { op: "reply_main" } => {}
            other => panic!("unexpected {other}"),
        }
    }

    #[tokio::test]
    async fn replies_12009_is_api_not_closed() {
        let server = MockServer::start().await;
        mount_main(
            &server,
            json!({"code": 12009, "message": "评论主体的type不合法", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect_err("type");
        match err {
            Error::Api { code: 12009, .. } => {}
            other => panic!("unexpected {other}"),
        }
    }

    #[tokio::test]
    async fn reply_children_parses_page() {
        let server = MockServer::start().await;
        mount_children(
            &server,
            envelope(json!({
                "replies": [reply_item(21, "子1"), reply_item(22, "子2")],
                "page": {"num": 1, "size": 20, "count": 40},
                "root": reply_item(1, "根")
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .reply_children(ReplyTarget::archive(AID), 1, 1)
            .await
            .expect("children");
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.page, 1);
        assert_eq!(page.total, 40);
        assert!(!page.is_end);
        assert_eq!(page.items[0].rpid, 21);
        assert!(page.items[0].preview.is_empty());
        let root = page.root.as_ref().expect("root");
        assert_eq!(root.rpid, 1);
        assert!(root.preview.is_empty());

        let queries = child_queries(&server).await;
        assert_eq!(queries.len(), 1);
        let q = &queries[0];
        assert!(q.contains("oid=80433022"), "{q}");
        assert!(q.split('&').any(|p| p == "type=1"), "{q}");
        assert!(q.contains("root=1"), "{q}");
        assert!(q.contains("pn=1"), "{q}");
        assert!(q.contains("ps=20"), "{q}");
        assert!(
            !q.contains("w_rid="),
            "reply_children must be unsigned, got {q}"
        );
    }

    #[tokio::test]
    async fn reply_children_empty_is_end() {
        let server = MockServer::start().await;
        mount_children(
            &server,
            envelope(json!({
                "replies": [],
                "page": {"num": 2, "size": 20, "count": 20}
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .reply_children(ReplyTarget::archive(AID), 1, 2)
            .await
            .expect("empty");
        assert!(page.items.is_empty());
        assert!(page.is_end);
        assert_eq!(page.page, 2);
        assert_eq!(page.total, 20);
    }

    #[tokio::test]
    async fn reply_children_page_zeros_is_end() {
        let server = MockServer::start().await;
        mount_children(
            &server,
            envelope(json!({
                "replies": [],
                "page": {"num": 0, "size": 0, "count": 0}
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .reply_children(ReplyTarget::archive(AID), 1, 2)
            .await
            .expect("zeros");
        assert!(page.is_end);
        assert!(page.items.is_empty());
        assert_eq!(page.total, 0);
        assert_eq!(page.page, 2);
    }

    #[tokio::test]
    async fn reply_children_count_math_is_end() {
        let server = MockServer::start().await;
        mount_children(
            &server,
            envelope(json!({
                "replies": [reply_item(21, "last")],
                "page": {"num": 2, "size": 20, "count": 21}
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .reply_children(ReplyTarget::archive(AID), 1, 2)
            .await
            .expect("last");
        assert!(page.is_end, "pn*ps >= count");
        assert_eq!(page.items.len(), 1);
    }

    #[tokio::test]
    async fn reply_children_missing_optional_fields() {
        let server = MockServer::start().await;
        mount_children(
            &server,
            envelope(json!({
                "replies": [{"rpid": 3, "content": {"message": "x"}}]
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .reply_children(ReplyTarget::archive(AID), 1, 1)
            .await
            .expect("sparse");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].author.mid, 0);
        assert!(page.items[0].location.is_none());
        assert!(page.is_end, "missing page.num is 0 → end");
        assert!(page.root.is_none(), "missing data.root");
    }

    #[test]
    fn reply_action_parses_known_values() {
        let parse =
            |v: Value| parse_reply(&json!({"rpid": 1, "action": v}), false).map(|r| r.action);
        assert_eq!(parse(json!(1)), Some(ReplyAction::Liked));
        assert_eq!(parse(json!(2)), Some(ReplyAction::Disliked));
        assert_eq!(parse(json!("2")), Some(ReplyAction::Disliked));
        assert_eq!(parse(json!(0)), Some(ReplyAction::None));
        assert_eq!(parse(json!(3)), Some(ReplyAction::None));
        assert_eq!(parse(json!(-1)), Some(ReplyAction::None));
        assert_eq!(parse(Value::Null), Some(ReplyAction::None));
        assert_eq!(
            parse_reply(&json!({"rpid": 1}), false).map(|r| r.action),
            Some(ReplyAction::None)
        );
    }

    #[tokio::test]
    async fn reply_children_12002_is_comments_closed() {
        let server = MockServer::start().await;
        mount_children(
            &server,
            json!({"code": 12002, "message": "评论区已关闭", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .reply_children(ReplyTarget::archive(AID), 1, 1)
            .await
            .expect_err("closed");
        match err {
            Error::CommentsClosed {
                op: "reply_children",
            } => {}
            other => panic!("unexpected {other}"),
        }
    }

    /// Picture dynamics comment on `type=11` with `oid=rid` (not the
    /// dynamic id); both endpoints must forward the target verbatim.
    #[tokio::test]
    async fn replies_dynamic_target_sends_type_and_oid() {
        const RID: u64 = 400_000_123;
        let target = ReplyTarget { oid: RID, kind: 11 };
        let server = MockServer::start().await;
        mount_main(
            &server,
            envelope(json!({
                "replies": [reply_item(1, "动态评论")],
                "cursor": {"is_end": true, "all_count": 1}
            })),
        )
        .await;
        mount_children(
            &server,
            envelope(json!({
                "replies": [reply_item(21, "子")],
                "page": {"num": 1, "size": 20, "count": 1}
            })),
        )
        .await;
        let client = mock_client(&server).await;
        let page = client
            .replies(target, ReplySort::Hot, None)
            .await
            .expect("main");
        assert_eq!(page.items.len(), 1);
        client.reply_children(target, 1, 1).await.expect("children");

        let main = main_queries(&server).await;
        assert_eq!(main.len(), 1);
        let q = &main[0];
        assert!(q.split('&').any(|p| p == "type=11"), "{q}");
        assert!(q.split('&').any(|p| p == "oid=400000123"), "{q}");
        assert!(q.contains("w_rid="), "{q}");

        let children = child_queries(&server).await;
        assert_eq!(children.len(), 1);
        let q = &children[0];
        assert!(q.split('&').any(|p| p == "type=11"), "{q}");
        assert!(q.split('&').any(|p| p == "oid=400000123"), "{q}");
        assert!(!q.contains("w_rid="), "{q}");
    }

    const MAIN_FIXTURE: &str = include_str!("../tests/fixtures/reply_main_page.json");
    const CHILDREN_FIXTURE: &str = include_str!("../tests/fixtures/reply_children_page.json");

    fn fixture(src: &str) -> Value {
        serde_json::from_str(src).expect("fixture json")
    }

    #[test]
    fn picture_icon_state_three_hides() {
        let hidden = |control: Value| parse_main_page(&json!({"control": control})).pictures_hidden;
        assert!(hidden(json!({"upload_picture_icon_state": 3})));
        assert!(hidden(json!({"upload_picture_icon_state": "3"})));
        for state in [0, 1, 2] {
            assert!(
                !hidden(json!({"upload_picture_icon_state": state})),
                "{state}"
            );
        }
        assert!(!hidden(json!({})));
        assert!(!parse_main_page(&json!({})).pictures_hidden);
    }

    #[tokio::test]
    async fn main_fixture_parses_new_fields() {
        let server = MockServer::start().await;
        mount_main(&server, fixture(MAIN_FIXTURE)).await;
        let client = mock_client(&server).await;
        let page = client
            .replies(ReplyTarget::archive(900_001), ReplySort::Hot, None)
            .await
            .expect("page");

        assert_eq!(page.upper_mid, 1000);
        assert_eq!(page.total, Some(128));
        assert_eq!(page.next_offset.as_deref(), Some("fixture-offset-1"));
        assert!(!page.is_end);
        assert!(page.input_disabled);
        assert!(!page.pictures_hidden, "no upload_picture_icon_state");

        // The viewer's votes: pinned, items (0 / unknown 7 → none) and preview.
        assert_eq!(page.top[0].action, ReplyAction::Liked);
        let actions: Vec<ReplyAction> = page.items.iter().map(|r| r.action).collect();
        assert_eq!(
            actions,
            vec![ReplyAction::None, ReplyAction::None, ReplyAction::Liked]
        );
        let preview: Vec<ReplyAction> = page.items[0].preview.iter().map(|r| r.action).collect();
        assert_eq!(preview, vec![ReplyAction::Disliked, ReplyAction::None]);

        // Pinned reply.
        assert_eq!(page.top.len(), 1);
        let top = &page.top[0];
        assert_eq!(top.rpid, 5001);
        assert_eq!(top.author.mid, 1000);
        assert_eq!((top.root, top.parent, top.dialog), (0, 0, 0));
        assert!(top.labels.is_empty());
        assert!(top.pictures.is_empty());
        assert_eq!(top.spans, vec![ReplySpan::Text("置顶说明".into())]);

        assert_eq!(page.items.len(), 3);
        let r = &page.items[0];
        assert_eq!(r.rpid, 2001);
        assert_eq!((r.root, r.parent, r.dialog), (0, 0, 0));
        assert_eq!(r.author.vip_color.as_deref(), Some("#FB7299"));
        assert_eq!(r.author.level, 5);
        assert_eq!(r.labels, vec!["UP主觉得很赞".to_owned()]);
        assert!(r.up_replied);
        assert_eq!(r.reply_count, 4);
        assert_eq!(r.location.as_deref(), Some("IP属地：上海"));
        assert_eq!(
            r.pictures,
            vec![
                DynPic {
                    url: "https://i0.hdslb.com/bfs/new_dyn/fixture-pic1.jpg".into(),
                    width: 1920,
                    height: 1080,
                },
                DynPic {
                    url: "https://i0.hdslb.com/bfs/new_dyn/fixture-pic2.png".into(),
                    width: 800,
                    height: 3000,
                },
            ]
        );
        assert_eq!(
            r.spans,
            vec![
                ReplySpan::Text("开头".into()),
                ReplySpan::Emote {
                    name: "[微笑]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/fixture-smile.png".into(),
                    anim_url: None,
                    large: false,
                },
                ReplySpan::Text("中间".into()),
                ReplySpan::Emote {
                    name: "[热词系列_大表情]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/fixture-big.png".into(),
                    anim_url: None,
                    large: true,
                },
                ReplySpan::Text("结尾 ".into()),
                ReplySpan::Link {
                    text: "测试关键词".into(),
                    target: None,
                },
            ]
        );

        // Preview keeps the tree fields: 3002 replies to the sub-reply 3001.
        assert_eq!(r.preview.len(), 2);
        let p0 = &r.preview[0];
        assert_eq!((p0.root, p0.parent, p0.dialog), (2001, 2001, 3001));
        assert_eq!(p0.author.vip_color, None);
        let p1 = &r.preview[1];
        assert_eq!((p1.root, p1.parent, p1.dialog), (2001, 3001, 3001));
        assert_eq!(p1.author.vip_color.as_deref(), Some("#FB7299"));
        assert_eq!(
            p1.spans,
            vec![
                ReplySpan::Text("回复 ".into()),
                ReplySpan::Mention {
                    name: "测试路人甲".into(),
                    mid: 3333,
                },
                ReplySpan::Text(" :二楼回复".into()),
            ]
        );

        // Expired vip (vipStatus 0) and a non-hex color give no vip color.
        let expired = &page.items[1];
        assert_eq!(expired.author.vip_color, None);
        assert!(!expired.up_replied);
        assert!(expired.labels.is_empty());
        assert_eq!(expired.location, None);
        let odd = &page.items[2];
        assert_eq!(odd.author.vip_color, None);
        assert!(odd.pictures.is_empty());
        assert!(!odd.up_replied);
    }

    #[tokio::test]
    async fn children_fixture_parses_reply_chain() {
        let server = MockServer::start().await;
        mount_children(&server, fixture(CHILDREN_FIXTURE)).await;
        let client = mock_client(&server).await;
        let page = client
            .reply_children(ReplyTarget::archive(900_001), 2001, 1)
            .await
            .expect("page");

        assert_eq!(page.upper_mid, 1000);
        assert_eq!(page.total, 4);
        assert!(page.is_end);
        let chain: Vec<(i64, u64, u64, u64)> = page
            .items
            .iter()
            .map(|r| (r.rpid, r.root, r.parent, r.dialog))
            .collect();
        assert_eq!(
            chain,
            vec![
                (3001, 2001, 2001, 3001),
                (3002, 2001, 3001, 3001),
                (3003, 2001, 3002, 3001),
                (3004, 2001, 2001, 3004),
            ]
        );
        // Children never carry a preview.
        assert!(page.items.iter().all(|r| r.preview.is_empty()));
        let actions: Vec<ReplyAction> = page.items.iter().map(|r| r.action).collect();
        assert_eq!(
            actions,
            vec![
                ReplyAction::Liked,
                ReplyAction::Disliked,
                ReplyAction::None,
                ReplyAction::None
            ]
        );

        let up = &page.items[1];
        assert_eq!(up.author.vip_color.as_deref(), Some("#fb7299"));
        assert!(matches!(
            up.spans.last(),
            Some(ReplySpan::Emote { large: false, .. })
        ));

        let third = &page.items[2];
        assert_eq!(third.labels, vec!["UP主觉得很赞".to_owned()]);
        assert_eq!(third.author.vip_color, None);
        assert_eq!(
            third.pictures,
            vec![DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/fixture-pic3.webp".into(),
                width: 640,
                height: 640,
            }]
        );
        assert_eq!(page.items[0].location.as_deref(), Some("IP属地：广东"));
    }

    #[test]
    fn parse_spans_link_only_where_present() {
        let jump = serde_json::from_value::<Map<String, Value>>(json!({
            "关键词": {"title": "关键词"},
            "缺席": {"title": "缺席"},
            "": {}
        }))
        .unwrap();
        let spans = parse_spans("前关键词后关键词", None, None, None, Some(&jump));
        assert_eq!(
            spans,
            vec![
                ReplySpan::Text("前".into()),
                link("关键词", None),
                ReplySpan::Text("后".into()),
                link("关键词", None),
            ]
        );
        let none = parse_spans("没有", None, None, None, Some(&jump));
        assert_eq!(none, vec![ReplySpan::Text("没有".into())]);
    }

    #[test]
    fn parse_spans_link_yields_to_earlier_mention_and_emote() {
        // A keyword inside a mention or an emote key must not split them;
        // free-standing occurrences still become links.
        let jump = serde_json::from_value::<Map<String, Value>>(json!({
            "关键词": {}, "微笑": {}
        }))
        .unwrap();
        let emote = serde_json::from_value::<Map<String, Value>>(json!({
            "[微笑]": {"url": "https://i0.hdslb.com/bfs/emote/s.png", "meta": {"size": 2}}
        }))
        .unwrap();
        let members = vec![json!({"mid": "7", "uname": "测试关键词"})];
        let spans = parse_spans(
            "@测试关键词 [微笑]关键词微笑",
            Some(&emote),
            Some(&members),
            None,
            Some(&jump),
        );
        assert_eq!(
            spans,
            vec![
                ReplySpan::Mention {
                    name: "测试关键词".into(),
                    mid: 7,
                },
                ReplySpan::Text(" ".into()),
                ReplySpan::Emote {
                    name: "[微笑]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/s.png".into(),
                    anim_url: None,
                    large: true,
                },
                link("关键词", None),
                link("微笑", None),
            ]
        );
    }

    fn link(text: &str, target: Option<&str>) -> ReplySpan {
        ReplySpan::Link {
            text: text.into(),
            target: target.map(|t| RichTarget::Url(t.into())),
        }
    }

    fn jump_map(v: Value) -> Map<String, Value> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn parse_spans_search_words_are_plain_text() {
        let jump = jump_map(json!({
            "原神": {
                "title": "原神",
                "pc_url": "//search.bilibili.com/all?from_source=webcommentline_search&keyword=原神",
                "extra": {"is_word_search": true},
                "match_once": true
            }
        }));
        let spans = parse_spans("我玩原神", None, None, None, Some(&jump));
        assert_eq!(spans, vec![ReplySpan::Text("我玩原神".into())]);
    }

    #[test]
    fn parse_spans_video_keys_show_title() {
        let jump = jump_map(json!({
            "BV1rH4y1j7xP": {"title": "视频标题", "pc_url": "", "extra": {}, "match_once": false},
            "av170001": {"title": "", "pc_url": ""},
            "https://www.bilibili.com/video/BV1GJ411x7h7?p=2": {"title": "链接标题", "pc_url": ""}
        }));
        let spans = parse_spans(
            "看BV1rH4y1j7xP和av170001，还有https://www.bilibili.com/video/BV1GJ411x7h7?p=2",
            None,
            None,
            None,
            Some(&jump),
        );
        assert_eq!(
            spans,
            vec![
                ReplySpan::Text("看".into()),
                link(
                    "▶ 视频标题",
                    Some("https://www.bilibili.com/video/BV1rH4y1j7xP")
                ),
                ReplySpan::Text("和".into()),
                link(
                    "▶ av170001",
                    Some("https://www.bilibili.com/video/av170001")
                ),
                ReplySpan::Text("，还有".into()),
                link(
                    "▶ 链接标题",
                    Some("https://www.bilibili.com/video/BV1GJ411x7h7?p=2")
                ),
            ]
        );
    }

    #[test]
    fn parse_spans_other_keys_prefer_pc_url() {
        let jump = jump_map(json!({
            "https://b23.tv/mall-abc": {
                "title": "商品标题",
                "pc_url": "https://mall.bilibili.com/detail.html?itemsId=1",
                "extra": {"is_word_search": false}
            },
            "https://b23.tv/xyz": {"title": "", "pc_url": ""},
            "普通词": {"title": "普通词", "pc_url": ""}
        }));
        let spans = parse_spans(
            "https://b23.tv/mall-abc 和 https://b23.tv/xyz 和普通词",
            None,
            None,
            None,
            Some(&jump),
        );
        assert_eq!(
            spans,
            vec![
                link(
                    "https://b23.tv/mall-abc",
                    Some("https://mall.bilibili.com/detail.html?itemsId=1")
                ),
                ReplySpan::Text(" 和 ".into()),
                link("https://b23.tv/xyz", Some("https://b23.tv/xyz")),
                ReplySpan::Text(" 和".into()),
                link("普通词", None),
            ]
        );
    }

    #[test]
    fn parse_spans_match_once_keeps_first_accepted() {
        let jump = jump_map(json!({
            "BV1rH4y1j7xP": {"title": "标题", "match_once": true},
            "词": {"title": "词", "match_once": false}
        }));
        // The first occurrence of the once-key sits inside a mention, so the
        // next free-standing one is the one kept.
        let members = vec![json!({"mid": "7", "uname": "BV1rH4y1j7xP"})];
        let spans = parse_spans(
            "@BV1rH4y1j7xP BV1rH4y1j7xP BV1rH4y1j7xP 词词",
            None,
            Some(&members),
            None,
            Some(&jump),
        );
        assert_eq!(
            spans,
            vec![
                ReplySpan::Mention {
                    name: "BV1rH4y1j7xP".into(),
                    mid: 7,
                },
                ReplySpan::Text(" ".into()),
                link(
                    "▶ 标题",
                    Some("https://www.bilibili.com/video/BV1rH4y1j7xP")
                ),
                ReplySpan::Text(" BV1rH4y1j7xP ".into()),
                link("词", None),
                link("词", None),
            ]
        );
    }

    #[test]
    fn parse_spans_bare_urls_skip_marked_runs() {
        let emote = jump_map(json!({
            "[https://e.com/x]": {"url": "https://i0.hdslb.com/bfs/emote/e.png"}
        }));
        let members = vec![json!({"mid": "8", "uname": "http://name.cn"})];
        let jump = jump_map(json!({
            "https://b23.tv/known": {"title": "", "pc_url": ""}
        }));
        let spans = parse_spans(
            "[https://e.com/x] @http://name.cn https://b23.tv/known 看https://example.com/a?b=1。",
            Some(&emote),
            Some(&members),
            None,
            Some(&jump),
        );
        assert_eq!(
            spans,
            vec![
                ReplySpan::Emote {
                    name: "[https://e.com/x]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/e.png".into(),
                    anim_url: None,
                    large: false,
                },
                ReplySpan::Text(" ".into()),
                ReplySpan::Mention {
                    name: "http://name.cn".into(),
                    mid: 8,
                },
                ReplySpan::Text(" ".into()),
                link("https://b23.tv/known", Some("https://b23.tv/known")),
                ReplySpan::Text(" 看".into()),
                link(
                    "https://example.com/a?b=1",
                    Some("https://example.com/a?b=1")
                ),
                ReplySpan::Text("。".into()),
            ]
        );
    }

    #[test]
    fn parse_spans_emote_resolves_webp_and_gif_anim_urls() {
        let emote = jump_map(json!({
            "[both]": {
                "url": "http://i0.hdslb.com/bfs/emote/both.png",
                "webp_url": "http://i0.hdslb.com/bfs/emote/both.webp",
                "gif_url": "http://i0.hdslb.com/bfs/emote/both.gif",
                "meta": {"size": 2}
            },
            "[gif]": {
                "url": "https://i0.hdslb.com/bfs/emote/g.png",
                "gif_url": "//i0.hdslb.com/bfs/emote/g.gif",
                "meta": {"size": 1}
            },
            "[static]": {
                "url": "https://i0.hdslb.com/bfs/emote/s.png",
                "meta": {"size": 1}
            }
        }));
        let spans = parse_spans("[both][gif][static]", Some(&emote), None, None, None);
        assert_eq!(
            spans,
            vec![
                ReplySpan::Emote {
                    name: "[both]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/both.png".into(),
                    anim_url: Some("https://i0.hdslb.com/bfs/emote/both.webp".into()),
                    large: true,
                },
                ReplySpan::Emote {
                    name: "[gif]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/g.png".into(),
                    anim_url: Some("https://i0.hdslb.com/bfs/emote/g.gif".into()),
                    large: false,
                },
                ReplySpan::Emote {
                    name: "[static]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/s.png".into(),
                    anim_url: None,
                    large: false,
                },
            ]
        );
    }

    #[test]
    fn parse_spans_timestamps_and_zero_mid_mention() {
        let members = vec![json!({"mid": "0", "uname": "无名"})];
        let spans = parse_spans(
            "@无名 03:25 和 1:02:03，不是 99:99 或 https://x.cn:80/12:34",
            None,
            Some(&members),
            None,
            None,
        );
        assert_eq!(
            spans,
            vec![
                ReplySpan::Mention {
                    name: "无名".into(),
                    mid: 0,
                },
                ReplySpan::Text(" ".into()),
                ReplySpan::Time {
                    text: "03:25".into(),
                    secs: 205,
                },
                ReplySpan::Text(" 和 ".into()),
                ReplySpan::Time {
                    text: "1:02:03".into(),
                    secs: 3723,
                },
                ReplySpan::Text("，不是 99:99 或 ".into()),
                link("https://x.cn:80/12:34", Some("https://x.cn:80/12:34")),
            ]
        );
    }

    #[test]
    fn vip_color_requires_active_hex() {
        let ok = json!({"vip": {"vipStatus": 1, "nickname_color": "#A1b2C3"}});
        assert_eq!(vip_color(&ok).as_deref(), Some("#A1b2C3"));
        for bad in [
            json!({"vip": {"vipStatus": 0, "nickname_color": "#FB7299"}}),
            json!({"vip": {"vipStatus": 1, "nickname_color": ""}}),
            json!({"vip": {"vipStatus": 1, "nickname_color": "FB7299"}}),
            json!({"vip": {"vipStatus": 1, "nickname_color": "#FB72"}}),
            json!({"vip": {"vipStatus": 1, "nickname_color": "#GGGGGG"}}),
            json!({}),
        ] {
            assert_eq!(vip_color(&bad), None, "{bad}");
        }
    }

    #[test]
    fn reply_target_archive_is_type_1() {
        assert_eq!(ReplyTarget::archive(AID), ReplyTarget { oid: AID, kind: 1 });
    }

    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn replies_live() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        let page = client
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect("live replies");
        assert!(
            page.total.is_some() || !page.items.is_empty() || page.is_end,
            "unexpected empty live page"
        );
        for item in &page.items {
            assert!(item.rpid != 0);
        }
    }

    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn reply_children_live() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        let main = client
            .replies(ReplyTarget::archive(AID), ReplySort::Hot, None)
            .await
            .expect("live replies");
        let root = main
            .items
            .iter()
            .find(|r| r.reply_count > 0)
            .or_else(|| main.items.first())
            .map(|r| r.rpid)
            .expect("need a root rpid");
        let page = client
            .reply_children(ReplyTarget::archive(AID), root, 1)
            .await
            .expect("live children");
        assert_eq!(page.page, 1);
    }
}
