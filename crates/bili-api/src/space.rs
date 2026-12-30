//! Space tab counts (`x/space/navnum`), uploads (`x/space/wbi/arc/search`), the space-owner
//! profile (`x/web-interface/card`), the viewer's relation to a user
//! (`x/relation`), the followings list (`x/relation/followings`), the
//! fans list (`x/relation/fans`), the follow-group list (`x/relation/tags`)
//! and members (`x/relation/tag`), and the follow/unfollow write
//! (`x/relation/modify`).
//!
//! The arc-search endpoint risk-controls non-browser clients hard: besides
//! the WBI signature it expects the `dm_img_*` fingerprint params and
//! web-shaped extras (`platform=web`, `web_location`, `order_avoided=true`),
//! plus a space.bilibili.com Referer. Anonymous non-browser requests are
//! blocked with HTTP 412 / -352 / -799 (task 10-25-dynamics research), so
//! callers must be logged in in practice.
//!
//! Unlike search, this endpoint reports a trustworthy total (`page.count`),
//! so pagination ends by count math; the echoed `page.pn` clamp check is a
//! defensive fallback only.
//!
//! `card` works anonymously; `relation` requires a session; the
//! `relation/modify` write carries the csrf token (`bili_jct`) inside the
//! form body and succeeds with an envelope that has no `data` field.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::feed::{FeedItem, https_cover};

/// Items per request. The web frontend and PiliPlus use 30; the server cap
/// is ~50 (Mineral). The echoed `page.ps` is unreliable, so callers must do
/// pagination math against this request-side constant.
pub const SPACE_ARC_PS: u32 = 30;

/// Items per followings / fans request. PiliPlus sends 20; callers must
/// paginate against this request-side constant (do not probe past `total`).
pub const FOLLOWINGS_PS: u32 = 20;

/// Sort order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceArcOrder {
    /// Newest uploads (web default).
    Pubdate,
    /// Most played.
    Click,
    /// Most stowed (favorited).
    Stow,
}

impl SpaceArcOrder {
    fn as_str(self) -> &'static str {
        match self {
            SpaceArcOrder::Pubdate => "pubdate",
            SpaceArcOrder::Click => "click",
            SpaceArcOrder::Stow => "stow",
        }
    }
}

/// One upload entry, with the endpoint's fields parsed for the feed grid.
#[derive(Debug, Clone)]
pub struct SpaceArcItem {
    pub bvid: String,
    pub title: String,
    /// `https` cover URL without a size suffix; see [`crate::cover_url`].
    pub cover: String,
    /// Play count. Numeric on this endpoint (string on search), parsed
    /// both ways because sibling endpoints have drifted before.
    pub play: u64,
    /// Danmaku count (`video_review`); `None` when the entry omits it.
    pub danmaku: Option<u64>,
    /// Like count; the documented `vlist` shape has no `like`, so this is
    /// normally `None` (parsed only if a response ever carries it).
    pub like: Option<u64>,
    /// Upload time, unix seconds.
    pub created: i64,
    /// Video length in seconds, parsed from the `length` text.
    pub duration: u32,
}

impl SpaceArcItem {
    /// Convert for the feed grid. `cid` is 0 (the vod pipeline resolves the
    /// real one from view). Owner fields come from the page, not the entry:
    /// collab uploads carry a different `author`/`mid` than the space owner.
    pub fn into_feed_item(self, owner_name: &str, owner_mid: i64) -> FeedItem {
        FeedItem {
            bvid: self.bvid,
            cid: 0,
            title: self.title,
            owner_name: owner_name.to_owned(),
            owner_mid,
            cover: self.cover,
            duration: self.duration,
            view: self.play,
            danmaku: self.danmaku,
            like: self.like,
            pubdate: self.created,
            rank: None,
            dislike: None,
        }
    }
}

/// One page of uploads plus the paging fields end detection needs.
#[derive(Debug, Clone)]
pub struct SpaceArcPage {
    pub items: Vec<SpaceArcItem>,
    /// Page number echoed by the server (`data.page.pn`). A mismatch with
    /// the requested page means the request was clamped back.
    pub page: u32,
    /// Total upload count (`data.page.count`). With `tid`/`special_type`
    /// filters this is the filtered count; this API never filters.
    pub count: u64,
}

impl SpaceArcPage {
    /// True when the server pulled `req_page` back to an earlier page.
    /// A missing/zero echo (never observed) counts as not clamped.
    pub fn clamped(&self, req_page: u32) -> bool {
        self.page != 0 && self.page != req_page
    }
}

// Static `dm_img_*` fingerprint values. Risk control checks presence, not
// content: yt-dlp sends random base64 strings, Mineral a fixed set, and both
// work in production (task 10-25-dynamics research). `dm_img_inter` mirrors
// the compact JSON of the web frontend's bili-user-fingerprint.js; the
// screen-metric arrays accept zeros (PiliPlus ships the same shape).
pub(crate) const DM_IMG_LIST: &str = "[]";
pub(crate) const DM_IMG_STR: &str = "V2ViR0w=";
pub(crate) const DM_COVER_IMG_STR: &str = "V2ViR0w=";
pub(crate) const DM_IMG_INTER: &str = r#"{"ds":[],"wh":[0,0,0],"of":[0,0,0]}"#;

#[derive(Deserialize, Default)]
struct SpaceArcDataRaw {
    #[serde(default)]
    list: ListRaw,
    #[serde(default)]
    page: PageRaw,
}

#[derive(Deserialize, Default)]
struct ListRaw {
    #[serde(default)]
    vlist: Vec<Value>,
}

#[derive(Deserialize, Default)]
struct PageRaw {
    #[serde(default)]
    pn: Value,
    #[serde(default)]
    count: Value,
}

impl Client {
    /// Fetch one page of a user's upload list (1-based `page`). Practically
    /// requires a logged-in session: anonymous non-browser requests are
    /// risk-controlled (412 / -352 / -799).
    pub async fn space_arc_list(
        &self,
        mid: i64,
        page: u32,
        order: SpaceArcOrder,
    ) -> Result<SpaceArcPage> {
        let url = format!("{}/x/space/wbi/arc/search", self.config().api_base);
        // Web requests carry the space page as Referer (both `/{mid}` and
        // longer suffixes are accepted in the wild); the default www
        // Referer was never verified against this endpoint.
        let referer = format!("https://space.bilibili.com/{mid}");
        let params = [
            ("mid", mid.to_string()),
            ("pn", page.to_string()),
            ("ps", SPACE_ARC_PS.to_string()),
            ("order", order.as_str().to_owned()),
            ("platform", "web".to_owned()),
            ("web_location", "333.1387".to_owned()),
            ("order_avoided", "true".to_owned()),
            ("dm_img_list", DM_IMG_LIST.to_owned()),
            ("dm_img_str", DM_IMG_STR.to_owned()),
            ("dm_cover_img_str", DM_COVER_IMG_STR.to_owned()),
            ("dm_img_inter", DM_IMG_INTER.to_owned()),
        ];
        let data: SpaceArcDataRaw = self.get_signed_with(&url, &params, Some(&referer)).await?;
        let mut items = Vec::with_capacity(data.list.vlist.len());
        let mut dropped = 0u32;
        for value in &data.list.vlist {
            match item_from_value(value) {
                Some(item) => items.push(item),
                None => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = "space_arc_list",
                dropped,
                "dropped malformed upload entries"
            );
        }
        let resp_page = page_u32(&data.page.pn);
        let count = value_u64(&data.page.count);
        tracing::debug!(
            target: "bili_api",
            op = "space_arc_list",
            page = resp_page,
            count,
            n = items.len(),
            "space arc"
        );
        Ok(SpaceArcPage {
            items,
            page: resp_page,
            count,
        })
    }
}

/// Tab counts from the space navigation bar. Master counts can include
/// private content and only apply when viewing one's own space.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpaceNavNum {
    pub video: u64,
    pub article: u64,
    pub season_num: u64,
    pub channel_master: u64,
    pub channel_guest: u64,
    pub favourite_master: u64,
    pub favourite_guest: u64,
    pub bangumi: u64,
    pub cinema: u64,
}

impl SpaceNavNum {
    pub fn seasons_count(&self, is_own: bool) -> u64 {
        self.season_num.saturating_add(if is_own {
            self.channel_master
        } else {
            self.channel_guest
        })
    }

    pub fn fav_count(&self, is_own: bool) -> u64 {
        if is_own {
            self.favourite_master
        } else {
            self.favourite_guest
        }
    }
}

/// Verification category from `card.Official` / `card.official_verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfficialKind {
    Personal,
    Organization,
}

/// Verified account badge and description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfficialInfo {
    pub kind: OfficialKind,
    pub text: String,
}

/// Space-owner profile card (`x/web-interface/card`, anonymous usable).
#[derive(Clone)]
pub struct SpaceCard {
    pub mid: i64,
    pub name: String,
    /// `https` avatar URL without a size suffix; see [`crate::cover_url`].
    pub face: String,
    /// `https` space banner URL without a size suffix (`data.space.l_img` /
    /// `s_img`), or empty when absent.
    pub banner: String,
    pub sign: String,
    /// Account level (`0..=6`), 0 when missing.
    pub level: u8,
    pub is_senior_member: bool,
    pub official: Option<OfficialInfo>,
    /// Active VIP badge text (e.g. "年度大会员"), or `None` when inactive.
    pub vip_label: Option<String>,
    pub follower: u64,
    pub archive_count: u64,
    pub like_num: u64,
}

impl std::fmt::Debug for SpaceCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpaceCard")
            .field("mid", &self.mid)
            .field("level", &self.level)
            .finish_non_exhaustive()
    }
}

/// The viewer's relation to a user (`GET /x/relation`, login required).
/// `attribute`: 0 none / 2 following / 6 mutual / 128 blocked; unknown
/// values are carried through unchanged. `special`: 1 = special follow.
/// `tags`: the follow groups `fid` is in (`data.tag`; includes
/// [`crate::FOLLOW_TAG_SPECIAL`]); empty when only in the default group
/// (`null`) or not followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationState {
    pub attribute: i64,
    pub special: i64,
    pub tags: Vec<i64>,
}

/// Follow / unfollow action for [`Client::relation_modify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowAct {
    Follow,
    Unfollow,
}

impl FollowAct {
    fn as_act(self) -> &'static str {
        match self {
            FollowAct::Follow => "1",
            FollowAct::Unfollow => "2",
        }
    }
}

#[derive(Deserialize, Default)]
struct CardDataRaw {
    #[serde(default)]
    card: Value,
    #[serde(default)]
    space: Value,
    #[serde(default)]
    follower: Value,
    #[serde(default)]
    archive_count: Value,
    #[serde(default)]
    like_num: Value,
}

#[derive(Deserialize, Default)]
struct RelationRaw {
    #[serde(default)]
    attribute: Value,
    #[serde(default)]
    special: Value,
    #[serde(default)]
    tag: Value,
}

impl Client {
    /// Fetch the space tab counts in a single unsigned request.
    pub async fn space_navnum(&self, mid: i64) -> Result<SpaceNavNum> {
        if mid <= 0 {
            return Err(Error::decode("space_navnum", "missing mid"));
        }
        let url = format!("{}/x/space/navnum", self.config().api_base);
        let referer = format!("https://space.bilibili.com/{mid}");
        let params = [("mid", mid.to_string())];
        let data: Value = self.get_json_with(&url, &params, Some(&referer)).await?;
        let counts = SpaceNavNum {
            video: u64_field(&data, "video"),
            article: u64_field(&data, "article"),
            season_num: u64_field(&data, "season_num"),
            channel_master: u64_field(&data["channel"], "master"),
            channel_guest: u64_field(&data["channel"], "guest"),
            favourite_master: u64_field(&data["favourite"], "master"),
            favourite_guest: u64_field(&data["favourite"], "guest"),
            bangumi: u64_field(&data, "bangumi"),
            cinema: u64_field(&data, "cinema"),
        };
        tracing::debug!(
            target: "bili_api",
            op = "space_navnum",
            mid,
            video = counts.video,
            article = counts.article,
            season_num = counts.season_num,
            bangumi = counts.bangumi,
            cinema = counts.cinema,
            "space tab counts"
        );
        Ok(counts)
    }

    /// Space-owner profile: name, avatar, banner (`photo=true`), signature,
    /// level, official verification, active VIP label, follower and upload
    /// counts in one request. Works anonymously (`mid=0` is `-400`).
    pub async fn card(&self, mid: i64) -> Result<SpaceCard> {
        let url = format!("{}/x/web-interface/card", self.config().api_base);
        let params = [("mid", mid.to_string()), ("photo", "true".to_owned())];
        let data: CardDataRaw = self.get_json(&url, &params).await?;
        let card = SpaceCard {
            mid: i64_field(&data.card, "mid"),
            name: str_field(&data.card, "name").to_owned(),
            face: https_cover(str_field(&data.card, "face")),
            banner: parse_space_banner(&data.space),
            sign: str_field(&data.card, "sign").to_owned(),
            level: parse_card_level(&data.card),
            is_senior_member: badge_code(&data.card["is_senior_member"]) == Some(1),
            official: parse_official(&data.card),
            vip_label: parse_vip_label(&data.card),
            follower: value_u64(&data.follower),
            archive_count: value_u64(&data.archive_count),
            like_num: value_u64(&data.like_num),
        };
        tracing::debug!(
            target: "bili_api",
            op = "card",
            mid = card.mid,
            follower = card.follower,
            "space card"
        );
        Ok(card)
    }

    /// Fetch a space owner's high-resolution top banner (`GET /x/space/wbi/acc/info`).
    /// Prefers `top_photo_v2.l_200h_img` (up to 3840x400), falling back to
    /// `top_photo_v2.l_img` and `top_photo`.
    pub async fn space_top_photo(&self, mid: i64) -> Result<Option<String>> {
        if mid <= 0 {
            return Err(Error::decode("space_top_photo", "missing mid"));
        }
        let url = format!("{}/x/space/wbi/acc/info", self.config().api_base);
        let referer = format!("https://space.bilibili.com/{mid}");
        let params = [
            ("mid", mid.to_string()),
            ("platform", "web".to_owned()),
            ("web_location", "1550101".to_owned()),
            ("dm_img_list", DM_IMG_LIST.to_owned()),
            ("dm_img_str", DM_IMG_STR.to_owned()),
            ("dm_cover_img_str", DM_COVER_IMG_STR.to_owned()),
            ("dm_img_inter", DM_IMG_INTER.to_owned()),
        ];
        let data: Value = self.get_signed_with(&url, &params, Some(&referer)).await?;
        let banner = parse_acc_top_photo(&data);
        tracing::debug!(
            target: "bili_api",
            op = "space_top_photo",
            mid,
            has_banner = banner.is_some(),
            "space top photo"
        );
        Ok(banner)
    }

    /// The viewer's relation to `fid` (following state). Login is enforced
    /// server-side; anonymous calls map to [`crate::Error::NotLoggedIn`].
    pub async fn relation(&self, fid: i64) -> Result<RelationState> {
        let url = format!("{}/x/relation", self.config().api_base);
        let params = [("fid", fid.to_string())];
        let data: RelationRaw = self.get_json(&url, &params).await?;
        let state = RelationState {
            attribute: value_i64(&data.attribute),
            special: value_i64(&data.special),
            tags: tag_ids(&data.tag),
        };
        tracing::debug!(
            target: "bili_api",
            op = "relation",
            fid,
            attribute = state.attribute,
            tags = state.tags.len(),
            "relation"
        );
        Ok(state)
    }

    /// Follow (`Follow`) or unfollow (`Unfollow`) `fid`. The csrf token is
    /// read from the session cookie jar (`bili_jct`); without it the request
    /// is not sent at all ([`crate::Error::NotLoggedIn`]). The space-domain
    /// `Origin` / `Referer` and the web-shaped extra form fields mirror what
    /// the web frontend sends (gaia anti-fraud surface). `22014` ("already
    /// following") is treated as idempotent success on `Follow`.
    pub async fn relation_modify(&self, fid: i64, act: FollowAct) -> Result<()> {
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/relation/modify", self.config().api_base);
        let referer = format!("https://space.bilibili.com/{fid}/dynamic");
        let form = [
            ("fid", fid.to_string()),
            ("act", act.as_act().to_owned()),
            ("re_src", "11".to_owned()),
            ("csrf", csrf),
            ("gaia_source", "web_main".to_owned()),
            ("spmid", "333.1387".to_owned()),
        ];
        match self
            .post_form_with(
                "relation_modify",
                &url,
                &form,
                Some(&referer),
                Some("https://space.bilibili.com"),
            )
            .await
        {
            Err(Error::Api { code: 22014, .. }) if act == FollowAct::Follow => {
                tracing::debug!(
                    target: "bili_api",
                    op = "relation_modify",
                    fid,
                    "already following; treated as success"
                );
                Ok(())
            }
            other => other,
        }
    }

    /// One page of the logged-in user's followings (`GET /x/relation/followings`).
    /// Login is enforced server-side; anonymous calls map to
    /// [`crate::Error::NotLoggedIn`]. Callers must not request past `total`
    /// (`pn * ps >= total`); an empty `list` is also the end.
    pub async fn followings(&self, vmid: i64, page: u32) -> Result<FollowingsPage> {
        let url = format!("{}/x/relation/followings", self.config().api_base);
        let params = [
            ("vmid", vmid.to_string()),
            ("pn", page.to_string()),
            ("ps", FOLLOWINGS_PS.to_string()),
            ("order", "desc".to_owned()),
        ];
        let data: FollowingsDataRaw = self.get_json(&url, &params).await?;
        let rows = match data.list {
            Value::Array(rows) => rows,
            _ => Vec::new(),
        };
        let page_data = followings_from_rows(&rows, value_i64(&data.total), "followings", true);
        tracing::debug!(
            target: "bili_api",
            op = "followings",
            page,
            total = page_data.total,
            n = page_data.users.len(),
            "followings"
        );
        Ok(page_data)
    }

    /// One page of the logged-in user's fans (`GET /x/relation/fans`).
    /// Login is enforced server-side; anonymous calls map to
    /// [`crate::Error::NotLoggedIn`]. Callers must not request past `total`
    /// (`pn * ps >= total`); an empty `list` is also the end. The wiki
    /// spelling `/x/relation/followers` is not this endpoint.
    pub async fn fans(&self, vmid: i64, page: u32) -> Result<FollowingsPage> {
        let url = format!("{}/x/relation/fans", self.config().api_base);
        let params = [
            ("vmid", vmid.to_string()),
            ("pn", page.to_string()),
            ("ps", FOLLOWINGS_PS.to_string()),
            ("order", "desc".to_owned()),
        ];
        let data: FollowingsDataRaw = self.get_json(&url, &params).await?;
        let rows = match data.list {
            Value::Array(rows) => rows,
            _ => Vec::new(),
        };
        let page_data = followings_from_rows(&rows, value_i64(&data.total), "fans", false);
        tracing::debug!(
            target: "bili_api",
            op = "fans",
            page,
            total = page_data.total,
            n = page_data.users.len(),
            "fans"
        );
        Ok(page_data)
    }

    /// Follow groups of the logged-in account (`GET /x/relation/tags`).
    /// Login is enforced server-side. The client does not synthesize "all"
    /// or "special follow"; callers prepend "全部" in the UI.
    pub async fn follow_tags(&self) -> Result<Vec<FollowTag>> {
        let url = format!("{}/x/relation/tags", self.config().api_base);
        let data: Value = self.get_json(&url, &[]).await?;
        let rows = match data {
            Value::Array(rows) => rows,
            _ => Vec::new(),
        };
        let mut tags = Vec::with_capacity(rows.len());
        let mut dropped = 0u32;
        for value in &rows {
            match follow_tag_from_value(value) {
                Some(tag) => tags.push(tag),
                None => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = "follow_tags",
                dropped,
                "dropped malformed follow tags"
            );
        }
        tracing::debug!(
            target: "bili_api",
            op = "follow_tags",
            n = tags.len(),
            "follow tags"
        );
        Ok(tags)
    }

    /// One page of followings in a group (`GET /x/relation/tag`). Login is
    /// enforced server-side. Callers must not request past `total` when the
    /// response carries one; an empty `list` is also the end. `mid` is the
    /// account being listed (PiliPlus sends it; typically the viewer).
    pub async fn followings_in_tag(
        &self,
        mid: i64,
        tagid: i64,
        page: u32,
    ) -> Result<FollowingsPage> {
        let url = format!("{}/x/relation/tag", self.config().api_base);
        let params = [
            ("mid", mid.to_string()),
            ("tagid", tagid.to_string()),
            ("pn", page.to_string()),
            ("ps", FOLLOWINGS_PS.to_string()),
        ];
        let data: Value = self.get_json(&url, &params).await?;
        let page_data = followings_page_from_data(data, "followings_in_tag", page);
        tracing::debug!(
            target: "bili_api",
            op = "followings_in_tag",
            page,
            total = page_data.total,
            n = page_data.users.len(),
            "followings in tag"
        );
        Ok(page_data)
    }
}

/// One followed user on a [`FollowingsPage`].
#[derive(Debug, Clone)]
pub struct FollowUser {
    pub mid: i64,
    pub uname: String,
    /// `https` avatar URL without a size suffix; see [`crate::cover_url`].
    pub face: String,
    pub sign: String,
    /// Follow groups the user is in (`tag`, includes
    /// [`crate::FOLLOW_TAG_SPECIAL`]); `Some(empty)` = default group only.
    /// `None` when the endpoint does not report groups (the group-members
    /// and fans endpoints).
    pub tags: Option<Vec<i64>>,
    /// Special follow (`special == 1`); always false where `tags` is `None`.
    pub special: bool,
}

/// One follow group from [`Client::follow_tags`]. `id` is the server
/// `tagid` (0 is the default group; negative ids such as special-follow
/// are passed through when the server sends them).
#[derive(Debug, Clone)]
pub struct FollowTag {
    pub id: i64,
    pub name: String,
    pub count: i64,
}

/// One page of followings plus the total the caller uses to stop paging.
#[derive(Debug, Clone)]
pub struct FollowingsPage {
    pub users: Vec<FollowUser>,
    /// Total following count (`data.total`, or `data.count` on the tag
    /// endpoint). With no group filter this is the unfiltered total.
    /// `i64::MAX` means the response had no total (bare array); callers
    /// stop on an empty list.
    pub total: i64,
}

#[derive(Deserialize, Default)]
pub(crate) struct FollowingsDataRaw {
    #[serde(default)]
    pub(crate) list: Value,
    #[serde(default)]
    pub(crate) total: Value,
}

/// `with_tags`: the endpoint reports `tag` / `special` per row (followings
/// and followings search); otherwise both are left unknown.
fn follow_user_from_value(v: &Value, with_tags: bool) -> Option<FollowUser> {
    let mid = i64_field(v, "mid");
    if mid == 0 {
        return None;
    }
    let (tags, special) = if with_tags {
        let tags = v.get("tag").map(tag_ids);
        (tags, i64_field(v, "special") == 1)
    } else {
        (None, false)
    };
    Some(FollowUser {
        mid,
        uname: str_field(v, "uname").to_owned(),
        face: https_cover(str_field(v, "face")),
        sign: str_field(v, "sign").to_owned(),
        tags,
        special,
    })
}

/// `tag` field: an id array (numbers or numeric strings); `null` or any
/// other shape is the default group (empty). Zero / unparseable ids drop.
pub(crate) fn tag_ids(v: &Value) -> Vec<i64> {
    match v {
        Value::Array(ids) => ids
            .iter()
            .filter_map(|id| match id {
                Value::Number(n) => n.as_i64(),
                Value::String(s) => s.trim().parse().ok(),
                _ => None,
            })
            .filter(|&id| id != 0)
            .collect(),
        _ => Vec::new(),
    }
}

fn follow_tag_from_value(v: &Value) -> Option<FollowTag> {
    let name = str_field(v, "name").to_owned();
    let id_val = v.get("tagid").or_else(|| v.get("id"));
    let has_id = match id_val {
        Some(Value::Number(_)) => true,
        Some(Value::String(s)) => s.trim().parse::<i64>().is_ok(),
        _ => false,
    };
    if name.is_empty() && !has_id {
        return None;
    }
    Some(FollowTag {
        id: id_val.map(value_i64).unwrap_or(0),
        name,
        count: i64_field(v, "count"),
    })
}

pub(crate) fn followings_from_rows(
    rows: &[Value],
    total: i64,
    op: &'static str,
    with_tags: bool,
) -> FollowingsPage {
    let mut users = Vec::with_capacity(rows.len());
    let mut dropped = 0u32;
    for value in rows {
        match follow_user_from_value(value, with_tags) {
            Some(user) => users.push(user),
            None => dropped += 1,
        }
    }
    if dropped > 0 {
        tracing::debug!(
            target: "bili_api",
            op,
            dropped,
            "dropped malformed followings entries"
        );
    }
    FollowingsPage { users, total }
}

/// Tag-endpoint `data` is a user array (PiliPlus); some envelopes wrap
/// `{list, total|count}` like followings. A missing total on a full page
/// is `i64::MAX` so callers keep paging until an empty list. A short page
/// infers total from the **raw** row count (not the post-drop user count)
/// so a full page with a few bad rows still continues, and callers do not
/// probe past a genuinely short last page.
fn followings_page_from_data(data: Value, op: &'static str, page: u32) -> FollowingsPage {
    match data {
        Value::Array(rows) => {
            let total = inferred_tag_total(rows.len(), page, None);
            followings_from_rows(&rows, total, op, false)
        }
        other => {
            let rows = match other.get("list") {
                Some(Value::Array(rows)) => rows.as_slice(),
                _ => &[],
            };
            let given = other
                .get("total")
                .or_else(|| other.get("count"))
                .map(value_i64);
            let total = inferred_tag_total(rows.len(), page, given);
            followings_from_rows(rows, total, op, false)
        }
    }
}

fn inferred_tag_total(raw_n: usize, page: u32, given: Option<i64>) -> i64 {
    if let Some(total) = given {
        return total;
    }
    let n = u32::try_from(raw_n).unwrap_or(u32::MAX);
    if n == 0 {
        0
    } else if n < FOLLOWINGS_PS {
        i64::from(page.saturating_sub(1))
            .saturating_mul(i64::from(FOLLOWINGS_PS))
            .saturating_add(i64::from(n))
    } else {
        i64::MAX
    }
}

fn parse_space_banner(space: &Value) -> String {
    let raw = ["l_img", "s_img"]
        .into_iter()
        .map(|k| str_field(space, k).trim())
        .find(|s| !s.is_empty())
        .unwrap_or("");
    https_cover(raw)
}

fn parse_acc_top_photo(data: &Value) -> Option<String> {
    let v2 = data.get("top_photo_v2");
    [
        v2.and_then(|v| v.get("l_200h_img")).and_then(Value::as_str),
        v2.and_then(|v| v.get("l_img")).and_then(Value::as_str),
        data.get("top_photo").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .find_map(normalize_space_image)
}

fn normalize_space_image(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    if trimmed.starts_with("https://") {
        return Some(trimmed.to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        return Some(format!("https://{rest}"));
    }
    if trimmed.starts_with("//") {
        return Some(format!("https:{trimmed}"));
    }
    if trimmed.contains("://") {
        return None;
    }
    Some(format!(
        "https://i0.hdslb.com/{}",
        trimmed.trim_start_matches('/')
    ))
}

/// Badge flags must be exact integers. Missing or malformed values must
/// never imply personal verification (0) or senior membership (1).
pub(crate) fn badge_code(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn parse_card_level(card: &Value) -> u8 {
    let level = card
        .get("level_info")
        .map(|l| i64_field(l, "current_level"))
        .unwrap_or(0);
    level.clamp(0, 6) as u8
}

fn parse_official(card: &Value) -> Option<OfficialInfo> {
    let official = card.get("Official").or_else(|| card.get("official"));
    let verify = card.get("official_verify");
    let kind_code = official
        .and_then(|o| o.get("type"))
        .and_then(badge_code)
        .or_else(|| verify.and_then(|v| badge_code(&v["type"])));
    let kind = match kind_code {
        Some(0) => OfficialKind::Personal,
        Some(1) => OfficialKind::Organization,
        _ => return None,
    };
    let text = [
        official.map(|o| str_field(o, "title")),
        official.map(|o| str_field(o, "desc")),
        verify.map(|v| str_field(v, "desc")),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|s| !s.is_empty())?
    .to_owned();
    Some(OfficialInfo { kind, text })
}

fn parse_vip_label(card: &Value) -> Option<String> {
    let vip = card.get("vip").filter(|v| v.is_object())?;
    let active = i64_field(vip, "status") == 1 || i64_field(vip, "vipStatus") == 1;
    if !active {
        return None;
    }
    let text = vip
        .get("label")
        .map(|l| str_field(l, "text").trim())
        .filter(|s| !s.is_empty());
    if let Some(text) = text {
        return Some(text.to_owned());
    }
    let kind = vip
        .get("type")
        .or_else(|| vip.get("vipType"))
        .map(value_i64)
        .unwrap_or(0);
    Some(if kind == 2 {
        "年度大会员".to_owned()
    } else {
        "大会员".to_owned()
    })
}

fn item_from_value(v: &Value) -> Option<SpaceArcItem> {
    let bvid = str_field(v, "bvid");
    if bvid.is_empty() {
        return None;
    }
    Some(SpaceArcItem {
        bvid: bvid.to_owned(),
        // No `<em>` highlight tags on this endpoint, unlike search.
        title: str_field(v, "title").to_owned(),
        cover: https_cover(str_field(v, "pic")),
        play: u64_field(v, "play"),
        danmaku: opt_u64_field(v, "video_review"),
        like: opt_u64_field(v, "like"),
        created: i64_field(v, "created"),
        duration: parse_length_secs(str_field(v, "length")),
    })
}

pub(crate) fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Numbers on this endpoint; strings accepted defensively (field types have
/// drifted on sibling endpoints, e.g. pilipro#31).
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
    v.get(key).map(value_u64).unwrap_or(0)
}

/// `None` when the key is absent or null (the card omits the item).
pub(crate) fn opt_u64_field(v: &Value, key: &str) -> Option<u64> {
    match v.get(key) {
        None | Some(Value::Null) => None,
        Some(other) => Some(value_u64(other)),
    }
}

/// Number, or a numeric string (万/亿 shorthand accepted like search's
/// counts); anything else is 0.
pub(crate) fn value_u64(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => parse_count(s),
        _ => 0,
    }
}

pub(crate) fn page_u32(v: &Value) -> u32 {
    match v {
        Value::Number(n) => u32::try_from(n.as_u64().unwrap_or(0)).unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Bare `Value` → i64, number or numeric string (card/relation fields have
/// int/String drift like the arc list); anything else is 0.
pub(crate) fn value_i64(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Plain digits or a 万/亿 shorthand (the string form search uses); anything
/// else is 0.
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

/// `"22:11"` / `"1:02:03"` (also full-width `：`) → seconds via
/// Σ segment×60^i, so any colon count works (PiliPlus parses the same way;
/// >1h lengths exist). Unparseable input is 0.
fn parse_length_secs(raw: &str) -> u32 {
    let normalized = raw.replace('：', ":");
    let Some(parts) = normalized
        .split(':')
        .map(|p| p.trim().parse::<u32>().ok())
        .collect::<Option<Vec<_>>>()
    else {
        return 0;
    };
    let mut secs = 0u32;
    for part in parts {
        secs = secs.saturating_mul(60).saturating_add(part);
    }
    secs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn entry(bvid: &str, title: &str) -> serde_json::Value {
        json!({
            "bvid": bvid,
            "aid": 12345,
            "title": title,
            "pic": "http://i2.hdslb.com/bfs/archive/abc.jpg",
            "play": 89478,
            "created": 1778211000,
            "length": "22:11",
            "comment": 12,
            "video_review": 174,
            "author": "测试UP主",
            "mid": 42,
            "typeid": 21
        })
    }

    fn arc_body(echo_pn: u32, count: u64, vlist: Vec<serde_json::Value>) -> serde_json::Value {
        json!({
            "code": 0,
            "message": "0",
            "data": {
                "list": {"vlist": vlist},
                "page": {"pn": echo_pn, "ps": 30, "count": count}
            }
        })
    }

    #[test]
    fn arc_optional_counts() {
        let it = item_from_value(&entry("BV1a", "t")).expect("item");
        assert_eq!(it.danmaku, Some(174));
        assert_eq!(it.like, None, "documented vlist has no like");
        let mut v = entry("BV1b", "t");
        v["video_review"] = json!("2.3万");
        v["like"] = json!(5);
        let it = item_from_value(&v).expect("item");
        assert_eq!(it.danmaku, Some(23_000));
        assert_eq!(it.like, Some(5));
        v.as_object_mut().unwrap().remove("video_review");
        let feed = item_from_value(&v).expect("item").into_feed_item("UP", 42);
        assert_eq!(feed.danmaku, None);
        assert_eq!(feed.like, Some(5));
    }

    #[test]
    fn parse_length_any_colon_count_and_full_width() {
        assert_eq!(parse_length_secs("22:11"), 1331);
        assert_eq!(parse_length_secs("1:02:03"), 3723);
        assert_eq!(parse_length_secs("1：02：03"), 3723);
        assert_eq!(parse_length_secs("12"), 12);
        assert_eq!(parse_length_secs(""), 0);
        assert_eq!(parse_length_secs("ab:cd"), 0);
    }

    #[test]
    fn parse_count_plain_wan_and_yi() {
        assert_eq!(parse_count("89478"), 89_478);
        assert_eq!(parse_count("8.9万"), 89_000);
        assert_eq!(parse_count("--"), 0);
    }

    #[test]
    fn clamped_flags_echo_mismatch() {
        let p = SpaceArcPage {
            items: Vec::new(),
            page: 3,
            count: 61,
        };
        assert!(p.clamped(5));
        assert!(!p.clamped(3));
        let missing = SpaceArcPage {
            items: Vec::new(),
            page: 0,
            count: 61,
        };
        assert!(!missing.clamped(5));
    }

    #[tokio::test]
    async fn space_arc_list_parses_page_and_sends_web_params() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/space/wbi/arc/search"))
            .and(query_param("mid", "42"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "30"))
            .and(query_param("order", "click"))
            .and(query_param("platform", "web"))
            .and(query_param("web_location", "333.1387"))
            .and(query_param("order_avoided", "true"))
            .and(query_param("dm_img_list", "[]"))
            .and(query_param("dm_img_str", DM_IMG_STR))
            .and(query_param("dm_cover_img_str", DM_COVER_IMG_STR))
            .and(query_param("dm_img_inter", DM_IMG_INTER))
            .and(wiremock::matchers::header(
                "referer",
                "https://space.bilibili.com/42",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(arc_body(
                1,
                61,
                vec![
                    entry("BV1t1", "普通标题"),
                    json!({"title": "无 bvid 条目"}),
                    json!({"bvid": "BV1t2", "play": "8.9万", "length": "1:02:03", "pic": "//i2.hdslb.com/bfs/archive/x.jpg"}),
                ],
            )))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .space_arc_list(42, 1, SpaceArcOrder::Click)
            .await
            .expect("space arc");
        assert_eq!(page.page, 1);
        assert!(!page.clamped(1));
        assert_eq!(page.count, 61);
        assert_eq!(page.items.len(), 2, "bvid-less entries drop");
        let it = &page.items[0];
        assert_eq!(it.bvid, "BV1t1");
        assert_eq!(it.title, "普通标题");
        assert_eq!(it.play, 89_478);
        assert_eq!(it.created, 1_778_211_000);
        assert_eq!(it.duration, 1331);
        assert_eq!(it.cover, "https://i2.hdslb.com/bfs/archive/abc.jpg");
        // String-typed play and multi-segment length parse too.
        assert_eq!(page.items[1].play, 89_000);
        assert_eq!(page.items[1].duration, 3723);
        assert_eq!(
            page.items[1].cover,
            "https://i2.hdslb.com/bfs/archive/x.jpg"
        );
        let feed = it.clone().into_feed_item("测试UP主", 42);
        assert_eq!(feed.cid, 0);
        assert_eq!(feed.owner_mid, 42);
        assert_eq!(feed.owner_name, "测试UP主");
        assert_eq!(feed.view, 89_478);
        assert_eq!(feed.pubdate, 1_778_211_000);
    }

    #[tokio::test]
    async fn space_arc_list_detects_clamped_echo() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/space/wbi/arc/search"))
            .and(query_param("pn", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(arc_body(
                3,
                61,
                vec![entry("BV1last", "尽头内容")],
            )))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .space_arc_list(42, 5, SpaceArcOrder::Pubdate)
            .await
            .expect("space arc");
        assert_eq!(page.page, 3);
        assert!(page.clamped(5));
    }

    #[tokio::test]
    async fn space_arc_list_not_logged_in_and_rate_limited() {
        for (code, check) in [(-101_i64, 0), (-799, 1)] {
            let server = MockServer::start().await;
            mount_nav(&server).await;
            Mock::given(method("GET"))
                .and(path("/x/space/wbi/arc/search"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code,
                    "message": "m",
                    "data": {}
                })))
                .expect(1)
                .mount(&server)
                .await;
            let err = mock_client(&server)
                .await
                .space_arc_list(42, 1, SpaceArcOrder::Pubdate)
                .await
                .expect_err("error envelope");
            match (check, &err) {
                (0, Error::NotLoggedIn) | (1, Error::RateLimited { .. }) => {}
                _ => panic!("code {code}: unexpected {err:?}"),
            }
        }
    }

    #[tokio::test]
    async fn space_arc_list_v_voucher_maps_to_risk_verification() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/space/wbi/arc/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"v_voucher": "voucher-1", "list": {"vlist": []}}
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .space_arc_list(42, 1, SpaceArcOrder::Pubdate)
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }

    async fn logged_in_client(server: &MockServer) -> Client {
        let client = mock_client(server).await;
        client.load_session(&crate::session::Session::new(
            crate::session::Secret::new("test-sessdata"),
            crate::session::Secret::new("test-bili-jct"),
            "12345".into(),
            "test-ckmd5".into(),
            Some("test-sid".into()),
            crate::session::Secret::new("test-refresh-token"),
        ));
        client
    }

    #[tokio::test]
    async fn space_navnum_sends_only_mid_and_selects_counts_for_viewer() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/space/navnum"))
            .and(wiremock::matchers::header(
                "referer",
                "https://space.bilibili.com/42",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "data": {
                    "video": "37", "article": 5, "season_num": "24",
                    "channel": {"master": 9, "guest": "8"},
                    "favourite": {"master": "7", "guest": 3},
                    "bangumi": 12, "cinema": "2"
                }
            })))
            .mount(&server)
            .await;
        let counts = mock_client(&server)
            .await
            .space_navnum(42)
            .await
            .expect("counts");
        let requests = server.received_requests().await.expect("recorded");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url.query(), Some("mid=42"));
        assert_eq!(
            (counts.video, counts.article, counts.bangumi, counts.cinema),
            (37, 5, 12, 2)
        );
        assert_eq!(counts.seasons_count(true), 33);
        assert_eq!(counts.seasons_count(false), 32);
        assert_eq!(counts.fav_count(true), 7);
        assert_eq!(counts.fav_count(false), 3);
    }

    #[tokio::test]
    async fn space_navnum_rejects_invalid_mid_locally_and_defaults_bad_counts() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;
        for mid in [0, -1] {
            assert!(matches!(
                client.space_navnum(mid).await,
                Err(Error::Decode {
                    op: "space_navnum",
                    ..
                })
            ));
        }
        assert!(
            server
                .received_requests()
                .await
                .expect("recorded")
                .is_empty()
        );
        Mock::given(method("GET"))
            .and(path("/x/space/navnum"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "data": {
                    "article": "unknown", "channel": false, "favourite": null, "cinema": -1
                }
            })))
            .mount(&server)
            .await;
        assert_eq!(
            client.space_navnum(42).await.expect("counts"),
            SpaceNavNum::default()
        );
    }

    #[test]
    fn space_navnum_keeps_private_counts_out_of_guest_totals() {
        let counts = SpaceNavNum {
            season_num: 1,
            channel_master: u64::MAX,
            favourite_master: 3,
            ..SpaceNavNum::default()
        };
        assert_eq!(counts.seasons_count(true), u64::MAX);
        assert_eq!(counts.seasons_count(false), 1);
        assert_eq!(counts.fav_count(false), 0);
    }

    #[test]
    fn parse_acc_top_photo_prefers_200h_and_normalizes_paths() {
        assert_eq!(
            parse_acc_top_photo(&json!({
                "top_photo_v2": {
                    "l_200h_img": "//i0.hdslb.com/bfs/space/hi.png",
                    "l_img": "http://i0.hdslb.com/bfs/space/mid.jpg"
                },
                "top_photo": "bfs/space/legacy.jpg"
            })),
            Some("https://i0.hdslb.com/bfs/space/hi.png".to_owned())
        );
        assert_eq!(
            parse_acc_top_photo(&json!({
                "top_photo_v2": {
                    "l_200h_img": "   ",
                    "l_img": "http://i0.hdslb.com/bfs/space/mid.jpg"
                },
                "top_photo": "bfs/space/legacy.jpg"
            })),
            Some("https://i0.hdslb.com/bfs/space/mid.jpg".to_owned())
        );
        assert_eq!(
            parse_acc_top_photo(&json!({
                "top_photo": "bfs/space/legacy.jpg"
            })),
            Some("https://i0.hdslb.com/bfs/space/legacy.jpg".to_owned())
        );
        assert_eq!(
            parse_acc_top_photo(&json!({
                "top_photo": "/bfs/space/leading.jpg"
            })),
            Some("https://i0.hdslb.com/bfs/space/leading.jpg".to_owned())
        );
        assert_eq!(
            parse_acc_top_photo(&json!({
                "top_photo": "ftp://example.com/bad.jpg"
            })),
            None
        );
        assert_eq!(
            parse_acc_top_photo(&json!({
                "top_photo": "bfs/space/has space.jpg"
            })),
            None
        );
        assert_eq!(parse_acc_top_photo(&json!({})), None);
    }

    #[tokio::test]
    async fn space_top_photo_sends_wbi_params_and_parses_banner() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;
        assert!(matches!(
            client.space_top_photo(0).await,
            Err(Error::Decode {
                op: "space_top_photo",
                ..
            })
        ));
        assert!(
            server
                .received_requests()
                .await
                .expect("recorded")
                .is_empty()
        );
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/space/wbi/acc/info"))
            .and(wiremock::matchers::header(
                "referer",
                "https://space.bilibili.com/208259",
            ))
            .and(query_param("mid", "208259"))
            .and(query_param("platform", "web"))
            .and(query_param("web_location", "1550101"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {
                    "top_photo_v2": {
                        "l_200h_img": "http://i0.hdslb.com/bfs/space/banner_3840x400.png",
                        "l_img": "http://i0.hdslb.com/bfs/space/banner_1280x200.jpg"
                    },
                    "top_photo": "bfs/space/legacy.jpg"
                }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let banner = client
            .space_top_photo(208259)
            .await
            .expect("space top photo");
        assert_eq!(
            banner,
            Some("https://i0.hdslb.com/bfs/space/banner_3840x400.png".to_owned())
        );
        let received = server.received_requests().await.expect("recorded");
        let req = received
            .iter()
            .find(|r| r.url.path() == "/x/space/wbi/acc/info")
            .expect("acc info request");
        let query = req.url.query().unwrap_or("");
        assert!(
            query.contains("w_rid=") && query.contains("wts="),
            "{query}"
        );
        assert!(
            query.contains("dm_img_list=") && query.contains("dm_img_inter="),
            "{query}"
        );
    }

    #[tokio::test]
    async fn card_parses_top_level_counts_and_string_mid() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/card"))
            .and(query_param("mid", "42"))
            .and(query_param("photo", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {
                    "card": {
                        "mid": "42",
                        "name": "测试UP主",
                        "face": "//i0.hdslb.com/bfs/face/abc.jpg",
                        "sign": "签名文本",
                        "official": {"type": 0, "role": 0}
                    },
                    "space": null,
                    "following": false,
                    "archive_count": 61,
                    "follower": "8.9万",
                    "like_num": 123456
                }
            })))
            .mount(&server)
            .await;
        let card = mock_client(&server).await.card(42).await.expect("card");
        assert_eq!(card.mid, 42);
        assert_eq!(card.name, "测试UP主");
        assert_eq!(card.sign, "签名文本");
        assert_eq!(card.face, "https://i0.hdslb.com/bfs/face/abc.jpg");
        assert_eq!(card.banner, "");
        assert_eq!(card.level, 0);
        assert!(!card.is_senior_member);
        assert!(!format!("{card:?}").contains("hdslb.com"));
        assert_eq!(card.official, None);
        assert_eq!(card.vip_label, None);
        assert_eq!(card.archive_count, 61);
        assert_eq!(card.follower, 89_000, "万 shorthand in a string parses");
        assert_eq!(card.like_num, 123_456);
    }

    #[tokio::test]
    async fn card_parses_banner_level_official_and_vip() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/card"))
            .and(query_param("mid", "946974"))
            .and(query_param("photo", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {
                    "card": {
                        "mid": "946974",
                        "name": "影视飓风",
                        "face": "https://i0.hdslb.com/bfs/face/a.jpg",
                        "sign": "",
                        "level_info": {"current_level": "8"},
                        "is_senior_member": "1",
                        "Official": {"role": 7, "title": "2025百大UP主", "desc": "", "type": 0},
                        "vip": {"type": 2, "status": 1, "label": {"text": "十年大会员"}}
                    },
                    "space": {
                        "s_img": "//i0.hdslb.com/bfs/space/s.jpg",
                        "l_img": "//i0.hdslb.com/bfs/space/l.jpg"
                    },
                    "archive_count": 900,
                    "follower": 1000,
                    "like_num": 2000
                }
            })))
            .mount(&server)
            .await;
        let card = mock_client(&server).await.card(946974).await.expect("card");
        assert_eq!(card.banner, "https://i0.hdslb.com/bfs/space/l.jpg");
        assert_eq!(card.level, 6, "clamped above 6");
        assert!(card.is_senior_member);
        assert_eq!(
            card.official,
            Some(OfficialInfo {
                kind: OfficialKind::Personal,
                text: "2025百大UP主".to_owned(),
            })
        );
        assert_eq!(card.vip_label.as_deref(), Some("十年大会员"));

        // Fallbacks: s_img, organization official_verify.desc, annual vip without label, expired vip.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/card"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {
                    "card": {
                        "mid": 7,
                        "name": "机构号",
                        "face": "",
                        "level_info": {"current_level": 4},
                        "is_senior_member": 0,
                        "Official": {"role": 3, "title": "", "desc": "", "type": 1},
                        "official_verify": {"type": 1, "desc": "官方账号"},
                        "vip": {"vipType": 2, "vipStatus": 1, "label": {"text": ""}}
                    },
                    "space": {"s_img": "http://i0.hdslb.com/bfs/space/s.jpg", "l_img": ""},
                    "archive_count": 1,
                    "follower": 2,
                    "like_num": 3
                }
            })))
            .mount(&server)
            .await;
        let org = mock_client(&server).await.card(7).await.expect("org");
        assert_eq!(org.banner, "https://i0.hdslb.com/bfs/space/s.jpg");
        assert_eq!(org.level, 4);
        assert!(!org.is_senior_member);
        assert_eq!(
            org.official,
            Some(OfficialInfo {
                kind: OfficialKind::Organization,
                text: "官方账号".to_owned(),
            })
        );
        assert_eq!(org.vip_label.as_deref(), Some("年度大会员"));

        assert_eq!(
            parse_vip_label(
                &json!({"vip": {"status": 0, "type": 2, "label": {"text": "年度大会员"}}})
            ),
            None
        );
        assert_eq!(
            parse_vip_label(&json!({"vip": {"status": 1, "type": 1, "label": {"text": ""}}}))
                .as_deref(),
            Some("大会员")
        );
        assert_eq!(
            parse_official(&json!({"Official": {"type": -1, "title": "不应显示"}})),
            None
        );
        assert_eq!(
            parse_official(&json!({"Official": {"type": "invalid", "title": "不应显示"}})),
            None
        );
    }

    #[tokio::test]
    async fn card_minus_400_maps_to_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/card"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -400,
                "message": "请求错误"
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server).await.card(0).await.expect_err("-400");
        assert!(matches!(err, Error::Api { code: -400, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn relation_parses_attribute_values_and_login_error() {
        for (attribute, special) in [(0_i64, 0_i64), (2, 0), (6, 0), (2, 1), (128, 0)] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/relation"))
                .and(query_param("fid", "42"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0,
                    "message": "0",
                    "data": {"mid": 42, "attribute": attribute, "mtime": 0, "tag": 0, "special": special}
                })))
                .mount(&server)
                .await;
            let state = mock_client(&server)
                .await
                .relation(42)
                .await
                .expect("relation");
            assert_eq!(state.attribute, attribute);
            assert_eq!(state.special, special);
        }
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101,
                "message": "账号未登录"
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .relation(42)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn relation_parses_tag_array_and_null() {
        for (tag, want) in [
            (json!([-10, "194111"]), vec![-10_i64, 194111]),
            (json!(null), vec![]),
            (json!([]), vec![]),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/relation"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0,
                    "message": "0",
                    "data": {"mid": 42, "attribute": 2, "tag": tag, "special": 0}
                })))
                .mount(&server)
                .await;
            let state = mock_client(&server)
                .await
                .relation(42)
                .await
                .expect("relation");
            assert_eq!(state.tags, want);
        }
    }

    #[tokio::test]
    async fn relation_modify_sends_full_web_form() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/modify"))
            // The whole web-shaped form must be present; the csrf is a fake
            // test value, never a real credential.
            .and(wiremock::matchers::body_string_contains("fid=42"))
            .and(wiremock::matchers::body_string_contains("act=1"))
            .and(wiremock::matchers::body_string_contains("re_src=11"))
            .and(wiremock::matchers::body_string_contains(
                "csrf=test-bili-jct",
            ))
            .and(wiremock::matchers::body_string_contains(
                "gaia_source=web_main",
            ))
            .and(wiremock::matchers::body_string_contains("spmid=333.1387"))
            .and(wiremock::matchers::header(
                "referer",
                "https://space.bilibili.com/42/dynamic",
            ))
            .and(wiremock::matchers::header(
                "origin",
                "https://space.bilibili.com",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "ttl": 1
            })))
            .expect(1)
            .mount(&server)
            .await;
        logged_in_client(&server)
            .await
            .relation_modify(42, FollowAct::Follow)
            .await
            .expect("follow");
    }

    #[tokio::test]
    async fn relation_modify_unfollow_sends_act_2() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/modify"))
            .and(wiremock::matchers::body_string_contains("act=2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;
        logged_in_client(&server)
            .await
            .relation_modify(42, FollowAct::Unfollow)
            .await
            .expect("unfollow");
    }

    #[tokio::test]
    async fn relation_modify_22014_is_idempotent_success_on_follow() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/modify"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 22014,
                "message": "已关注勿重复"
            })))
            .mount(&server)
            .await;
        let client = logged_in_client(&server).await;
        client
            .relation_modify(42, FollowAct::Follow)
            .await
            .expect("22014 idempotent on follow");
        let err = client
            .relation_modify(42, FollowAct::Unfollow)
            .await
            .expect_err("22014 is an error on unfollow");
        assert!(matches!(err, Error::Api { code: 22014, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn relation_modify_error_mapping() {
        for (code, check) in [(-111_i64, 0), (22002, 1), (-799, 2)] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/x/relation/modify"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code,
                    "message": "m"
                })))
                .expect(1)
                .mount(&server)
                .await;
            let err = logged_in_client(&server)
                .await
                .relation_modify(42, FollowAct::Follow)
                .await
                .expect_err("error envelope");
            match (check, &err) {
                (0, Error::CsrfInvalid { .. })
                | (1, Error::Api { .. })
                | (2, Error::RateLimited { .. }) => {}
                _ => panic!("code {code}: unexpected {err:?}"),
            }
        }
    }

    #[tokio::test]
    async fn relation_modify_without_csrf_sends_nothing() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;
        let err = client
            .relation_modify(42, FollowAct::Follow)
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let received = server.received_requests().await.unwrap_or_default();
        assert!(received.is_empty(), "no request may leave without csrf");
    }

    fn following(mid: i64, uname: &str) -> serde_json::Value {
        json!({
            "mid": mid,
            "attribute": 2,
            "mtime": 1_778_211_000,
            "tag": null,
            "special": 0,
            "uname": uname,
            "face": "http://i1.hdslb.com/bfs/face/abc.jpg",
            "sign": "签名文本",
        })
    }

    fn followings_body(total: i64, list: Vec<serde_json::Value>) -> serde_json::Value {
        json!({
            "code": 0,
            "message": "0",
            "data": {"list": list, "re_version": 0, "total": total}
        })
    }

    #[tokio::test]
    async fn followings_parses_page_and_sends_params() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/followings"))
            .and(query_param("vmid", "42"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "20"))
            .and(query_param("order", "desc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(followings_body(
                41,
                vec![
                    following(7, "UP甲"),
                    json!({"uname": "无 mid 条目"}),
                    json!({
                        "mid": "8",
                        "uname": "UP乙",
                        "face": "//i1.hdslb.com/bfs/face/x.jpg",
                        "sign": ""
                    }),
                    json!({"mid": 0, "uname": "mid 为零"}),
                ],
            )))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .followings(42, 1)
            .await
            .expect("followings");
        assert_eq!(page.total, 41);
        assert_eq!(page.users.len(), 2, "mid-less and mid=0 entries drop");
        assert_eq!(page.users[0].mid, 7);
        assert_eq!(page.users[0].uname, "UP甲");
        assert_eq!(page.users[0].sign, "签名文本");
        assert_eq!(page.users[0].face, "https://i1.hdslb.com/bfs/face/abc.jpg");
        assert_eq!(page.users[1].mid, 8, "string mid parses");
        assert_eq!(page.users[1].sign, "");
        assert_eq!(page.users[1].face, "https://i1.hdslb.com/bfs/face/x.jpg");
        assert_eq!(
            page.users[0].tags.as_deref(),
            Some(&[][..]),
            "tag: null is the default group"
        );
        assert!(!page.users[0].special);
        assert_eq!(page.users[1].tags, None, "row without tag: unknown");

        let received = server.received_requests().await.unwrap_or_default();
        let req = received
            .iter()
            .find(|r| r.url.path() == "/x/relation/followings")
            .expect("followings request");
        let query = req.url.query().unwrap_or("");
        assert!(
            !query.contains("order_type"),
            "default sort omits order_type: {query}"
        );
        assert!(
            !query.contains("w_rid") && !query.contains("wts="),
            "followings is unsigned get_json, not WBI: {query}"
        );
    }

    #[tokio::test]
    async fn followings_rows_carry_tags_and_special() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/followings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(followings_body(
                1,
                vec![json!({"mid": 7, "uname": "甲", "tag": [-10, 194111, 0], "special": 1})],
            )))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .followings(42, 1)
            .await
            .expect("followings");
        assert_eq!(page.users[0].tags.as_deref(), Some(&[-10, 194111][..]));
        assert!(page.users[0].special);
    }

    #[tokio::test]
    async fn followings_empty_page_and_missing_fields() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/followings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {}
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .followings(42, 2)
            .await
            .expect("empty followings");
        assert!(page.users.is_empty());
        assert_eq!(page.total, 0, "missing total is 0");
    }

    #[tokio::test]
    async fn followings_string_total_parses() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/followings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"list": [], "total": "7"}
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .followings(42, 1)
            .await
            .expect("string total");
        assert!(page.users.is_empty());
        assert_eq!(page.total, 7, "string total is dual-compat");
    }

    #[tokio::test]
    async fn followings_not_logged_in_and_rate_limited() {
        for (code, check) in [(-101_i64, 0), (-799, 1)] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/relation/followings"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code,
                    "message": "m"
                })))
                .expect(1)
                .mount(&server)
                .await;
            let err = mock_client(&server)
                .await
                .followings(42, 1)
                .await
                .expect_err("error envelope");
            match (check, &err) {
                (0, Error::NotLoggedIn) | (1, Error::RateLimited { .. }) => {}
                _ => panic!("code {code}: unexpected {err:?}"),
            }
        }
    }

    #[tokio::test]
    async fn fans_parses_page_and_sends_params() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/fans"))
            .and(query_param("vmid", "42"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "20"))
            .and(query_param("order", "desc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(followings_body(
                41,
                vec![
                    following(7, "粉甲"),
                    json!({"uname": "无 mid 条目"}),
                    json!({
                        "mid": "8",
                        "uname": "粉乙",
                        "face": "//i1.hdslb.com/bfs/face/x.jpg",
                        "sign": ""
                    }),
                    json!({"mid": 0, "uname": "mid 为零"}),
                ],
            )))
            .mount(&server)
            .await;

        let page = mock_client(&server).await.fans(42, 1).await.expect("fans");
        assert_eq!(page.total, 41);
        assert_eq!(page.users.len(), 2, "mid-less and mid=0 entries drop");
        assert_eq!(page.users[0].mid, 7);
        assert_eq!(page.users[0].uname, "粉甲");
        assert_eq!(page.users[0].sign, "签名文本");
        assert_eq!(page.users[0].face, "https://i1.hdslb.com/bfs/face/abc.jpg");
        assert_eq!(page.users[1].mid, 8, "string mid parses");
        assert_eq!(page.users[1].sign, "");
        assert_eq!(page.users[1].face, "https://i1.hdslb.com/bfs/face/x.jpg");

        let received = server.received_requests().await.unwrap_or_default();
        let req = received
            .iter()
            .find(|r| r.url.path() == "/x/relation/fans")
            .expect("fans request");
        let query = req.url.query().unwrap_or("");
        assert!(
            !query.contains("order_type"),
            "default sort omits order_type: {query}"
        );
        assert!(
            !query.contains("w_rid") && !query.contains("wts="),
            "fans is unsigned get_json, not WBI: {query}"
        );
        assert!(
            !query.contains("followers"),
            "endpoint is /x/relation/fans, not /followers: {query}"
        );
    }

    #[tokio::test]
    async fn fans_empty_page_and_missing_fields() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/fans"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {}
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .fans(42, 2)
            .await
            .expect("empty fans");
        assert!(page.users.is_empty());
        assert_eq!(page.total, 0, "missing total is 0");
    }

    #[tokio::test]
    async fn fans_string_total_parses() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/fans"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"list": [], "total": "7"}
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .fans(42, 1)
            .await
            .expect("string total");
        assert!(page.users.is_empty());
        assert_eq!(page.total, 7, "string total is dual-compat");
    }

    #[tokio::test]
    async fn fans_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/fans"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101,
                "message": "账号未登录"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .fans(42, 1)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    fn tag_item(tagid: i64, name: &str, count: i64) -> serde_json::Value {
        json!({"tagid": tagid, "name": name, "count": count, "tip": ""})
    }

    #[tokio::test]
    async fn follow_tags_parses_array_and_drops_bad_rows() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": [
                    tag_item(0, "默认分组", 10),
                    json!({"uname": "无名且无 id"}),
                    json!({"tagid": "7", "name": "动画", "count": "3"}),
                    json!({"id": -10, "name": "特别关注", "count": 1}),
                    json!({"tagid": 3}),
                    json!({"name": ""}),
                ]
            })))
            .mount(&server)
            .await;

        let tags = mock_client(&server)
            .await
            .follow_tags()
            .await
            .expect("follow tags");
        assert_eq!(tags.len(), 4, "nameless-and-idless rows drop");
        assert_eq!(tags[0].id, 0);
        assert_eq!(tags[0].name, "默认分组");
        assert_eq!(tags[0].count, 10);
        assert_eq!(tags[1].id, 7, "string tagid parses");
        assert_eq!(tags[1].name, "动画");
        assert_eq!(tags[1].count, 3, "string count parses");
        assert_eq!(tags[2].id, -10, "id alias and negative tagid pass through");
        assert_eq!(tags[2].name, "特别关注");
        assert_eq!(tags[3].id, 3, "nameless with id is kept");
        assert!(tags[3].name.is_empty());

        let received = server.received_requests().await.unwrap_or_default();
        let req = received
            .iter()
            .find(|r| r.url.path() == "/x/relation/tags")
            .expect("tags request");
        let query = req.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid") && !query.contains("wts="),
            "follow_tags is unsigned get_json, not WBI: {query}"
        );
    }

    #[tokio::test]
    async fn follow_tags_empty_array() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": []
            })))
            .mount(&server)
            .await;
        let tags = mock_client(&server)
            .await
            .follow_tags()
            .await
            .expect("empty tags");
        assert!(tags.is_empty());
    }

    #[tokio::test]
    async fn follow_tags_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101,
                "message": "账号未登录"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .follow_tags()
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn followings_in_tag_parses_array_and_sends_params() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tag"))
            .and(query_param("mid", "42"))
            .and(query_param("tagid", "7"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": [
                    following(7, "UP甲"),
                    json!({"uname": "无 mid 条目"}),
                    json!({
                        "mid": "8",
                        "uname": "UP乙",
                        "face": "//i1.hdslb.com/bfs/face/x.jpg",
                        "sign": ""
                    }),
                ]
            })))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .followings_in_tag(42, 7, 1)
            .await
            .expect("tag page");
        assert_eq!(page.users.len(), 2, "mid-less entries drop");
        assert_eq!(page.users[0].mid, 7);
        assert_eq!(page.users[1].mid, 8, "string mid parses");
        assert_eq!(page.users[1].face, "https://i1.hdslb.com/bfs/face/x.jpg");
        assert_eq!(
            page.total, 3,
            "short array page infers total from raw rows so callers stop"
        );
        assert!(
            page.users.iter().all(|u| u.tags.is_none() && !u.special),
            "the tag endpoint does not report groups"
        );

        let received = server.received_requests().await.unwrap_or_default();
        let req = received
            .iter()
            .find(|r| r.url.path() == "/x/relation/tag")
            .expect("tag request");
        let query = req.url.query().unwrap_or("");
        assert!(
            !query.contains("order_type"),
            "default sort omits order_type: {query}"
        );
        assert!(
            !query.contains("w_rid") && !query.contains("wts="),
            "followings_in_tag is unsigned get_json, not WBI: {query}"
        );
    }

    #[tokio::test]
    async fn followings_in_tag_full_page_keeps_paging() {
        let list: Vec<_> = (1..=20).map(|i| following(i, "u")).collect();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tag"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": list
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .followings_in_tag(42, 7, 1)
            .await
            .expect("full tag page");
        assert_eq!(page.users.len(), 20);
        assert_eq!(
            page.total,
            i64::MAX,
            "a full array page has no total; callers keep paging until an empty list"
        );
    }

    #[tokio::test]
    async fn followings_in_tag_full_page_with_dropped_row_keeps_paging() {
        let mut list: Vec<_> = (1..=19).map(|i| following(i, "u")).collect();
        list.push(json!({"uname": "无 mid"}));
        assert_eq!(list.len(), 20);
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tag"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": list
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .followings_in_tag(42, 7, 1)
            .await
            .expect("full tag page with a bad row");
        assert_eq!(page.users.len(), 19, "mid-less entry drops");
        assert_eq!(
            page.total,
            i64::MAX,
            "short-page inference uses raw row count, not post-drop users"
        );
    }

    #[tokio::test]
    async fn followings_in_tag_empty_array_is_the_end() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tag"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": []
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .followings_in_tag(42, 7, 2)
            .await
            .expect("empty tag page");
        assert!(page.users.is_empty());
        assert_eq!(page.total, 0);
    }

    #[tokio::test]
    async fn followings_in_tag_object_total_and_count_keys() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tag"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"list": [following(1, "甲")], "total": "9"}
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .followings_in_tag(42, 7, 1)
            .await
            .expect("object total");
        assert_eq!(page.users.len(), 1);
        assert_eq!(page.total, 9, "string total is dual-compat");

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tag"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"list": [following(1, "甲")], "count": 4}
            })))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .followings_in_tag(42, 7, 1)
            .await
            .expect("object count");
        assert_eq!(page.total, 4, "count is the total fallback");
    }

    #[tokio::test]
    async fn followings_in_tag_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/relation/tag"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101,
                "message": "账号未登录"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .followings_in_tag(42, 7, 1)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }
}
