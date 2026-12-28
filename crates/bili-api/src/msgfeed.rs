//! Message center feeds: unread counts (`GET /x/msgfeed/unread`) and the
//! "replies to me" / "@ me" / "likes" lists (`GET /x/msgfeed/{reply,at,like}`).
//!
//! All login-only (`code -101` → [`crate::Error::NotLoggedIn`]), unsigned,
//! with `platform=web&build=0&mobi_app=web`. Pages are 20 items; the next
//! page sends the previous cursor's `id` plus `<kind>_time`. The like feed
//! pages by `total.cursor` only; its `latest.items` block is merged at the
//! top of the first page. There is no read ack: fetching the first reply
//! page moves the server's `last_view_at` (task probe 2026-11-25).
//!
//! Every item is normalized into a [`MsgOpen`] target (pure functions,
//! see `open_for_notice` / `open_for_like`). Logs carry the op, item
//! counts and `is_end` only — never URLs, ids, names or content.

use percent_encoding::percent_decode_str;
use serde_json::Value;

use crate::client::Client;
use crate::dynamics::{i64_field, str_field, u64_field};
use crate::error::Result;
use crate::feed::https_cover;
use crate::reply::ReplyTarget;

/// Unread counts of the message feeds (`data.reply` / `data.at` /
/// `data.like` / `data.sys_msg`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MsgCounts {
    pub reply: u32,
    pub at: u32,
    pub like: u32,
    pub sys_msg: u32,
}

impl MsgCounts {
    pub fn get(&self, kind: MsgKind) -> u32 {
        match kind {
            MsgKind::Reply => self.reply,
            MsgKind::At => self.at,
            MsgKind::Like => self.like,
        }
    }

    pub fn total(&self) -> u32 {
        self.reply
            .saturating_add(self.at)
            .saturating_add(self.like)
            .saturating_add(self.sys_msg)
    }
}

/// Which feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsgKind {
    Reply,
    At,
    Like,
}

impl MsgKind {
    pub const ALL: [MsgKind; 3] = [MsgKind::Reply, MsgKind::At, MsgKind::Like];

    fn path(self) -> &'static str {
        match self {
            MsgKind::Reply => "reply",
            MsgKind::At => "at",
            MsgKind::Like => "like",
        }
    }

    /// Cursor time parameter and item time field.
    fn time_key(self) -> &'static str {
        match self {
            MsgKind::Reply => "reply_time",
            MsgKind::At => "at_time",
            MsgKind::Like => "like_time",
        }
    }

    fn op(self) -> &'static str {
        match self {
            MsgKind::Reply => "msg_replies",
            MsgKind::At => "msg_ats",
            MsgKind::Like => "msg_likes",
        }
    }
}

/// Next-page parameters (`cursor.id` / `cursor.time`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsgCursor {
    pub id: u64,
    pub time: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsgPage {
    pub items: Vec<MsgItem>,
    /// `None` = `is_end` (or a cursor the next request could not use).
    pub next: Option<MsgCursor>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsgUser {
    pub mid: i64,
    pub name: String,
    /// https avatar URL; may be empty.
    pub face: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LikeDetailItem {
    pub user: MsgUser,
    pub like_time: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LikeDetailPage {
    pub items: Vec<LikeDetailItem>,
    pub is_end: bool,
    /// Last valid user in this page, or the incoming cursor on an empty page.
    pub last_mid: i64,
}

/// What the message is about (the right-hand side of a row).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsgSubject {
    pub title: String,
    pub desc: String,
    /// https cover; empty when the subject has none.
    pub image: String,
    /// My comment that was replied to (`target_reply_content`, else
    /// `root_reply_content`); empty for likes and direct comments.
    pub reply_content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsgItem {
    /// Item id (for likes: the aggregated card id).
    pub id: u64,
    /// `reply_time` / `at_time` / `like_time` (unix seconds).
    pub time: i64,
    /// One sender for replies / @; the latest few likers for likes.
    pub users: Vec<MsgUser>,
    /// Total likers for likes; 1 otherwise.
    pub counts: u32,
    /// `item.type`: `reply` / `video` / `dynamic` / `media-list` / `danmu` …
    pub item_type: String,
    /// `item.business`: 「视频」「动态」「评论」…, for the action text.
    pub business: String,
    /// `item.business_id` (comment-area `type` for replies; 0 for likes).
    pub business_id: u32,
    /// `item.target_id > 0`: the sender replied to one of my comments.
    pub to_my_reply: bool,
    /// The sender's text (`source_content`); empty for likes.
    pub content: String,
    pub subject: MsgSubject,
    pub open: MsgOpen,
}

/// Where clicking a message goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MsgOpen {
    Video {
        aid: u64,
        thread: Option<ThreadAnchor>,
    },
    Dynamic {
        id: String,
        thread: Option<ThreadAnchor>,
    },
    Article {
        cvid: u64,
        thread: Option<ThreadAnchor>,
    },
    FavFolder {
        media_id: u64,
    },
    Unsupported,
}

/// A comment thread to expand on open: root comment `root` in `target`,
/// highlighting `focus` (equal to `root` when the root itself is meant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadAnchor {
    pub target: ReplyTarget,
    pub root: i64,
    pub focus: i64,
}

/// Comment area `type` values.
const KIND_ARCHIVE: u32 = 1;
const KIND_PIC_DYNAMIC: u32 = 11;
const KIND_ARTICLE: u32 = 12;
const KIND_DYNAMIC: u32 = 17;

impl Client {
    /// Unread counts (`GET /x/msgfeed/unread`).
    pub async fn msg_unread(&self) -> Result<MsgCounts> {
        let url = format!("{}/x/msgfeed/unread", self.config().api_base);
        let data: Value = self.get_json(&url, &base_params()).await?;
        let counts = MsgCounts {
            reply: clamp(u64_field(&data, "reply")),
            at: clamp(u64_field(&data, "at")),
            like: clamp(u64_field(&data, "like")),
            sys_msg: clamp(u64_field(&data, "sys_msg")),
        };
        tracing::debug!(
            target: "bili_api",
            op = "msg_unread",
            reply = counts.reply,
            at = counts.at,
            like = counts.like,
            sys_msg = counts.sys_msg,
            "msgfeed unread"
        );
        Ok(counts)
    }

    /// One page of a feed; `cursor` is the previous page's
    /// [`MsgPage::next`], `None` for the first page.
    pub async fn msg_page(&self, kind: MsgKind, cursor: Option<MsgCursor>) -> Result<MsgPage> {
        let url = format!("{}/x/msgfeed/{}", self.config().api_base, kind.path());
        let mut params = base_params();
        if let Some(c) = cursor {
            params.push(("id", c.id.to_string()));
            params.push((kind.time_key(), c.time.to_string()));
        }
        let data: Value = self.get_json(&url, &params).await?;
        let page = match kind {
            MsgKind::Like => parse_like_page(&data, cursor.is_none()),
            _ => parse_notice_page(&data, kind),
        };
        tracing::debug!(
            target: "bili_api",
            op = kind.op(),
            items = page.items.len(),
            is_end = page.next.is_none(),
            "msgfeed page"
        );
        Ok(page)
    }

    /// "Replies to me" (`/x/msgfeed/reply`).
    pub async fn msg_replies(&self, cursor: Option<MsgCursor>) -> Result<MsgPage> {
        self.msg_page(MsgKind::Reply, cursor).await
    }

    /// "@ me" (`/x/msgfeed/at`).
    pub async fn msg_ats(&self, cursor: Option<MsgCursor>) -> Result<MsgPage> {
        self.msg_page(MsgKind::At, cursor).await
    }

    /// "Likes" (`/x/msgfeed/like`), aggregated per liked item.
    pub async fn msg_likes(&self, cursor: Option<MsgCursor>) -> Result<MsgPage> {
        self.msg_page(MsgKind::Like, cursor).await
    }

    /// Login-only, unsigned likers of an aggregated message card.
    pub async fn msg_like_detail(
        &self,
        card_id: u64,
        pn: u32,
        last_mid: i64,
    ) -> Result<LikeDetailPage> {
        let url = format!("{}/x/msgfeed/like_detail", self.config().api_base);
        let mut params = base_params();
        params.extend([
            ("card_id", card_id.to_string()),
            ("pn", pn.max(1).to_string()),
            ("last_mid", last_mid.to_string()),
        ]);
        let data: Value = self.get_json(&url, &params).await?;
        let items: Vec<LikeDetailItem> = items_of(data.get("items"))
            .map(|v| LikeDetailItem {
                user: parse_user(&v["user"]),
                like_time: i64_field(v, "like_time"),
            })
            .filter(|item| item.user.mid > 0)
            .collect();
        let page = LikeDetailPage {
            is_end: items.is_empty() || data["page"]["is_end"].as_bool().unwrap_or(true),
            last_mid: items.last().map_or(last_mid, |item| item.user.mid),
            items,
        };
        tracing::debug!(
            target: "bili_api",
            op = "msg_like_detail",
            items = page.items.len(),
            is_end = page.is_end,
            "msgfeed like detail"
        );
        Ok(page)
    }
}

fn base_params() -> Vec<(&'static str, String)> {
    vec![
        ("platform", "web".to_owned()),
        ("build", "0".to_owned()),
        ("mobi_app", "web".to_owned()),
    ]
}

fn clamp(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// `cursor{is_end, id, time}` → next page; ends on `is_end`, a missing
/// cursor, a zero id or an empty page.
fn next_cursor(cursor: Option<&Value>, page_empty: bool) -> Option<MsgCursor> {
    let c = cursor?;
    if page_empty || c.get("is_end").and_then(Value::as_bool).unwrap_or(true) {
        return None;
    }
    let id = u64_field(c, "id");
    (id > 0).then(|| MsgCursor {
        id,
        time: i64_field(c, "time"),
    })
}

fn items_of(v: Option<&Value>) -> impl Iterator<Item = &Value> {
    v.and_then(Value::as_array).into_iter().flatten()
}

fn parse_notice_page(data: &Value, kind: MsgKind) -> MsgPage {
    let items: Vec<MsgItem> = items_of(data.get("items"))
        .filter_map(|v| parse_notice(v, kind))
        .collect();
    let next = next_cursor(data.get("cursor"), items.is_empty());
    MsgPage { items, next }
}

fn parse_like_page(data: &Value, first: bool) -> MsgPage {
    let total = data.get("total");
    let mut items: Vec<MsgItem> = Vec::new();
    let latest = first
        .then(|| data.get("latest").and_then(|l| l.get("items")))
        .flatten();
    for v in items_of(latest).chain(items_of(total.and_then(|t| t.get("items")))) {
        if let Some(item) = parse_like(v)
            && !items.iter().any(|i| i.id == item.id)
        {
            items.push(item);
        }
    }
    let total_empty = items_of(total.and_then(|t| t.get("items")))
        .next()
        .is_none();
    let next = next_cursor(total.and_then(|t| t.get("cursor")), total_empty);
    MsgPage { items, next }
}

fn parse_user(v: &Value) -> MsgUser {
    MsgUser {
        mid: i64_field(v, "mid"),
        name: str_field(v, "nickname").to_owned(),
        face: https_cover(str_field(v, "avatar")),
    }
}

fn parse_subject(item: &Value) -> MsgSubject {
    let target = str_field(item, "target_reply_content");
    let reply_content = if target.is_empty() {
        str_field(item, "root_reply_content")
    } else {
        target
    };
    MsgSubject {
        title: str_field(item, "title").to_owned(),
        desc: str_field(item, "desc").to_owned(),
        image: https_cover(str_field(item, "image")),
        reply_content: reply_content.to_owned(),
    }
}

/// A reply / @ item. `None` when it has no id.
fn parse_notice(v: &Value, kind: MsgKind) -> Option<MsgItem> {
    let id = u64_field(v, "id");
    if id == 0 {
        return None;
    }
    let empty = Value::Null;
    let item = v.get("item").unwrap_or(&empty);
    let open = open_for_notice(item);
    let users = v.get("user").map(parse_user).into_iter().collect();
    Some(MsgItem {
        id,
        time: i64_field(v, kind.time_key()),
        users,
        counts: 1,
        item_type: str_field(item, "type").to_owned(),
        business: str_field(item, "business").to_owned(),
        business_id: clamp(u64_field(item, "business_id")),
        to_my_reply: u64_field(item, "target_id") > 0,
        content: str_field(item, "source_content").to_owned(),
        subject: parse_subject(item),
        open: log_unsupported(open, kind, item),
    })
}

/// An aggregated like item. `None` when it has no id.
fn parse_like(v: &Value) -> Option<MsgItem> {
    let id = u64_field(v, "id");
    if id == 0 {
        return None;
    }
    let empty = Value::Null;
    let item = v.get("item").unwrap_or(&empty);
    let users: Vec<MsgUser> = items_of(v.get("users")).map(parse_user).collect();
    let counts = clamp(u64_field(v, "counts")).max(users.len().try_into().unwrap_or(u32::MAX));
    Some(MsgItem {
        id,
        time: i64_field(v, "like_time"),
        users,
        counts,
        item_type: str_field(item, "type").to_owned(),
        business: str_field(item, "business").to_owned(),
        business_id: clamp(u64_field(item, "business_id")),
        to_my_reply: false,
        content: String::new(),
        subject: parse_subject(item),
        open: log_unsupported(open_for_like(item), MsgKind::Like, item),
    })
}

fn log_unsupported(open: MsgOpen, kind: MsgKind, item: &Value) -> MsgOpen {
    if open == MsgOpen::Unsupported {
        tracing::debug!(
            target: "bili_api",
            op = kind.op(),
            item_type = str_field(item, "type"),
            business_id = u64_field(item, "business_id"),
            "msgfeed item has no open target"
        );
    }
    open
}

/// Open target of a reply / @ item (`item` object).
///
/// With a `source_id` and a comment-area `business_id` the target is that
/// comment's thread (`root = root_id || source_id`, `focus = source_id`);
/// for dynamics the dynamic id comes from `uri` / `native_uri` (a type-11
/// `subject_id` is the picture rid, not the dynamic id). Mentions in
/// dynamic text / video descriptions have no `source_id`.
pub(crate) fn open_for_notice(item: &Value) -> MsgOpen {
    let item_type = str_field(item, "type");
    if item_type == "danmu" {
        return MsgOpen::Unsupported;
    }
    let uri = str_field(item, "uri");
    let native = str_field(item, "native_uri");
    let subject = u64_field(item, "subject_id");
    let source = i64_field(item, "source_id");
    let business = clamp(u64_field(item, "business_id"));
    if source > 0 && subject > 0 && business > 0 {
        let root = Some(i64_field(item, "root_id"))
            .filter(|r| *r > 0)
            .unwrap_or(source);
        let thread = Some(ThreadAnchor {
            target: ReplyTarget {
                oid: subject,
                kind: business,
            },
            root,
            focus: source,
        });
        return match business {
            KIND_ARCHIVE => MsgOpen::Video {
                aid: subject,
                thread,
            },
            KIND_ARTICLE => MsgOpen::Article {
                cvid: subject,
                thread,
            },
            KIND_PIC_DYNAMIC | KIND_DYNAMIC => {
                let id = dynamic_id(uri, native)
                    .or_else(|| (business == KIND_DYNAMIC).then(|| subject.to_string()));
                match id {
                    Some(id) => MsgOpen::Dynamic { id, thread },
                    None => MsgOpen::Unsupported,
                }
            }
            _ => MsgOpen::Unsupported,
        };
    }
    match item_type {
        "dynamic" => {
            match dynamic_id(uri, native).or_else(|| (subject > 0).then(|| subject.to_string())) {
                Some(id) => MsgOpen::Dynamic { id, thread: None },
                None => MsgOpen::Unsupported,
            }
        }
        "video" => match native_video_aid(native) {
            Some(aid) => MsgOpen::Video { aid, thread: None },
            None => MsgOpen::Unsupported,
        },
        _ => MsgOpen::Unsupported,
    }
}

/// Open target of a like item (`item` object). `business_id` is always 0
/// here, so the comment area comes from `native_uri` only.
pub(crate) fn open_for_like(item: &Value) -> MsgOpen {
    let uri = str_field(item, "uri");
    let native = str_field(item, "native_uri");
    match str_field(item, "type") {
        "reply" => liked_reply(native, i64_field(item, "item_id")),
        "video" => match native_video_aid(native) {
            Some(aid) => MsgOpen::Video { aid, thread: None },
            None => MsgOpen::Unsupported,
        },
        "dynamic" => match dynamic_id(uri, native) {
            Some(id) => MsgOpen::Dynamic { id, thread: None },
            None => MsgOpen::Unsupported,
        },
        "media-list" => match fav_media_id(uri, native) {
            Some(media_id) => MsgOpen::FavFolder { media_id },
            None => MsgOpen::Unsupported,
        },
        _ => MsgOpen::Unsupported,
    }
}

/// `bilibili://video/<aid>?…comment_root_id=<root>[&comment_secondary_id=<rpid>]`
/// or `bilibili://comment/detail/<type>/<oid>/<root>/?…anchor=<rpid>…&enterUri=<content>`.
fn liked_reply(native: &str, item_id: i64) -> MsgOpen {
    let Some(uri) = BiliUri::parse(native) else {
        return MsgOpen::Unsupported;
    };
    let focus_or = |q: Option<i64>| q.filter(|r| *r > 0).or((item_id > 0).then_some(item_id));
    match uri.segments.as_slice() {
        ["video", aid] => {
            let Some(aid) = digits(aid) else {
                return MsgOpen::Unsupported;
            };
            let thread = uri.query_num("comment_root_id").map(|root| ThreadAnchor {
                target: ReplyTarget::archive(aid),
                root,
                focus: focus_or(uri.query_num("comment_secondary_id")).unwrap_or(root),
            });
            MsgOpen::Video { aid, thread }
        }
        ["comment", "detail", kind, oid, root, ..] => {
            let (Some(kind), Some(oid), Some(root)) = (digits(kind), digits(oid), digits(root))
            else {
                return MsgOpen::Unsupported;
            };
            let (Ok(kind), Ok(root)) = (u32::try_from(kind), i64::try_from(root)) else {
                return MsgOpen::Unsupported;
            };
            let thread = Some(ThreadAnchor {
                target: ReplyTarget { oid, kind },
                root,
                focus: focus_or(uri.query_num("anchor")).unwrap_or(root),
            });
            let enter_raw = uri.query("enterUri");
            let enter = enter_raw.as_deref().and_then(BiliUri::parse);
            let content = enter.as_ref().map(|e| e.segments.as_slice());
            match content {
                Some(["opus", "detail", id, ..]) | Some(["following", "detail", id, ..])
                    if digits(id).is_some() =>
                {
                    MsgOpen::Dynamic {
                        id: (*id).to_owned(),
                        thread,
                    }
                }
                Some(["article", cvid, ..]) if digits(cvid).is_some() => MsgOpen::Article {
                    cvid: digits(cvid).unwrap_or(0),
                    thread,
                },
                Some(["video", aid, ..]) if digits(aid).is_some() => MsgOpen::Video {
                    aid: digits(aid).unwrap_or(0),
                    thread,
                },
                Some(_) => MsgOpen::Unsupported,
                // No enterUri: the comment area itself tells the content.
                None => match kind {
                    KIND_ARCHIVE => MsgOpen::Video { aid: oid, thread },
                    KIND_ARTICLE => MsgOpen::Article { cvid: oid, thread },
                    KIND_DYNAMIC => MsgOpen::Dynamic {
                        id: oid.to_string(),
                        thread,
                    },
                    _ => MsgOpen::Unsupported,
                },
            }
        }
        _ => MsgOpen::Unsupported,
    }
}

/// Dynamic id from `uri` (`t.bilibili.com/<id>`, `…bilibili.com/opus/<id>`)
/// or `native_uri` (`opus/detail/<id>`, `following/detail/<id>`).
fn dynamic_id(uri: &str, native: &str) -> Option<String> {
    let from_web = WebUri::parse(uri).and_then(|w| match w.segments.as_slice() {
        [id, ..] if w.host == "t.bilibili.com" && digits(id).is_some() => Some((*id).to_owned()),
        ["opus", id, ..] if w.host.ends_with("bilibili.com") && digits(id).is_some() => {
            Some((*id).to_owned())
        }
        _ => None,
    });
    from_web.or_else(|| {
        BiliUri::parse(native).and_then(|n| match n.segments.as_slice() {
            ["opus" | "following", "detail", id, ..] if digits(id).is_some() => {
                Some((*id).to_owned())
            }
            _ => None,
        })
    })
}

/// `bilibili://video/<aid>`.
fn native_video_aid(native: &str) -> Option<u64> {
    BiliUri::parse(native).and_then(|n| match n.segments.as_slice() {
        ["video", aid, ..] => digits(aid),
        _ => None,
    })
}

/// `bilibili://music/playlist/detail/<id>` or `…/medialist/detail/ml<id>`.
fn fav_media_id(uri: &str, native: &str) -> Option<u64> {
    let from_native = BiliUri::parse(native).and_then(|n| match n.segments.as_slice() {
        ["music", "playlist", "detail", id, ..] => digits(id),
        _ => None,
    });
    from_native.or_else(|| {
        WebUri::parse(uri).and_then(|w| {
            w.segments
                .windows(3)
                .find(|s| s[0] == "medialist" && s[1] == "detail")
                .and_then(|s| s[2].strip_prefix("ml"))
                .and_then(digits)
        })
    })
}

/// Non-empty ASCII digits that fit in u64.
fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|n| *n > 0)
}

/// `bilibili://<seg>/<seg>…?<query>` (the first segment is the "host").
struct BiliUri<'a> {
    segments: Vec<&'a str>,
    query: &'a str,
}

impl<'a> BiliUri<'a> {
    fn parse(raw: &'a str) -> Option<Self> {
        let rest = raw.trim().strip_prefix("bilibili://")?;
        let rest = rest.split('#').next().unwrap_or("");
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        (!segments.is_empty()).then_some(Self { segments, query })
    }

    /// Percent-decoded value of `key`. An unencoded nested URI's own
    /// `?…&…` spills into later pairs, which are ignored.
    fn query(&self, key: &str) -> Option<String> {
        self.query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == key).then(|| percent_decode_str(v).decode_utf8_lossy().into_owned())
        })
    }

    fn query_num(&self, key: &str) -> Option<i64> {
        self.query(key)
            .and_then(|v| digits(&v))
            .and_then(|n| i64::try_from(n).ok())
    }
}

/// `http(s)://host/<seg>…` or protocol-relative `//host/…`.
struct WebUri<'a> {
    host: &'a str,
    segments: Vec<&'a str>,
}

impl<'a> WebUri<'a> {
    fn parse(raw: &'a str) -> Option<Self> {
        let raw = raw.trim();
        let rest = raw
            .strip_prefix("https://")
            .or_else(|| raw.strip_prefix("http://"))
            .or_else(|| raw.strip_prefix("//"))?;
        let rest = rest.split(['#', '?']).next().unwrap_or("");
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let segments = path.split('/').filter(|s| !s.is_empty()).collect();
        (!host.is_empty()).then_some(Self { host, segments })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Every id, name and URL below is made up.
    const AID: u64 = 100_000_001;
    const DYN: &str = "1000000000000000001";
    const DYN_BIG: u64 = 1_000_000_000_000_000_001;

    #[tokio::test]
    async fn msg_like_detail_pages_unsigned_and_filters_invalid_users() {
        for (pn, last_mid) in [(0, 0), (2, 2001)] {
            let server = server_with(
                "/x/msgfeed/like_detail",
                ok(json!({
                    "items": [
                        {"user": {"mid": 0, "nickname": "invalid"}},
                        {"user": {"mid": -1}},
                        {"user": {"mid": "2002", "nickname": "fixture-liker",
                                  "avatar": "//i0.hdslb.com/bfs/face/fixture.jpg"},
                         "like_time": "1700000000"},
                        {"user": {"mid": 2003}, "like_time": 1700000001}
                    ],
                    "page": {"is_end": false}
                })),
            )
            .await;
            let page = mock_client(&server)
                .await
                .msg_like_detail(5_000_000_000_000_000_001, pn, last_mid)
                .await
                .unwrap();
            assert_eq!(page.items.len(), 2);
            assert_eq!(page.items[0].user.mid, 2002);
            assert_eq!(page.items[0].user.name, "fixture-liker");
            assert_eq!(
                page.items[0].user.face,
                "https://i0.hdslb.com/bfs/face/fixture.jpg"
            );
            assert_eq!(page.items[0].like_time, 1700000000);
            assert_eq!(page.last_mid, 2003);
            assert!(!page.is_end);
            let query = query_of(&server, "/x/msgfeed/like_detail").await;
            for param in [
                "platform=web".to_owned(),
                "build=0".to_owned(),
                "mobi_app=web".to_owned(),
                "card_id=5000000000000000001".to_owned(),
                format!("pn={}", pn.max(1)),
                format!("last_mid={last_mid}"),
            ] {
                assert!(query.contains(&param), "{query:?}");
            }
            assert!(
                !query
                    .iter()
                    .any(|p| p.starts_with("csrf") || p.starts_with("w_"))
            );
        }
    }

    #[tokio::test]
    async fn msg_like_detail_ends_on_empty_invalid_missing_or_end_page() {
        for data in [
            json!({"items": [], "page": {"is_end": false}}),
            json!({"items": [{"user": {"mid": 0}}], "page": {"is_end": false}}),
            json!({"items": [{"user": {"mid": 2001}}]}),
            json!({"items": [{"user": {"mid": 2001}}], "page": {"is_end": true}}),
            json!({}),
        ] {
            let server = server_with("/x/msgfeed/like_detail", ok(data)).await;
            let page = mock_client(&server)
                .await
                .msg_like_detail(1, 1, 1999)
                .await
                .unwrap();
            assert!(page.is_end);
            assert_eq!(
                page.last_mid,
                if page.items.is_empty() { 1999 } else { 2001 }
            );
        }
    }

    #[tokio::test]
    async fn msg_like_detail_minus_101_maps_to_not_logged_in() {
        let server = server_with(
            "/x/msgfeed/like_detail",
            json!({"code": -101, "message": "not logged in", "data": null}),
        )
        .await;
        assert!(matches!(
            mock_client(&server).await.msg_like_detail(1, 1, 0).await,
            Err(Error::NotLoggedIn)
        ));
    }

    fn anchor(oid: u64, kind: u32, root: i64, focus: i64) -> Option<ThreadAnchor> {
        Some(ThreadAnchor {
            target: ReplyTarget { oid, kind },
            root,
            focus,
        })
    }

    // ---- open_for_notice ----

    #[test]
    fn reply_on_my_video_opens_its_root() {
        let item = json!({
            "type": "video", "business": "视频", "business_id": 1,
            "subject_id": AID, "source_id": 501, "root_id": 0, "target_id": 0,
            "uri": "https://www.bilibili.com/video/BV1xx411c7aa",
            "native_uri": format!("bilibili://video/{AID}?page=0&comment_root_id=501")
        });
        assert_eq!(
            open_for_notice(&item),
            MsgOpen::Video {
                aid: AID,
                thread: anchor(AID, 1, 501, 501)
            }
        );
    }

    #[test]
    fn reply_to_my_comment_uses_root_id() {
        let item = json!({
            "type": "reply", "business": "评论", "business_id": 1,
            "subject_id": AID.to_string(), "source_id": "503", "root_id": 400, "target_id": 450
        });
        assert_eq!(
            open_for_notice(&item),
            MsgOpen::Video {
                aid: AID,
                thread: anchor(AID, 1, 400, 503)
            }
        );
    }

    #[test]
    fn reply_on_article_opens_article() {
        let item = json!({
            "type": "reply", "business_id": 12, "subject_id": 41_000_001,
            "source_id": 600, "root_id": 0
        });
        assert_eq!(
            open_for_notice(&item),
            MsgOpen::Article {
                cvid: 41_000_001,
                thread: anchor(41_000_001, 12, 600, 600)
            }
        );
    }

    #[test]
    fn reply_on_dynamic_takes_id_from_uri() {
        // type 17: subject_id is the dynamic id, but uri wins.
        let item = json!({
            "type": "dynamic", "business_id": 17, "subject_id": DYN_BIG,
            "source_id": 700, "root_id": 0,
            "uri": format!("https://t.bilibili.com/{DYN}#reply700"),
            "native_uri": format!("bilibili://opus/detail/{DYN}?comment_root_id=700&comment_on=1")
        });
        assert_eq!(
            open_for_notice(&item),
            MsgOpen::Dynamic {
                id: DYN.into(),
                thread: anchor(DYN_BIG, 17, 700, 700)
            }
        );
        // type 11: subject_id is the picture rid; the id comes from uri.
        let item = json!({
            "type": "dynamic", "business_id": 11, "subject_id": 300_001,
            "source_id": 701, "root_id": 0,
            "uri": format!("https://www.bilibili.com/opus/{DYN}#reply701")
        });
        assert_eq!(
            open_for_notice(&item),
            MsgOpen::Dynamic {
                id: DYN.into(),
                thread: anchor(300_001, 11, 701, 701)
            }
        );
    }

    #[test]
    fn reply_on_dynamic_falls_back_to_native_uri() {
        for native in [
            format!("bilibili://opus/detail/{DYN}?comment_root_id=702"),
            format!("bilibili://following/detail/{DYN}"),
        ] {
            let item = json!({
                "type": "dynamic", "business_id": 11, "subject_id": 300_001,
                "source_id": 702, "uri": "", "native_uri": native
            });
            assert_eq!(
                open_for_notice(&item),
                MsgOpen::Dynamic {
                    id: DYN.into(),
                    thread: anchor(300_001, 11, 702, 702)
                }
            );
        }
        // type 11 without any dynamic id: the rid is not a dynamic id.
        let item =
            json!({"type": "dynamic", "business_id": 11, "subject_id": 300_001, "source_id": 703});
        assert_eq!(open_for_notice(&item), MsgOpen::Unsupported);
        // type 17 without uri: subject_id is the dynamic id.
        let item =
            json!({"type": "dynamic", "business_id": 17, "subject_id": DYN, "source_id": 704});
        assert!(matches!(open_for_notice(&item), MsgOpen::Dynamic { id, .. } if id == DYN));
    }

    #[test]
    fn at_in_dynamic_text_opens_dynamic() {
        let item = json!({
            "type": "dynamic", "business_id": 0, "subject_id": DYN_BIG,
            "source_id": 0, "root_id": 0, "target_id": 0,
            "uri": format!("https://t.bilibili.com/{DYN}"),
            "native_uri": format!("bilibili://following/detail/{DYN}")
        });
        assert_eq!(
            open_for_notice(&item),
            MsgOpen::Dynamic {
                id: DYN.into(),
                thread: None
            }
        );
        let item = json!({"type": "dynamic", "business_id": 0, "subject_id": DYN});
        assert_eq!(
            open_for_notice(&item),
            MsgOpen::Dynamic {
                id: DYN.into(),
                thread: None
            }
        );
    }

    #[test]
    fn at_in_video_takes_aid_from_native_uri() {
        let item = json!({
            "type": "video", "business_id": 3, "subject_id": 0, "source_id": 0,
            "uri": "https://www.bilibili.com/video/BV1xx411c7aa",
            "native_uri": format!("bilibili://video/{AID}")
        });
        assert_eq!(
            open_for_notice(&item),
            MsgOpen::Video {
                aid: AID,
                thread: None
            }
        );
        let item = json!({"type": "video", "business_id": 3, "native_uri": ""});
        assert_eq!(open_for_notice(&item), MsgOpen::Unsupported);
    }

    #[test]
    fn notice_danmu_and_unknown_are_unsupported() {
        let item = json!({"type": "danmu", "business_id": 1, "subject_id": AID, "source_id": 5});
        assert_eq!(open_for_notice(&item), MsgOpen::Unsupported);
        let item = json!({"type": "reply", "business_id": 99, "subject_id": 5, "source_id": 5});
        assert_eq!(open_for_notice(&item), MsgOpen::Unsupported);
        assert_eq!(open_for_notice(&json!({})), MsgOpen::Unsupported);
        assert_eq!(open_for_notice(&Value::Null), MsgOpen::Unsupported);
    }

    // ---- open_for_like ----

    #[test]
    fn liked_video_comment_from_native_uri() {
        let item = json!({
            "type": "reply", "item_id": 801, "business_id": 0,
            "native_uri": format!("bilibili://video/{AID}?page=0&comment_root_id=801")
        });
        assert_eq!(
            open_for_like(&item),
            MsgOpen::Video {
                aid: AID,
                thread: anchor(AID, 1, 801, 801)
            }
        );
        let item = json!({
            "type": "reply", "item_id": 802,
            "native_uri": format!(
                "bilibili://video/{AID}?page=0&comment_root_id=800&comment_secondary_id=802"
            )
        });
        assert_eq!(
            open_for_like(&item),
            MsgOpen::Video {
                aid: AID,
                thread: anchor(AID, 1, 800, 802)
            }
        );
    }

    #[test]
    fn liked_comment_detail_with_encoded_and_plain_enter_uri() {
        let encoded = format!(
            "bilibili://comment/detail/11/300001/900/?subType=0&anchor=901&showEnter=1&enterUri=bilibili%3A%2F%2Fopus%2Fdetail%2F{DYN}%3Ffoo%3D1&enterName=x"
        );
        let plain = format!(
            "bilibili://comment/detail/11/300001/900/?anchor=901&enterUri=bilibili://opus/detail/{DYN}?foo=1&bar=2"
        );
        for native in [encoded, plain] {
            let item = json!({"type": "reply", "item_id": 901, "native_uri": native});
            assert_eq!(
                open_for_like(&item),
                MsgOpen::Dynamic {
                    id: DYN.into(),
                    thread: anchor(300_001, 11, 900, 901)
                }
            );
        }
    }

    #[test]
    fn liked_comment_detail_article_video_and_fallbacks() {
        let item = json!({
            "type": "reply", "item_id": 911,
            "native_uri": "bilibili://comment/detail/12/41000001/910/?enterUri=bilibili%3A%2F%2Farticle%2F41000001"
        });
        assert_eq!(
            open_for_like(&item),
            MsgOpen::Article {
                cvid: 41_000_001,
                thread: anchor(41_000_001, 12, 910, 911)
            }
        );
        let item = json!({
            "type": "reply", "item_id": 0,
            "native_uri": format!("bilibili://comment/detail/1/{AID}/920/?anchor=921&enterUri=bilibili://video/{AID}")
        });
        assert_eq!(
            open_for_like(&item),
            MsgOpen::Video {
                aid: AID,
                thread: anchor(AID, 1, 920, 921)
            }
        );
        // No anchor, no enterUri: focus falls back to item_id, content to
        // the comment area.
        let item = json!({
            "type": "reply", "item_id": 931,
            "native_uri": "bilibili://comment/detail/12/41000001/930/"
        });
        assert_eq!(
            open_for_like(&item),
            MsgOpen::Article {
                cvid: 41_000_001,
                thread: anchor(41_000_001, 12, 930, 931)
            }
        );
        let item = json!({
            "type": "reply", "item_id": 941,
            "native_uri": "bilibili://comment/detail/11/300001/940/"
        });
        assert_eq!(open_for_like(&item), MsgOpen::Unsupported);
        let item = json!({
            "type": "reply", "item_id": 951,
            "native_uri": "bilibili://comment/detail/x/300001/950/"
        });
        assert_eq!(open_for_like(&item), MsgOpen::Unsupported);
    }

    #[test]
    fn liked_video_dynamic_and_fav_folder() {
        let item = json!({"type": "video", "native_uri": format!("bilibili://video/{AID}")});
        assert_eq!(
            open_for_like(&item),
            MsgOpen::Video {
                aid: AID,
                thread: None
            }
        );
        let item =
            json!({"type": "dynamic", "native_uri": format!("bilibili://opus/detail/{DYN}")});
        assert_eq!(
            open_for_like(&item),
            MsgOpen::Dynamic {
                id: DYN.into(),
                thread: None
            }
        );
        let item = json!({
            "type": "media-list",
            "uri": "https://www.bilibili.com/medialist/detail/ml7000001",
            "native_uri": "bilibili://music/playlist/detail/7000001"
        });
        assert_eq!(
            open_for_like(&item),
            MsgOpen::FavFolder {
                media_id: 7_000_001
            }
        );
        let item = json!({
            "type": "media-list",
            "uri": "https://www.bilibili.com/medialist/detail/ml7000002?type=1",
            "native_uri": ""
        });
        assert_eq!(
            open_for_like(&item),
            MsgOpen::FavFolder {
                media_id: 7_000_002
            }
        );
    }

    #[test]
    fn like_danmu_and_unknown_are_unsupported() {
        for item in [
            json!({"type": "danmu", "item_id": 1}),
            json!({"type": "album", "native_uri": "bilibili://album/1"}),
            json!({"type": "reply", "native_uri": "https://www.bilibili.com/video/BV1"}),
            json!({"type": "video", "native_uri": "bilibili://video/BV1xx"}),
            json!({"type": "media-list", "uri": "", "native_uri": ""}),
            json!({}),
        ] {
            assert_eq!(open_for_like(&item), MsgOpen::Unsupported, "{item}");
        }
    }

    // ---- HTTP ----

    fn ok(data: Value) -> Value {
        json!({"code": 0, "message": "0", "data": data})
    }

    async fn server_with(route: &str, body: Value) -> MockServer {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        server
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

    fn reply_item(id: u64, time: i64) -> Value {
        json!({
            "id": id,
            "user": {"mid": 2001, "nickname": "用户甲", "avatar": "http://i0.hdslb.com/bfs/face/x.jpg"},
            "item": {
                "type": "reply", "business": "评论", "business_id": 1,
                "subject_id": AID, "source_id": 503, "root_id": 400, "target_id": 450,
                "source_content": "回复正文", "target_reply_content": "我的评论",
                "root_reply_content": "根评论", "title": "视频标题", "desc": "",
                "image": "//i0.hdslb.com/bfs/archive/x.jpg"
            },
            "counts": 1,
            "reply_time": time
        })
    }

    #[tokio::test]
    async fn msg_unread_reads_counts() {
        let server = server_with(
            "/x/msgfeed/unread",
            ok(json!({"reply": 3, "at": "2", "like": 120, "sys_msg": 9, "up": 0})),
        )
        .await;
        let counts = mock_client(&server)
            .await
            .msg_unread()
            .await
            .expect("counts");
        assert_eq!(
            counts,
            MsgCounts {
                reply: 3,
                at: 2,
                like: 120,
                sys_msg: 9,
            }
        );
        assert_eq!(counts.total(), 134);
        assert_eq!(counts.get(MsgKind::At), 2);
        let q = query_of(&server, "/x/msgfeed/unread").await;
        for p in ["platform=web", "build=0", "mobi_app=web"] {
            assert!(q.iter().any(|x| x == p), "{p} missing in {q:?}");
        }
        assert!(!q.iter().any(|x| x.starts_with("w_rid")), "{q:?}");

        let server = server_with("/x/msgfeed/unread", ok(json!({}))).await;
        let counts = mock_client(&server).await.msg_unread().await.expect("zero");
        assert_eq!(counts, MsgCounts::default());
    }

    #[tokio::test]
    async fn msg_unread_minus_101_maps_to_not_logged_in() {
        let server = server_with(
            "/x/msgfeed/unread",
            json!({"code": -101, "message": "账号未登录", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .msg_unread()
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn msg_replies_first_page_parses_items_and_cursor() {
        let server = server_with(
            "/x/msgfeed/reply",
            ok(json!({
                "cursor": {"is_end": false, "id": "5000000000000000001", "time": 1_700_000_100},
                "items": [reply_item(5_000_000_000_000_000_003, 1_700_000_300), {"id": 0}],
                "last_view_at": 1_700_000_000
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .msg_replies(None)
            .await
            .expect("page");
        assert_eq!(page.items.len(), 1, "id 0 dropped");
        assert_eq!(
            page.next,
            Some(MsgCursor {
                id: 5_000_000_000_000_000_001,
                time: 1_700_000_100
            })
        );
        let it = &page.items[0];
        assert_eq!(it.id, 5_000_000_000_000_000_003);
        assert_eq!(it.time, 1_700_000_300);
        assert_eq!(
            it.users,
            vec![MsgUser {
                mid: 2001,
                name: "用户甲".into(),
                face: "https://i0.hdslb.com/bfs/face/x.jpg".into()
            }]
        );
        assert_eq!(it.counts, 1);
        assert_eq!(it.item_type, "reply");
        assert_eq!(it.business, "评论");
        assert_eq!(it.business_id, 1);
        assert!(it.to_my_reply);
        assert_eq!(it.content, "回复正文");
        assert_eq!(it.subject.title, "视频标题");
        assert_eq!(it.subject.image, "https://i0.hdslb.com/bfs/archive/x.jpg");
        assert_eq!(it.subject.reply_content, "我的评论");
        assert_eq!(
            it.open,
            MsgOpen::Video {
                aid: AID,
                thread: anchor(AID, 1, 400, 503)
            }
        );
        let q = query_of(&server, "/x/msgfeed/reply").await;
        assert!(!q.iter().any(|x| x.starts_with("id=")), "{q:?}");
        assert!(!q.iter().any(|x| x.starts_with("reply_time=")), "{q:?}");
        assert!(!q.iter().any(|x| x.starts_with("w_rid")), "{q:?}");
    }

    #[tokio::test]
    async fn msg_pages_send_cursor_and_stop_at_is_end() {
        let cursor = MsgCursor {
            id: 5_000_000_000_000_000_001,
            time: 1_700_000_100,
        };
        for (kind, route, time_key) in [
            (MsgKind::Reply, "/x/msgfeed/reply", "reply_time"),
            (MsgKind::At, "/x/msgfeed/at", "at_time"),
        ] {
            let server = server_with(
                route,
                ok(json!({
                    "cursor": {"is_end": true, "id": 1, "time": 1},
                    "items": [reply_item(7, 1)]
                })),
            )
            .await;
            let page = mock_client(&server)
                .await
                .msg_page(kind, Some(cursor))
                .await
                .expect("page");
            assert_eq!(page.items.len(), 1);
            assert_eq!(page.next, None, "is_end");
            let q = query_of(&server, route).await;
            assert!(q.iter().any(|x| x == "id=5000000000000000001"), "{q:?}");
            let t = format!("{time_key}=1700000100");
            assert!(q.contains(&t), "{t} missing in {q:?}");
            assert!(q.iter().any(|x| x == "mobi_app=web"), "{q:?}");
        }
    }

    #[tokio::test]
    async fn msg_ats_parses_at_time_and_text_mentions() {
        let server = server_with(
            "/x/msgfeed/at",
            ok(json!({
                "cursor": {"is_end": true, "id": 0, "time": 0},
                "items": [{
                    "id": 31,
                    "user": {"mid": "2002", "nickname": "用户乙", "avatar": ""},
                    "item": {
                        "type": "dynamic", "business": "动态", "business_id": 0,
                        "subject_id": DYN, "source_id": 0, "root_id": 0, "target_id": 0,
                        "uri": format!("https://t.bilibili.com/{DYN}"),
                        "native_uri": format!("bilibili://following/detail/{DYN}"),
                        "source_content": "正文 @我"
                    },
                    "at_time": 1_700_000_500
                }],
                "last_view_at": null
            })),
        )
        .await;
        let page = mock_client(&server).await.msg_ats(None).await.expect("ats");
        assert_eq!(page.next, None);
        let it = &page.items[0];
        assert_eq!(it.time, 1_700_000_500);
        assert_eq!(it.users[0].mid, 2002);
        assert!(!it.to_my_reply);
        assert_eq!(
            it.open,
            MsgOpen::Dynamic {
                id: DYN.into(),
                thread: None
            }
        );
    }

    fn like_item(id: u64, users: usize, counts: u64) -> Value {
        let users: Vec<Value> = (0..users)
            .map(|i| json!({"mid": 3000 + i, "nickname": format!("点赞者{i}"), "avatar": ""}))
            .collect();
        json!({
            "id": id,
            "users": users,
            "item": {
                "item_id": 801, "type": "reply", "business": "评论", "business_id": 0,
                "title": "我的评论", "desc": "", "image": "",
                "native_uri": format!("bilibili://video/{AID}?page=0&comment_root_id=801")
            },
            "counts": counts,
            "like_time": 1_700_000_900,
            "notice_state": 0
        })
    }

    #[tokio::test]
    async fn msg_likes_first_page_merges_latest_on_top() {
        let server = server_with(
            "/x/msgfeed/like",
            ok(json!({
                "latest": {"items": [like_item(41, 2, 2), like_item(42, 1, 1)], "last_view_at": 0},
                "total": {
                    "cursor": {"id": 43, "is_end": false, "time": 1_700_000_800},
                    "items": [like_item(42, 1, 1), like_item(43, 5, 9)]
                }
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .msg_likes(None)
            .await
            .expect("likes");
        let ids: Vec<u64> = page.items.iter().map(|i| i.id).collect();
        assert_eq!(ids, [41, 42, 43], "latest first, deduped by id");
        assert_eq!(
            page.next,
            Some(MsgCursor {
                id: 43,
                time: 1_700_000_800
            })
        );
        let last = &page.items[2];
        assert_eq!(last.users.len(), 5);
        assert_eq!(last.counts, 9);
        assert_eq!(last.time, 1_700_000_900);
        assert!(last.content.is_empty());
        assert_eq!(last.subject.title, "我的评论");
        assert_eq!(
            last.open,
            MsgOpen::Video {
                aid: AID,
                thread: anchor(AID, 1, 801, 801)
            }
        );
    }

    #[tokio::test]
    async fn msg_likes_next_page_ignores_latest_and_sends_like_time() {
        let server = server_with(
            "/x/msgfeed/like",
            ok(json!({
                "latest": {"items": [like_item(41, 1, 1)]},
                "total": {
                    "cursor": {"id": 50, "is_end": true, "time": 1},
                    "items": [like_item(44, 1, 1)]
                }
            })),
        )
        .await;
        let page = mock_client(&server)
            .await
            .msg_likes(Some(MsgCursor {
                id: 43,
                time: 1_700_000_800,
            }))
            .await
            .expect("likes");
        let ids: Vec<u64> = page.items.iter().map(|i| i.id).collect();
        assert_eq!(ids, [44]);
        assert_eq!(page.next, None);
        let q = query_of(&server, "/x/msgfeed/like").await;
        assert!(q.iter().any(|x| x == "id=43"), "{q:?}");
        assert!(q.iter().any(|x| x == "like_time=1700000800"), "{q:?}");
    }

    #[tokio::test]
    async fn msg_pages_end_on_empty_items_or_missing_cursor() {
        let server = server_with(
            "/x/msgfeed/reply",
            ok(json!({"cursor": {"is_end": false, "id": 9, "time": 9}, "items": []})),
        )
        .await;
        let page = mock_client(&server)
            .await
            .msg_replies(None)
            .await
            .expect("empty");
        assert!(page.items.is_empty());
        assert_eq!(page.next, None, "empty page ends");

        let server = server_with("/x/msgfeed/like", ok(json!({}))).await;
        let page = mock_client(&server)
            .await
            .msg_likes(None)
            .await
            .expect("bare");
        assert_eq!(page, MsgPage::default());
    }

    #[tokio::test]
    async fn msg_pages_minus_101_maps_to_not_logged_in() {
        for (kind, route) in [
            (MsgKind::Reply, "/x/msgfeed/reply"),
            (MsgKind::At, "/x/msgfeed/at"),
            (MsgKind::Like, "/x/msgfeed/like"),
        ] {
            let server = server_with(
                route,
                json!({"code": -101, "message": "账号未登录", "data": null}),
            )
            .await;
            let err = mock_client(&server)
                .await
                .msg_page(kind, None)
                .await
                .expect_err("-101");
            assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        }
    }
}
