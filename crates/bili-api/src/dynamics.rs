//! User dynamics feed (`GET /x/polymer/web-dynamic/v1/feed/all`): the
//! followed-UPs timeline of the logged-in account, and — with the
//! documented `host_mid` parameter — one UP's dynamics timeline.
//!
//! The endpoint is login-only (`code -101` otherwise) and needs no WBI
//! signature (task research: every live implementation calls it unsigned),
//! so it goes through `get_json`. It always sends `features=itemOpusStyle`:
//! without it new-format picture posts come back as `MAJOR_TYPE_DRAW` with
//! pictures only and no caption anywhere in the item (2026-11-07 probe);
//! with it they are `MAJOR_TYPE_OPUS` carrying title and body. Pagination
//! uses the opaque `data.offset`
//! cursor, passed through verbatim; the end is signaled by
//! `has_more == false`. The feed's "no data" business code (4101132) is
//! intercepted here as an empty page instead of an error — the shared
//! envelope layer stays untouched.
//!
//! Entries are parsed one by one so a malformed or unsupported entry is
//! dropped (with a count) instead of failing the whole batch. Every kept
//! entry is an author + pin flag + counts + [`DynContent`]: videos,
//! picture / text / article posts, plain-text posts (no major, text in
//! `module_dynamic.desc`, let through by `item.type == DYNAMIC_TYPE_WORD`)
//! and forwards (caption in `desc`, the original post in `orig`, parsed
//! with the same content parser; a deleted or unsupported original becomes
//! [`DynForward::Unavailable`]). Live rooms, pgc / ugc-season updates
//! ([`DynBody::Live`] / [`DynBody::Media`]) and courses, music, medialists
//! and common shares ([`DynBody::Compact`]) are dispatched by `item.type`;
//! other kinds (`COMMON_VERTICAL`…) are dropped. A pgc author is a season,
//! not a user: its `mid` is reported as 0. Field types are read
//! defensively (int/String drift, e.g. pilipro#31), mirroring the search
//! module's field helpers.
//!
//! Single picture/text dynamics are opened with
//! `GET /x/polymer/web-dynamic/v1/detail` ([`Client::dynamic_detail`]):
//! unsigned, login-only, and `data.item` has the same shape as a feed
//! item, so the same field and body helpers read it.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::feed::{FeedItem, https_cover};
use crate::reply::ReplyTarget;
use crate::rich_link::{RichTarget, normalize_url};
use crate::video_ref::exact_bvid;

/// One parsed feed entry.
#[derive(Debug, Clone)]
pub struct DynamicsEntry {
    /// Dynamic id (`items[].id_str`, opaque).
    pub dyn_id: String,
    pub author: DynAuthor,
    /// `modules.module_tag.text == "置顶"`.
    pub pinned: bool,
    pub stat: DynStat,
    pub content: DynContent,
}

/// New-style topic attached to a dynamic (`modules.module_dynamic.topic`),
/// separate from inline `#…#` `RICH_TEXT_NODE_TYPE_TOPIC` nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynTopic {
    pub id: i64,
    pub name: String,
    /// Normalised `http(s)://` URL; empty when missing or rejected by
    /// [`normalize_url`].
    pub jump_url: String,
}

/// Displayable content of one dynamic (a feed entry, or the original post
/// inside a forward).
#[derive(Debug, Clone)]
pub struct DynContent {
    /// Optional new-style topic tag (`modules.module_dynamic.topic`).
    pub topic: Option<DynTopic>,
    /// Bold title (`opus.title` / `article.title`); `None` when blank.
    pub title: Option<String>,
    /// Body text, or the caption of a video / forward (empty nodes dropped).
    pub nodes: Vec<RichNode>,
    /// `opus.summary.has_more`: the server cut the body short.
    pub truncated: bool,
    /// Article (专栏) post (`DYNAMIC_TYPE_ARTICLE` or `MAJOR_TYPE_ARTICLE`):
    /// shown as a card but not openable in the dynamic detail page.
    pub article: bool,
    pub body: DynBody,
}

/// Main block of a dynamic, below its text.
#[derive(Debug, Clone)]
pub enum DynBody {
    /// Plain text: nothing below the text.
    Text,
    /// Picture / article post (article covers are pictures too). Never empty.
    Pics(Vec<DynPic>),
    Video(DynVideo),
    /// Only at the top level: the original of a forward is never itself a
    /// forward.
    Forward(Box<DynForward>),
    /// Live room (`LIVE_RCMD`, `LIVE`, `SUBSCRIPTION_NEW`).
    Live(DynLive),
    /// Large-cover media: pgc episodes and ugc-season updates.
    Media(DynMedia),
    /// Compact strip: courses, music, medialists, common shares.
    Compact(DynCompact),
}

/// Live room block. `room_id` is never 0 and `title` never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynLive {
    pub room_id: u64,
    pub title: String,
    /// https URL without a size suffix; empty when missing.
    pub cover: String,
    /// Live now (`live_status == 1` / `live_state == 1`).
    pub live: bool,
    /// Area name; may be empty.
    pub area: String,
    /// Server-formatted audience text (`7947人看过`); may be empty.
    pub watched: String,
}

/// Large-cover media block. `title` is never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynMedia {
    pub kind: MediaKind,
    pub title: String,
    /// https URL without a size suffix; empty when missing.
    pub cover: String,
    /// Kind badge (`纪录片`, `合集`…); may be empty.
    pub badge: String,
    /// Seconds; 0 when unknown.
    pub duration: u32,
    pub play: u64,
    pub danmaku: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    /// Bangumi / film episode (`PGC`, `PGC_UNION`).
    Pgc { target: crate::PgcId },
    /// Ugc-season update: plays this episode's video. `aid` is never 0.
    UgcSeason { aid: u64 },
}

/// Compact strip block. `title` is never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynCompact {
    pub kind: CompactKind,
    pub title: String,
    /// May be empty.
    pub subtitle: String,
    /// https URL without a size suffix; empty when missing.
    pub cover: String,
    /// May be empty.
    pub badge: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactKind {
    Courses,
    Music,
    /// Favourite folder; `id` is never 0 (a missing id is [`Self::Common`]).
    Medialist {
        id: i64,
    },
    Common,
}

/// Video post: the feed-card shape plus the danmaku count.
#[derive(Debug, Clone)]
pub struct DynVideo {
    /// `cid` is always 0 (the vod pipeline fetches the real cid from the
    /// view endpoint); owner and pubdate come from the dynamic's author.
    pub item: FeedItem,
    pub danmaku: u64,
}

/// Original post inside a forward.
#[derive(Debug, Clone)]
#[allow(
    clippy::large_enum_variant,
    reason = "always held behind the Box in DynBody::Forward"
)]
pub enum DynForward {
    /// `content.body` is never [`DynBody::Forward`]. Originals carry no
    /// counts and usually an empty `pub_time` (task probe 2026-11-07).
    Orig {
        dyn_id: String,
        author: DynAuthor,
        content: DynContent,
    },
    /// Deleted original (`major.none.tips`) or a kind this client cannot
    /// show (`COMMON_VERTICAL`, a live room without its room id…); `tip`
    /// is empty when the server sent none.
    Unavailable { tip: String },
}

/// Full content of one picture / text dynamic or one forward
/// ([`Client::dynamic_detail`]).
#[derive(Debug, Clone)]
pub struct DynDetail {
    /// Dynamic id (`item.id_str`, opaque).
    pub dyn_id: String,
    pub author: DynAuthor,
    /// Optional new-style topic tag (`modules.module_dynamic.topic`).
    pub topic: Option<DynTopic>,
    /// `opus.title`; `None` when null or empty.
    pub title: Option<String>,
    /// Body as rich-text nodes (empty nodes dropped); a forward's caption
    /// (`module_dynamic.desc`, may be empty).
    pub nodes: Vec<RichNode>,
    /// `opus.summary.has_more`: the server marked the body as incomplete.
    pub truncated: bool,
    pub pics: Vec<DynPic>,
    pub stat: DynStat,
    /// Comment subject (`basic.comment_type` + `basic.comment_id_str`);
    /// `None` when either is missing.
    pub comment: Option<ReplyTarget>,
    /// `Some` only for a forward (`DYNAMIC_TYPE_FORWARD`): its original,
    /// parsed like the feed's. A forward has no title, pictures, or
    /// truncation.
    pub forward: Option<DynForward>,
}

/// Dynamic author (`modules.module_author`).
#[derive(Debug, Clone, Default)]
pub struct DynAuthor {
    pub mid: i64,
    pub name: String,
    /// https avatar URL without a size suffix; see [`crate::cover_url`].
    pub face: String,
    /// Publish time, unix seconds (0 when missing).
    pub pub_ts: i64,
    /// Server-formatted publish time (`pub_time`, e.g. "2小时前"); may be empty.
    pub pub_time: String,
    /// Action text (`pub_action`, e.g. "投稿了视频"); often empty.
    pub pub_action: String,
}

/// One picture of a dynamic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynPic {
    /// https URL without a size suffix; see [`crate::image_url_width`] /
    /// [`crate::cover_url`].
    pub url: String,
    /// Original pixel size; 0 when missing.
    pub width: u32,
    pub height: u32,
}

/// Interaction counts (`modules.module_stat.*.count`) and whether the
/// logged-in user liked the dynamic (`module_stat.like.status`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DynStat {
    pub like: u64,
    pub comment: u64,
    pub forward: u64,
    pub liked: bool,
}

/// One rich-text body node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RichNode {
    Text(String),
    /// Emoji `text` (e.g. `[doge]`) with its image: `url` is the https
    /// `emoji.icon_url` (may be empty: show `text`), `anim_url` prefers
    /// `webp_url` over `gif_url` (or `icon_url` if `.gif`/`.webp`), `large` is
    /// `emoji.size == 2` (40 px, else 20 px).
    Emoji {
        text: String,
        url: String,
        anim_url: Option<String>,
        large: bool,
    },
    /// Any other node (topic, @, link, BV, lottery, vote…): highlighted.
    /// `text` is shown (a video's title for BV / AV); `orig` is the source
    /// text for copying (`orig_text`, else `text`). `target == None` is
    /// highlighted only.
    Highlight {
        kind: RichKind,
        text: String,
        orig: String,
        target: Option<RichTarget>,
    },
}

/// Highlight category of a [`RichNode::Highlight`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichKind {
    Topic,
    /// `@` node; the value is the mentioned user's mid (`rid`), 0 when
    /// missing or malformed.
    Mention(i64),
    Link,
    /// `BV` / `AV` node: `text` is the video title.
    Video,
    Other,
}

/// One page of the dynamics feed.
#[derive(Debug, Clone, Default)]
pub struct DynamicsPage {
    pub entries: Vec<DynamicsEntry>,
    /// Opaque cursor for the next request; `None` when the response
    /// carries no offset (an end signal alongside `has_more`).
    pub next_offset: Option<String>,
    pub has_more: bool,
    /// `data.update_baseline` (the newest dynamic id, opaque): the baseline
    /// of the new-dynamics check (`feed/all/update`). Only meaningful on a
    /// first page; `None` when missing, empty or `"0"`.
    pub update_baseline: Option<String>,
    /// `data.total` reported by `feed/space` (`None` on `feed/all` or when
    /// absent / unparseable).
    pub total: Option<u64>,
}

#[derive(Deserialize, Default)]
struct FeedAllData {
    #[serde(default)]
    items: Vec<Value>,
    #[serde(default)]
    offset: Value,
    #[serde(default)]
    has_more: Value,
    #[serde(default)]
    update_baseline: Value,
    #[serde(default)]
    total: Value,
}

impl FeedAllData {
    fn into_page(self) -> DynamicsPage {
        let mut entries = Vec::with_capacity(self.items.len());
        let mut dropped = 0u32;
        for item in self.items {
            match parse_entry(&item) {
                Some(entry) => entries.push(entry),
                None => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = "feed_all",
                dropped,
                "dropped unsupported or malformed dynamics"
            );
        }
        let next_offset = self
            .offset
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let update_baseline = match &self.update_baseline {
            Value::String(s) => Some(s.trim().to_owned()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
        .filter(|s| !s.is_empty() && s != "0");
        let total = match &self.total {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.trim().parse::<u64>().ok(),
            _ => None,
        };
        DynamicsPage {
            entries,
            next_offset,
            has_more: self.has_more.as_bool().unwrap_or(false),
            update_baseline,
            total,
        }
    }
}

/// Type filter of the followed feed (`type` query value; the web dynamics
/// page's tabs). Only [`Client::feed_all`] sends it: `host_mid` and `type`
/// are mutually exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DynFeedType {
    #[default]
    All,
    /// 视频投稿.
    Video,
    /// 追番追剧.
    Pgc,
    /// 专栏.
    Article,
}

impl DynFeedType {
    pub fn as_param(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Video => "video",
            Self::Pgc => "pgc",
            Self::Article => "article",
        }
    }
}

/// One UP of the "recently updated" strip (`portal` / `uplist`
/// `up_list.items[]`). `mid` is never 0 and `uname` never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynUpItem {
    pub mid: u64,
    pub uname: String,
    /// https avatar URL without a size suffix; may be empty.
    pub face: String,
    /// The UP has dynamics the account has not seen yet.
    pub has_update: bool,
}

/// One live followed UP from `portal`'s `live_users.items[]`.
/// `room_id` is always > 0 and `uname` is never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynLiveUser {
    pub mid: u64,
    pub uname: String,
    /// https avatar URL without a size suffix; may be empty.
    pub face: String,
    pub room_id: u64,
    /// Live room title (trimmed); may be empty.
    pub title: String,
}

/// Live followed UPs returned in `portal`'s `live_users` block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DynLiveUsers {
    pub count: u32,
    pub items: Vec<DynLiveUser>,
}

/// Combined result of the dynamics `portal` (+ `uplist` continuation) call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DynPortal {
    pub ups: Vec<DynUpItem>,
    pub live_users: DynLiveUsers,
}

/// Page cap of the `uplist` continuation (the first `portal` page counts).
pub const UP_LIST_MAX_PAGES: usize = 10;

const SPACE_DYN_FEATURES: &str = "itemOpusStyle,listOnlyfans,opusBigCover,onlyfansVote,decorationCard,onlyfansAssetsV2,forwardListHidden,ugcDelete";
const SPACE_DEVICE_REQ_JSON: &str = r#"{"platform":"web","device":"pc","spmid":"333.1387"}"#;

impl Client {
    /// Fetch one page of the logged-in account's dynamics feed, filtered by
    /// `kind` (always sent as `type`). The offset is the previous
    /// response's cursor verbatim (never synthesized); `None` requests the
    /// first page.
    pub async fn feed_all(&self, kind: DynFeedType, offset: Option<&str>) -> Result<DynamicsPage> {
        self.feed_all_inner(None, Some(kind), offset).await
    }

    /// Fetch one page of one UP's dynamics timeline via `feed/all?host_mid=`.
    pub async fn feed_all_host(&self, host_mid: u64, offset: Option<&str>) -> Result<DynamicsPage> {
        self.feed_all_inner(Some(host_mid), None, offset).await
    }

    /// Fetch one page of one UP's space dynamics timeline
    /// (`GET /x/polymer/web-dynamic/v1/feed/space`). WBI-signed with space
    /// `Referer` / `Origin` and web fingerprint params; login-mandatory in
    /// practice (anonymous requests return an empty shell). Carries pinned
    /// entries first and reports `DynamicsPage::total`.
    pub async fn feed_space(&self, host_mid: u64, offset: Option<&str>) -> Result<DynamicsPage> {
        let url = format!(
            "{}/x/polymer/web-dynamic/v1/feed/space",
            self.config().api_base
        );
        let referer = format!("https://space.bilibili.com/{host_mid}/dynamic");
        let params = [
            ("offset", offset.unwrap_or("").to_owned()),
            ("host_mid", host_mid.to_string()),
            ("timezone_offset", "-480".to_owned()),
            ("features", SPACE_DYN_FEATURES.to_owned()),
            ("platform", "web".to_owned()),
            ("web_location", "333.1387".to_owned()),
            ("dm_img_list", crate::space::DM_IMG_LIST.to_owned()),
            ("dm_img_str", crate::space::DM_IMG_STR.to_owned()),
            (
                "dm_cover_img_str",
                crate::space::DM_COVER_IMG_STR.to_owned(),
            ),
            ("dm_img_inter", crate::space::DM_IMG_INTER.to_owned()),
            ("x-bili-device-req-json", SPACE_DEVICE_REQ_JSON.to_owned()),
        ];
        let data: FeedAllData = self
            .get_signed_with_origin(
                &url,
                &params,
                Some(&referer),
                Some("https://space.bilibili.com"),
            )
            .await?;
        let page = data.into_page();
        tracing::debug!(
            target: "bili_api",
            op = "feed_space",
            host_mid,
            n = page.entries.len(),
            has_more = page.has_more,
            total = page.total,
            "space dynamics"
        );
        Ok(page)
    }

    /// The dynamics `portal` (`up_list_more=1`) plus `uplist` continuation up
    /// to [`UP_LIST_MAX_PAGES`] pages: returns both the "recently updated" UP
    /// strip (server order, `mid` deduplicated) and the currently live followed
    /// UPs (`data.live_users`, server order, `room_id` deduplicated). Login-only,
    /// unsigned. `my_info` is ignored. A failed continuation page keeps what
    /// was already fetched.
    pub async fn dyn_portal(&self) -> Result<DynPortal> {
        const OP: &str = "dyn_portal";
        let base = &self.config().api_base;
        let url = format!("{base}/x/polymer/web-dynamic/v1/portal");
        let data: Value = self
            .get_json(&url, &[("up_list_more", "1".to_owned())])
            .await?;
        let (live_users, live_dropped) = parse_live_users(data.get("live_users"));
        let mut ups = Vec::new();
        let (mut has_more, mut offset) = push_up_list(&mut ups, data.get("up_list"));
        let mut pages = 1;
        let url = format!("{base}/x/polymer/web-dynamic/v1/uplist");
        while has_more && pages < UP_LIST_MAX_PAGES {
            let Some(cursor) = offset.take() else { break };
            let params = [("offset", cursor), ("platform", "web".to_owned())];
            match self.get_json::<Value>(&url, &params).await {
                Ok(data) => {
                    // `uplist` returns the list object as `data` itself.
                    let list = data.get("up_list").unwrap_or(&data);
                    (has_more, offset) = push_up_list(&mut ups, Some(list));
                    pages += 1;
                }
                Err(e) => {
                    // No URL / cookie: the error's Display carries neither.
                    tracing::debug!(target: "bili_api", op = OP, pages, error = %e, "up list continuation failed");
                    break;
                }
            }
        }
        tracing::debug!(
            target: "bili_api",
            op = OP,
            pages,
            ups = ups.len(),
            live = live_users.items.len(),
            live_count = live_users.count,
            live_dropped,
            "portal"
        );
        Ok(DynPortal { ups, live_users })
    }

    /// The "recently updated" UP strip of the dynamics page: delegates to
    /// [`Client::dyn_portal`] and returns `ups`.
    pub async fn dyn_up_list(&self) -> Result<Vec<DynUpItem>> {
        self.dyn_portal().await.map(|portal| portal.ups)
    }

    async fn feed_all_inner(
        &self,
        host_mid: Option<u64>,
        kind: Option<DynFeedType>,
        offset: Option<&str>,
    ) -> Result<DynamicsPage> {
        let url = format!(
            "{}/x/polymer/web-dynamic/v1/feed/all",
            self.config().api_base
        );
        let mut params: Vec<(&str, String)> =
            offset.iter().map(|o| ("offset", (*o).to_owned())).collect();
        params.extend(host_mid.iter().map(|m| ("host_mid", m.to_string())));
        params.extend(kind.iter().map(|k| ("type", k.as_param().to_owned())));
        params.push(("features", "itemOpusStyle".to_owned()));
        match self.get_json::<FeedAllData>(&url, &params).await {
            Ok(data) => Ok(data.into_page()),
            // The feed's "no data" business code: an empty result, not an
            // error (see the endpoint research).
            Err(Error::Api {
                code: 4_101_132, ..
            }) => Ok(DynamicsPage::default()),
            Err(e) => Err(e),
        }
    }

    /// Fetch one picture / text dynamic or one forward by its id
    /// (`id_str`). Articles, videos and other kinds, non-forward posts with
    /// neither text nor pictures, and missing / deleted posts
    /// (`code=4101105`, or `code=0` with an empty-shell item) are
    /// [`Error::Unsupported`]. A forward whose original cannot be shown is
    /// still returned, with [`DynForward::Unavailable`].
    pub async fn dynamic_detail(&self, dyn_id: &str) -> Result<DynDetail> {
        const OP: &str = "dynamic_detail";
        let url = format!("{}/x/polymer/web-dynamic/v1/detail", self.config().api_base);
        let params = [
            ("id", dyn_id.to_owned()),
            ("features", "itemOpusStyle".to_owned()),
        ];
        let data: Value = match self.get_json(&url, &params).await {
            Ok(data) => data,
            Err(Error::Api {
                code: 4_101_105, ..
            }) => return Err(Error::Unsupported { op: OP }),
            Err(e) => return Err(e),
        };
        let item = data
            .get("item")
            .filter(|v| v.is_object())
            .ok_or_else(|| Error::decode(OP, "missing .data.item"))?;
        parse_detail(item).ok_or(Error::Unsupported { op: OP })
    }
}

/// Append the UPs of one `up_list` (an object `{items, has_more, offset}`,
/// or a bare array without paging) to `out`, skipping duplicates and
/// entries without a mid or name. Returns `(has_more, next offset)`.
fn push_up_list(out: &mut Vec<DynUpItem>, list: Option<&Value>) -> (bool, Option<String>) {
    let Some(list) = list else {
        return (false, None);
    };
    let (entries, has_more, offset) = match list {
        Value::Array(a) => (a.as_slice(), false, None),
        Value::Object(_) => (
            list.get("items")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice),
            list.get("has_more").is_some_and(value_bool),
            match list.get("offset") {
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            },
        ),
        _ => (&[][..], false, None),
    };
    for entry in entries {
        let Some(mid) = positive_u64(entry, "mid") else {
            continue;
        };
        let uname = str_field(entry, "uname").trim();
        if uname.is_empty() || out.iter().any(|u| u.mid == mid) {
            continue;
        }
        out.push(DynUpItem {
            mid,
            uname: uname.to_owned(),
            face: https_cover(str_field(entry, "face")),
            has_update: entry.get("has_update").is_some_and(value_bool),
        });
    }
    (has_more, offset)
}

/// Parse `data.live_users` from `portal`. Non-objects / missing / null return
/// an empty [`DynLiveUsers`]; malformed or duplicate-`room_id` entries are
/// dropped without failing the batch. Returns `(parsed, dropped_count)`.
fn parse_live_users(live_users: Option<&Value>) -> (DynLiveUsers, usize) {
    let Some(obj) = live_users.filter(|v| v.is_object()) else {
        return (DynLiveUsers::default(), 0);
    };
    let entries = obj
        .get("items")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut items = Vec::with_capacity(entries.len());
    let mut dropped = 0usize;
    for entry in entries {
        let Some(room_id) = positive_u64(entry, "room_id") else {
            dropped += 1;
            continue;
        };
        let uname = str_field(entry, "uname").trim();
        if uname.is_empty() || items.iter().any(|u: &DynLiveUser| u.room_id == room_id) {
            dropped += 1;
            continue;
        }
        let mid = positive_u64(entry, "mid").unwrap_or(0);
        let face = https_cover(str_field(entry, "face").trim());
        let title = str_field(entry, "title").trim().to_owned();
        items.push(DynLiveUser {
            mid,
            uname: uname.to_owned(),
            face,
            room_id,
            title,
        });
    }
    let raw_count = u64::try_from(i64_field(obj, "count"))
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
        .unwrap_or(0);
    let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
    (
        DynLiveUsers {
            count: raw_count.max(len),
            items,
        },
        dropped,
    )
}

/// `None` when the item is an empty shell (id `""` / `"0"`, how some missing
/// posts come back with `code=0`), is neither a picture / text dynamic nor a
/// forward, or (non-forward) has nothing to show.
fn parse_detail(item: &Value) -> Option<DynDetail> {
    let dyn_id = str_field(item, "id_str");
    if dyn_id.is_empty() || dyn_id == "0" {
        return None;
    }
    let modules = item.get("modules")?;
    let module_dynamic = modules.get("module_dynamic").unwrap_or(&Value::Null);
    let (body, forward) = match str_field(item, "type") {
        // Original in `orig`, caption in `desc` (same as the feed). A bare
        // forward has no caption and is still shown.
        "DYNAMIC_TYPE_FORWARD" => (
            OpusBody {
                title: None,
                nodes: module_dynamic
                    .get("desc")
                    .map(|d| body_nodes(d, dyn_id))
                    .unwrap_or_default(),
                truncated: false,
                pics: Vec::new(),
            },
            Some(parse_forward(item.get("orig"))),
        ),
        // Empty: tolerate a missing type and decide on `major` alone.
        "DYNAMIC_TYPE_DRAW" | "DYNAMIC_TYPE_WORD" | "" => {
            let major = module_dynamic.get("major").filter(|m| !m.is_null());
            match major.map(|m| str_field(m, "type")).unwrap_or("") {
                // Legacy draw, or a plain-text post without major.
                "MAJOR_TYPE_OPUS" | "MAJOR_TYPE_DRAW" | "MAJOR_TYPE_NONE" | "" => {}
                _ => return None,
            }
            let body = opus_body(module_dynamic, dyn_id);
            if body.nodes.is_empty() && body.pics.is_empty() {
                return None;
            }
            (body, None)
        }
        // Articles (even when sent as opus), videos, live, pgc…
        _ => return None,
    };

    let basic = item.get("basic").unwrap_or(&Value::Null);
    let comment_kind = u32::try_from(i64_field(basic, "comment_type")).unwrap_or(0);
    // An id, not a count: `u64_field`'s 万/亿 shorthand must not apply.
    let comment_oid = u64::try_from(i64_field(basic, "comment_id_str")).unwrap_or(0);
    let comment = (comment_kind > 0 && comment_oid > 0).then_some(ReplyTarget {
        oid: comment_oid,
        kind: comment_kind,
    });

    Some(DynDetail {
        dyn_id: dyn_id.to_owned(),
        author: parse_author(modules),
        topic: parse_topic(module_dynamic),
        title: body.title,
        nodes: body.nodes,
        truncated: body.truncated,
        pics: body.pics,
        stat: parse_stat(modules),
        comment,
        forward,
    })
}

fn parse_topic(module_dynamic: &Value) -> Option<DynTopic> {
    let t = module_dynamic.get("topic").filter(|v| v.is_object())?;
    let name = str_field(t, "name").trim();
    if name.is_empty() {
        return None;
    }
    Some(DynTopic {
        id: i64_field(t, "id").max(0),
        name: name.to_owned(),
        jump_url: normalize_url(str_field(t, "jump_url")).unwrap_or_default(),
    })
}

/// Text and pictures of an opus / draw / plain-text post, shared by the
/// detail page and the feed cards.
struct OpusBody {
    title: Option<String>,
    nodes: Vec<RichNode>,
    truncated: bool,
    pics: Vec<DynPic>,
}

/// Body priority: `opus.summary` → `module_dynamic.desc` → legacy
/// `draw.item.description`; pictures `opus.pics` → draw (both formats).
/// Any other major contributes nothing but `desc`.
fn opus_body(module_dynamic: &Value, dyn_id: &str) -> OpusBody {
    let major = module_dynamic.get("major").filter(|m| !m.is_null());
    let opus = major
        .filter(|m| str_field(m, "type") == "MAJOR_TYPE_OPUS")
        .and_then(|m| m.get("opus"));
    let draw = major
        .filter(|m| str_field(m, "type") == "MAJOR_TYPE_DRAW")
        .and_then(|m| m.get("draw"));
    let summary = opus.and_then(|o| o.get("summary"));
    let nodes = [summary, module_dynamic.get("desc")]
        .into_iter()
        .flatten()
        .map(|d| body_nodes(d, dyn_id))
        .find(|nodes| !nodes.is_empty())
        .or_else(|| draw.map(draw_caption))
        .unwrap_or_default();
    let pics = opus
        .map(opus_pics)
        .filter(|p| !p.is_empty())
        .or_else(|| draw.map(draw_pics))
        .unwrap_or_default();
    OpusBody {
        title: opus.and_then(|o| title_field(o, "title")),
        nodes,
        truncated: summary
            .and_then(|s| s.get("has_more"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        pics,
    }
}

/// Trimmed non-blank string field.
fn title_field(v: &Value, key: &str) -> Option<String> {
    Some(str_field(v, key).trim())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

fn parse_author(modules: &Value) -> DynAuthor {
    let author = modules.get("module_author").unwrap_or(&Value::Null);
    // A pgc author is the season (mid = season id), not a user: no space.
    let mid = if str_field(author, "type") == "AUTHOR_TYPE_PGC" {
        0
    } else {
        i64_field(author, "mid")
    };
    DynAuthor {
        mid,
        name: str_field(author, "name").to_owned(),
        face: https_cover(str_field(author, "face")),
        pub_ts: i64_field(author, "pub_ts"),
        pub_time: str_field(author, "pub_time").to_owned(),
        pub_action: str_field(author, "pub_action").to_owned(),
    }
}

/// Missing `module_stat` (forward originals) is all zeros, not liked.
fn parse_stat(modules: &Value) -> DynStat {
    let stat = modules.get("module_stat").unwrap_or(&Value::Null);
    let count = |key: &str| stat.get(key).map(|s| u64_field(s, "count")).unwrap_or(0);
    DynStat {
        like: count("like"),
        comment: count("comment"),
        forward: count("forward"),
        liked: stat
            .get("like")
            .and_then(|l| l.get("status"))
            .is_some_and(value_bool),
    }
}

/// `true`, non-zero numbers, and `"1"` / `"true"` are true.
pub(crate) fn value_bool(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => matches!(s.trim(), "1" | "true"),
        _ => false,
    }
}

/// Body of an `opus.summary` or `module_dynamic.desc` object: its
/// `rich_text_nodes`, else its `text` as one plain node.
/// `dyn_id` is the dynamic the body belongs to (lottery links need it).
fn body_nodes(body: &Value, dyn_id: &str) -> Vec<RichNode> {
    let nodes: Vec<RichNode> = body
        .get("rich_text_nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|n| rich_node(n, dyn_id))
        .collect();
    if !nodes.is_empty() {
        return nodes;
    }
    let text = str_field(body, "text");
    if text.is_empty() {
        Vec::new()
    } else {
        vec![RichNode::Text(text.to_owned())]
    }
}

/// Older `draw.item.description`: the only copy of the caption when the
/// post has no `module_dynamic.desc` (same rule as the feed cards).
fn draw_caption(draw: &Value) -> Vec<RichNode> {
    let text = draw
        .get("item")
        .map(|i| str_field(i, "description"))
        .unwrap_or("");
    if text.is_empty() {
        Vec::new()
    } else {
        vec![RichNode::Text(text.to_owned())]
    }
}

fn rich_node(node: &Value, dyn_id: &str) -> Option<RichNode> {
    let orig_text = str_field(node, "orig_text");
    let mut text = str_field(node, "text");
    if text.is_empty() {
        text = orig_text;
    }
    let kind = str_field(node, "type");
    let emoji = node.get("emoji").filter(|e| e.is_object());
    if kind == "RICH_TEXT_NODE_TYPE_EMOJI" && text.is_empty() {
        text = emoji.map(|e| str_field(e, "text")).unwrap_or("");
    }
    if text.is_empty() {
        return None;
    }
    let orig = if orig_text.is_empty() {
        text
    } else {
        orig_text
    }
    .to_owned();
    let rid = id_text(node.get("rid"));
    let jump = || normalize_url(str_field(node, "jump_url")).map(RichTarget::Url);
    let watch = |id: String| RichTarget::Url(format!("https://www.bilibili.com/video/{id}"));
    let (kind, target) = match kind {
        "RICH_TEXT_NODE_TYPE_TEXT" | "" => return Some(RichNode::Text(text.to_owned())),
        "RICH_TEXT_NODE_TYPE_EMOJI" => {
            let (url, anim_url) = emoji
                .map(|e| {
                    crate::feed::resolve_emote_urls(
                        str_field(e, "icon_url"),
                        str_field(e, "webp_url"),
                        str_field(e, "gif_url"),
                    )
                })
                .unwrap_or_default();
            let large = emoji.is_some_and(|e| i64_field(e, "size") == 2);
            return Some(RichNode::Emoji {
                text: text.to_owned(),
                url,
                anim_url,
                large,
            });
        }
        "RICH_TEXT_NODE_TYPE_TOPIC" => {
            let keyword = orig.trim().trim_matches('#').trim();
            (
                RichKind::Topic,
                (!keyword.is_empty()).then(|| RichTarget::Search(keyword.to_owned())),
            )
        }
        "RICH_TEXT_NODE_TYPE_AT" => {
            let mid = i64_field(node, "rid").max(0);
            (
                RichKind::Mention(mid),
                (mid > 0).then_some(RichTarget::User(mid)),
            )
        }
        "RICH_TEXT_NODE_TYPE_BV" => (RichKind::Video, exact_bvid(&rid).map(watch).or_else(jump)),
        // `rid` is the numeric aid; `jump_url` carries a BV URL.
        "RICH_TEXT_NODE_TYPE_AV" => (
            RichKind::Video,
            positive_digits(&rid)
                .map(|aid| watch(format!("av{aid}")))
                .or_else(jump),
        ),
        "RICH_TEXT_NODE_TYPE_CV" => (
            RichKind::Other,
            positive_digits(&rid)
                .map(|cv| RichTarget::Url(format!("https://www.bilibili.com/read/cv{cv}")))
                .or_else(jump),
        ),
        "RICH_TEXT_NODE_TYPE_OPUS" => (
            RichKind::Other,
            positive_digits(&rid)
                .map(|id| RichTarget::Url(format!("https://www.bilibili.com/opus/{id}")))
                .or_else(jump),
        ),
        "RICH_TEXT_NODE_TYPE_LOTTERY" => (
            RichKind::Other,
            positive_digits(dyn_id).map(|id| {
                RichTarget::Url(format!(
                    "https://www.bilibili.com/h5/lottery/result?business_id={id}"
                ))
            }),
        ),
        "RICH_TEXT_NODE_TYPE_VOTE" => (RichKind::Other, None),
        // `jump_url` on view-picture nodes is meaningless (`//www.bilibili.com/read/cv/`);
        // carry the attached `pics[]` directly for the host page's image viewer.
        "RICH_TEXT_NODE_TYPE_VIEW_PICTURE" => {
            let pics = pic_list(node.get("pics"), &["src", "url"]);
            (
                RichKind::Other,
                (!pics.is_empty()).then_some(RichTarget::Pictures(pics)),
            )
        }
        "RICH_TEXT_NODE_TYPE_WEB" => (RichKind::Link, jump()),
        // GOODS, OGV_SEASON / OGV_EP, MAIL, LIVE…: their `jump_url`.
        _ => (RichKind::Other, jump()),
    };
    Some(RichNode::Highlight {
        kind,
        text: text.to_owned(),
        orig,
        target,
    })
}

/// `rid` as text: a string, or an integer.
fn id_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// All-digit, non-zero id, kept as text (opus / dynamic ids exceed i64
/// precision in some clients; keep them verbatim).
fn positive_digits(s: &str) -> Option<&str> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && s.bytes().any(|b| b != b'0'))
        .then_some(s)
}

/// `opus.pics[] {url, width, height}`.
fn opus_pics(opus: &Value) -> Vec<DynPic> {
    pic_list(opus.get("pics"), &["url"])
}

/// Legacy draw: new format `draw.items[] {src, width, height}`, else the
/// older `draw.item.pictures[]`.
fn draw_pics(draw: &Value) -> Vec<DynPic> {
    let items = pic_list(draw.get("items"), &["src"]);
    if !items.is_empty() {
        return items;
    }
    pic_list(
        draw.get("item").and_then(|i| i.get("pictures")),
        &["url", "src_uncompressed", "src", "img_src"],
    )
}

fn pic_list(list: Option<&Value>, url_keys: &[&str]) -> Vec<DynPic> {
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let url = url_keys
                .iter()
                .map(|k| str_field(p, k).trim())
                .find(|s| !s.is_empty())?;
            let dim = |keys: [&str; 2]| {
                keys.iter()
                    .map(|k| u32::try_from(i64_field(p, k)).unwrap_or(0))
                    .find(|v| *v > 0)
                    .unwrap_or(0)
            };
            Some(DynPic {
                url: https_cover(url),
                width: dim(["width", "img_width"]),
                height: dim(["height", "img_height"]),
            })
        })
        .collect()
}

fn parse_entry(item: &Value) -> Option<DynamicsEntry> {
    let dyn_id = str_field(item, "id_str");
    if dyn_id.is_empty() {
        return None;
    }
    let modules = item.get("modules")?;
    let content = if str_field(item, "type") == "DYNAMIC_TYPE_FORWARD" {
        let module_dynamic = modules.get("module_dynamic").unwrap_or(&Value::Null);
        DynContent {
            topic: parse_topic(module_dynamic),
            title: None,
            nodes: module_dynamic
                .get("desc")
                .map(|d| body_nodes(d, dyn_id))
                .unwrap_or_default(),
            truncated: false,
            article: false,
            body: DynBody::Forward(Box::new(parse_forward(item.get("orig")))),
        }
    } else {
        parse_content(item)?
    };
    let pinned = modules
        .get("module_tag")
        .is_some_and(|t| str_field(t, "text") == "置顶")
        || modules
            .get("module_author")
            .and_then(|a| a.get("is_top"))
            .is_some_and(value_bool);
    Some(DynamicsEntry {
        dyn_id: dyn_id.to_owned(),
        author: parse_author(modules),
        pinned,
        stat: parse_stat(modules),
        content,
    })
}

/// The original post of a forward. Anything [`parse_content`] cannot show
/// (deleted, unsupported kinds, a nested forward, no id) is `Unavailable`.
fn parse_forward(orig: Option<&Value>) -> DynForward {
    let unavailable = |tip: &str| DynForward::Unavailable {
        tip: tip.to_owned(),
    };
    let Some(orig) = orig.filter(|o| o.is_object()) else {
        return unavailable("");
    };
    let modules = orig.get("modules").unwrap_or(&Value::Null);
    let major = modules
        .get("module_dynamic")
        .and_then(|d| d.get("major"))
        .unwrap_or(&Value::Null);
    // Deleted originals: `DYNAMIC_TYPE_NONE` + `MAJOR_TYPE_NONE` with the
    // server's tip. A plain-text original may also carry `MAJOR_TYPE_NONE`,
    // so the tip only applies once parsing fails.
    let tip = major
        .get("none")
        .map(|n| str_field(n, "tips"))
        .unwrap_or("");
    let dyn_id = str_field(orig, "id_str");
    if dyn_id.is_empty() || dyn_id == "0" || str_field(orig, "type") == "DYNAMIC_TYPE_FORWARD" {
        return unavailable(tip);
    }
    match parse_content(orig) {
        Some(content) => DynForward::Orig {
            dyn_id: dyn_id.to_owned(),
            author: parse_author(modules),
            content,
        },
        None => unavailable(tip),
    }
}

/// Content of a non-forward item (top level or `orig`); `None` for kinds
/// this client does not show and for posts with nothing to show.
fn parse_content(item: &Value) -> Option<DynContent> {
    let item_type = str_field(item, "type");
    let dyn_id = str_field(item, "id_str");
    let modules = item.get("modules")?;
    let module_dynamic = modules.get("module_dynamic")?;
    let major = module_dynamic.get("major").unwrap_or(&Value::Null);
    let major_type = str_field(major, "type");
    let article = item_type == "DYNAMIC_TYPE_ARTICLE" || major_type == "MAJOR_TYPE_ARTICLE";
    let topic = parse_topic(module_dynamic);
    match major_type {
        "MAJOR_TYPE_ARCHIVE" => {
            let video = parse_video(major.get("archive")?, modules)?;
            Some(DynContent {
                topic,
                title: None,
                nodes: module_dynamic
                    .get("desc")
                    .map(|d| body_nodes(d, dyn_id))
                    .unwrap_or_default(),
                truncated: false,
                article: false,
                body: DynBody::Video(video),
            })
        }
        "MAJOR_TYPE_OPUS" | "MAJOR_TYPE_DRAW" => {
            text_content(opus_body(module_dynamic, dyn_id), article, topic)
        }
        "MAJOR_TYPE_ARTICLE" => {
            let a = major.get("article").unwrap_or(&Value::Null);
            let mut nodes = ["desc", "summary"]
                .iter()
                .map(|k| str_field(a, k))
                .find(|s| !s.is_empty())
                .map(|s| vec![RichNode::Text(s.to_owned())])
                .unwrap_or_default();
            if nodes.is_empty() {
                nodes = module_dynamic
                    .get("desc")
                    .map(|d| body_nodes(d, dyn_id))
                    .unwrap_or_default();
            }
            let pics = ["covers", "banner_urls"]
                .iter()
                .filter_map(|k| a.get(*k).and_then(Value::as_array))
                .flatten()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|url| DynPic {
                    url: https_cover(url),
                    width: 0,
                    height: 0,
                })
                .collect();
            text_content(
                OpusBody {
                    title: title_field(a, "title"),
                    nodes,
                    truncated: false,
                    pics,
                },
                true,
                topic,
            )
        }
        // Plain-text post: no major, the text is in `desc`. Forwards look the
        // same apart from the item type and never reach here.
        "MAJOR_TYPE_NONE" | "" if item_type == "DYNAMIC_TYPE_WORD" => {
            text_content(opus_body(module_dynamic, dyn_id), false, topic)
        }
        // Live rooms, pgc, ugc seasons, courses, music, medialists, common
        // shares (by item type); deleted and anything else is `None`.
        _ => Some(DynContent {
            body: special_body(item_type, major, modules)?,
            topic,
            title: None,
            nodes: module_dynamic
                .get("desc")
                .map(|d| body_nodes(d, dyn_id))
                .unwrap_or_default(),
            truncated: false,
            article: false,
        }),
    }
}

/// Body of the kinds dispatched by `item.type` (PiliPlus does the same and
/// picks the major sub-object by name). `None` for other kinds and for
/// entries missing their key fields (room id / aid / title).
fn special_body(item_type: &str, major: &Value, modules: &Value) -> Option<DynBody> {
    let sub = |key: &str| major.get(key).filter(|v| v.is_object());
    let compact =
        |obj: &Value, kind: CompactKind, title: Option<String>, subtitle_keys: &[&str]| {
            Some(DynBody::Compact(DynCompact {
                kind,
                title: title?,
                subtitle: subtitle_keys
                    .iter()
                    .map(|k| str_field(obj, k).trim())
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_owned(),
                cover: cover_of(obj),
                badge: badge_text(obj),
            }))
        };
    match item_type {
        "DYNAMIC_TYPE_LIVE_RCMD" => live_rcmd(sub("live_rcmd")?).map(DynBody::Live),
        "DYNAMIC_TYPE_SUBSCRIPTION_NEW" => {
            live_rcmd(sub("subscription_new")?.get("live_rcmd")?).map(DynBody::Live)
        }
        "DYNAMIC_TYPE_LIVE" => live_share(sub("live")?).map(DynBody::Live),
        "DYNAMIC_TYPE_PGC" | "DYNAMIC_TYPE_PGC_UNION" => {
            let pgc = sub("pgc")?;
            let target = pgc_target(pgc)?;
            let mut badge = badge_text(pgc);
            if badge.is_empty() {
                let author = modules.get("module_author").unwrap_or(&Value::Null);
                str_field(author, "label").trim().clone_into(&mut badge);
            }
            media(pgc, MediaKind::Pgc { target }, badge).map(DynBody::Media)
        }
        "DYNAMIC_TYPE_UGC_SEASON" => {
            let season = sub("ugc_season")?;
            let aid = positive_u64(season, "aid")?;
            media(season, MediaKind::UgcSeason { aid }, "合集".to_owned()).map(DynBody::Media)
        }
        "DYNAMIC_TYPE_COURSES_SEASON" => {
            let courses = sub("courses")?;
            compact(
                courses,
                CompactKind::Courses,
                title_field(courses, "title"),
                &["sub_title", "desc"],
            )
        }
        "DYNAMIC_TYPE_MUSIC" => {
            let music = sub("music")?;
            compact(
                music,
                CompactKind::Music,
                title_field(music, "title"),
                &["label"],
            )
        }
        "DYNAMIC_TYPE_MEDIALIST" => {
            let list = sub("medialist")?;
            let id = i64_field(list, "id");
            let kind = if id > 0 {
                CompactKind::Medialist { id }
            } else {
                CompactKind::Common
            };
            compact(list, kind, title_field(list, "title"), &["sub_title"])
        }
        "DYNAMIC_TYPE_COMMON_SQUARE" => {
            let common = sub("common").or_else(|| sub("upower_common"))?;
            let title = format!(
                "{}{}",
                str_field(common, "title_prefix"),
                str_field(common, "title")
            );
            let title = Some(title.trim().to_owned()).filter(|t| !t.is_empty());
            compact(common, CompactKind::Common, title, &["desc"])
        }
        // COMMON_VERTICAL, AD, APPLET, NONE (deleted)…
        _ => None,
    }
}

/// `live_rcmd.content` is a JSON string (`{"live_play_info": {…}}`); an
/// already-decoded object is accepted too. Bad JSON drops the entry.
fn live_rcmd(rcmd: &Value) -> Option<DynLive> {
    let decoded;
    let content = match rcmd.get("content")? {
        Value::String(s) => {
            decoded = serde_json::from_str::<Value>(s).ok()?;
            &decoded
        }
        v @ Value::Object(_) => v,
        _ => return None,
    };
    let info = content.get("live_play_info").filter(|v| v.is_object())?;
    let area = ["area_name", "parent_area_name"]
        .iter()
        .map(|k| str_field(info, k).trim())
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let watched = info
        .get("watched_show")
        .map(|w| str_field(w, "text_large").trim())
        .unwrap_or("");
    Some(DynLive {
        room_id: positive_u64(info, "room_id")?,
        title: title_field(info, "title")?,
        cover: cover_of(info),
        live: i64_field(info, "live_status") == 1,
        area: area.to_owned(),
        watched: watched.to_owned(),
    })
}

/// Shared live room (`major.live`).
fn live_share(live: &Value) -> Option<DynLive> {
    Some(DynLive {
        room_id: positive_u64(live, "id")?,
        title: title_field(live, "title")?,
        cover: cover_of(live),
        live: i64_field(live, "live_state") == 1,
        area: str_field(live, "desc_first").trim().to_owned(),
        watched: str_field(live, "desc_second").trim().to_owned(),
    })
}

fn pgc_target(pgc: &Value) -> Option<crate::PgcId> {
    if let Some(ep) = pgc.get("epid").and_then(crate::pgc::positive_id) {
        return Some(crate::PgcId::Episode(ep));
    }
    if let Some(ss) = pgc.get("season_id").and_then(crate::pgc::positive_id) {
        return Some(crate::PgcId::Season(ss));
    }
    if let Some(crate::ParsedInput::Pgc(r)) = crate::parse_input(str_field(pgc, "jump_url").trim())
    {
        return Some(r.id);
    }
    None
}

fn media(obj: &Value, kind: MediaKind, badge: String) -> Option<DynMedia> {
    let stat = obj.get("stat").unwrap_or(&Value::Null);
    Some(DynMedia {
        kind,
        title: title_field(obj, "title")?,
        cover: cover_of(obj),
        badge,
        duration: parse_duration_text(str_field(obj, "duration_text")),
        play: u64_field(stat, "play"),
        danmaku: u64_field(stat, "danmaku"),
    })
}

/// https `cover`, empty when missing.
fn cover_of(obj: &Value) -> String {
    let cover = str_field(obj, "cover").trim();
    if cover.is_empty() {
        String::new()
    } else {
        https_cover(cover)
    }
}

/// `badge.text` (the server's badge colors are ignored); empty when missing.
fn badge_text(obj: &Value) -> String {
    obj.get("badge")
        .map(|b| str_field(b, "text").trim())
        .unwrap_or("")
        .to_owned()
}

/// Positive integer id (number or numeric string).
fn positive_u64(v: &Value, key: &str) -> Option<u64> {
    u64::try_from(i64_field(v, key)).ok().filter(|n| *n > 0)
}

/// `None` when there is no title, text or picture.
fn text_content(body: OpusBody, article: bool, topic: Option<DynTopic>) -> Option<DynContent> {
    if body.title.is_none() && body.nodes.is_empty() && body.pics.is_empty() {
        return None;
    }
    Some(DynContent {
        topic,
        title: body.title,
        nodes: body.nodes,
        truncated: body.truncated,
        article,
        body: if body.pics.is_empty() {
            DynBody::Text
        } else {
            DynBody::Pics(body.pics)
        },
    })
}

fn parse_video(archive: &Value, modules: &Value) -> Option<DynVideo> {
    let bvid = str_field(archive, "bvid");
    if bvid.is_empty() {
        return None;
    }
    let author = modules.get("module_author").unwrap_or(&Value::Null);
    let stat = archive.get("stat").unwrap_or(&Value::Null);
    Some(DynVideo {
        item: FeedItem {
            bvid: bvid.to_owned(),
            cid: 0,
            title: str_field(archive, "title").to_owned(),
            owner_name: str_field(author, "name").to_owned(),
            owner_mid: i64_field(author, "mid"),
            cover: https_cover(str_field(archive, "cover")),
            // duration_text is display text ("4:12"); the feed card renders
            // seconds, so convert Σ segment×60^i like the space module does.
            duration: parse_duration_text(str_field(archive, "duration_text")),
            view: u64_field(stat, "play"),
            // Dynamic video blocks do not use FeedCard's stats row.
            danmaku: None,
            like: None,
            pubdate: i64_field(author, "pub_ts"),
            rank: None,
            dislike: None,
        },
        danmaku: u64_field(stat, "danmaku"),
    })
}

pub(crate) fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Number, or a numeric string (field types drift on this endpoint);
/// anything else is 0.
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

/// Number, or a numeric string with 万/亿 shorthand (`"8.9万"`), like the
/// search module's counts; anything else is 0.
pub(crate) fn u64_field(v: &Value, key: &str) -> u64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => parse_count(s),
        _ => 0,
    }
}

/// Plain digits or a 万/亿 shorthand; anything else is 0.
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

/// `"4:12"` / `"1:02:03"` → seconds via Σ segment×60^i, so any colon count
/// works. Unparseable input is 0.
fn parse_duration_text(raw: &str) -> u32 {
    raw.split(':')
        .rev()
        .enumerate()
        .try_fold(0u32, |acc, (i, seg)| {
            seg.trim()
                .parse::<u32>()
                .ok()
                .map(|v| acc.saturating_add(v.saturating_mul(60u32.saturating_pow(i as u32))))
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn archive_item(id: &str, bvid: &str) -> Value {
        json!({
            "id_str": id,
            "type": "DYNAMIC_TYPE_AV",
            "modules": {
                "module_author": {
                    "mid": "42",
                    "name": "测试UP主",
                    "face": "//i0.hdslb.com/bfs/face/a.jpg",
                    "pub_ts": 1_798_200_000
                },
                "module_dynamic": {
                    "major": {
                        "type": "MAJOR_TYPE_ARCHIVE",
                        "archive": {
                            "bvid": bvid,
                            "aid": "12345",
                            "title": "视频标题",
                            "cover": "http://i0.hdslb.com/bfs/archive/c.jpg",
                            "duration_text": "4:12",
                            "stat": {"play": "8.9万", "danmaku": "174"}
                        }
                    }
                }
            }
        })
    }

    fn opus_item(id: &str) -> Value {
        json!({
            "id_str": id,
            "type": "DYNAMIC_TYPE_DRAW",
            "modules": {
                "module_author": {"mid": 7, "name": "画师", "face": ""},
                "module_dynamic": {
                    "major": {
                        "type": "MAJOR_TYPE_OPUS",
                        "opus": {
                            "title": "图文标题",
                            "summary": {"has_more": false, "rich_text_nodes": [], "text": "正文摘要"},
                            "pics": [{"url": "https://i0.hdslb.com/bfs/new_dyn/p.jpg"}]
                        }
                    }
                }
            }
        })
    }

    fn draw_item(id: &str) -> Value {
        json!({
            "id_str": id,
            "type": "DYNAMIC_TYPE_DRAW",
            "modules": {
                "module_author": {"mid": 7, "name": "画师", "face": ""},
                "module_dynamic": {
                    "major": {
                        "type": "MAJOR_TYPE_DRAW",
                        "draw": {
                            "item": {
                                "description": "绘图描述",
                                "pictures": [
                                    {"src": "http://i0.hdslb.com/bfs/new_dyn/d.jpg"}
                                ]
                            }
                        }
                    }
                }
            }
        })
    }

    /// New-format draw post (2026-10-25 probe of feed/all): `draw.items[]`
    /// of picture objects with `src`, no `draw.item`; the caption (when
    /// present) lives in `module_dynamic.desc.text`.
    fn draw_items_item(id: &str, desc_text: &str) -> Value {
        json!({
            "id_str": id,
            "type": "DYNAMIC_TYPE_DRAW",
            "modules": {
                "module_author": {"mid": 7, "name": "画师", "face": ""},
                "module_dynamic": {
                    "desc": {"text": desc_text},
                    "major": {
                        "type": "MAJOR_TYPE_DRAW",
                        "draw": {
                            "id": "412965025",
                            "items": [
                                {
                                    "src": "http://i0.hdslb.com/bfs/new_dyn/n.png",
                                    "width": "1190",
                                    "height": "1683",
                                    "live_src": "",
                                    "size": "418",
                                    "tags": []
                                }
                            ]
                        }
                    }
                }
            }
        })
    }

    fn article_item(id: &str) -> Value {
        json!({
            "id_str": id,
            "type": "DYNAMIC_TYPE_ARTICLE",
            "modules": {
                "module_author": {"mid": 9, "name": "专栏作者", "face": ""},
                "module_dynamic": {
                    "major": {
                        "type": "MAJOR_TYPE_ARTICLE",
                        "article": {
                            "title": "专栏标题",
                            "summary": "专栏摘要",
                            "banner_urls": ["//i0.hdslb.com/bfs/article/b.jpg"]
                        }
                    }
                }
            }
        })
    }

    /// Forward whose original is missing entirely.
    fn forward_item(id: &str) -> Value {
        json!({
            "id_str": id,
            "type": "DYNAMIC_TYPE_FORWARD",
            "modules": {
                "module_author": {"mid": 3, "name": "转发的人"},
                "module_dynamic": {"major": {"type": "MAJOR_TYPE_NONE", "none": {}}}
            }
        })
    }

    fn word_item(id: &str, desc: Value, major: Option<Value>) -> Value {
        let mut module_dynamic = json!({"desc": desc});
        if let Some(major) = major {
            module_dynamic["major"] = major;
        }
        json!({
            "id_str": id,
            "type": "DYNAMIC_TYPE_WORD",
            "modules": {
                "module_author": {"mid": 7, "name": "写字的人", "face": "//i0.hdslb.com/bfs/face/w.jpg"},
                "module_dynamic": module_dynamic
            }
        })
    }

    fn page_body(items: Vec<Value>) -> Value {
        json!({
            "code": 0,
            "message": "0",
            "data": {
                "has_more": true,
                "offset": "966281785469042740",
                "items": items
            }
        })
    }

    async fn mount_feed(server: &MockServer, body: Value) {
        mount_nav(server).await;
        Mock::given(method("GET"))
            .and(path("/x/polymer/web-dynamic/v1/feed/all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn feed_of(body: Value) -> DynamicsPage {
        let server = MockServer::start().await;
        mount_feed(&server, body).await;
        mock_client(&server)
            .await
            .feed_all(DynFeedType::All, None)
            .await
            .expect("page")
    }

    /// All node texts joined.
    fn text_of(content: &DynContent) -> String {
        content
            .nodes
            .iter()
            .map(|n| match n {
                RichNode::Text(t)
                | RichNode::Emoji { text: t, .. }
                | RichNode::Highlight { text: t, .. } => t.as_str(),
            })
            .collect()
    }

    fn video_of(entry: &DynamicsEntry) -> &DynVideo {
        match &entry.content.body {
            DynBody::Video(v) => v,
            other => panic!("expected a video body, got {other:?}"),
        }
    }

    fn pics_of(content: &DynContent) -> &[DynPic] {
        match &content.body {
            DynBody::Pics(p) => p,
            DynBody::Text => &[],
            other => panic!("expected a text / pics body, got {other:?}"),
        }
    }

    fn forward_of(entry: &DynamicsEntry) -> &DynForward {
        match &entry.content.body {
            DynBody::Forward(f) => f,
            other => panic!("expected a forward body, got {other:?}"),
        }
    }

    const FEED_FIXTURE: &str = include_str!("../tests/fixtures/dyn_feed_page.json");

    fn feed_fixture() -> Value {
        serde_json::from_str(FEED_FIXTURE).expect("fixture json")
    }

    /// The sanitized fixture mirrors the 2026-11-07 probe structure: every
    /// kind the feed shows, plus a live recommendation without a room (dropped).
    #[tokio::test]
    async fn feed_all_fixture_covers_every_kind() {
        let page = feed_of(feed_fixture()).await;
        let ids: Vec<&str> = page.entries.iter().map(|e| e.dyn_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "1100000000000000101",
                "1100000000000000102",
                "1100000000000000103",
                "1100000000000000104",
                "1100000000000000105",
                "1100000000000000106",
                "1100000000000000107",
                "1100000000000000108",
            ],
            "a LIVE_RCMD without a room (empty content) is dropped, everything else kept in order"
        );
        assert!(page.has_more);
        assert_eq!(page.next_offset.as_deref(), Some("1100000000000000109"));
    }

    #[tokio::test]
    async fn feed_all_video_with_caption_danmaku_and_pin() {
        let page = feed_of(feed_fixture()).await;
        let entry = &page.entries[0];
        assert!(entry.pinned, "module_tag.text 置顶");
        assert_eq!(entry.author.mid, 10001);
        assert_eq!(entry.author.name, "视频作者");
        assert_eq!(
            entry.author.face,
            "https://i0.hdslb.com/bfs/face/test-10001.jpg"
        );
        assert_eq!(entry.author.pub_action, "投稿了视频");
        assert_eq!(entry.author.pub_time, "2小时前");
        assert_eq!(entry.author.pub_ts, 1_793_800_000);
        assert_eq!(
            entry.stat,
            DynStat {
                like: 12_345,
                comment: 67,
                forward: 8,
                liked: true,
            }
        );
        assert_eq!(
            entry.content.nodes,
            vec![
                RichNode::Text("视频附言 ".into()),
                RichNode::Highlight {
                    kind: RichKind::Topic,
                    text: "#测试话题#".into(),
                    orig: "#测试话题#".into(),
                    target: Some(RichTarget::Search("测试话题".into())),
                },
            ]
        );
        assert!(entry.content.title.is_none());
        assert!(!entry.content.article);
        let video = video_of(entry);
        assert_eq!(video.item.bvid, "BV1test00001");
        assert_eq!(video.item.title, "测试视频标题");
        assert_eq!(video.item.owner_mid, 10001);
        assert_eq!(video.item.owner_name, "视频作者");
        assert_eq!(
            video.item.cover,
            "https://i0.hdslb.com/bfs/archive/test-cover.jpg"
        );
        assert_eq!(video.item.duration, 754);
        assert_eq!(video.item.view, 89_000);
        assert_eq!(video.item.pubdate, 1_793_800_000);
        assert_eq!(video.danmaku, 174);
    }

    #[tokio::test]
    async fn feed_all_opus_keeps_title_body_all_pics_and_has_more() {
        let page = feed_of(feed_fixture()).await;
        let entry = &page.entries[1];
        assert!(!entry.pinned);
        assert_eq!(entry.author.pub_action, "");
        assert_eq!(entry.content.title.as_deref(), Some("图文标题"));
        assert_eq!(text_of(&entry.content), "第一段\n第二段");
        assert!(entry.content.truncated, "summary.has_more");
        assert!(!entry.content.article);
        let pics = pics_of(&entry.content);
        assert_eq!(pics.len(), 12, "every picture is kept");
        assert_eq!(
            pics[11],
            DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/test-11.jpg".into(),
                width: 1000,
                height: 1000,
            }
        );
    }

    #[tokio::test]
    async fn feed_all_plain_text_and_opus_article() {
        let page = feed_of(feed_fixture()).await;
        let word = &page.entries[2];
        assert_eq!(text_of(&word.content), "只有文字");
        assert!(matches!(word.content.body, DynBody::Text));
        assert_eq!(word.stat, DynStat::default());

        let article = &page.entries[3];
        assert!(article.content.article, "DYNAMIC_TYPE_ARTICLE sent as opus");
        assert_eq!(article.author.pub_action, "投稿了文章");
        assert_eq!(article.content.title.as_deref(), Some("专栏标题"));
        assert_eq!(text_of(&article.content), "专栏摘要");
        assert_eq!(pics_of(&article.content).len(), 1);
    }

    #[tokio::test]
    async fn feed_all_forward_of_picture_post() {
        let page = feed_of(feed_fixture()).await;
        let entry = &page.entries[4];
        assert_eq!(entry.author.name, "转发者一");
        assert_eq!(text_of(&entry.content), "转发附言");
        assert!(!entry.content.article);
        let DynForward::Orig {
            dyn_id,
            author,
            content,
        } = forward_of(entry)
        else {
            panic!("orig expected");
        };
        assert_eq!(dyn_id, "1100000000000000201");
        assert_eq!(author.mid, 20001);
        assert_eq!(author.name, "原作者图文");
        assert_eq!(author.pub_time, "", "originals carry no pub_time");
        assert!(content.title.is_none(), "null title");
        assert_eq!(text_of(content), "原动态正文");
        let pics = pics_of(content);
        assert_eq!(pics.len(), 2);
        assert_eq!((pics[1].width, pics[1].height), (600, 800));
    }

    #[tokio::test]
    async fn feed_all_forward_of_video_has_empty_caption() {
        let page = feed_of(feed_fixture()).await;
        let entry = &page.entries[5];
        assert!(entry.content.nodes.is_empty(), "empty desc is no caption");
        let DynForward::Orig {
            dyn_id,
            author,
            content,
        } = forward_of(entry)
        else {
            panic!("orig expected");
        };
        assert_eq!(dyn_id, "1100000000000000202");
        assert_eq!(author.pub_action, "与他人联合创作");
        let DynBody::Video(video) = &content.body else {
            panic!("video orig expected");
        };
        assert_eq!(video.item.bvid, "BV1test00002");
        assert_eq!(video.item.owner_mid, 20002, "owner is the original author");
        assert_eq!(video.danmaku, 174);
    }

    #[tokio::test]
    async fn feed_all_forward_of_deleted_and_live_is_unavailable() {
        let page = feed_of(feed_fixture()).await;
        let deleted = &page.entries[6];
        assert_eq!(text_of(&deleted.content), "删了");
        assert!(
            matches!(forward_of(deleted), DynForward::Unavailable { tip } if tip == "源动态已被作者删除"),
            "{:?}",
            forward_of(deleted)
        );
        let live = &page.entries[7];
        assert!(
            matches!(forward_of(live), DynForward::Unavailable { tip } if tip.is_empty()),
            "{:?}",
            forward_of(live)
        );
    }

    /// A forward with no `orig` at all, or a nested forward, is still kept.
    #[tokio::test]
    async fn feed_all_forward_without_usable_orig_is_unavailable() {
        let mut nested = forward_item("2");
        nested["orig"] = forward_item("3");
        let page = feed_of(page_body(vec![forward_item("1"), nested])).await;
        assert_eq!(page.entries.len(), 2);
        for entry in &page.entries {
            assert!(
                matches!(forward_of(entry), DynForward::Unavailable { tip } if tip.is_empty()),
                "{entry:?}"
            );
        }
    }

    /// A plain-text original may carry `MAJOR_TYPE_NONE`: it is still shown,
    /// not mistaken for a deleted original.
    #[tokio::test]
    async fn feed_all_forward_of_plain_text_with_none_major() {
        let mut item = forward_item("1");
        item["orig"] = word_item(
            "9",
            json!({"text": "原文字"}),
            Some(json!({"type": "MAJOR_TYPE_NONE", "none": {"tips": ""}})),
        );
        let page = feed_of(page_body(vec![item])).await;
        let DynForward::Orig {
            dyn_id, content, ..
        } = forward_of(&page.entries[0])
        else {
            panic!("orig expected: {:?}", page.entries[0]);
        };
        assert_eq!(dyn_id, "9");
        assert_eq!(text_of(content), "原文字");
        assert!(matches!(content.body, DynBody::Text));
    }

    /// Forwards carry a `desc` and no usable major, like a plain-text post;
    /// only the item type tells them apart — they must become forwards,
    /// never plain-text entries.
    #[tokio::test]
    async fn feed_all_forwards_with_desc_are_not_plain_text() {
        let forward = |major: Option<Value>| {
            let mut item = word_item("1", json!({"text": "转发理由"}), major);
            item["type"] = json!("DYNAMIC_TYPE_FORWARD");
            item
        };
        let page = feed_of(page_body(vec![
            forward(None),
            forward(Some(Value::Null)),
            forward(Some(json!({"type": "MAJOR_TYPE_NONE", "none": {}}))),
        ]))
        .await;
        assert_eq!(page.entries.len(), 3);
        for entry in &page.entries {
            assert_eq!(text_of(&entry.content), "转发理由");
            assert!(
                matches!(entry.content.body, DynBody::Forward(_)),
                "{entry:?}"
            );
        }
    }

    #[tokio::test]
    async fn feed_all_parses_mixed_page() {
        let page = feed_of(page_body(vec![
            archive_item("1", "BV1abc"),
            opus_item("2"),
            draw_item("3"),
            article_item("4"),
            forward_item("5"),
        ]))
        .await;
        assert_eq!(page.entries.len(), 5);
        assert!(page.has_more);
        assert_eq!(page.next_offset.as_deref(), Some("966281785469042740"));

        let video = video_of(&page.entries[0]);
        assert_eq!(video.item.bvid, "BV1abc");
        assert_eq!(video.item.title, "视频标题");
        // String mid drift (pilipro#31) must parse.
        assert_eq!(video.item.owner_mid, 42);
        assert_eq!(page.entries[0].author.mid, 42);
        assert_eq!(video.item.owner_name, "测试UP主");
        assert!(video.item.cover.starts_with("https://"));
        assert_eq!(video.item.duration, 252);
        // 万 shorthand in a string play count.
        assert_eq!(video.item.view, 89_000);
        assert_eq!(video.item.pubdate, 1_798_200_000);
        assert!(
            page.entries[0].content.nodes.is_empty(),
            "no desc, no caption"
        );

        let opus = &page.entries[1].content;
        assert_eq!(opus.title.as_deref(), Some("图文标题"));
        assert_eq!(text_of(opus), "正文摘要", "summary.text without nodes");
        assert_eq!(
            pics_of(opus)[0].url,
            "https://i0.hdslb.com/bfs/new_dyn/p.jpg"
        );

        let draw = &page.entries[2].content;
        assert_eq!(text_of(draw), "绘图描述");
        assert_eq!(
            pics_of(draw)[0].url,
            "https://i0.hdslb.com/bfs/new_dyn/d.jpg"
        );

        let article = &page.entries[3].content;
        assert_eq!(article.title.as_deref(), Some("专栏标题"));
        assert_eq!(text_of(article), "专栏摘要");
        assert_eq!(
            pics_of(article)[0].url,
            "https://i0.hdslb.com/bfs/article/b.jpg"
        );
        assert!(article.article, "MAJOR_TYPE_ARTICLE is an article");
        assert!(!opus.article);
        assert!(!draw.article);

        assert!(matches!(
            forward_of(&page.entries[4]),
            DynForward::Unavailable { .. }
        ));
    }

    /// New-style articles arrive as `DYNAMIC_TYPE_ARTICLE` with an opus
    /// major: still flagged by the item type.
    #[tokio::test]
    async fn feed_all_flags_opus_article_by_item_type() {
        let mut item = opus_item("1");
        item["type"] = json!("DYNAMIC_TYPE_ARTICLE");
        let page = feed_of(page_body(vec![item, opus_item("2")])).await;
        let flags: Vec<bool> = page.entries.iter().map(|e| e.content.article).collect();
        assert_eq!(flags, vec![true, false]);
    }

    #[tokio::test]
    async fn feed_all_parses_new_format_draw_items() {
        // Pure-image post: no desc text, kept on the pic alone.
        let page = feed_of(page_body(vec![
            draw_items_item("1", ""),
            draw_items_item("2", "图文说明"),
        ]))
        .await;
        assert_eq!(page.entries.len(), 2);

        let pure_image = &page.entries[0];
        assert_eq!(pure_image.dyn_id, "1");
        assert!(pure_image.content.nodes.is_empty());
        assert_eq!(
            pics_of(&pure_image.content),
            &[DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/n.png".into(),
                width: 1190,
                height: 1683,
            }],
            "src must be https-upgraded, string dims parsed"
        );

        let with_caption = &page.entries[1].content;
        assert_eq!(
            text_of(with_caption),
            "图文说明",
            "body must fall back to module_dynamic.desc.text"
        );
        assert_eq!(pics_of(with_caption).len(), 1);
    }

    #[tokio::test]
    async fn feed_all_drops_new_format_draw_without_pic_or_text() {
        let mut item = draw_items_item("1", "");
        item["modules"]["module_dynamic"]["major"]["draw"]["items"] = json!([]);
        let page = feed_of(page_body(vec![item, archive_item("2", "BV1abc")])).await;
        // No pics and no desc text: still dropped by the displayability filter.
        assert_eq!(page.entries.len(), 1);
        assert_eq!(video_of(&page.entries[0]).item.bvid, "BV1abc");
    }

    #[tokio::test]
    async fn feed_all_keeps_plain_text_posts() {
        let page = feed_of(page_body(vec![
            word_item("1", json!({"text": "无 major"}), None),
            word_item("2", json!({"text": "major 为 null"}), Some(Value::Null)),
            word_item(
                "3",
                json!({"text": "major 为 NONE"}),
                Some(json!({"type": "MAJOR_TYPE_NONE", "none": {}})),
            ),
        ]))
        .await;
        let texts: Vec<(String, String)> = page
            .entries
            .iter()
            .map(|e| {
                assert!(matches!(e.content.body, DynBody::Text));
                assert!(!e.content.article);
                assert_eq!(e.author.mid, 7);
                assert_eq!(e.author.name, "写字的人");
                assert_eq!(e.author.face, "https://i0.hdslb.com/bfs/face/w.jpg");
                (e.dyn_id.clone(), text_of(&e.content))
            })
            .collect();
        let expected: Vec<(String, String)> = [
            ("1", "无 major"),
            ("2", "major 为 null"),
            ("3", "major 为 NONE"),
        ]
        .iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect();
        assert_eq!(texts, expected);
    }

    #[tokio::test]
    async fn feed_all_drops_plain_text_post_without_text() {
        let page = feed_of(page_body(vec![
            word_item("1", json!({"text": ""}), None),
            word_item("2", Value::Null, Some(Value::Null)),
        ]))
        .await;
        assert!(page.entries.is_empty());
    }

    /// A plain-text item type does not open up other majors.
    #[tokio::test]
    async fn feed_all_word_with_unknown_major_is_dropped() {
        let page = feed_of(page_body(vec![word_item(
            "1",
            json!({"text": "正文"}),
            Some(json!({"type": "MAJOR_TYPE_LIVE_RCMD", "live_rcmd": {}})),
        )]))
        .await;
        assert!(page.entries.is_empty());
    }

    #[tokio::test]
    async fn feed_all_pinned_only_for_pin_tag() {
        let mut other = archive_item("2", "BV1two");
        other["modules"]["module_tag"] = json!({"text": "热门"});
        let page = feed_of(page_body(vec![archive_item("1", "BV1one"), other])).await;
        assert!(page.entries.iter().all(|e| !e.pinned));
    }

    #[tokio::test]
    async fn feed_all_yi_count_and_missing_stat() {
        let mut item = archive_item("1", "BV1abc");
        let archive = &mut item["modules"]["module_dynamic"]["major"]["archive"];
        archive["stat"]["play"] = json!("1.2亿");
        archive["stat"]["danmaku"] = json!("3.4万");
        archive.as_object_mut().unwrap().remove("duration_text");
        let page = feed_of(page_body(vec![item])).await;
        let entry = &page.entries[0];
        let video = video_of(entry);
        assert_eq!(video.item.view, 120_000_000);
        assert_eq!(video.danmaku, 34_000);
        assert_eq!(video.item.duration, 0);
        assert_eq!(entry.stat, DynStat::default(), "missing module_stat");
    }

    #[tokio::test]
    async fn feed_all_4101132_is_empty_page() {
        let server = MockServer::start().await;
        mount_feed(
            &server,
            json!({"code": 4101132, "message": "没有数据", "data": {}}),
        )
        .await;
        let page = mock_client(&server)
            .await
            .feed_all(DynFeedType::All, None)
            .await
            .expect("empty page");
        assert!(page.entries.is_empty());
        assert!(!page.has_more);
        assert!(page.next_offset.is_none());
    }

    #[tokio::test]
    async fn feed_all_reads_update_baseline() {
        let mut body = page_body(vec![archive_item("1", "BV1abc")]);
        body["data"]["update_baseline"] = json!("1000000000000000001");
        body["data"]["update_num"] = json!("0");
        let page = feed_of(body).await;
        assert_eq!(page.update_baseline.as_deref(), Some("1000000000000000001"));

        let mut body = page_body(vec![]);
        body["data"]["update_baseline"] = json!(1000000000000000002u64);
        assert_eq!(
            feed_of(body).await.update_baseline.as_deref(),
            Some("1000000000000000002"),
            "numeric baseline"
        );
    }

    #[tokio::test]
    async fn feed_all_zero_empty_or_missing_baseline_is_none() {
        for v in [json!("0"), json!(""), json!(0), json!(null)] {
            let mut body = page_body(vec![]);
            body["data"]["update_baseline"] = v.clone();
            assert!(feed_of(body).await.update_baseline.is_none(), "{v}");
        }
        assert!(feed_of(page_body(vec![])).await.update_baseline.is_none());
    }

    #[tokio::test]
    async fn feed_all_has_more_false_is_reported() {
        let server = MockServer::start().await;
        let mut body = page_body(vec![archive_item("1", "BV1abc")]);
        body["data"]["has_more"] = json!(false);
        mount_feed(&server, body).await;
        let page = mock_client(&server)
            .await
            .feed_all(DynFeedType::All, None)
            .await
            .expect("page");
        assert!(!page.has_more);
        assert_eq!(page.entries.len(), 1);
    }

    #[tokio::test]
    async fn feed_all_passes_offset_cursor_verbatim() {
        let server = MockServer::start().await;
        mount_feed(&server, page_body(vec![])).await;
        let client = mock_client(&server).await;
        client
            .feed_all(DynFeedType::All, None)
            .await
            .expect("first page");
        client
            .feed_all(DynFeedType::All, Some("966281785469042740"))
            .await
            .expect("second page");
        let requests = server.received_requests().await.expect("requests");
        let feed_requests: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path() == "/x/polymer/web-dynamic/v1/feed/all")
            .collect();
        assert_eq!(feed_requests.len(), 2);
        let first = feed_requests[0].url.query().unwrap_or("");
        assert!(!first.contains("offset"), "first page must omit offset");
        let second = feed_requests[1].url.query().unwrap_or("");
        assert!(
            second.contains("offset=966281785469042740"),
            "cursor must pass through verbatim, got {second}"
        );
        for req in &feed_requests {
            let query = req.url.query().unwrap_or("");
            assert!(
                query.split('&').any(|p| p == "features=itemOpusStyle"),
                "picture posts need the opus shape, got {query}"
            );
        }
    }

    #[tokio::test]
    async fn feed_all_minus_101_maps_to_not_logged_in() {
        let server = MockServer::start().await;
        mount_feed(
            &server,
            json!({"code": -101, "message": "账号未登录", "data": {}}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .feed_all(DynFeedType::All, None)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn feed_all_drops_malformed_items() {
        let server = MockServer::start().await;
        mount_feed(
            &server,
            page_body(vec![
                // No id_str.
                archive_item("", "BV1bad"),
                // Archive without bvid.
                json!({
                    "id_str": "2",
                    "modules": {
                        "module_author": {"mid": 1, "name": "a"},
                        "module_dynamic": {
                            "major": {"type": "MAJOR_TYPE_ARCHIVE", "archive": {"title": "x"}}
                        }
                    }
                }),
                archive_item("3", "BV1good"),
            ]),
        )
        .await;
        let page = mock_client(&server)
            .await
            .feed_all(DynFeedType::All, None)
            .await
            .expect("page");
        assert_eq!(page.entries.len(), 1);
        assert_eq!(video_of(&page.entries[0]).item.bvid, "BV1good");
    }

    // ---- live / media / compact kinds ---------------------------------

    const LIVE_RCMD_FIXTURE: &str = include_str!("../tests/fixtures/dyn_live_rcmd_item.json");
    const PGC_UNION_FIXTURE: &str = include_str!("../tests/fixtures/dyn_pgc_union_item.json");

    fn live_rcmd_fixture() -> Value {
        serde_json::from_str(LIVE_RCMD_FIXTURE).expect("fixture json")
    }

    fn pgc_union_fixture() -> Value {
        serde_json::from_str(PGC_UNION_FIXTURE).expect("fixture json")
    }

    /// Minimal item of `item_type` whose major carries `key: sub`.
    fn special_item(id: &str, item_type: &str, major_type: &str, key: &str, sub: Value) -> Value {
        json!({
            "id_str": id,
            "type": item_type,
            "modules": {
                "module_author": {"mid": "5", "name": "作者", "face": "", "type": "AUTHOR_TYPE_NORMAL"},
                "module_dynamic": {
                    "desc": null,
                    "major": {"type": major_type, key: sub}
                }
            }
        })
    }

    fn live_of(content: &DynContent) -> &DynLive {
        match &content.body {
            DynBody::Live(l) => l,
            other => panic!("expected a live body, got {other:?}"),
        }
    }

    fn media_of(content: &DynContent) -> &DynMedia {
        match &content.body {
            DynBody::Media(m) => m,
            other => panic!("expected a media body, got {other:?}"),
        }
    }

    fn compact_of(content: &DynContent) -> &DynCompact {
        match &content.body {
            DynBody::Compact(c) => c,
            other => panic!("expected a compact body, got {other:?}"),
        }
    }

    fn orig_content(entry: &DynamicsEntry) -> &DynContent {
        match forward_of(entry) {
            DynForward::Orig { content, .. } => content,
            other => panic!("orig expected, got {other:?}"),
        }
    }

    /// Sanitized logged-in sample (2026-11-24): `content` is a JSON string.
    #[tokio::test]
    async fn feed_all_live_rcmd_sample_decodes_content_string() {
        let page = feed_of(page_body(vec![live_rcmd_fixture()])).await;
        assert_eq!(page.entries.len(), 1);
        let entry = &page.entries[0];
        assert_eq!(entry.dyn_id, "1274074191223586852");
        assert_eq!(entry.author.pub_action, "直播了");
        assert!(entry.content.nodes.is_empty(), "desc is null");
        assert!(entry.content.title.is_none());
        assert_eq!(
            live_of(&entry.content),
            &DynLive {
                room_id: 5_055_636,
                title: "BLG无畏契约上新！还有斗破苍穹新品上新".into(),
                cover: "https://i0.hdslb.com/bfs/live/new_room_cover/c9a85c7114633e58d8727267363d5118d5cc6afe.jpg".into(),
                live: true,
                area: "购物".into(),
                watched: "7947人看过".into(),
            }
        );
        assert_eq!(entry.stat.like, 306);
    }

    #[tokio::test]
    async fn feed_all_live_rcmd_bad_content_is_dropped() {
        let with_content = |content: Value| {
            let mut item = live_rcmd_fixture();
            item["modules"]["module_dynamic"]["major"]["live_rcmd"]["content"] = content;
            item
        };
        let page = feed_of(page_body(vec![
            with_content(json!("{not json")),
            with_content(json!("{}")),
            with_content(json!(
                r#"{"live_play_info":{"room_id":0,"title":"无房间"}}"#
            )),
            with_content(json!(r#"{"live_play_info":{"room_id":"7","title":" "}}"#)),
            with_content(Value::Null),
            archive_item("2", "BV1ok"),
        ]))
        .await;
        assert_eq!(page.entries.len(), 1, "bad lives dropped, page kept");
        assert_eq!(video_of(&page.entries[0]).item.bvid, "BV1ok");
    }

    /// String room id / status, decoded-object content, ended room.
    #[tokio::test]
    async fn feed_all_live_rcmd_string_numbers_and_subscription_new() {
        let rcmd = special_item(
            "1",
            "DYNAMIC_TYPE_LIVE_RCMD",
            "MAJOR_TYPE_LIVE_RCMD",
            "live_rcmd",
            json!({"content": {"live_play_info": {
                "room_id": "123", "live_status": "0", "title": "下播了",
                "parent_area_name": "网游", "cover": "//i0.hdslb.com/bfs/live/c.jpg"
            }}}),
        );
        let sub = special_item(
            "2",
            "DYNAMIC_TYPE_SUBSCRIPTION_NEW",
            "MAJOR_TYPE_SUBSCRIPTION_NEW",
            "subscription_new",
            json!({"live_rcmd": {"content": r#"{"live_play_info":{"room_id":9,"live_status":1,"title":"订阅直播"}}"#}}),
        );
        let page = feed_of(page_body(vec![rcmd, sub])).await;
        assert_eq!(page.entries.len(), 2);
        let ended = live_of(&page.entries[0].content);
        assert_eq!(ended.room_id, 123);
        assert!(!ended.live);
        assert_eq!(ended.area, "网游", "parent area as fallback");
        assert_eq!(ended.cover, "https://i0.hdslb.com/bfs/live/c.jpg");
        assert_eq!(ended.watched, "");
        let subscribed = live_of(&page.entries[1].content);
        assert_eq!((subscribed.room_id, subscribed.live), (9, true));
        assert_eq!(subscribed.cover, "", "missing cover stays empty");
    }

    #[tokio::test]
    async fn feed_all_shared_live_room() {
        let live = special_item(
            "1",
            "DYNAMIC_TYPE_LIVE",
            "MAJOR_TYPE_LIVE",
            "live",
            json!({
                "id": "456", "live_state": 1, "title": "分享直播间",
                "cover": "http://i0.hdslb.com/bfs/live/s.jpg",
                "desc_first": "单机游戏", "desc_second": "1.2万人看过"
            }),
        );
        let no_id = special_item(
            "2",
            "DYNAMIC_TYPE_LIVE",
            "MAJOR_TYPE_LIVE",
            "live",
            json!({"title": "没有房间号"}),
        );
        let page = feed_of(page_body(vec![live, no_id])).await;
        assert_eq!(page.entries.len(), 1);
        assert_eq!(
            live_of(&page.entries[0].content),
            &DynLive {
                room_id: 456,
                title: "分享直播间".into(),
                cover: "https://i0.hdslb.com/bfs/live/s.jpg".into(),
                live: true,
                area: "单机游戏".into(),
                watched: "1.2万人看过".into(),
            }
        );
    }

    /// Sanitized logged-in sample: the author is the season (mid zeroed).
    #[tokio::test]
    async fn feed_all_pgc_union_sample_is_media_with_season_author() {
        let mut item = pgc_union_fixture();
        // The sample's mid was cleared; a season id must still read as 0.
        item["modules"]["module_author"]["mid"] = json!("330060");
        let page = feed_of(page_body(vec![item])).await;
        assert_eq!(page.entries.len(), 1);
        let entry = &page.entries[0];
        assert_eq!(entry.author.mid, 0, "AUTHOR_TYPE_PGC has no space");
        assert_eq!(entry.author.pub_action, "更新了");
        assert_eq!(
            media_of(&entry.content),
            &DynMedia {
                kind: MediaKind::Pgc {
                    target: crate::PgcId::Episode(6_828_387),
                },
                title: "贝尔的求生教室：第2集 雨林求生".into(),
                cover: "https://i0.hdslb.com/bfs/bangumi/image/460fd22e2998ad597ab43572a447a53efbed2787.png".into(),
                badge: "纪录片".into(),
                duration: 0,
                play: 70_000,
                danmaku: 18,
            }
        );
        assert_eq!(entry.stat.comment, 18);
    }

    #[tokio::test]
    async fn feed_all_pgc_badge_falls_back_to_author_label() {
        let mut item = special_item(
            "1",
            "DYNAMIC_TYPE_PGC",
            "MAJOR_TYPE_PGC",
            "pgc",
            json!({"season_id": "42290", "title": "第1话", "stat": {"play": 10, "danmaku": "2"}}),
        );
        item["modules"]["module_author"]["type"] = json!("AUTHOR_TYPE_PGC");
        item["modules"]["module_author"]["label"] = json!("番剧");
        let mut untitled = item.clone();
        untitled["id_str"] = json!("2");
        untitled["modules"]["module_dynamic"]["major"]["pgc"]["title"] = json!("");
        let page = feed_of(page_body(vec![item, untitled])).await;
        assert_eq!(page.entries.len(), 1, "untitled pgc dropped");
        let media = media_of(&page.entries[0].content);
        assert_eq!(
            media.kind,
            MediaKind::Pgc {
                target: crate::PgcId::Season(42_290)
            }
        );
        assert_eq!(media.badge, "番剧");
        assert_eq!((media.play, media.danmaku), (10, 2));
        assert_eq!(page.entries[0].author.mid, 0);
    }

    #[tokio::test]
    async fn feed_all_pgc_target_priority_and_invalid_drop() {
        let mk = |id: &str, pgc: Value| {
            special_item(id, "DYNAMIC_TYPE_PGC", "MAJOR_TYPE_PGC", "pgc", pgc)
        };
        let page = feed_of(page_body(vec![
            mk("1", json!({"epid": 101, "season_id": 202, "title": "ep优先"})),
            mk("2", json!({"epid": "0", "season_id": "202", "title": "回退season"})),
            mk("3", json!({"jump_url": "https://www.bilibili.com/bangumi/play/ep303", "title": "回退jump_url"})),
            mk("4", json!({"epid": 12.5, "season_id": 0, "title": "浮点与0丢弃"})),
            mk("5", json!({"epid": "-1", "title": "负数丢弃"})),
        ]))
        .await;
        assert_eq!(page.entries.len(), 3);
        assert_eq!(
            media_of(&page.entries[0].content).kind,
            MediaKind::Pgc {
                target: crate::PgcId::Episode(101)
            }
        );
        assert_eq!(
            media_of(&page.entries[1].content).kind,
            MediaKind::Pgc {
                target: crate::PgcId::Season(202)
            }
        );
        assert_eq!(
            media_of(&page.entries[2].content).kind,
            MediaKind::Pgc {
                target: crate::PgcId::Episode(303)
            }
        );
    }

    #[tokio::test]
    async fn feed_all_ugc_season_plays_episode() {
        let season = |id: &str, aid: Value| {
            special_item(
                id,
                "DYNAMIC_TYPE_UGC_SEASON",
                "MAJOR_TYPE_UGC_SEASON",
                "ugc_season",
                json!({
                    "aid": aid, "title": "合集第 3 集", "cover": "//i0.hdslb.com/bfs/archive/u.jpg",
                    "duration_text": "1:02:03", "stat": {"play": "3.4万", "danmaku": "56"},
                    "badge": {"text": "合集", "bg_color": "#FB7299"}
                }),
            )
        };
        let mut with_desc = season("1", json!("998877"));
        with_desc["modules"]["module_dynamic"]["desc"] = json!({"text": "更新啦"});
        let page = feed_of(page_body(vec![with_desc, season("2", json!(0))])).await;
        assert_eq!(page.entries.len(), 1, "aid 0 cannot play: dropped");
        let entry = &page.entries[0];
        assert_eq!(text_of(&entry.content), "更新啦", "desc is the caption");
        assert_eq!(entry.author.mid, 5, "normal author keeps its mid");
        assert_eq!(
            media_of(&entry.content),
            &DynMedia {
                kind: MediaKind::UgcSeason { aid: 998_877 },
                title: "合集第 3 集".into(),
                cover: "https://i0.hdslb.com/bfs/archive/u.jpg".into(),
                badge: "合集".into(),
                duration: 3723,
                play: 34_000,
                danmaku: 56,
            }
        );
    }

    #[tokio::test]
    async fn feed_all_compact_kinds() {
        let page = feed_of(page_body(vec![
            special_item(
                "1",
                "DYNAMIC_TYPE_COURSES_SEASON",
                "MAJOR_TYPE_COURSES",
                "courses",
                json!({"id": 77, "title": "课程名", "sub_title": "", "desc": "更新至第 5 期",
                       "cover": "//i0.hdslb.com/c.jpg", "badge": {"text": "付费"}}),
            ),
            special_item(
                "2",
                "DYNAMIC_TYPE_MUSIC",
                "MAJOR_TYPE_MUSIC",
                "music",
                json!({"id": "13", "title": "歌名", "label": "原创 · 电子", "cover": ""}),
            ),
            special_item(
                "3",
                "DYNAMIC_TYPE_MEDIALIST",
                "MAJOR_TYPE_MEDIALIST",
                "medialist",
                json!({"id": "1234567", "title": "收藏夹名", "sub_title": "12个内容",
                       "cover": "http://i0.hdslb.com/m.jpg", "badge": {"text": "收藏夹"}}),
            ),
            special_item(
                "4",
                "DYNAMIC_TYPE_MEDIALIST",
                "MAJOR_TYPE_MEDIALIST",
                "medialist",
                json!({"title": "没有 id 的收藏夹"}),
            ),
            special_item(
                "5",
                "DYNAMIC_TYPE_COMMON_SQUARE",
                "MAJOR_TYPE_COMMON",
                "common",
                json!({"title_prefix": "装扮 | ", "title": "某装扮", "desc": "限时",
                       "cover": "//i0.hdslb.com/d.png", "badge": {"text": "装扮"}}),
            ),
            special_item(
                "6",
                "DYNAMIC_TYPE_COMMON_SQUARE",
                "MAJOR_TYPE_UPOWER_COMMON",
                "upower_common",
                json!({"title": "充电专属"}),
            ),
        ]))
        .await;
        let got: Vec<&DynCompact> = page
            .entries
            .iter()
            .map(|e| compact_of(&e.content))
            .collect();
        assert_eq!(
            got,
            vec![
                &DynCompact {
                    kind: CompactKind::Courses,
                    title: "课程名".into(),
                    subtitle: "更新至第 5 期".into(),
                    cover: "https://i0.hdslb.com/c.jpg".into(),
                    badge: "付费".into(),
                },
                &DynCompact {
                    kind: CompactKind::Music,
                    title: "歌名".into(),
                    subtitle: "原创 · 电子".into(),
                    cover: String::new(),
                    badge: String::new(),
                },
                &DynCompact {
                    kind: CompactKind::Medialist { id: 1_234_567 },
                    title: "收藏夹名".into(),
                    subtitle: "12个内容".into(),
                    cover: "https://i0.hdslb.com/m.jpg".into(),
                    badge: "收藏夹".into(),
                },
                &DynCompact {
                    kind: CompactKind::Common,
                    title: "没有 id 的收藏夹".into(),
                    subtitle: String::new(),
                    cover: String::new(),
                    badge: String::new(),
                },
                &DynCompact {
                    kind: CompactKind::Common,
                    title: "装扮 | 某装扮".into(),
                    subtitle: "限时".into(),
                    cover: "https://i0.hdslb.com/d.png".into(),
                    badge: "装扮".into(),
                },
                &DynCompact {
                    kind: CompactKind::Common,
                    title: "充电专属".into(),
                    subtitle: String::new(),
                    cover: String::new(),
                    badge: String::new(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn feed_all_drops_untitled_compact_and_other_kinds() {
        let page = feed_of(page_body(vec![
            special_item(
                "1",
                "DYNAMIC_TYPE_MUSIC",
                "MAJOR_TYPE_MUSIC",
                "music",
                json!({"title": "  "}),
            ),
            special_item(
                "2",
                "DYNAMIC_TYPE_COMMON_SQUARE",
                "MAJOR_TYPE_COMMON",
                "common",
                json!({"title_prefix": "", "title": ""}),
            ),
            special_item(
                "3",
                "DYNAMIC_TYPE_COMMON_VERTICAL",
                "MAJOR_TYPE_COMMON",
                "common",
                json!({"title": "竖卡"}),
            ),
            // A kind whose major sub-object is missing.
            special_item(
                "4",
                "DYNAMIC_TYPE_PGC",
                "MAJOR_TYPE_PGC",
                "archive",
                json!({}),
            ),
        ]))
        .await;
        assert!(page.entries.is_empty(), "{:?}", page.entries);
    }

    /// Forwarded live rooms / pgc are shown, not「暂不支持查看此动态」.
    #[tokio::test]
    async fn feed_all_forward_of_live_and_pgc_is_shown() {
        let mut fwd_live = forward_item("1");
        fwd_live["orig"] = live_rcmd_fixture();
        let mut fwd_pgc = forward_item("2");
        fwd_pgc["orig"] = pgc_union_fixture();
        let mut fwd_bad = forward_item("3");
        let mut bad = live_rcmd_fixture();
        bad["modules"]["module_dynamic"]["major"]["live_rcmd"]["content"] = json!("oops");
        fwd_bad["orig"] = bad;
        let page = feed_of(page_body(vec![fwd_live, fwd_pgc, fwd_bad])).await;
        assert_eq!(page.entries.len(), 3);
        assert_eq!(live_of(orig_content(&page.entries[0])).room_id, 5_055_636);
        let DynForward::Orig { author, .. } = forward_of(&page.entries[1]) else {
            unreachable!()
        };
        assert_eq!(author.mid, 0, "season author in a forward too");
        assert_eq!(
            media_of(orig_content(&page.entries[1])).kind,
            MediaKind::Pgc {
                target: crate::PgcId::Episode(6_828_387),
            }
        );
        assert!(
            matches!(forward_of(&page.entries[2]), DynForward::Unavailable { .. }),
            "unreadable live original"
        );
    }

    #[test]
    fn duration_text_any_colon_count() {
        assert_eq!(parse_duration_text("0:16"), 16);
        assert_eq!(parse_duration_text("4:12"), 252);
        assert_eq!(parse_duration_text("1:02:03"), 3723);
        assert_eq!(parse_duration_text(""), 0);
        assert_eq!(parse_duration_text("ab:cd"), 0);
    }

    #[tokio::test]
    async fn feed_all_host_sends_host_mid_without_type() {
        let server = MockServer::start().await;
        mount_feed(&server, page_body(vec![archive_item("1", "BV1abc")])).await;
        let client = mock_client(&server).await;
        client.feed_all_host(42, None).await.expect("first page");
        client
            .feed_all_host(42, Some("966281785469042740"))
            .await
            .expect("second page");
        let requests = server.received_requests().await.expect("requests");
        let feed_requests: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path() == "/x/polymer/web-dynamic/v1/feed/all")
            .collect();
        assert_eq!(feed_requests.len(), 2);
        for req in &feed_requests {
            let query = req.url.query().unwrap_or("");
            assert!(
                query.split('&').any(|p| p == "host_mid=42"),
                "host_mid must be sent, got {query}"
            );
            assert!(
                !query.contains("type="),
                "host_mid and type are mutually exclusive, got {query}"
            );
        }
        let first = feed_requests[0].url.query().unwrap_or("");
        assert!(!first.contains("offset"), "first page must omit offset");
        let second = feed_requests[1].url.query().unwrap_or("");
        assert!(
            second.contains("offset=966281785469042740"),
            "cursor must pass through verbatim, got {second}"
        );
    }

    #[tokio::test]
    async fn feed_all_host_parses_like_feed_all() {
        let server = MockServer::start().await;
        mount_feed(
            &server,
            page_body(vec![archive_item("1", "BV1abc"), forward_item("2")]),
        )
        .await;
        let page = mock_client(&server)
            .await
            .feed_all_host(42, None)
            .await
            .expect("page");
        assert_eq!(page.entries.len(), 2, "forwards are kept");
        assert!(page.has_more);
        assert_eq!(page.next_offset.as_deref(), Some("966281785469042740"));
        assert_eq!(video_of(&page.entries[0]).item.bvid, "BV1abc");
        assert!(matches!(page.entries[1].content.body, DynBody::Forward(_)));
    }

    #[tokio::test]
    async fn feed_all_host_4101132_is_empty_page() {
        let server = MockServer::start().await;
        mount_feed(
            &server,
            json!({"code": 4101132, "message": "没有数据", "data": {}}),
        )
        .await;
        let page = mock_client(&server)
            .await
            .feed_all_host(42, None)
            .await
            .expect("empty page");
        assert!(page.entries.is_empty());
        assert!(!page.has_more);
        assert!(page.next_offset.is_none());
    }

    #[tokio::test]
    async fn feed_all_host_has_more_false_is_reported() {
        let server = MockServer::start().await;
        let mut body = page_body(vec![archive_item("1", "BV1abc")]);
        body["data"]["has_more"] = json!(false);
        mount_feed(&server, body).await;
        let page = mock_client(&server)
            .await
            .feed_all_host(42, None)
            .await
            .expect("page");
        assert!(!page.has_more);
        assert_eq!(page.entries.len(), 1);
    }

    #[tokio::test]
    async fn feed_all_host_minus_101_maps_to_not_logged_in() {
        let server = MockServer::start().await;
        mount_feed(
            &server,
            json!({"code": -101, "message": "账号未登录", "data": {}}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .feed_all_host(42, None)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn feed_all_sends_each_type_value() {
        let server = MockServer::start().await;
        mount_feed(&server, page_body(vec![])).await;
        let client = mock_client(&server).await;
        let kinds = [
            DynFeedType::All,
            DynFeedType::Video,
            DynFeedType::Pgc,
            DynFeedType::Article,
        ];
        for kind in kinds {
            client.feed_all(kind, None).await.expect("page");
        }
        client
            .feed_all(DynFeedType::Pgc, Some("966281785469042740"))
            .await
            .expect("next page");
        let requests = server.received_requests().await.expect("requests");
        let queries: Vec<String> = requests
            .iter()
            .filter(|r| r.url.path() == "/x/polymer/web-dynamic/v1/feed/all")
            .map(|r| r.url.query().unwrap_or("").to_owned())
            .collect();
        assert_eq!(queries.len(), 5);
        for (query, value) in queries
            .iter()
            .zip(["all", "video", "pgc", "article", "pgc"])
        {
            let types: Vec<&str> = query
                .split('&')
                .filter(|p| p.starts_with("type="))
                .collect();
            assert_eq!(types, [format!("type={value}")], "got {query}");
            assert!(!query.contains("host_mid"), "got {query}");
        }
        assert!(queries[4].contains("offset=966281785469042740"));
    }

    #[tokio::test]
    async fn feed_space_sends_signed_web_params_and_headers() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/polymer/web-dynamic/v1/feed/space"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page_body(vec![])))
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        client.feed_space(946974, None).await.expect("page 1");
        client
            .feed_space(946974, Some("966281785469042740"))
            .await
            .expect("page 2");
        let requests = server.received_requests().await.expect("requests");
        let space_reqs: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path() == "/x/polymer/web-dynamic/v1/feed/space")
            .collect();
        assert_eq!(space_reqs.len(), 2);
        let q1 = space_reqs[0].url.query().unwrap_or("");
        assert!(q1.contains("w_rid="), "{q1}");
        assert!(
            q1.contains("offset=&"),
            "first page sends empty offset: {q1}"
        );
        assert!(q1.contains("host_mid=946974"), "{q1}");
        assert!(q1.contains("dm_img_list="), "{q1}");
        assert!(q1.contains("x-bili-device-req-json="), "{q1}");
        assert_eq!(
            space_reqs[0]
                .headers
                .get("referer")
                .and_then(|v| v.to_str().ok()),
            Some("https://space.bilibili.com/946974/dynamic")
        );
        assert_eq!(
            space_reqs[0]
                .headers
                .get("origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://space.bilibili.com")
        );
        let q2 = space_reqs[1].url.query().unwrap_or("");
        assert!(q2.contains("offset=966281785469042740"), "{q2}");
    }

    #[tokio::test]
    async fn feed_space_parses_total_and_is_top_pinned() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        let mut item1 = archive_item("10", "BV1top");
        item1["modules"]["module_author"]["is_top"] = json!(true);
        let mut item2 = archive_item("11", "BV1tag");
        item2["modules"]["module_tag"] = json!({"text": "置顶"});
        let item3 = archive_item("12", "BV1plain");
        Mock::given(method("GET"))
            .and(path("/x/polymer/web-dynamic/v1/feed/space"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {
                    "has_more": true,
                    "offset": "",
                    "total": "128",
                    "items": [item1, item2, item3]
                }
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .feed_space(42, None)
            .await
            .expect("page");
        assert_eq!(page.total, Some(128));
        assert!(page.next_offset.is_none(), "empty offset is None");
        assert!(page.entries[0].pinned, "is_top marks pinned");
        assert!(page.entries[1].pinned, "module_tag marks pinned");
        assert!(!page.entries[2].pinned);
    }

    #[tokio::test]
    async fn feed_space_minus_101_maps_to_not_logged_in() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/polymer/web-dynamic/v1/feed/space"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101,
                "message": "账号未登录",
                "data": {}
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .feed_space(42, None)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    // ---- dyn_up_list ---------------------------------------------------

    const PORTAL_PATH: &str = "/x/polymer/web-dynamic/v1/portal";
    const UPLIST_PATH: &str = "/x/polymer/web-dynamic/v1/uplist";

    fn up(mid: Value, name: &str, has_update: Value) -> Value {
        json!({
            "mid": mid,
            "uname": name,
            "face": "http://i0.hdslb.com/bfs/face/x.jpg",
            "has_update": has_update,
            "is_reserve_recall": false
        })
    }

    async fn mount_portal(server: &MockServer, body: Value) {
        mount_nav(server).await;
        Mock::given(method("GET"))
            .and(path(PORTAL_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn mount_uplist(server: &MockServer, body: Value) {
        Mock::given(method("GET"))
            .and(path(UPLIST_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    fn ok(data: Value) -> Value {
        json!({"code": 0, "message": "0", "data": data})
    }

    #[tokio::test]
    async fn dyn_up_list_object_form_mixed_mid_types() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            ok(json!({
                "up_list": {
                    "items": [
                        up(json!(101), "甲", json!(true)),
                        up(json!("102"), "乙", json!(0)),
                        up(json!(103), "丙", json!(1)),
                        up(json!(0), "无mid", json!(true)),
                        up(json!(104), " ", json!(true)),
                        up(json!("101"), "重复", json!(false))
                    ],
                    "has_more": false,
                    "offset": ""
                },
                "live_users": {"count": 1, "items": [{"mid": "9", "room_id": "1", "uname": "直播"}]},
                "my_info": {"mid": 5}
            })),
        )
        .await;
        let ups = mock_client(&server).await.dyn_up_list().await.expect("ups");
        let mids: Vec<u64> = ups.iter().map(|u| u.mid).collect();
        assert_eq!(
            mids,
            [101, 102, 103],
            "server order, bad / duplicate dropped"
        );
        assert_eq!(ups[0].uname, "甲");
        assert_eq!(ups[0].face, "https://i0.hdslb.com/bfs/face/x.jpg");
        assert_eq!(
            ups.iter().map(|u| u.has_update).collect::<Vec<_>>(),
            [true, false, true]
        );
        let requests = server.received_requests().await.expect("requests");
        let portal: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path() == PORTAL_PATH)
            .collect();
        assert_eq!(portal.len(), 1);
        let query = portal[0].url.query().unwrap_or("");
        assert!(
            query.split('&').any(|p| p == "up_list_more=1"),
            "got {query}"
        );
        assert!(!query.contains("w_rid"), "unsigned, got {query}");
        assert!(requests.iter().all(|r| r.url.path() != UPLIST_PATH));
    }

    #[tokio::test]
    async fn dyn_up_list_array_form_has_no_paging() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            ok(json!({"up_list": [up(json!("7"), "甲", json!(false))]})),
        )
        .await;
        mount_uplist(&server, ok(json!({"items": [], "has_more": false}))).await;
        let ups = mock_client(&server).await.dyn_up_list().await.expect("ups");
        assert_eq!(ups.len(), 1);
        assert_eq!(ups[0].mid, 7);
        assert!(!ups[0].has_update);
        let requests = server.received_requests().await.expect("requests");
        assert!(requests.iter().all(|r| r.url.path() != UPLIST_PATH));
    }

    #[tokio::test]
    async fn dyn_up_list_null_up_list_is_empty() {
        let server = MockServer::start().await;
        mount_portal(&server, ok(json!({"up_list": null, "live_users": null}))).await;
        let ups = mock_client(&server).await.dyn_up_list().await.expect("ups");
        assert!(ups.is_empty());
    }

    #[tokio::test]
    async fn dyn_up_list_continues_with_uplist() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            ok(json!({"up_list": {
                "items": [up(json!(1), "甲", json!(true))],
                "has_more": true,
                "offset": "cursor1"
            }})),
        )
        .await;
        mount_uplist(
            &server,
            ok(json!({
                "items": [up(json!(1), "甲", json!(true)), up(json!("2"), "乙", json!(false))],
                "has_more": false,
                "offset": "cursor2"
            })),
        )
        .await;
        let ups = mock_client(&server).await.dyn_up_list().await.expect("ups");
        assert_eq!(ups.iter().map(|u| u.mid).collect::<Vec<_>>(), [1, 2]);
        let requests = server.received_requests().await.expect("requests");
        let more: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path() == UPLIST_PATH)
            .collect();
        assert_eq!(more.len(), 1);
        let query = more[0].url.query().unwrap_or("");
        assert!(
            query.split('&').any(|p| p == "offset=cursor1"),
            "got {query}"
        );
        assert!(query.split('&').any(|p| p == "platform=web"), "got {query}");
    }

    #[tokio::test]
    async fn dyn_up_list_stops_at_page_cap() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            ok(json!({"up_list": {
                "items": [up(json!(1), "甲", json!(false))],
                "has_more": true,
                "offset": "c"
            }})),
        )
        .await;
        // Always "more", always the same UP: only the cap ends it.
        mount_uplist(
            &server,
            ok(json!({"items": [up(json!(2), "乙", json!(false))], "has_more": true, "offset": "c"})),
        )
        .await;
        let ups = mock_client(&server).await.dyn_up_list().await.expect("ups");
        assert_eq!(ups.len(), 2);
        let requests = server.received_requests().await.expect("requests");
        let more = requests
            .iter()
            .filter(|r| r.url.path() == UPLIST_PATH)
            .count();
        assert_eq!(more, UP_LIST_MAX_PAGES - 1);
    }

    #[tokio::test]
    async fn dyn_up_list_failed_continuation_keeps_first_page() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            ok(json!({"up_list": {
                "items": [up(json!(1), "甲", json!(true))],
                "has_more": true,
                "offset": "c"
            }})),
        )
        .await;
        mount_uplist(
            &server,
            json!({"code": -500, "message": "err", "data": null}),
        )
        .await;
        let ups = mock_client(&server).await.dyn_up_list().await.expect("ups");
        assert_eq!(ups.iter().map(|u| u.mid).collect::<Vec<_>>(), [1]);
    }

    #[tokio::test]
    async fn dyn_up_list_minus_101_maps_to_not_logged_in() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            json!({"code": -101, "message": "账号未登录", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .dyn_up_list()
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn dyn_up_list_other_code_is_api_error() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            json!({"code": -352, "message": "风控", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .dyn_up_list()
            .await
            .expect_err("-352");
        assert!(!matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    // ---- dyn_portal / live_users ---------------------------------------

    #[tokio::test]
    async fn dyn_portal_parses_live_users_mixed_types_dedup_and_drops_bad() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            ok(json!({
                "up_list": {
                    "items": [up(json!(101), "甲", json!(true))],
                    "has_more": false,
                    "offset": ""
                },
                "live_users": {
                    "count": "5",
                    "group": "default",
                    "items": [
                        {
                            "mid": "2001",
                            "room_id": "5055636",
                            "uname": " 主播甲 ",
                            "face": "http://i0.hdslb.com/bfs/face/live1.jpg",
                            "title": "  今晚打游戏  "
                        },
                        {
                            "mid": 2002,
                            "room_id": 600001,
                            "uname": "主播乙",
                            "face": "//i0.hdslb.com/bfs/face/live2.jpg",
                            "title": ""
                        },
                        {
                            "mid": 0,
                            "room_id": "700002",
                            "uname": "无Mid主播",
                            "face": "",
                            "title": "闲聊"
                        },
                        {
                            "mid": "2003",
                            "room_id": 0,
                            "uname": "坏房间0",
                            "face": "",
                            "title": "x"
                        },
                        {
                            "mid": "2004",
                            "room_id": "bad",
                            "uname": "坏房间字符串",
                            "face": "",
                            "title": "x"
                        },
                        {
                            "mid": "2005",
                            "room_id": 800003,
                            "uname": "   ",
                            "face": "",
                            "title": "空名"
                        },
                        {
                            "mid": "2006",
                            "room_id": 5055636,
                            "uname": "重复房间",
                            "face": "",
                            "title": "dup"
                        }
                    ]
                }
            })),
        )
        .await;
        let portal = mock_client(&server)
            .await
            .dyn_portal()
            .await
            .expect("portal");
        assert_eq!(portal.ups.len(), 1);
        assert_eq!(portal.live_users.count, 5);
        assert_eq!(
            portal.live_users.items,
            vec![
                DynLiveUser {
                    mid: 2001,
                    uname: "主播甲".into(),
                    face: "https://i0.hdslb.com/bfs/face/live1.jpg".into(),
                    room_id: 5_055_636,
                    title: "今晚打游戏".into(),
                },
                DynLiveUser {
                    mid: 2002,
                    uname: "主播乙".into(),
                    face: "https://i0.hdslb.com/bfs/face/live2.jpg".into(),
                    room_id: 600_001,
                    title: String::new(),
                },
                DynLiveUser {
                    mid: 0,
                    uname: "无Mid主播".into(),
                    face: String::new(),
                    room_id: 700_002,
                    title: "闲聊".into(),
                },
            ]
        );
    }

    #[test]
    fn parse_live_users_count_floor_and_empty_shapes() {
        let (empty_none, dropped) = parse_live_users(None);
        assert_eq!(empty_none, DynLiveUsers::default());
        assert_eq!(dropped, 0);

        let (empty_null, _) = parse_live_users(Some(&Value::Null));
        assert_eq!(empty_null, DynLiveUsers::default());

        let (empty_arr, _) = parse_live_users(Some(&json!([])));
        assert_eq!(empty_arr, DynLiveUsers::default());

        let (empty_obj, _) = parse_live_users(Some(&json!({})));
        assert_eq!(empty_obj, DynLiveUsers::default());

        // Missing or smaller count falls back to items.len().
        let val = json!({
            "count": 1,
            "items": [
                {"mid": 1, "room_id": 10, "uname": "甲", "face": "", "title": "t1"},
                {"mid": 2, "room_id": 20, "uname": "乙", "face": "", "title": "t2"}
            ]
        });
        let (parsed, dropped) = parse_live_users(Some(&val));
        assert_eq!(dropped, 0);
        assert_eq!(parsed.count, 2);
        assert_eq!(parsed.items.len(), 2);
    }

    #[tokio::test]
    async fn dyn_portal_failed_uplist_keeps_first_page_ups_and_live_users() {
        let server = MockServer::start().await;
        mount_portal(
            &server,
            ok(json!({
                "up_list": {
                    "items": [up(json!(1), "甲", json!(true))],
                    "has_more": true,
                    "offset": "c"
                },
                "live_users": {
                    "count": 1,
                    "items": [{"mid": "9", "room_id": "999", "uname": "在播", "face": "", "title": "开播中"}]
                }
            })),
        )
        .await;
        mount_uplist(
            &server,
            json!({"code": -500, "message": "err", "data": null}),
        )
        .await;
        let portal = mock_client(&server)
            .await
            .dyn_portal()
            .await
            .expect("portal");
        assert_eq!(portal.ups.iter().map(|u| u.mid).collect::<Vec<_>>(), [1]);
        assert_eq!(portal.live_users.count, 1);
        assert_eq!(portal.live_users.items.len(), 1);
        assert_eq!(portal.live_users.items[0].room_id, 999);
    }

    // ---- dynamic_detail ----------------------------------------------

    const DETAIL_PATH: &str = "/x/polymer/web-dynamic/v1/detail";
    const DETAIL_FIXTURE: &str = include_str!("../tests/fixtures/dyn_detail_opus.json");

    fn detail_fixture() -> Value {
        serde_json::from_str(DETAIL_FIXTURE).expect("fixture json")
    }

    async fn mount_detail(server: &MockServer, body: Value) {
        mount_nav(server).await;
        Mock::given(method("GET"))
            .and(path(DETAIL_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn detail_of(body: Value) -> Result<DynDetail> {
        let server = MockServer::start().await;
        mount_detail(&server, body).await;
        mock_client(&server)
            .await
            .dynamic_detail("1100000000000000001")
            .await
    }

    fn item_mut(body: &mut Value) -> &mut Value {
        &mut body["data"]["item"]
    }

    #[tokio::test]
    async fn dynamic_detail_request_is_unsigned_with_id_and_features() {
        let server = MockServer::start().await;
        mount_detail(&server, detail_fixture()).await;
        mock_client(&server)
            .await
            .dynamic_detail("1100000000000000001")
            .await
            .expect("detail");
        let requests = server.received_requests().await.expect("requests");
        let queries: Vec<String> = requests
            .iter()
            .filter(|r| r.url.path() == DETAIL_PATH)
            .map(|r| r.url.query().unwrap_or("").to_owned())
            .collect();
        assert_eq!(queries.len(), 1);
        let q = &queries[0];
        assert!(q.split('&').any(|p| p == "id=1100000000000000001"), "{q}");
        assert!(q.split('&').any(|p| p == "features=itemOpusStyle"), "{q}");
        assert!(!q.contains("w_rid="), "detail must be unsigned, got {q}");
    }

    #[tokio::test]
    async fn dynamic_detail_parses_opus_multi_image() {
        let detail = detail_of(detail_fixture()).await.expect("detail");
        assert_eq!(detail.dyn_id, "1100000000000000001");
        assert_eq!(detail.author.mid, 10001);
        assert_eq!(detail.author.name, "测试作者");
        assert_eq!(
            detail.author.face,
            "https://i0.hdslb.com/bfs/face/test-face.jpg"
        );
        assert_eq!(detail.author.pub_ts, 1_793_800_000);
        assert_eq!(detail.author.pub_time, "2小时前");
        assert_eq!(detail.title.as_deref(), Some("测试标题"));
        // The empty text node is dropped; markup-looking text stays raw.
        assert_eq!(
            detail.nodes,
            vec![
                RichNode::Highlight {
                    kind: RichKind::Topic,
                    text: "#测试话题#".into(),
                    orig: "#测试话题#".into(),
                    target: Some(RichTarget::Search("测试话题".into())),
                },
                RichNode::Text("第一行 <b>&amp;</b>\n第二行".into()),
                RichNode::Emoji {
                    text: "[doge]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/test-doge.png".into(),
                    anim_url: None,
                    large: false,
                },
            ]
        );
        assert!(!detail.truncated);
        assert_eq!(detail.pics.len(), 10);
        assert!(
            detail.pics.iter().all(|p| p.url.starts_with("https://")),
            "http pics must be https-upgraded"
        );
        assert_eq!(
            detail.pics[1],
            DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/test-1.jpg".into(),
                width: 3901,
                height: 21549,
            }
        );
        assert_eq!(
            detail.stat,
            DynStat {
                like: 12_345,
                comment: 9,
                forward: 2,
                liked: false,
            }
        );
        assert_eq!(
            detail.comment,
            Some(ReplyTarget {
                oid: 300_000_001,
                kind: 11,
            })
        );
    }

    #[tokio::test]
    async fn dynamic_detail_text_only_opus() {
        let mut body = detail_fixture();
        let item = item_mut(&mut body);
        item["type"] = json!("DYNAMIC_TYPE_WORD");
        item["basic"] = json!({"comment_id_str": "1100000000000000001", "comment_type": "17"});
        let opus = &mut item["modules"]["module_dynamic"]["major"]["opus"];
        opus["pics"] = json!([]);
        opus["title"] = Value::Null;
        opus["summary"]["rich_text_nodes"] = json!([]);
        opus["summary"]["text"] = json!("只有文字");
        let detail = detail_of(body).await.expect("detail");
        assert!(detail.pics.is_empty());
        assert!(detail.title.is_none(), "null title is None");
        assert_eq!(detail.nodes, vec![RichNode::Text("只有文字".into())]);
        assert_eq!(
            detail.comment,
            Some(ReplyTarget {
                oid: 1_100_000_000_000_000_001,
                kind: 17,
            }),
            "string comment_type must parse"
        );
    }

    #[tokio::test]
    async fn dynamic_detail_empty_title_is_none() {
        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["major"]["opus"]["title"] = json!("");
        let detail = detail_of(body).await.expect("detail");
        assert!(detail.title.is_none());

        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["major"]["opus"]["title"] = json!("  ");
        let detail = detail_of(body).await.expect("detail");
        assert!(detail.title.is_none(), "blank title is None");
    }

    /// The documented plain-text shape: no major at all, text in `desc`.
    #[tokio::test]
    async fn dynamic_detail_word_without_major_reads_desc() {
        let word = |major: Option<Value>| {
            let mut body = detail_fixture();
            let item = item_mut(&mut body);
            item["type"] = json!("DYNAMIC_TYPE_WORD");
            item["basic"] = json!({"comment_id_str": "1100000000000000001", "comment_type": 17});
            let module_dynamic = item["modules"]["module_dynamic"].as_object_mut().unwrap();
            module_dynamic.insert(
                "desc".into(),
                json!({"text": "纯文字", "rich_text_nodes": [
                    {"text": "纯文字", "type": "RICH_TEXT_NODE_TYPE_TEXT"}
                ]}),
            );
            match major {
                Some(m) => module_dynamic.insert("major".into(), m),
                None => module_dynamic.remove("major"),
            };
            body
        };
        for major in [
            None,
            Some(Value::Null),
            Some(json!({"type": "MAJOR_TYPE_NONE", "none": {}})),
        ] {
            let detail = detail_of(word(major)).await.expect("detail");
            assert_eq!(detail.nodes, vec![RichNode::Text("纯文字".into())]);
            assert!(detail.pics.is_empty());
            assert!(detail.title.is_none());
            assert_eq!(
                detail.comment,
                Some(ReplyTarget {
                    oid: 1_100_000_000_000_000_001,
                    kind: 17,
                })
            );
        }
    }

    #[tokio::test]
    async fn dynamic_detail_missing_item_type_decides_on_major() {
        let mut body = detail_fixture();
        item_mut(&mut body).as_object_mut().unwrap().remove("type");
        let detail = detail_of(body).await.expect("detail");
        assert_eq!(detail.pics.len(), 10);
    }

    #[tokio::test]
    async fn dynamic_detail_summary_wins_over_desc() {
        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["desc"] = json!({"text": "不该用这段"});
        let detail = detail_of(body).await.expect("detail");
        assert_eq!(detail.nodes.len(), 3);
        assert!(!detail.nodes.contains(&RichNode::Text("不该用这段".into())));
    }

    #[tokio::test]
    async fn dynamic_detail_empty_summary_falls_back_to_desc() {
        let mut body = detail_fixture();
        let module_dynamic = &mut item_mut(&mut body)["modules"]["module_dynamic"];
        module_dynamic["desc"] = json!({"text": "desc 正文"});
        module_dynamic["major"]["opus"]["summary"] =
            json!({"has_more": false, "rich_text_nodes": [], "text": ""});
        let detail = detail_of(body).await.expect("detail");
        assert_eq!(detail.nodes, vec![RichNode::Text("desc 正文".into())]);
    }

    #[tokio::test]
    async fn dynamic_detail_blank_nodes_fall_back_to_summary_text() {
        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["major"]["opus"]["summary"] = json!({
            "has_more": false,
            "rich_text_nodes": [{"text": "", "type": "RICH_TEXT_NODE_TYPE_TEXT"}],
            "text": "摘要全文"
        });
        let detail = detail_of(body).await.expect("detail");
        assert_eq!(detail.nodes, vec![RichNode::Text("摘要全文".into())]);
    }

    #[test]
    fn rich_node_text_fallbacks() {
        assert_eq!(
            rich_node(
                &json!({"orig_text": "原文", "type": "RICH_TEXT_NODE_TYPE_TEXT"}),
                "1"
            ),
            Some(RichNode::Text("原文".into()))
        );
        assert_eq!(
            rich_node(
                &json!({"emoji": {"text": "[笑]"}, "type": "RICH_TEXT_NODE_TYPE_EMOJI"}),
                "1"
            ),
            Some(RichNode::Emoji {
                text: "[笑]".into(),
                url: String::new(),
                anim_url: None,
                large: false,
            })
        );
        assert_eq!(
            rich_node(
                &json!({"text": "抽奖", "type": "RICH_TEXT_NODE_TYPE_LOTTERY"}),
                ""
            ),
            Some(RichNode::Highlight {
                kind: RichKind::Other,
                text: "抽奖".into(),
                orig: "抽奖".into(),
                target: None,
            })
        );
        assert_eq!(
            rich_node(&json!({"text": "", "type": "RICH_TEXT_NODE_TYPE_AT"}), "1"),
            None
        );
    }

    /// `(kind, text, orig, target)` of a highlight node.
    fn highlight(node: Value) -> (RichKind, String, String, Option<RichTarget>) {
        match rich_node(&node, "900000000000000001") {
            Some(RichNode::Highlight {
                kind,
                text,
                orig,
                target,
            }) => (kind, text, orig, target),
            other => panic!("not a highlight: {other:?}"),
        }
    }

    fn url(s: &str) -> Option<RichTarget> {
        Some(RichTarget::Url(s.to_owned()))
    }

    #[test]
    fn rich_node_targets_by_kind() {
        // Every key present with empty values, like the full payload objects.
        let node = |kind: &str, extra: Value| {
            let mut n = json!({
                "type": kind, "text": "", "orig_text": "", "rid": "", "jump_url": "",
                "emoji": null, "goods": null, "icon_name": "", "pics": [], "style": null
            });
            for (k, v) in extra.as_object().unwrap() {
                n[k] = v.clone();
            }
            n
        };
        let cases: Vec<(Value, RichKind, &str, &str, Option<RichTarget>)> = vec![
            (
                node(
                    "RICH_TEXT_NODE_TYPE_AT",
                    json!({"text": "@甲 ", "rid": "30003"}),
                ),
                RichKind::Mention(30003),
                "@甲 ",
                "@甲 ",
                Some(RichTarget::User(30003)),
            ),
            (
                node("RICH_TEXT_NODE_TYPE_AT", json!({"text": "@乙", "rid": ""})),
                RichKind::Mention(0),
                "@乙",
                "@乙",
                None,
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_TOPIC",
                    json!({"text": "#话题 名#", "orig_text": "#话题 名#",
                           "jump_url": "//search.bilibili.com/all?keyword=%23x%23"}),
                ),
                RichKind::Topic,
                "#话题 名#",
                "#话题 名#",
                Some(RichTarget::Search("话题 名".into())),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_BV",
                    json!({"text": "视频标题", "orig_text": "https://b23.tv/BV1xx411c7mD",
                           "rid": "BV1xx411c7mD",
                           "jump_url": "https://www.bilibili.com/video/BV1xx411c7mD/?share=x"}),
                ),
                RichKind::Video,
                "视频标题",
                "https://b23.tv/BV1xx411c7mD",
                url("https://www.bilibili.com/video/BV1xx411c7mD"),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_AV",
                    json!({"text": "av 标题", "rid": 170001,
                           "jump_url": "https://www.bilibili.com/video/BV17x411w7KC"}),
                ),
                RichKind::Video,
                "av 标题",
                "av 标题",
                url("https://www.bilibili.com/video/av170001"),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_AV",
                    json!({"text": "无 rid", "rid": "",
                           "jump_url": "//www.bilibili.com/video/BV17x411w7KC"}),
                ),
                RichKind::Video,
                "无 rid",
                "无 rid",
                url("https://www.bilibili.com/video/BV17x411w7KC"),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_CV",
                    json!({"text": "专栏标题", "orig_text": "cv41358718", "rid": "41358718",
                           "jump_url": "//www.bilibili.com/read/cv41358718/"}),
                ),
                RichKind::Other,
                "专栏标题",
                "cv41358718",
                url("https://www.bilibili.com/read/cv41358718"),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_OPUS",
                    json!({"text": "图文", "rid": "1056353752004427792"}),
                ),
                RichKind::Other,
                "图文",
                "图文",
                url("https://www.bilibili.com/opus/1056353752004427792"),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_WEB",
                    json!({"text": "网页链接", "jump_url": "https://example.com/a"}),
                ),
                RichKind::Link,
                "网页链接",
                "网页链接",
                url("https://example.com/a"),
            ),
            (
                node("RICH_TEXT_NODE_TYPE_WEB", json!({"text": "网页链接"})),
                RichKind::Link,
                "网页链接",
                "网页链接",
                None,
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_GOODS",
                    json!({"text": "商品", "rid": "9", "icon_name": "taobao",
                           "jump_url": "https://s.click.taobao.com/x"}),
                ),
                RichKind::Other,
                "商品",
                "商品",
                url("https://s.click.taobao.com/x"),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_OGV_SEASON",
                    json!({"text": "番剧", "jump_url": "//www.bilibili.com/bangumi/play/ss1"}),
                ),
                RichKind::Other,
                "番剧",
                "番剧",
                url("https://www.bilibili.com/bangumi/play/ss1"),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_LOTTERY",
                    json!({"text": "互动抽奖", "rid": "777"}),
                ),
                RichKind::Other,
                "互动抽奖",
                "互动抽奖",
                url("https://www.bilibili.com/h5/lottery/result?business_id=900000000000000001"),
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_VOTE",
                    json!({"text": "投票", "rid": "5"}),
                ),
                RichKind::Other,
                "投票",
                "投票",
                None,
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_VIEW_PICTURE",
                    json!({"text": "查看图片", "jump_url": "//www.bilibili.com/read/cv/"}),
                ),
                RichKind::Other,
                "查看图片",
                "查看图片",
                None,
            ),
            (
                node(
                    "RICH_TEXT_NODE_TYPE_MAIL",
                    json!({"text": "a@b.c", "jump_url": "javascript:void(0)"}),
                ),
                RichKind::Other,
                "a@b.c",
                "a@b.c",
                None,
            ),
        ];
        for (input, kind, text, orig, target) in cases {
            let got = highlight(input.clone());
            assert_eq!(got, (kind, text.into(), orig.into(), target), "{input}");
        }
        // TEXT nodes (including the server's folded 「网页链接」) stay text.
        assert_eq!(
            rich_node(
                &node(
                    "RICH_TEXT_NODE_TYPE_TEXT",
                    json!({"text": "网页链接", "orig_text": "网页链接"})
                ),
                "1"
            ),
            Some(RichNode::Text("网页链接".into()))
        );
    }

    #[test]
    fn rich_node_emoji_image_and_size() {
        let emoji = |e: Value| {
            rich_node(
                &json!({"type": "RICH_TEXT_NODE_TYPE_EMOJI", "text": "[笑]", "emoji": e}),
                "1",
            )
        };
        assert_eq!(
            emoji(
                json!({"icon_url": "http://i0.hdslb.com/bfs/emote/a.png", "size": 2, "text": "[笑]"})
            ),
            Some(RichNode::Emoji {
                text: "[笑]".into(),
                url: "https://i0.hdslb.com/bfs/emote/a.png".into(),
                anim_url: None,
                large: true,
            })
        );
        assert_eq!(
            emoji(json!({"icon_url": "https://i0.hdslb.com/bfs/emote/b.png", "size": "1"})),
            Some(RichNode::Emoji {
                text: "[笑]".into(),
                url: "https://i0.hdslb.com/bfs/emote/b.png".into(),
                anim_url: None,
                large: false,
            })
        );
        assert_eq!(
            emoji(json!({
                "icon_url": "http://i0.hdslb.com/bfs/emote/c.png",
                "webp_url": "http://i0.hdslb.com/bfs/emote/c.webp",
                "gif_url": "http://i0.hdslb.com/bfs/emote/c.gif",
                "size": 2
            })),
            Some(RichNode::Emoji {
                text: "[笑]".into(),
                url: "https://i0.hdslb.com/bfs/emote/c.png".into(),
                anim_url: Some("https://i0.hdslb.com/bfs/emote/c.webp".into()),
                large: true,
            })
        );
        assert_eq!(
            emoji(json!({
                "icon_url": "",
                "gif_url": "http://i0.hdslb.com/bfs/emote/d.gif",
                "size": 2
            })),
            Some(RichNode::Emoji {
                text: "[笑]".into(),
                url: "https://i0.hdslb.com/bfs/emote/d.gif".into(),
                anim_url: Some("https://i0.hdslb.com/bfs/emote/d.gif".into()),
                large: true,
            })
        );
        assert_eq!(
            emoji(json!({"icon_url": "", "size": 2})),
            Some(RichNode::Emoji {
                text: "[笑]".into(),
                url: String::new(),
                anim_url: None,
                large: true,
            })
        );
        assert_eq!(
            emoji(Value::Null),
            Some(RichNode::Emoji {
                text: "[笑]".into(),
                url: String::new(),
                anim_url: None,
                large: false,
            })
        );
    }

    #[tokio::test]
    async fn dynamic_detail_reads_like_status() {
        for (status, liked) in [
            (json!(true), true),
            (json!(1), true),
            (json!("1"), true),
            (json!(false), false),
            (json!(0), false),
            (Value::Null, false),
        ] {
            let mut body = detail_fixture();
            body["data"]["item"]["modules"]["module_stat"]["like"]["status"] = status.clone();
            let detail = detail_of(body).await.expect("detail");
            assert_eq!(detail.stat.liked, liked, "status {status}");
        }
    }

    #[test]
    fn mention_node_keeps_rid() {
        let at = |node: Value| match rich_node(&node, "1") {
            Some(RichNode::Highlight { kind, .. }) => kind,
            other => panic!("not a highlight: {other:?}"),
        };
        let base =
            |rid: Value| json!({"text": "@甲", "rid": rid, "type": "RICH_TEXT_NODE_TYPE_AT"});
        assert_eq!(at(base(json!(30003))), RichKind::Mention(30003));
        assert_eq!(at(base(json!("30003"))), RichKind::Mention(30003));
        assert_eq!(at(base(json!("abc"))), RichKind::Mention(0));
        assert_eq!(at(base(json!(-5))), RichKind::Mention(0));
        assert_eq!(
            at(json!({"text": "@乙", "type": "RICH_TEXT_NODE_TYPE_AT"})),
            RichKind::Mention(0)
        );
    }

    #[tokio::test]
    async fn dynamic_detail_stat_counts_tolerate_shorthand_and_missing() {
        let mut body = detail_fixture();
        let stat = &mut item_mut(&mut body)["modules"]["module_stat"];
        stat["like"]["count"] = json!("1.2万");
        stat.as_object_mut().unwrap().remove("forward");
        let detail = detail_of(body).await.expect("detail");
        assert_eq!(
            detail.stat,
            DynStat {
                like: 12_000,
                comment: 9,
                forward: 0,
                liked: false,
            }
        );
    }

    #[tokio::test]
    async fn dynamic_detail_legacy_draw_with_desc() {
        let mut body = detail_fixture();
        let module_dynamic = &mut item_mut(&mut body)["modules"]["module_dynamic"];
        module_dynamic["desc"] = json!({
            "text": "旧格式说明 @某人",
            "rich_text_nodes": [
                {"text": "旧格式说明 ", "type": "RICH_TEXT_NODE_TYPE_TEXT"},
                {"text": "@某人", "rid": "20002", "type": "RICH_TEXT_NODE_TYPE_AT"},
                {"text": "网页链接", "type": "RICH_TEXT_NODE_TYPE_WEB"},
                {"text": "BV1xx411c7mD", "type": "RICH_TEXT_NODE_TYPE_BV"}
            ]
        });
        module_dynamic["major"] = json!({
            "type": "MAJOR_TYPE_DRAW",
            "draw": {
                "id": "300000002",
                "items": [
                    {"src": "http://i0.hdslb.com/bfs/new_dyn/old-0.png", "width": "1190", "height": "1683", "size": "418", "tags": []},
                    {"src": "http://i0.hdslb.com/bfs/new_dyn/old-1.png", "width": 800, "height": 600}
                ]
            }
        });
        let detail = detail_of(body).await.expect("detail");
        assert!(detail.title.is_none());
        assert!(!detail.truncated);
        assert_eq!(
            detail.nodes,
            vec![
                RichNode::Text("旧格式说明 ".into()),
                RichNode::Highlight {
                    kind: RichKind::Mention(20002),
                    text: "@某人".into(),
                    orig: "@某人".into(),
                    target: Some(RichTarget::User(20002)),
                },
                RichNode::Highlight {
                    kind: RichKind::Link,
                    text: "网页链接".into(),
                    orig: "网页链接".into(),
                    target: None,
                },
                RichNode::Highlight {
                    kind: RichKind::Video,
                    text: "BV1xx411c7mD".into(),
                    orig: "BV1xx411c7mD".into(),
                    target: None,
                },
            ]
        );
        assert_eq!(
            detail.pics,
            vec![
                DynPic {
                    url: "https://i0.hdslb.com/bfs/new_dyn/old-0.png".into(),
                    width: 1190,
                    height: 1683,
                },
                DynPic {
                    url: "https://i0.hdslb.com/bfs/new_dyn/old-1.png".into(),
                    width: 800,
                    height: 600,
                },
            ]
        );
    }

    #[tokio::test]
    async fn dynamic_detail_legacy_draw_item_pictures() {
        let mut body = detail_fixture();
        let module_dynamic = &mut item_mut(&mut body)["modules"]["module_dynamic"];
        module_dynamic["desc"] = json!({"text": "纯文本说明", "rich_text_nodes": []});
        module_dynamic["major"] = json!({
            "type": "MAJOR_TYPE_DRAW",
            "draw": {"item": {
                "description": "纯文本说明",
                "pictures": [{"img_src": "//i0.hdslb.com/bfs/album/a.jpg", "img_width": 640, "img_height": 480}]
            }}
        });
        let detail = detail_of(body).await.expect("detail");
        assert_eq!(detail.nodes, vec![RichNode::Text("纯文本说明".into())]);
        assert_eq!(
            detail.pics,
            vec![DynPic {
                url: "https://i0.hdslb.com/bfs/album/a.jpg".into(),
                width: 640,
                height: 480,
            }]
        );
    }

    /// The older draw format may be the only copy of the caption.
    #[tokio::test]
    async fn dynamic_detail_legacy_draw_description_without_desc() {
        let mut body = detail_fixture();
        let module_dynamic = &mut item_mut(&mut body)["modules"]["module_dynamic"];
        module_dynamic["desc"] = Value::Null;
        module_dynamic["major"] = json!({
            "type": "MAJOR_TYPE_DRAW",
            "draw": {"item": {
                "description": "只在 draw 里的说明",
                "pictures": [{"src": "http://i0.hdslb.com/bfs/album/b.jpg"}]
            }}
        });
        let detail = detail_of(body).await.expect("detail");
        assert_eq!(
            detail.nodes,
            vec![RichNode::Text("只在 draw 里的说明".into())]
        );
        assert_eq!(detail.pics.len(), 1);
        assert_eq!(detail.pics[0].url, "https://i0.hdslb.com/bfs/album/b.jpg");
    }

    #[tokio::test]
    async fn dynamic_detail_summary_has_more_is_truncated() {
        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["major"]["opus"]["summary"]["has_more"] =
            json!(true);
        let detail = detail_of(body).await.expect("detail");
        assert!(detail.truncated);
        assert!(!detail.nodes.is_empty(), "the partial body is still shown");
    }

    #[tokio::test]
    async fn dynamic_detail_missing_comment_type_is_none() {
        let mut body = detail_fixture();
        item_mut(&mut body)["basic"]
            .as_object_mut()
            .unwrap()
            .remove("comment_type");
        let detail = detail_of(body).await.expect("detail");
        assert!(detail.comment.is_none());
    }

    #[tokio::test]
    async fn dynamic_detail_comment_id_is_strict() {
        for (id, expected) in [
            (json!(null), None),
            (json!(""), None),
            (json!("0"), None),
            (json!("1.2万"), None),
            (json!(300_000_001u64), Some(300_000_001u64)),
        ] {
            let mut body = detail_fixture();
            item_mut(&mut body)["basic"]["comment_id_str"] = id;
            let detail = detail_of(body).await.expect("detail");
            assert_eq!(detail.comment.map(|c| c.oid), expected);
        }
    }

    #[tokio::test]
    async fn dynamic_detail_missing_dims_are_zero() {
        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["major"]["opus"]["pics"] =
            json!([{"url": "http://i0.hdslb.com/bfs/new_dyn/nodim.jpg"}]);
        let detail = detail_of(body).await.expect("detail");
        assert_eq!(
            detail.pics,
            vec![DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/nodim.jpg".into(),
                width: 0,
                height: 0,
            }]
        );
    }

    const DETAIL_FORWARD_FIXTURE: &str =
        include_str!("../tests/fixtures/dyn_detail_forward_item.json");

    /// Desensitized `detail` response of a forward of a video (2026-11-24).
    fn detail_forward_fixture() -> Value {
        let item: Value = serde_json::from_str(DETAIL_FORWARD_FIXTURE).expect("fixture json");
        json!({"code": 0, "message": "0", "ttl": 1, "data": {"item": item}})
    }

    fn detail_forward(detail: &DynDetail) -> &DynForward {
        detail.forward.as_ref().expect("forward detail")
    }

    #[tokio::test]
    async fn dynamic_detail_forward_parses_caption_orig_and_comment() {
        let detail = detail_of(detail_forward_fixture()).await.expect("forward");
        assert_eq!(detail.dyn_id, "1100000000000000101");
        assert_eq!(detail.author.name, "<UP>");
        assert_eq!(detail.author.pub_time, "2026年11月24日 12:31");
        assert_eq!(detail.nodes, vec![RichNode::Text("分享视频".into())]);
        assert!(detail.title.is_none());
        assert!(detail.pics.is_empty());
        assert!(!detail.truncated);
        assert_eq!(
            detail.stat,
            DynStat {
                like: 76,
                comment: 1,
                forward: 0,
                liked: false,
            }
        );
        assert_eq!(
            detail.comment,
            Some(ReplyTarget {
                oid: 1_100_000_000_000_000_101,
                kind: 17,
            })
        );
        match detail_forward(&detail) {
            DynForward::Orig {
                dyn_id,
                author,
                content,
            } => {
                assert_eq!(dyn_id, "1100000000000000102");
                assert_eq!(author.pub_action, "投稿了视频");
                match &content.body {
                    DynBody::Video(v) => {
                        assert_eq!(v.item.bvid, "BV1fwdtest01");
                        assert_eq!(v.item.title, "测试视频");
                    }
                    other => panic!("expected a video original, got {other:?}"),
                }
            }
            other => panic!("expected an original, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dynamic_detail_forward_with_deleted_orig_is_unavailable() {
        let mut body = detail_forward_fixture();
        item_mut(&mut body)["orig"] = json!({
            "id_str": "0",
            "type": "DYNAMIC_TYPE_NONE",
            "modules": {"module_dynamic": {
                "major": {"type": "MAJOR_TYPE_NONE", "none": {"tips": "源动态已被作者删除"}}
            }}
        });
        let detail = detail_of(body).await.expect("forward of deleted");
        assert!(
            matches!(detail_forward(&detail), DynForward::Unavailable { tip } if tip == "源动态已被作者删除"),
            "{:?}",
            detail.forward
        );
        assert_eq!(detail.comment.map(|c| c.kind), Some(17));
    }

    #[tokio::test]
    async fn dynamic_detail_forward_without_caption_is_ok() {
        let mut body = detail_forward_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["desc"] = Value::Null;
        let detail = detail_of(body).await.expect("bare forward");
        assert!(detail.nodes.is_empty());
        assert!(matches!(detail_forward(&detail), DynForward::Orig { .. }));
    }

    #[tokio::test]
    async fn dynamic_detail_forward_of_forward_is_unavailable() {
        let mut body = detail_forward_fixture();
        let item = item_mut(&mut body);
        item["orig"]["type"] = json!("DYNAMIC_TYPE_FORWARD");
        item["orig"]["modules"]["module_dynamic"]["major"] = Value::Null;
        let detail = detail_of(body).await.expect("forward of forward");
        assert!(
            matches!(detail_forward(&detail), DynForward::Unavailable { .. }),
            "{:?}",
            detail.forward
        );
    }

    #[tokio::test]
    async fn dynamic_detail_picture_post_has_no_forward() {
        let detail = detail_of(detail_fixture()).await.expect("detail");
        assert!(detail.forward.is_none());
    }

    #[tokio::test]
    async fn dynamic_detail_article_is_unsupported() {
        // New-style article: opus major under an article item type.
        let mut body = detail_fixture();
        item_mut(&mut body)["type"] = json!("DYNAMIC_TYPE_ARTICLE");
        let err = detail_of(body).await.expect_err("article item type");
        assert!(matches!(err, Error::Unsupported { .. }), "{err:?}");

        // Legacy article major under an otherwise allowed item type.
        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["major"] = json!({
            "type": "MAJOR_TYPE_ARTICLE",
            "article": {"title": "专栏", "summary": "摘要", "banner_urls": []}
        });
        let err = detail_of(body).await.expect_err("article major");
        assert!(matches!(err, Error::Unsupported { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn dynamic_detail_video_is_unsupported() {
        let mut body = detail_fixture();
        item_mut(&mut body)["type"] = json!("DYNAMIC_TYPE_AV");
        let err = detail_of(body).await.expect_err("video");
        assert!(matches!(err, Error::Unsupported { .. }), "{err:?}");
    }

    /// Allow-list: a major this page cannot show is unsupported even under
    /// an allowed item type.
    #[tokio::test]
    async fn dynamic_detail_unknown_major_is_unsupported() {
        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["major"] =
            json!({"type": "MAJOR_TYPE_LIVE_RCMD", "live_rcmd": {}});
        let err = detail_of(body).await.expect_err("live rcmd");
        assert!(matches!(err, Error::Unsupported { .. }), "{err:?}");
    }

    /// Deleted-looking post: allowed type, `MAJOR_TYPE_NONE`, no text.
    #[tokio::test]
    async fn dynamic_detail_none_major_without_text_is_unsupported() {
        let mut body = detail_fixture();
        item_mut(&mut body)["modules"]["module_dynamic"]["major"] =
            json!({"type": "MAJOR_TYPE_NONE", "none": {"tips": "内容已失效"}});
        let err = detail_of(body).await.expect_err("none major");
        assert!(matches!(err, Error::Unsupported { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn dynamic_detail_empty_post_is_unsupported() {
        let mut body = detail_fixture();
        let opus = &mut item_mut(&mut body)["modules"]["module_dynamic"]["major"]["opus"];
        opus["pics"] = json!([]);
        opus["summary"] = json!({"has_more": false, "rich_text_nodes": [], "text": ""});
        let err = detail_of(body).await.expect_err("empty");
        assert!(matches!(err, Error::Unsupported { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn dynamic_detail_not_found_code_is_unsupported() {
        let err = detail_of(json!({"code": 4101105, "message": "动态不存在", "data": null}))
            .await
            .expect_err("not found");
        assert!(
            matches!(
                err,
                Error::Unsupported {
                    op: "dynamic_detail"
                }
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn dynamic_detail_other_api_error_stays_api() {
        let err = detail_of(json!({"code": 4101106, "message": "其它错误", "data": null}))
            .await
            .expect_err("api error");
        assert!(matches!(err, Error::Api { code: 4101106, .. }), "{err:?}");
    }

    /// Some missing posts answer `code=0` with an empty-shell item.
    #[tokio::test]
    async fn dynamic_detail_empty_shell_is_unsupported() {
        for id in [json!("0"), json!(""), Value::Null] {
            let mut body = detail_fixture();
            item_mut(&mut body)["id_str"] = id;
            let err = detail_of(body).await.expect_err("empty shell");
            assert!(matches!(err, Error::Unsupported { .. }), "{err:?}");
        }

        let mut body = detail_fixture();
        item_mut(&mut body)
            .as_object_mut()
            .unwrap()
            .remove("id_str");
        let err = detail_of(body).await.expect_err("missing id_str");
        assert!(matches!(err, Error::Unsupported { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn dynamic_detail_missing_item_is_decode() {
        let err = detail_of(json!({"code": 0, "message": "0", "data": {}}))
            .await
            .expect_err("no item");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");

        for data in [json!({"item": null}), Value::Null] {
            let err = detail_of(json!({"code": 0, "message": "0", "data": data}))
                .await
                .expect_err("null item");
            assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        }
    }

    #[tokio::test]
    async fn dynamic_detail_minus_101_maps_to_not_logged_in() {
        let err = detail_of(json!({"code": -101, "message": "账号未登录", "data": {}}))
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[test]
    fn parse_topic_handles_valid_edge_and_invalid_values() {
        assert_eq!(parse_topic(&json!({})), None);
        assert_eq!(parse_topic(&json!({"topic": null})), None);
        assert_eq!(
            parse_topic(
                &json!({"topic": {"id": 123, "name": "   ", "jump_url": "https://m.bilibili.com/topic-detail?topic_id=123"}})
            ),
            None
        );
        assert_eq!(
            parse_topic(&json!({
                "topic": {
                    "id": 1280313,
                    "name": "  我的日常  ",
                    "jump_url": "//m.bilibili.com/topic-detail?topic_id=1280313&topic_name=%E6%88%91%E7%9A%84%E6%97%A5%E5%B8%B8"
                }
            })),
            Some(DynTopic {
                id: 1_280_313,
                name: "我的日常".into(),
                jump_url: "https://m.bilibili.com/topic-detail?topic_id=1280313&topic_name=%E6%88%91%E7%9A%84%E6%97%A5%E5%B8%B8".into(),
            })
        );
        assert_eq!(
            parse_topic(&json!({
                "topic": {
                    "id": "998877",
                    "name": "字符串ID",
                    "jump_url": "javascript:alert(1)"
                }
            })),
            Some(DynTopic {
                id: 998_877,
                name: "字符串ID".into(),
                jump_url: String::new(),
            })
        );
        assert_eq!(
            parse_topic(&json!({
                "topic": {
                    "id": -7,
                    "name": "负ID无链接"
                }
            })),
            Some(DynTopic {
                id: 0,
                name: "负ID无链接".into(),
                jump_url: String::new(),
            })
        );
    }

    #[tokio::test]
    async fn feed_forward_and_detail_parse_module_dynamic_topic() {
        let mut opus = opus_item("1");
        opus["modules"]["module_dynamic"]["topic"] = json!({
            "id": 42,
            "name": "顶层话题",
            "jump_url": "https://m.bilibili.com/topic-detail?topic_id=42"
        });
        let mut fwd = forward_item("2");
        fwd["modules"]["module_dynamic"]["topic"] = json!({
            "id": "100",
            "name": "转发外层话题",
            "jump_url": ""
        });
        let mut orig = opus_item("3");
        orig["modules"]["module_dynamic"]["topic"] = json!({
            "id": 200,
            "name": "原动态话题",
            "jump_url": "//m.bilibili.com/topic-detail?topic_id=200"
        });
        fwd["orig"] = orig;

        // Topic alone must not keep an empty plain-text post.
        let mut empty_word = word_item("4", json!({"text": "", "rich_text_nodes": []}), None);
        empty_word["modules"]["module_dynamic"]["topic"] = json!({
            "id": 300,
            "name": "仅话题的空动态",
            "jump_url": "https://m.bilibili.com/topic-detail?topic_id=300"
        });

        let page = feed_of(page_body(vec![opus, fwd, empty_word])).await;
        assert_eq!(page.entries.len(), 2, "topic-only empty post dropped");
        assert_eq!(
            page.entries[0].content.topic,
            Some(DynTopic {
                id: 42,
                name: "顶层话题".into(),
                jump_url: "https://m.bilibili.com/topic-detail?topic_id=42".into(),
            })
        );
        assert_eq!(
            page.entries[1].content.topic,
            Some(DynTopic {
                id: 100,
                name: "转发外层话题".into(),
                jump_url: String::new(),
            })
        );
        let DynForward::Orig { content, .. } = forward_of(&page.entries[1]) else {
            panic!("expected orig");
        };
        assert_eq!(
            content.topic,
            Some(DynTopic {
                id: 200,
                name: "原动态话题".into(),
                jump_url: "https://m.bilibili.com/topic-detail?topic_id=200".into(),
            })
        );

        let mut detail_body = detail_fixture();
        item_mut(&mut detail_body)["modules"]["module_dynamic"]["topic"] = json!({
            "id": 555,
            "name": "详情页话题",
            "jump_url": "https://m.bilibili.com/topic-detail?topic_id=555"
        });
        let detail = detail_of(detail_body).await.expect("detail");
        assert_eq!(
            detail.topic,
            Some(DynTopic {
                id: 555,
                name: "详情页话题".into(),
                jump_url: "https://m.bilibili.com/topic-detail?topic_id=555".into(),
            })
        );
    }

    #[test]
    fn rich_node_view_picture_parses_pics_and_keeps_gif_urls() {
        let with_pics = json!({
            "type": "RICH_TEXT_NODE_TYPE_VIEW_PICTURE",
            "text": "查看图片",
            "orig_text": "查看图片",
            "jump_url": "//www.bilibili.com/read/cv/",
            "pics": [
                {
                    "src": "http://i0.hdslb.com/bfs/new_dyn/anim.gif",
                    "width": 480,
                    "height": 270
                },
                {
                    "url": "//i0.hdslb.com/bfs/new_dyn/still.png",
                    "img_width": "1200",
                    "img_height": "800"
                }
            ]
        });
        assert_eq!(
            rich_node(&with_pics, "1"),
            Some(RichNode::Highlight {
                kind: RichKind::Other,
                text: "查看图片".into(),
                orig: "查看图片".into(),
                target: Some(RichTarget::Pictures(vec![
                    DynPic {
                        url: "https://i0.hdslb.com/bfs/new_dyn/anim.gif".into(),
                        width: 480,
                        height: 270,
                    },
                    DynPic {
                        url: "https://i0.hdslb.com/bfs/new_dyn/still.png".into(),
                        width: 1200,
                        height: 800,
                    },
                ])),
            })
        );

        let empty_pics = json!({
            "type": "RICH_TEXT_NODE_TYPE_VIEW_PICTURE",
            "text": "查看图片",
            "jump_url": "//www.bilibili.com/read/cv/",
            "pics": []
        });
        assert_eq!(
            rich_node(&empty_pics, "1"),
            Some(RichNode::Highlight {
                kind: RichKind::Other,
                text: "查看图片".into(),
                orig: "查看图片".into(),
                target: None,
            })
        );
    }

    /// Needs a logged-in session in the keyring. Opens the first openable
    /// picture / text dynamic of the feed. Prints counts only.
    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn dynamic_detail_live() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        let session = crate::store::SessionStore::load()
            .await
            .expect("keyring")
            .expect("logged-in session in keyring");
        client.load_session(&session);
        let mut offset: Option<String> = None;
        let mut target = None;
        for _ in 0..5 {
            let page = client
                .feed_all(DynFeedType::All, offset.as_deref())
                .await
                .expect("feed");
            target = page.entries.iter().find_map(|e| match e.content.body {
                DynBody::Text | DynBody::Pics(_) if !e.content.article => Some(e.dyn_id.clone()),
                _ => None,
            });
            if target.is_some() || !page.has_more {
                break;
            }
            offset = page.next_offset;
        }
        let dyn_id = target.expect("a picture / text dynamic in the first pages");
        let detail = client.dynamic_detail(&dyn_id).await.expect("detail");
        eprintln!(
            "nodes={} pics={} truncated={} comment_kind={:?}",
            detail.nodes.len(),
            detail.pics.len(),
            detail.truncated,
            detail.comment.map(|c| c.kind)
        );
        assert!(detail.comment.is_some());
        assert!(!detail.nodes.is_empty() || !detail.pics.is_empty());
    }
}
