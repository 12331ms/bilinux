//! Account-overview endpoints used by the mine page: nav counters plus
//! first-screen previews for created fav folders, watch-later, and history.
//! Watch-later uses numbered pagination and single-item removal; history
//! uses a `max`/`view_at` cursor plus single-item delete, and a separate
//! numbered search (`history_search`). Created folders and their contents
//! use numbered pagination (`fav_folders` / `fav_resources`); an item
//! inside a folder can be unfavoured with `fav_resources_del`. Folder rows
//! themselves can be created, renamed, or deleted
//! (`fav_folder_add` / `fav_folder_edit` / `fav_folder_del`).
//! Library management: folder content sort ([`FavOrder`]), watch-later
//! clear-all (`toview_clear`), history category tabs ([`HistoryKind`]),
//! history clear (`history_clear`) and pause (`history_pause_set`).

use serde::Deserialize;
use serde_json::Value;

use crate::article::ArticleRef;
use crate::client::Client;
use crate::error::{Error, Result};
use crate::feed::https_cover;
use crate::pgc::PgcId;
use crate::video_ref::{ParsedInput, parse_input};

/// Watch-later page size. The mine-rail preview uses the same `ps`.
pub const TOVIEW_PS: u32 = 20;

/// First-screen page size for the three preview rails, and for
/// created-folder list pagination (`fav_folders`).
pub const PREVIEW_PS: u32 = TOVIEW_PS;

/// Fav-folder resource page size. Same `ps` as the mine-rail previews.
pub const FAV_PS: u32 = PREVIEW_PS;

/// Counters from `GET /x/web-interface/nav/stat`. Missing fields are 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavStat {
    pub dynamic_count: i64,
    pub following: i64,
    pub follower: i64,
}

/// One created favourite folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FavFolder {
    pub id: i64,
    pub title: String,
    /// Folder description. Empty is valid.
    pub intro: String,
    /// `https` cover URL without a size suffix; see [`crate::cover_url`].
    pub cover: String,
    pub media_count: i64,
    /// Server `attr` bitfield. [`Self::is_default`] hides the delete
    /// button: `(attr & 2) == 0`. Missing / unparsable `attr` is 0.
    pub attr: i64,
    /// Last update, Unix seconds. 0 when missing or negative: `list-all`
    /// rows have no `mtime`, and a folder just created by
    /// [`Client::fav_folder_add`] has none yet.
    pub mtime: i64,
}

impl FavFolder {
    /// Default folder (the one the site creates for every account).
    /// The bit is a server flag; do not guess from the title.
    pub fn is_default(&self) -> bool {
        (self.attr & 2) == 0
    }

    /// `privacy` form value for [`Client::fav_folder_edit`]: `1` if
    /// `(attr & 1) != 0`, otherwise `0`. Not a UI toggle.
    pub fn privacy(&self) -> i64 {
        i64::from((self.attr & 1) != 0)
    }

    /// `(attr & 1) == 0` is public (PiliPlus `isPublicFav`).
    pub fn is_public(&self) -> bool {
        (self.attr & 1) == 0
    }
}

/// Folder metadata from `data.info` on [`Client::fav_resources`].
/// Missing fields are empty / 0; the page is still valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FavFolderInfo {
    pub id: i64,
    pub title: String,
    pub intro: String,
    /// `https` cover URL without a size suffix; see [`crate::cover_url`].
    pub cover: String,
    pub media_count: i64,
    /// Server `attr` bitfield. [`Self::is_default`] hides delete:
    /// `(attr & 2) == 0`. [`Self::is_public`] is `(attr & 1) == 0`.
    pub attr: i64,
    pub upper_mid: i64,
    pub upper_name: String,
    /// `https` creator avatar URL without a size suffix; empty when missing.
    pub upper_face: String,
    /// The logged-in user subscribed to this folder (`fav_state == 1`).
    /// Missing is `false`.
    pub subscribed: bool,
}

impl FavFolderInfo {
    /// Default folder (the one the site creates for every account).
    /// Same bit as [`FavFolder::is_default`]; do not guess from the title.
    pub fn is_default(&self) -> bool {
        (self.attr & 2) == 0
    }

    /// `privacy` form value for [`Client::fav_folder_edit`]: `1` if
    /// `(attr & 1) != 0`, otherwise `0`.
    pub fn privacy(&self) -> i64 {
        i64::from((self.attr & 1) != 0)
    }

    /// `(attr & 1) == 0` is public (PiliPlus `isPublicFav`).
    pub fn is_public(&self) -> bool {
        (self.attr & 1) == 0
    }
}

/// One page of created favourite folders (`pn` / `ps = `[`PREVIEW_PS`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FavFolderPage {
    pub folders: Vec<FavFolder>,
    pub count: i64,
}

/// Sort order of a created folder's contents (`order` on
/// `fav/resource/list`). Combines with a search keyword.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FavOrder {
    /// 最近收藏 (the folder's default order).
    #[default]
    Mtime,
    /// 最多播放.
    View,
    /// 最新投稿.
    Pubtime,
}

impl FavOrder {
    /// Display order of the sort dropdown.
    pub const ALL: [Self; 3] = [Self::Mtime, Self::View, Self::Pubtime];

    pub fn as_param(self) -> &'static str {
        match self {
            Self::Mtime => "mtime",
            Self::View => "view",
            Self::Pubtime => "pubtime",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mtime => "最近收藏",
            Self::View => "最多播放",
            Self::Pubtime => "最新投稿",
        }
    }
}

/// Identifier of one resource item in a favourite folder (`{id}:{type}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FavResourceKey {
    pub id: i64,
    pub resource_type: i64,
}

/// One row inside a created favourite folder.
/// [`FavResourceItem::playable`] is true when [`Self::input`] is a BV/av
/// string [`parse_input`] accepts. `aid` is the folder-item id (dedup
/// key); `aid == 0` is kept on the list but is not a dedup key.
/// `resource_type` is the server `type` used by [`Client::fav_resources_del`];
/// `0` means the unfav button stays hidden (do not guess `2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FavResourceItem {
    pub title: String,
    pub cover: String,
    /// BV id or `av{aid}` when playable; empty otherwise.
    pub input: String,
    pub aid: i64,
    pub resource_type: i64,
    /// Expired / removed (`attr & 1 != 0`). The list still shows it; a
    /// play queue skips it.
    pub invalid: bool,
    /// Seconds (int / String); 0 when missing. Shown in play-queue rows.
    pub duration: i64,
    /// Uploader name (`upper.name`); empty when missing.
    pub upper_name: String,
    /// Play count (`cnt_info.play`); 0 when missing.
    pub play_count: u64,
    /// Time added to this folder (unix seconds); 0 when missing.
    pub fav_time: i64,
}

impl FavResourceItem {
    pub fn playable(&self) -> bool {
        !self.input.is_empty()
    }
}

/// One page of a created favourite folder (`pn` / `ps = `[`FAV_PS`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FavResourcePage {
    pub items: Vec<FavResourceItem>,
    pub count: i64,
    /// Present when `data.info` is an object. Missing `upper` / `intro`
    /// are empty, not a decode error. Callers keep a previous header
    /// when a later page omits this.
    pub info: Option<FavFolderInfo>,
    /// `data.has_more`. Missing / unparsable is `false`. Search
    /// pagination uses this instead of [`Self::count`] (`media_count`
    /// is the folder total, not the hit count).
    pub has_more: bool,
}

/// First page of watch-later items (preview rail; no `aid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToviewPreview {
    pub items: Vec<PreviewItem>,
    pub count: i64,
}

/// Watch-later playback classification from `progress` / `duration` (seconds).
/// Unseen rows (`progress == 0`) only belong in an "all" filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToviewWatchState {
    Finished,
    Watching,
    Unseen,
}

/// One watch-later row. [`ToviewItem::playable`] is true when [`Self::input`]
/// is a BV/av string [`parse_input`] accepts. `aid` is the delete key;
/// `aid == 0` means the row can still play but cannot be removed.
/// `progress` / `duration` are seconds; they are not copied into
/// [`PreviewItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToviewItem {
    pub title: String,
    pub cover: String,
    /// BV id or `av{aid}` when playable; empty otherwise.
    pub input: String,
    pub aid: i64,
    pub owner_name: String,
    pub add_at: i64,
    pub progress: i64,
    pub duration: i64,
}

impl ToviewItem {
    pub fn playable(&self) -> bool {
        !self.input.is_empty()
    }

    /// Finished: `progress < 0` or `duration > 0 && progress >= duration`.
    /// Watching: `progress > 0` and not finished. Everything else is unseen.
    pub fn watch_state(&self) -> ToviewWatchState {
        watch_state_of(self.progress, self.duration)
    }
}

fn watch_state_of(progress: i64, duration: i64) -> ToviewWatchState {
    if progress < 0 || (duration > 0 && progress >= duration) {
        ToviewWatchState::Finished
    } else if progress > 0 {
        ToviewWatchState::Watching
    } else {
        ToviewWatchState::Unseen
    }
}

impl From<ToviewItem> for PreviewItem {
    fn from(item: ToviewItem) -> Self {
        Self {
            title: item.title,
            cover: item.cover,
            input: item.input,
            pgc: None,
            live_room: None,
            author_name: item.owner_name,
            duration: item.duration,
            progress: item.progress,
            view_at: 0,
            business: String::new(),
        }
    }
}

/// One page of the watch-later list (`pn` / `ps = `[`TOVIEW_PS`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToviewPage {
    pub items: Vec<ToviewItem>,
    pub count: i64,
}

/// First page of watch history (preview rail; no delete keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPreview {
    pub items: Vec<PreviewItem>,
}

/// One watch-history row. [`HistoryItem::playable`] is true when
/// [`Self::input`] is a BV/av string [`parse_input`] accepts.
/// `kid` + `business` form the delete key; `oid` / `view_at` are the
/// cursor. Never treat `oid` as a playback `aid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryItem {
    pub title: String,
    pub cover: String,
    /// BV id or `av{aid}` when playable; empty otherwise.
    pub input: String,
    pub kid: i64,
    pub business: String,
    pub oid: i64,
    pub view_at: i64,
    pub author_name: String,
    pub duration: i64,
    pub progress: i64,
    pub live_status: Option<i64>,
    /// Projected PGC target when `business == "pgc"`, never guessed from `oid`.
    pub pgc: Option<PgcId>,
}

impl HistoryItem {
    pub fn playable(&self) -> bool {
        !self.input.is_empty()
    }

    pub fn watch_state(&self) -> ToviewWatchState {
        watch_state_of(self.progress, self.duration)
    }

    /// The article this row names: `business == "article"` with a positive
    /// `oid` (the cv). The business value is from the API docs, not yet
    /// seen in a live response.
    pub fn article(&self) -> Option<ArticleRef> {
        (self.business == "article" && self.oid > 0)
            .then(|| ArticleRef::Cv(self.oid.unsigned_abs()))
    }

    /// Live room id when this row is a live entry (`business == "live"` and
    /// positive `oid`). `oid` as the room id follows `spec/core/mine-api.md`
    /// and awaits on-screen verification.
    pub fn live_room(&self) -> Option<i64> {
        (self.business == "live" && self.oid > 0).then_some(self.oid)
    }

    /// `{business}_{kid}` when both are present; `None` hides the
    /// delete button.
    pub fn delete_kid(&self) -> Option<String> {
        if self.kid > 0 && !self.business.is_empty() {
            Some(format!("{}_{}", self.business, self.kid))
        } else {
            None
        }
    }
}

impl From<HistoryItem> for PreviewItem {
    fn from(item: HistoryItem) -> Self {
        Self {
            live_room: item.live_room(),
            title: item.title,
            cover: item.cover,
            input: item.input,
            pgc: item.pgc,
            author_name: item.author_name,
            duration: item.duration,
            progress: item.progress,
            view_at: item.view_at,
            business: item.business,
        }
    }
}

/// Watch-history category (cursor `type`). The site's tabs are
/// 视频 / 直播 / 专栏; 全部 is added by the client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HistoryKind {
    #[default]
    All,
    Archive,
    Live,
    Article,
}

impl HistoryKind {
    /// Display order of the category chips.
    pub const ALL: [Self; 4] = [Self::All, Self::Archive, Self::Live, Self::Article];

    pub fn as_param(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Archive => "archive",
            Self::Live => "live",
            Self::Article => "article",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Archive => "视频",
            Self::Live => "直播",
            Self::Article => "专栏",
        }
    }

    /// `business` values [`Client::history_clear`] is called with to clear
    /// this category (web history page mapping). `None` clears everything.
    pub fn clear_businesses(self) -> &'static [Option<&'static str>] {
        match self {
            Self::All => &[None],
            Self::Archive => &[Some("archive"), Some("pgc"), Some("cheese")],
            Self::Live => &[Some("live")],
            Self::Article => &[Some("article"), Some("article-list")],
        }
    }
}

/// Watch-history cursor. The first page is [`HistoryCursor::default`].
/// `business` is the previous page's `data.cursor.business`; empty is
/// not sent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryCursor {
    pub max: i64,
    pub view_at: i64,
    pub business: String,
}

/// One cursor page of watch history. `next.max` / `next.view_at` come
/// from the **raw** last row (before dropping malformed items) so a
/// discarded trailer does not skip the cursor; `next.business` is
/// `data.cursor.business`. An empty `list` sets [`Self::ended`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub next: HistoryCursor,
    pub ended: bool,
}

/// One numbered page of watch-history search. `total` is `data.page.total`
/// (int / String, default 0). Callers stop on an empty `items` or when
/// `pn * PREVIEW_PS >= total`; this is not a cursor page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistorySearchPage {
    pub items: Vec<HistoryItem>,
    pub total: i64,
}

/// A cover-rail entry. [`PreviewItem::playable`] is true when [`Self::input`]
/// is a BV/av string [`parse_input`] accepts. Carries read-only display fields
/// (`author_name`, `duration`, `progress`, `view_at`, `business`) without
/// delete keys (`aid` / `kid` / `oid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewItem {
    pub title: String,
    /// `https` cover URL without a size suffix; see [`crate::cover_url`].
    pub cover: String,
    /// BV id or `av{aid}` when playable; empty otherwise.
    pub input: String,
    /// Projected PGC target (when from watch history); `None` for watch-later.
    pub pgc: Option<PgcId>,
    /// Live playback target from history, independent of the VOD input.
    pub live_room: Option<i64>,
    /// Owner/author name (`ToviewItem::owner_name` / `HistoryItem::author_name`).
    pub author_name: String,
    /// Seconds (clamped >= 0).
    pub duration: i64,
    /// Signed playback progress in seconds (`-1` means finished).
    pub progress: i64,
    /// History view timestamp (unix seconds); `0` for watch-later.
    pub view_at: i64,
    /// History business (`archive` / `pgc` / `live` / `article` / …); empty for watch-later.
    pub business: String,
}

impl PreviewItem {
    pub fn playable(&self) -> bool {
        !self.input.is_empty()
    }

    pub fn watch_state(&self) -> ToviewWatchState {
        watch_state_of(self.progress, self.duration)
    }
}

#[derive(Deserialize, Default)]
struct NavStatRaw {
    #[serde(default)]
    dynamic_count: Value,
    #[serde(default)]
    following: Value,
    #[serde(default)]
    follower: Value,
}

#[derive(Deserialize, Default)]
struct FavDataRaw {
    #[serde(default)]
    count: Value,
    #[serde(default)]
    list: Option<Vec<Value>>,
}

#[derive(Deserialize, Default)]
struct FavResourceDataRaw {
    #[serde(default)]
    medias: Option<Vec<Value>>,
    #[serde(default)]
    info: Option<FavResourceInfoRaw>,
    #[serde(default)]
    has_more: Value,
}

#[derive(Deserialize, Default)]
struct FavResourceInfoRaw {
    #[serde(default)]
    id: Value,
    #[serde(default)]
    title: Value,
    #[serde(default)]
    intro: Value,
    #[serde(default)]
    cover: Value,
    #[serde(default)]
    media_count: Value,
    #[serde(default)]
    attr: Value,
    #[serde(default)]
    fav_state: Value,
    #[serde(default)]
    upper: Option<FavResourceUpperRaw>,
}

#[derive(Deserialize, Default)]
struct FavResourceUpperRaw {
    #[serde(default)]
    mid: Value,
    #[serde(default)]
    name: Value,
    #[serde(default)]
    face: Value,
}

#[derive(Deserialize, Default)]
struct ToviewDataRaw {
    #[serde(default)]
    count: Value,
    #[serde(default)]
    list: Option<Vec<Value>>,
}

#[derive(Deserialize, Default)]
struct HistoryDataRaw {
    #[serde(default)]
    list: Option<Vec<Value>>,
    #[serde(default)]
    cursor: Option<HistoryCursorRaw>,
}

#[derive(Deserialize, Default)]
struct HistoryCursorRaw {
    #[serde(default)]
    business: Value,
}

#[derive(Deserialize, Default)]
struct HistorySearchDataRaw {
    #[serde(default)]
    list: Option<Vec<Value>>,
    #[serde(default)]
    page: Option<HistorySearchPageRaw>,
}

#[derive(Deserialize, Default)]
struct HistorySearchPageRaw {
    #[serde(default)]
    total: Value,
}

impl Client {
    /// Login-gated counters shown above the mine rails.
    pub async fn nav_stat(&self) -> Result<NavStat> {
        let url = format!("{}/x/web-interface/nav/stat", self.config().api_base);
        let data: NavStatRaw = self.get_json(&url, &[]).await?;
        let stat = NavStat {
            dynamic_count: value_i64(&data.dynamic_count),
            following: value_i64(&data.following),
            follower: value_i64(&data.follower),
        };
        tracing::debug!(
            target: "bili_api",
            op = "nav_stat",
            dynamic_count = stat.dynamic_count,
            following = stat.following,
            follower = stat.follower,
            "ok"
        );
        Ok(stat)
    }

    /// One page of folders created by `up_mid`. Only the owner sees private folders.
    /// Callers must not request past `count` (`pn * ps >= count`).
    /// `up_mid <= 0` is [`Error::Decode`] and does not send a request.
    /// Empty / null `list` is an empty page, not an error.
    pub async fn fav_folders(&self, up_mid: i64, page: u32) -> Result<FavFolderPage> {
        if up_mid <= 0 {
            return Err(Error::decode("fav_folders", "missing up_mid"));
        }
        let url = format!("{}/x/v3/fav/folder/created/list", self.config().api_base);
        let params = [
            ("up_mid", up_mid.to_string()),
            ("pn", page.to_string()),
            ("ps", PREVIEW_PS.to_string()),
        ];
        let data: FavDataRaw = self.get_json(&url, &params).await?;
        let mut folders = Vec::new();
        let mut dropped = 0u32;
        for value in data.list.unwrap_or_default() {
            match fav_from_value(&value) {
                Some(folder) => folders.push(folder),
                None => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = "fav_folders",
                dropped,
                "dropped malformed fav folders"
            );
        }
        let count = value_i64(&data.count);
        tracing::debug!(
            target: "bili_api",
            op = "fav_folders",
            count,
            n = folders.len(),
            "ok"
        );
        Ok(FavFolderPage { folders, count })
    }

    /// One page of a created favourite folder (unsigned). Callers must
    /// not request past `count` (`pn * ps >= count`) unless searching.
    /// A trimmed-empty `keyword` is omitted from the query; a non-empty
    /// one searches the current folder (`type=0`) and is sorted by the
    /// same `order`. `media_id <= 0` is [`Error::Decode`] and does not
    /// send a request. Empty / null `medias` is an empty page, not an
    /// error.
    pub async fn fav_resources(
        &self,
        media_id: i64,
        page: u32,
        keyword: &str,
        order: FavOrder,
    ) -> Result<FavResourcePage> {
        if media_id <= 0 {
            return Err(Error::decode("fav_resources", "missing media_id"));
        }
        let url = format!("{}/x/v3/fav/resource/list", self.config().api_base);
        let mut params = vec![
            ("media_id", media_id.to_string()),
            ("pn", page.to_string()),
            ("ps", FAV_PS.to_string()),
            ("order", order.as_param().to_owned()),
            ("type", "0".to_owned()),
            ("tid", "0".to_owned()),
            ("platform", "web".to_owned()),
        ];
        let keyword = keyword.trim();
        if !keyword.is_empty() {
            params.push(("keyword", keyword.to_owned()));
        }
        let data: FavResourceDataRaw = self.get_json(&url, &params).await?;
        Ok(parse_fav_resources(data, "fav_resources"))
    }

    /// Remove one item from a created favourite folder. The csrf token
    /// is read from the session cookie jar (`bili_jct`); without it the
    /// request is not sent ([`Error::NotLoggedIn`]). Success has no
    /// business `data`. This POST is not WBI-signed.
    /// `media_id <= 0`, `aid <= 0`, or `resource_type <= 0` is
    /// [`Error::Decode`] and does not send a request.
    pub async fn fav_resources_del(
        &self,
        media_id: i64,
        aid: i64,
        resource_type: i64,
    ) -> Result<()> {
        let items = [FavResourceKey {
            id: aid,
            resource_type,
        }];
        self.post_fav_batch_del("fav_resources_del", media_id, &items)
            .await
    }

    /// Remove one or more items from a created favourite folder via
    /// `POST /x/v3/fav/resource/batch-deal` (unsigned).
    pub async fn fav_resources_batch_del(
        &self,
        media_id: i64,
        items: &[FavResourceKey],
    ) -> Result<()> {
        self.post_fav_batch_del("fav_resources_batch_del", media_id, items)
            .await
    }

    async fn post_fav_batch_del(
        &self,
        op: &'static str,
        media_id: i64,
        items: &[FavResourceKey],
    ) -> Result<()> {
        if media_id <= 0 {
            return Err(Error::decode(op, "missing media_id"));
        }
        let resources = join_fav_resources(op, items)?;
        let csrf = self.csrf()?;
        let url = format!("{}/x/v3/fav/resource/batch-deal", self.config().api_base);
        let form = [
            ("resources", resources),
            ("add_media_ids", String::new()),
            ("del_media_ids", media_id.to_string()),
            ("csrf", csrf),
        ];
        self.post_form_with(op, &url, &form, None, None).await?;
        tracing::debug!(
            target: "bili_api",
            op,
            media_id,
            n = items.len(),
            "ok"
        );
        Ok(())
    }

    /// Copy items from `src_media_id` to `tar_media_id`
    /// (`POST /x/v3/fav/resource/copy`, unsigned).
    pub async fn fav_resources_copy(
        &self,
        src_media_id: i64,
        tar_media_id: i64,
        items: &[FavResourceKey],
    ) -> Result<()> {
        self.post_fav_transfer(
            "fav_resources_copy",
            "copy",
            src_media_id,
            tar_media_id,
            items,
        )
        .await
    }

    /// Move items from `src_media_id` to `tar_media_id`
    /// (`POST /x/v3/fav/resource/move`, unsigned).
    pub async fn fav_resources_move(
        &self,
        src_media_id: i64,
        tar_media_id: i64,
        items: &[FavResourceKey],
    ) -> Result<()> {
        self.post_fav_transfer(
            "fav_resources_move",
            "move",
            src_media_id,
            tar_media_id,
            items,
        )
        .await
    }

    async fn post_fav_transfer(
        &self,
        op: &'static str,
        action: &str,
        src_media_id: i64,
        tar_media_id: i64,
        items: &[FavResourceKey],
    ) -> Result<()> {
        if src_media_id <= 0 || tar_media_id <= 0 {
            return Err(Error::decode(op, "missing media_id"));
        }
        if src_media_id == tar_media_id {
            return Err(Error::decode(op, "same source and target folder"));
        }
        let resources = join_fav_resources(op, items)?;
        let mid = self.session_mid()?;
        let csrf = self.csrf()?;
        let url = format!("{}/x/v3/fav/resource/{action}", self.config().api_base);
        let form = [
            ("src_media_id", src_media_id.to_string()),
            ("tar_media_id", tar_media_id.to_string()),
            ("mid", mid.to_string()),
            ("resources", resources),
            ("platform", "web".to_owned()),
            ("csrf", csrf),
        ];
        self.post_form_with(op, &url, &form, None, None).await?;
        tracing::debug!(
            target: "bili_api",
            op,
            src_media_id,
            tar_media_id,
            n = items.len(),
            "ok"
        );
        Ok(())
    }

    /// Clear all expired / invalid items in `media_id`
    /// (`POST /x/v3/fav/resource/clean`, unsigned).
    pub async fn fav_resources_clean(&self, media_id: i64) -> Result<()> {
        const OP: &str = "fav_resources_clean";
        if media_id <= 0 {
            return Err(Error::decode(OP, "missing media_id"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/v3/fav/resource/clean", self.config().api_base);
        let form = [
            ("media_id", media_id.to_string()),
            ("platform", "web".to_owned()),
            ("csrf", csrf),
        ];
        self.post_form_with(OP, &url, &form, None, None).await?;
        tracing::debug!(target: "bili_api", op = OP, media_id, "ok");
        Ok(())
    }

    /// Create a folder. Title-only: `privacy=0`, empty `intro`/`cover`.
    /// Empty / whitespace `title` is [`Error::Decode`] and does not send.
    /// Missing csrf is [`Error::NotLoggedIn`] and does not send. This POST
    /// is not WBI-signed. Success `data` is the new folder.
    pub async fn fav_folder_add(&self, title: &str) -> Result<FavFolder> {
        let title = title.trim();
        if title.is_empty() {
            return Err(Error::decode("fav_folder_add", "missing title"));
        }
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/v3/fav/folder/add", self.config().api_base);
        let form = [
            ("title", title.to_owned()),
            ("intro", String::new()),
            ("privacy", "0".to_owned()),
            ("cover", String::new()),
            ("csrf", csrf),
        ];
        let data = post_folder_write(self, "fav_folder_add", &url, &form).await?;
        let folder = fav_from_value(&data)
            .ok_or_else(|| Error::decode("fav_folder_add", "missing folder"))?;
        tracing::debug!(
            target: "bili_api",
            op = "fav_folder_add",
            id = folder.id,
            "ok"
        );
        Ok(folder)
    }

    /// Rename a folder while echoing the current `intro` / `cover` /
    /// `privacy`. `intro` and `cover` are sent as-is (empty is fine).
    /// `privacy` must be `0` or `1`; any other value, `media_id <= 0`,
    /// or empty / whitespace `title` is [`Error::Decode`] and does not
    /// send. Missing csrf is [`Error::NotLoggedIn`] and does not send.
    /// This POST is not WBI-signed. Success has no business `data`.
    pub async fn fav_folder_edit(
        &self,
        media_id: i64,
        title: &str,
        intro: &str,
        cover: &str,
        privacy: i64,
    ) -> Result<()> {
        let title = title.trim();
        if media_id <= 0 {
            return Err(Error::decode("fav_folder_edit", "missing media_id"));
        }
        if title.is_empty() {
            return Err(Error::decode("fav_folder_edit", "missing title"));
        }
        if privacy != 0 && privacy != 1 {
            return Err(Error::decode("fav_folder_edit", "invalid privacy"));
        }
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/v3/fav/folder/edit", self.config().api_base);
        let form = [
            ("media_id", media_id.to_string()),
            ("title", title.to_owned()),
            ("intro", intro.to_owned()),
            ("privacy", privacy.to_string()),
            ("cover", cover.to_owned()),
            ("csrf", csrf),
        ];
        self.post_form_with("fav_folder_edit", &url, &form, None, None)
            .await?;
        tracing::debug!(
            target: "bili_api",
            op = "fav_folder_edit",
            media_id,
            "ok"
        );
        Ok(())
    }

    /// Delete a created folder. `media_id <= 0` is [`Error::Decode`] and
    /// does not send. Missing csrf is [`Error::NotLoggedIn`] and does not
    /// send. This POST is not WBI-signed. Success has no business `data`.
    pub async fn fav_folder_del(&self, media_id: i64) -> Result<()> {
        if media_id <= 0 {
            return Err(Error::decode("fav_folder_del", "missing media_id"));
        }
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/v3/fav/folder/del", self.config().api_base);
        let form = [
            ("media_ids", media_id.to_string()),
            ("platform", "web".to_owned()),
            ("csrf", csrf),
        ];
        self.post_form_with("fav_folder_del", &url, &form, None, None)
            .await?;
        tracing::debug!(
            target: "bili_api",
            op = "fav_folder_del",
            media_id,
            "ok"
        );
        Ok(())
    }

    /// One page of the watch-later list (WBI-signed; server currently
    /// requires the signature). Callers must not request past `count`
    /// (`pn * ps >= count`).
    pub async fn toview(&self, page: u32) -> Result<ToviewPage> {
        let url = format!("{}/x/v2/history/toview/web", self.config().api_base);
        let params = [("pn", page.to_string()), ("ps", TOVIEW_PS.to_string())];
        let data: ToviewDataRaw = self.get_signed(&url, &params).await?;
        Ok(parse_toview(data, "toview"))
    }

    /// First page of the watch-later list, mapped to preview-rail items
    /// (no `aid`; the overview must not grow a delete key).
    pub async fn toview_preview(&self) -> Result<ToviewPreview> {
        let page = self.toview(1).await?;
        Ok(ToviewPreview {
            items: page.items.into_iter().map(PreviewItem::from).collect(),
            count: page.count,
        })
    }

    /// Add `bvid` to the watch-later list (`POST /x/v2/history/toview/add`,
    /// form `bvid` + `csrf`, not WBI-signed). The csrf token is read from
    /// the session cookie jar (`bili_jct`); without it the request is not
    /// sent ([`Error::NotLoggedIn`]). An empty `bvid` is [`Error::Decode`]
    /// and nothing is sent. Business codes (`90001` list full, `90003`
    /// archive gone, …) stay [`Error::Api`] for the app to map.
    pub async fn toview_add(&self, bvid: &str) -> Result<()> {
        let bvid = bvid.trim();
        if bvid.is_empty() {
            return Err(Error::decode("toview_add", "missing bvid"));
        }
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/v2/history/toview/add", self.config().api_base);
        let form = [("bvid", bvid.to_owned()), ("csrf", csrf)];
        self.post_form_with("toview_add", &url, &form, None, None)
            .await?;
        tracing::debug!(target: "bili_api", op = "toview_add", "ok");
        Ok(())
    }

    /// Remove one watch-later item by `aid`. See [`Self::toview_del_many`].
    pub async fn toview_del(&self, aid: i64) -> Result<()> {
        self.toview_del_many(&[aid]).await
    }

    /// Remove watch-later items by `aid`. `resources` is the comma-joined
    /// positive ids. The csrf token is read from the session cookie jar
    /// (`bili_jct`); without it the request is not sent
    /// ([`Error::NotLoggedIn`]). An empty slice or any `aid <= 0` is
    /// [`Error::Decode`] and the request is not sent. Success has no
    /// business `data`. This POST is not WBI-signed. Do not use
    /// `viewed=true`; clearing everything is [`Self::toview_clear`].
    pub async fn toview_del_many(&self, aids: &[i64]) -> Result<()> {
        if aids.is_empty() || aids.iter().any(|&aid| aid <= 0) {
            return Err(Error::decode("toview_del", "missing aid"));
        }
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/v2/history/toview/v2/dels", self.config().api_base);
        let resources = aids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let form = [("resources", resources), ("csrf", csrf)];
        self.post_form_with("toview_del", &url, &form, None, None)
            .await?;
        tracing::debug!(
            target: "bili_api",
            op = "toview_del",
            n = aids.len(),
            "ok"
        );
        Ok(())
    }

    /// Clear the whole watch-later list (`POST /x/v2/history/toview/clear`,
    /// form `clean_type=0` + `csrf`, not WBI-signed). Missing csrf is
    /// [`Error::NotLoggedIn`] and nothing is sent. Success has no
    /// business `data`.
    pub async fn toview_clear(&self) -> Result<()> {
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/v2/history/toview/clear", self.config().api_base);
        let form = [("clean_type", "0".to_owned()), ("csrf", csrf)];
        self.post_form_with("toview_clear", &url, &form, None, None)
            .await?;
        tracing::debug!(target: "bili_api", op = "toview_clear", "ok");
        Ok(())
    }

    /// One page of watch history in `kind` (cursor `type`, unsigned).
    /// Callers must not request after [`HistoryPage::ended`]. `cursor` is
    /// the previous page's [`HistoryPage::next`]; the first page is
    /// [`HistoryCursor::default`]. An empty `business` is not sent.
    pub async fn history(&self, kind: HistoryKind, cursor: &HistoryCursor) -> Result<HistoryPage> {
        let url = format!("{}/x/web-interface/history/cursor", self.config().api_base);
        let mut params = vec![
            ("type", kind.as_param().to_owned()),
            ("ps", PREVIEW_PS.to_string()),
            ("max", cursor.max.to_string()),
            ("view_at", cursor.view_at.to_string()),
        ];
        if !cursor.business.is_empty() {
            params.push(("business", cursor.business.clone()));
        }
        let data: HistoryDataRaw = self.get_json(&url, &params).await?;
        Ok(parse_history(data, "history"))
    }

    /// First page of watch history, mapped to preview-rail items
    /// (no `kid` / `oid`; the overview must not grow a delete key).
    pub async fn history_preview(&self) -> Result<HistoryPreview> {
        let page = self
            .history(HistoryKind::All, &HistoryCursor::default())
            .await?;
        Ok(HistoryPreview {
            items: page.items.into_iter().map(PreviewItem::from).collect(),
        })
    }

    /// Numbered search over watch history (`business=all`, unsigned).
    /// A trimmed-empty `keyword` is [`Error::Decode`] and does not send.
    /// Do not send `ps`; page size matches [`PREVIEW_PS`] on the server.
    /// Empty / null `list` is an empty page, not an error. This is not
    /// the cursor endpoint: do not put `keyword` on [`Self::history`].
    /// Path is `/x/web-interface/history/search`; the old goblin URL 404s.
    pub async fn history_search(&self, keyword: &str, page: u32) -> Result<HistorySearchPage> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(Error::decode("history_search", "missing keyword"));
        }
        let url = format!("{}/x/web-interface/history/search", self.config().api_base);
        let params = [
            ("pn", page.to_string()),
            ("keyword", keyword.to_owned()),
            ("business", "all".to_owned()),
        ];
        let data: HistorySearchDataRaw = self.get_json(&url, &params).await?;
        Ok(parse_history_search(data, "history_search"))
    }

    /// Remove one history item by the composed `{business}_{kid}` key.
    /// The csrf token is read from the session cookie jar (`bili_jct`);
    /// without it the request is not sent ([`Error::NotLoggedIn`]).
    /// Success has no business `data`. This POST is not WBI-signed.
    pub async fn history_del(&self, kid: &str) -> Result<()> {
        if kid.is_empty() {
            return Err(Error::decode("history_del", "missing kid"));
        }
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/web-interface/history/delete", self.config().api_base);
        let form = [
            ("kid", kid.to_owned()),
            ("jsonp", "jsonp".to_owned()),
            ("csrf", csrf),
        ];
        self.post_form_with("history_del", &url, &form, None, None)
            .await?;
        tracing::debug!(target: "bili_api", op = "history_del", "ok");
        Ok(())
    }

    /// Clear watch history (`POST /x/v2/history/clear`, form `csrf` +
    /// `jsonp=jsonp`, plus `business` when `Some`; not WBI-signed).
    /// `None` clears every category; see [`HistoryKind::clear_businesses`].
    /// Missing csrf is [`Error::NotLoggedIn`] and nothing is sent.
    pub async fn history_clear(&self, business: Option<&str>) -> Result<()> {
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/v2/history/clear", self.config().api_base);
        let mut form = vec![("jsonp", "jsonp".to_owned())];
        if let Some(business) = business.filter(|b| !b.is_empty()) {
            form.push(("business", business.to_owned()));
        }
        form.push(("csrf", csrf));
        self.post_form_with("history_clear", &url, &form, None, None)
            .await?;
        tracing::debug!(
            target: "bili_api",
            op = "history_clear",
            business = business.unwrap_or("all"),
            "ok"
        );
        Ok(())
    }

    /// Pause (`true`) or resume (`false`) recording watch history
    /// (`POST /x/v2/history/shadow/set`, form `switch` + `csrf`; not
    /// WBI-signed). Existing records are kept. Read the state with
    /// [`Self::history_paused`]. Missing csrf is [`Error::NotLoggedIn`]
    /// and nothing is sent.
    pub async fn history_pause_set(&self, paused: bool) -> Result<()> {
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}/x/v2/history/shadow/set", self.config().api_base);
        let form = [("switch", paused.to_string()), ("csrf", csrf)];
        self.post_form_with("history_shadow_set", &url, &form, None, None)
            .await?;
        tracing::debug!(target: "bili_api", op = "history_shadow_set", paused, "ok");
        Ok(())
    }
}

pub(crate) fn fav_from_value(v: &Value) -> Option<FavFolder> {
    let title = str_field(v, "title");
    let cover = https_cover(first_str(v, &["cover", "pic"]));
    if title.is_empty() && cover.is_empty() {
        return None;
    }
    Some(FavFolder {
        id: i64_field(v, "id"),
        title: title.to_owned(),
        intro: str_field(v, "intro").to_owned(),
        cover,
        media_count: i64_field(v, "media_count"),
        attr: i64_field(v, "attr"),
        mtime: i64_field(v, "mtime").max(0),
    })
}

/// Write envelope that still maps `-111` → [`Error::CsrfInvalid`] and
/// returns `data` (possibly `null`) so [`Client::fav_folder_add`] can
/// parse the new folder. Edit / delete use [`Client::post_form_with`].
async fn post_folder_write(
    client: &Client,
    op: &'static str,
    url: &str,
    form: &[(&str, String)],
) -> Result<Value> {
    client.post_form_data(op, url, form, None, None).await
}

fn parse_fav_resources(data: FavResourceDataRaw, op: &'static str) -> FavResourcePage {
    let mut items = Vec::new();
    let mut dropped = 0u32;
    for value in data.medias.unwrap_or_default() {
        match fav_resource_from_value(&value) {
            Some(item) => items.push(item),
            None => dropped += 1,
        }
    }
    if dropped > 0 {
        tracing::debug!(
            target: "bili_api",
            op,
            dropped,
            "dropped malformed fav resources"
        );
    }
    let has_more = value_truthy(&data.has_more);
    let count = fav_resource_count(&data.info, has_more);
    let info = fav_folder_info(data.info);
    tracing::debug!(
        target: "bili_api",
        op,
        count,
        has_more,
        n = items.len(),
        "ok"
    );
    FavResourcePage {
        items,
        count,
        info,
        has_more,
    }
}

fn fav_folder_info(raw: Option<FavResourceInfoRaw>) -> Option<FavFolderInfo> {
    let raw = raw?;
    let upper = raw.upper.unwrap_or_default();
    Some(FavFolderInfo {
        id: value_i64(&raw.id),
        title: value_str(&raw.title).to_owned(),
        intro: value_str(&raw.intro).to_owned(),
        cover: https_cover(value_str(&raw.cover)),
        media_count: value_i64(&raw.media_count),
        attr: value_i64(&raw.attr),
        upper_mid: value_i64(&upper.mid),
        upper_name: value_str(&upper.name).to_owned(),
        upper_face: https_cover(value_str(&upper.face)),
        subscribed: value_i64(&raw.fav_state) == 1,
    })
}

fn value_str(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn value_truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64() == Some(1) || n.as_f64() == Some(1.0),
        Value::String(s) => s == "true" || s == "1",
        _ => false,
    }
}

/// Folder total from `info.media_count`. When that is missing, `has_more`
/// keeps pagination open (`true`) or treats the folder as empty (`false`).
fn fav_resource_count(info: &Option<FavResourceInfoRaw>, has_more: bool) -> i64 {
    let from_info = info
        .as_ref()
        .map(|i| value_i64(&i.media_count))
        .unwrap_or(0);
    if from_info > 0 {
        return from_info;
    }
    if has_more { i64::MAX } else { from_info }
}

fn join_fav_resources(op: &'static str, items: &[FavResourceKey]) -> Result<String> {
    if items.is_empty() {
        return Err(Error::decode(op, "missing resources"));
    }
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        if item.id <= 0 || item.resource_type <= 0 {
            return Err(Error::decode(op, "invalid resource key"));
        }
        parts.push(format!("{}:{}", item.id, item.resource_type));
    }
    Ok(parts.join(","))
}

fn fav_resource_from_value(v: &Value) -> Option<FavResourceItem> {
    let title = str_field(v, "title");
    let cover = https_cover(first_str(v, &["cover", "pic"]));
    if title.is_empty() && cover.is_empty() {
        return None;
    }
    let aid = i64_field(v, "id");
    Some(FavResourceItem {
        title: title.to_owned(),
        cover,
        input: playable_input(str_field(v, "bvid"), aid),
        aid,
        resource_type: i64_field(v, "type"),
        invalid: (i64_field(v, "attr") & 1) != 0,
        duration: i64_field(v, "duration").max(0),
        upper_name: v
            .get("upper")
            .map(|u| str_field(u, "name"))
            .unwrap_or("")
            .trim()
            .to_owned(),
        play_count: v
            .get("cnt_info")
            .map(|c| u64::try_from(i64_field(c, "play").max(0)).unwrap_or(0))
            .unwrap_or(0),
        fav_time: i64_field(v, "fav_time").max(0),
    })
}

fn parse_toview(data: ToviewDataRaw, op: &'static str) -> ToviewPage {
    let mut items = Vec::new();
    let mut dropped = 0u32;
    for value in data.list.unwrap_or_default() {
        match toview_from_value(&value) {
            Some(item) => items.push(item),
            None => dropped += 1,
        }
    }
    if dropped > 0 {
        tracing::debug!(
            target: "bili_api",
            op,
            dropped,
            "dropped malformed toview entries"
        );
    }
    let count = value_i64(&data.count);
    tracing::debug!(target: "bili_api", op, count, n = items.len(), "ok");
    ToviewPage { items, count }
}

fn toview_from_value(v: &Value) -> Option<ToviewItem> {
    let title = str_field(v, "title");
    let cover = https_cover(first_str(v, &["pic", "cover"]));
    if title.is_empty() && cover.is_empty() {
        return None;
    }
    let aid = i64_field(v, "aid");
    Some(ToviewItem {
        title: title.to_owned(),
        cover,
        input: playable_input(str_field(v, "bvid"), aid),
        aid,
        owner_name: v
            .get("owner")
            .map(|owner| str_field(owner, "name"))
            .unwrap_or("")
            .trim()
            .to_owned(),
        add_at: i64_field(v, "add_at").max(0),
        progress: i64_field(v, "progress"),
        duration: i64_field(v, "duration").max(0),
    })
}

fn parse_history(data: HistoryDataRaw, op: &'static str) -> HistoryPage {
    let list = data.list.unwrap_or_default();
    let ended = list.is_empty();
    let (max, view_at) = match list.last() {
        Some(last) => raw_history_cursor(last),
        None => (0, 0),
    };
    let business = data
        .cursor
        .as_ref()
        .map(|c| value_str(&c.business).to_owned())
        .unwrap_or_default();
    let items = keep_history_items(list, op);
    tracing::debug!(
        target: "bili_api",
        op,
        n = items.len(),
        ended,
        "ok"
    );
    HistoryPage {
        items,
        next: HistoryCursor {
            max,
            view_at,
            business,
        },
        ended,
    }
}

fn parse_history_search(data: HistorySearchDataRaw, op: &'static str) -> HistorySearchPage {
    let list = data.list.unwrap_or_default();
    let total = data.page.as_ref().map(|p| value_i64(&p.total)).unwrap_or(0);
    let items = keep_history_items(list, op);
    tracing::debug!(
        target: "bili_api",
        op,
        n = items.len(),
        total,
        "ok"
    );
    HistorySearchPage { items, total }
}

fn keep_history_items(list: Vec<Value>, op: &'static str) -> Vec<HistoryItem> {
    let mut items = Vec::new();
    let mut dropped = 0u32;
    for value in list {
        match history_from_value(&value) {
            Some(item) => items.push(item),
            None => dropped += 1,
        }
    }
    if dropped > 0 {
        tracing::debug!(
            target: "bili_api",
            op,
            dropped,
            "dropped malformed history entries"
        );
    }
    items
}

/// Cursor for the next request: `history.oid` and `view_at` of the raw
/// last row, including rows we later drop as malformed.
fn raw_history_cursor(v: &Value) -> (i64, i64) {
    let history = v.get("history");
    let oid = history.map(|h| i64_field(h, "oid")).unwrap_or(0);
    let view_at = {
        let top = i64_field(v, "view_at");
        if top != 0 {
            top
        } else {
            history.map(|h| i64_field(h, "view_at")).unwrap_or(0)
        }
    };
    (oid, view_at)
}

fn is_absent_or_zero_id(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Number(n) => n.as_u64() == Some(0),
        Value::String(s) => {
            let t = s.trim();
            t.is_empty() || t == "0"
        }
        _ => false,
    }
}

fn pgc_target_from_history(v: &Value, history: Option<&Value>) -> Option<PgcId> {
    if let Some(epid) = history.and_then(|h| h.get("epid"))
        && !is_absent_or_zero_id(epid)
    {
        return crate::pgc::positive_id(epid).map(PgcId::Episode);
    }
    let uri = str_field(v, "uri").trim();
    if !uri.is_empty() {
        let normalized = uri.strip_prefix("//").unwrap_or(uri);
        if let Some(ParsedInput::Pgc(pgc)) = parse_input(normalized) {
            return Some(pgc.id);
        }
    }
    v.get("kid")
        .and_then(crate::pgc::positive_id)
        .map(PgcId::Season)
}

fn history_from_value(v: &Value) -> Option<HistoryItem> {
    let title = str_field(v, "title");
    let mut cover_value = first_str(v, &["cover", "pic"]);
    if cover_value.is_empty() {
        cover_value = v
            .get("covers")
            .and_then(Value::as_array)
            .and_then(|covers| {
                covers
                    .iter()
                    .find_map(|c| c.as_str().map(str::trim).filter(|s| !s.is_empty()))
            })
            .unwrap_or("");
    }
    let cover = https_cover(cover_value);
    if title.is_empty() && cover.is_empty() {
        return None;
    }
    let history = v.get("history");
    let business = history.map(|h| str_field(h, "business")).unwrap_or("");
    let bvid = {
        let top = str_field(v, "bvid");
        if !top.is_empty() {
            top
        } else {
            history.map(|h| str_field(h, "bvid")).unwrap_or("")
        }
    };
    // `history.oid` is overloaded (avid / room id / season id) so only a
    // dedicated `aid` counts; PGC rows never fall back to archive playback.
    let aid = i64_field(v, "aid");
    let (input, pgc) = if business == "pgc" {
        (String::new(), pgc_target_from_history(v, history))
    } else {
        (playable_input(bvid, aid), None)
    };
    Some(HistoryItem {
        title: title.to_owned(),
        cover,
        input,
        kid: i64_field(v, "kid"),
        business: business.to_owned(),
        oid: history.map(|h| i64_field(h, "oid")).unwrap_or(0),
        view_at: {
            let top = i64_field(v, "view_at");
            if top != 0 {
                top
            } else {
                history.map(|h| i64_field(h, "view_at")).unwrap_or(0)
            }
        },
        author_name: str_field(v, "author_name").trim().to_owned(),
        duration: i64_field(v, "duration").max(0),
        progress: i64_field(v, "progress"),
        live_status: opt_i64_field(v, "live_status"),
        pgc,
    })
}

fn playable_input(bvid: &str, aid: i64) -> String {
    if !bvid.is_empty() && parse_input(bvid).is_some() {
        return bvid.to_owned();
    }
    if aid > 0 {
        let av = format!("av{aid}");
        if parse_input(&av).is_some() {
            return av;
        }
    }
    String::new()
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn first_str<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .map(|k| str_field(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

fn i64_field(v: &Value, key: &str) -> i64 {
    v.get(key).map(value_i64).unwrap_or(0)
}

fn opt_i64_field(v: &Value, key: &str) -> Option<i64> {
    match v.get(key)? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Value::String(value) => value.trim().parse().ok(),
        _ => None,
    }
}

fn value_i64(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const BV: &str = "BV1xx411c7mD";

    fn envelope(data: Value) -> Value {
        json!({"code": 0, "message": "0", "data": data})
    }

    fn err_body(code: i64) -> Value {
        json!({"code": code, "message": "账号未登录", "data": null})
    }

    #[test]
    fn history_article_needs_business_and_oid() {
        let row = |business: &str, oid: i64| HistoryItem {
            title: "测试专栏".into(),
            cover: String::new(),
            input: String::new(),
            kid: 1,
            business: business.into(),
            oid,
            view_at: 0,
            author_name: String::new(),
            duration: 0,
            progress: 0,
            live_status: None,
            pgc: None,
        };
        assert_eq!(
            row("article", 41358718).article(),
            Some(ArticleRef::Cv(41358718))
        );
        assert_eq!(row("article", 0).article(), None);
        assert_eq!(row("article", -3).article(), None);
        assert_eq!(row("article-list", 7).article(), None);
        assert_eq!(row("archive", 7).article(), None);
        assert_eq!(row("live", 23929781).live_room(), Some(23_929_781));
        assert_eq!(row("live", 0).live_room(), None);
        assert_eq!(row("live", -1).live_room(), None);
        assert_eq!(row("archive", 23929781).live_room(), None);
        assert_eq!(row("pgc", 333).live_room(), None);
    }

    #[test]
    fn playable_input_accepts_bvid_or_av() {
        assert_eq!(playable_input(BV, 0), BV);
        assert_eq!(playable_input("", 12345), "av12345");
        assert_eq!(playable_input("not-a-video", 0), "");
        assert_eq!(playable_input("", 0), "");
    }

    #[tokio::test]
    async fn nav_stat_parses_and_defaults() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav/stat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "dynamic_count": 4,
                "following": "12",
                "follower": 100
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let stat = mock_client(&server).await.nav_stat().await.expect("stat");
        assert_eq!(
            stat,
            NavStat {
                dynamic_count: 4,
                following: 12,
                follower: 100,
            }
        );
    }

    #[tokio::test]
    async fn nav_stat_missing_fields_are_zero() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav/stat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .mount(&server)
            .await;

        let stat = mock_client(&server).await.nav_stat().await.expect("stat");
        assert_eq!(stat, NavStat::default());
    }

    #[tokio::test]
    async fn nav_stat_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav/stat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .mount(&server)
            .await;

        let err = mock_client(&server)
            .await
            .nav_stat()
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn));
    }

    #[tokio::test]
    async fn fav_folders_parses_page() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list"))
            .and(query_param("up_mid", "42"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "count": 2,
                "list": [
                    {
                        "id": 1,
                        "title": "默认收藏夹",
                        "intro": "常用稿件",
                        "cover": "http://i0.hdslb.com/bfs/archive/a.jpg",
                        "media_count": 8,
                        "attr": 1
                    },
                    {
                        "id": 2,
                        "title": "稍后再看夹",
                        "cover": "//i0.hdslb.com/bfs/archive/b.jpg",
                        "media_count": "3",
                        "attr": "2"
                    },
                    {"id": 3}
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_folders(42, 1)
            .await
            .expect("fav");
        assert_eq!(page.count, 2);
        assert_eq!(page.folders.len(), 2);
        assert_eq!(page.folders[0].id, 1);
        assert_eq!(page.folders[0].title, "默认收藏夹");
        assert_eq!(page.folders[0].intro, "常用稿件");
        assert_eq!(
            page.folders[0].cover,
            "https://i0.hdslb.com/bfs/archive/a.jpg"
        );
        assert_eq!(page.folders[0].media_count, 8);
        assert_eq!(page.folders[0].attr, 1);
        assert!(page.folders[0].is_default());
        assert_eq!(page.folders[0].privacy(), 1);
        assert_eq!(page.folders[1].intro, "");
        assert_eq!(page.folders[1].media_count, 3);
        assert_eq!(page.folders[1].attr, 2);
        assert!(!page.folders[1].is_default());
        assert_eq!(
            page.folders[1].cover,
            "https://i0.hdslb.com/bfs/archive/b.jpg"
        );

        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/folder/created/list")
            .expect("fav folders request");
        let query = req.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "fav_folders must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "fav_folders must not be WBI-signed"
        );
    }

    #[tokio::test]
    async fn fav_folders_parses_mtime() {
        let server = MockServer::start().await;
        let cover = "http://i0.hdslb.com/bfs/archive/a.jpg";
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "count": 4,
                "list": [
                    {"id": 1, "title": "int", "cover": cover, "mtime": 1700000000},
                    {"id": 2, "title": "string", "cover": cover, "mtime": "1700000100"},
                    {"id": 3, "title": "missing", "cover": cover},
                    {"id": 4, "title": "negative", "cover": cover, "mtime": -7}
                ]
            }))))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_folders(42, 1)
            .await
            .expect("fav");
        let mtimes: Vec<i64> = page.folders.iter().map(|f| f.mtime).collect();
        assert_eq!(mtimes, [1_700_000_000, 1_700_000_100, 0, 0]);
    }

    #[tokio::test]
    async fn fav_folders_page_two_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list"))
            .and(query_param("up_mid", "42"))
            .and(query_param("pn", "2"))
            .and(query_param("ps", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "count": 21,
                "list": [
                    {
                        "id": 21,
                        "title": "第二页",
                        "cover": "http://i0.hdslb.com/bfs/archive/c.jpg",
                        "media_count": 1
                    }
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_folders(42, 2)
            .await
            .expect("page 2");
        assert_eq!(page.count, 21);
        assert_eq!(page.folders.len(), 1);
        assert_eq!(page.folders[0].id, 21);

        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/folder/created/list")
            .expect("fav folders request");
        let query = req.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "fav_folders must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "fav_folders must not be WBI-signed"
        );
    }

    #[tokio::test]
    async fn fav_folders_empty_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "count": 0,
                "list": null
            }))))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_folders(1, 1)
            .await
            .expect("empty");
        assert_eq!(page.count, 0);
        assert!(page.folders.is_empty());
    }

    #[tokio::test]
    async fn fav_folders_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .mount(&server)
            .await;

        let err = mock_client(&server)
            .await
            .fav_folders(1, 1)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn));
    }

    #[tokio::test]
    async fn fav_folders_rejects_non_positive_up_mid() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;

        let err = mock_client(&server)
            .await
            .fav_folders(0, 1)
            .await
            .expect_err("missing up_mid");
        assert!(matches!(
            err,
            Error::Decode {
                op: "fav_folders",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn fav_resources_parses_page_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .and(query_param("media_id", "77"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "20"))
            .and(query_param("order", "mtime"))
            .and(query_param("type", "0"))
            .and(query_param("tid", "0"))
            .and(query_param("platform", "web"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "info": {
                    "id": "77",
                    "title": "默认收藏夹",
                    "intro": "常用稿件",
                    "cover": "http://i0.hdslb.com/bfs/archive/f.jpg",
                    "media_count": "3",
                    "attr": 0,
                    "upper": {"mid": 42, "name": "UP", "face": "http://i0.hdslb.com/bfs/face/u.jpg"}
                },
                "medias": [
                    {
                        "id": "9",
                        "type": "2",
                        "title": "稿件",
                        "cover": "http://i0.hdslb.com/bfs/archive/a.jpg",
                        "bvid": BV,
                        "duration": 125,
                        "upper": {"mid": 42, "name": "  测试UP  "},
                        "cnt_info": {"play": "12345"},
                        "fav_time": "1700000000"
                    },
                    {
                        "id": 10,
                        "duration": "61",
                        "type": 2,
                        "attr": "9",
                        "title": "仅 aid",
                        "cover": "//i0.hdslb.com/bfs/archive/b.jpg",
                        "cnt_info": {"play": -5},
                        "fav_time": -10
                    },
                    {
                        "title": "番剧",
                        "cover": "http://i0.hdslb.com/bfs/bangumi/p.jpg"
                    },
                    {"id": 11}
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_resources(77, 1, "", FavOrder::Mtime)
            .await
            .expect("fav resources");
        assert_eq!(page.count, 3);
        assert!(!page.has_more, "missing has_more defaults to false");
        let info = page.info.expect("folder info");
        assert_eq!(info.id, 77);
        assert_eq!(info.title, "默认收藏夹");
        assert_eq!(info.intro, "常用稿件");
        assert_eq!(info.cover, "https://i0.hdslb.com/bfs/archive/f.jpg");
        assert_eq!(info.media_count, 3);
        assert_eq!(info.attr, 0);
        assert!(info.is_public());
        assert_eq!(info.upper_mid, 42);
        assert_eq!(info.upper_name, "UP");
        assert_eq!(info.upper_face, "https://i0.hdslb.com/bfs/face/u.jpg");
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.items[0].aid, 9);
        assert_eq!(page.items[0].resource_type, 2);
        assert_eq!(page.items[0].input, BV);
        assert!(page.items[0].playable());
        assert_eq!(
            page.items[0].cover,
            "https://i0.hdslb.com/bfs/archive/a.jpg"
        );
        assert_eq!(page.items[1].aid, 10);
        assert_eq!(page.items[1].resource_type, 2);
        assert_eq!(page.items[1].input, "av10");
        assert!(page.items[1].playable());
        assert!(!page.items[0].invalid, "missing attr is valid");
        assert!(page.items[1].invalid, "attr & 1 is expired");
        assert_eq!(page.items[0].duration, 125);
        assert_eq!(page.items[0].upper_name, "测试UP");
        assert_eq!(page.items[0].play_count, 12345);
        assert_eq!(page.items[0].fav_time, 1_700_000_000);
        assert_eq!(page.items[1].duration, 61, "string duration");
        assert_eq!(page.items[1].upper_name, "");
        assert_eq!(page.items[1].play_count, 0, "negative play clamps to 0");
        assert_eq!(page.items[1].fav_time, 0, "negative fav_time clamps to 0");
        assert_eq!(page.items[2].duration, 0, "missing duration");
        assert_eq!(page.items[2].upper_name, "");
        assert_eq!(page.items[2].play_count, 0);
        assert_eq!(page.items[2].fav_time, 0);
        assert!(!page.items[2].playable());
        assert_eq!(page.items[2].input, "");
        assert_eq!(page.items[2].resource_type, 0);

        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/resource/list")
            .expect("fav request");
        let query = req.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "fav_resources must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "fav_resources must not be WBI-signed"
        );
        assert!(
            !query.contains("keyword="),
            "fav_resources must not send keyword"
        );
    }

    #[tokio::test]
    async fn fav_resources_info_missing_upper_and_intro() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "info": {
                    "id": 9,
                    "title": "无简介",
                    "cover": "http://i0.hdslb.com/bfs/archive/a.jpg",
                    "media_count": 1,
                    "attr": 0
                },
                "medias": []
            }))))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_resources(9, 1, "", FavOrder::Mtime)
            .await
            .expect("info defaults");
        let info = page.info.expect("folder info");
        assert_eq!(info.id, 9);
        assert_eq!(info.title, "无简介");
        assert_eq!(info.intro, "");
        assert_eq!(info.upper_mid, 0);
        assert_eq!(info.upper_name, "");
        assert!(info.is_public());
        assert_eq!(info.cover, "https://i0.hdslb.com/bfs/archive/a.jpg");
    }

    #[tokio::test]
    async fn fav_resources_info_subscribed_from_fav_state() {
        for (fav_state, expected) in [
            (Some(json!(1)), true),
            (Some(json!("1")), true),
            (Some(json!(0)), false),
            (Some(json!("0")), false),
            (Some(json!(2)), false),
            (Some(Value::Null), false),
            (Some(json!("not-a-number")), false),
            (None, false),
        ] {
            let mut info = json!({
                "id": 9,
                "title": "别人的夹",
                "media_count": 1,
                "attr": 0,
                "upper": {"mid": 7, "name": "UP"}
            });
            if let Some(state) = fav_state.clone() {
                info["fav_state"] = state;
            }
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/v3/fav/resource/list"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(envelope(json!({"info": info, "medias": []}))),
                )
                .mount(&server)
                .await;

            let page = mock_client(&server)
                .await
                .fav_resources(9, 1, "", FavOrder::Mtime)
                .await
                .expect("info");
            let info = page.info.expect("folder info");
            assert_eq!(info.subscribed, expected, "fav_state {fav_state:?}");
        }
    }

    #[tokio::test]
    async fn fav_resources_info_string_attr() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "info": {
                    "id": 9,
                    "title": "私密夹",
                    "intro": "",
                    "media_count": 0,
                    "attr": "1",
                    "upper": {"mid": "7", "name": "UP"}
                },
                "medias": []
            }))))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_resources(9, 1, "", FavOrder::Mtime)
            .await
            .expect("string attr");
        let info = page.info.expect("folder info");
        assert_eq!(info.attr, 1);
        assert!(!info.is_public());
        assert_eq!(info.intro, "");
        assert_eq!(info.upper_mid, 7);
        assert_eq!(info.upper_name, "UP");
    }

    #[tokio::test]
    async fn fav_resources_has_more_without_count_stays_open() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "has_more": true,
                "medias": [{
                    "id": 1,
                    "title": "稿件",
                    "cover": "http://i0.hdslb.com/bfs/archive/a.jpg",
                    "bvid": BV
                }]
            }))))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_resources(1, 1, "", FavOrder::Mtime)
            .await
            .expect("open");
        assert_eq!(page.count, i64::MAX, "has_more keeps pagination open");
        assert!(page.has_more);
        assert_eq!(page.items.len(), 1);
        assert!(
            page.info.is_none(),
            "missing data.info is not a decode error"
        );
    }

    #[tokio::test]
    async fn fav_resources_empty_medias() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "info": {"media_count": 0},
                "medias": null
            }))))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_resources(1, 1, "", FavOrder::Mtime)
            .await
            .expect("empty");
        assert_eq!(page.count, 0);
        assert!(!page.has_more);
        assert!(page.items.is_empty());
        let info = page.info.expect("info object still parsed");
        assert_eq!(info.title, "");
        assert_eq!(info.intro, "");
        assert_eq!(info.upper_mid, 0);
        assert_eq!(info.upper_name, "");
        assert!(info.is_public());
    }

    #[tokio::test]
    async fn fav_resources_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .mount(&server)
            .await;

        let err = mock_client(&server)
            .await
            .fav_resources(1, 1, "", FavOrder::Mtime)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn));
    }

    #[tokio::test]
    async fn fav_resources_rejects_non_positive_media_id() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;

        let err = mock_client(&server)
            .await
            .fav_resources(0, 1, "", FavOrder::Mtime)
            .await
            .expect_err("missing media_id");
        assert!(matches!(
            err,
            Error::Decode {
                op: "fav_resources",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn fav_resources_damaged_json_is_decode() {
        let server = MockServer::start().await;
        mount_damaged(&server, "/x/v3/fav/resource/list").await;
        let err = mock_client(&server)
            .await
            .fav_resources(1, 1, "", FavOrder::Mtime)
            .await
            .expect_err("decode");
        assert!(matches!(err, Error::Decode { op: "get_json", .. }));
    }

    #[tokio::test]
    async fn fav_resources_sends_keyword_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .and(query_param("media_id", "77"))
            .and(query_param("keyword", "稿件"))
            .and(query_param("type", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "has_more": false,
                "info": {"media_count": 500},
                "medias": [{
                    "id": 1,
                    "title": "稿件",
                    "cover": "http://i0.hdslb.com/bfs/archive/a.jpg",
                    "bvid": BV
                }]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_resources(77, 1, "  稿件  ", FavOrder::Mtime)
            .await
            .expect("keyword search");
        assert!(!page.has_more, "search end is has_more, not media_count");
        assert_eq!(page.count, 500);
        assert_eq!(page.items.len(), 1);

        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/resource/list")
            .expect("fav request");
        let query = req.url.query().unwrap_or("");
        assert!(
            query.contains("keyword="),
            "non-empty keyword must be in the query"
        );
        assert!(
            !query.contains("w_rid="),
            "fav_resources must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "fav_resources must not be WBI-signed"
        );
    }

    #[tokio::test]
    async fn fav_resources_order_combines_with_keyword() {
        let server = MockServer::start().await;
        for (order, param) in [
            (FavOrder::Mtime, "mtime"),
            (FavOrder::View, "view"),
            (FavOrder::Pubtime, "pubtime"),
        ] {
            Mock::given(method("GET"))
                .and(path("/x/v3/fav/resource/list"))
                .and(query_param("order", param))
                .and(query_param("keyword", "稿件"))
                .and(query_param("type", "0"))
                .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                    "medias": []
                }))))
                .expect(1)
                .mount(&server)
                .await;
            mock_client(&server)
                .await
                .fav_resources(77, 1, "稿件", order)
                .await
                .expect("ordered search");
        }
        assert_eq!(FavOrder::default(), FavOrder::Mtime);
        assert_eq!(
            FavOrder::ALL.map(FavOrder::label),
            ["最近收藏", "最多播放", "最新投稿"]
        );
    }

    #[tokio::test]
    async fn fav_resources_blank_keyword_omits_param() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/resource/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "medias": []
            }))))
            .expect(1)
            .mount(&server)
            .await;

        mock_client(&server)
            .await
            .fav_resources(1, 1, "   ", FavOrder::Mtime)
            .await
            .expect("blank keyword");
        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/resource/list")
            .expect("fav request");
        let query = req.url.query().unwrap_or("");
        assert!(
            !query.contains("keyword="),
            "trimmed-empty keyword must be omitted"
        );
    }

    #[tokio::test]
    async fn history_preview_marks_unplayable_live() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .and(query_param("type", "all"))
            .and(query_param("ps", "20"))
            .and(query_param("max", "0"))
            .and(query_param("view_at", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": [
                    {
                        "title": "可播稿件",
                        "cover": "http://i0.hdslb.com/bfs/archive/v.jpg",
                        "history": {"bvid": BV, "oid": 111, "business": "archive"}
                    },
                    {
                        "title": "直播间",
                        "cover": "http://i0.hdslb.com/bfs/live/l.jpg",
                        "history": {"oid": 23929781, "business": "live"}
                    },
                    {
                        "title": "番剧",
                        "cover": "http://i0.hdslb.com/bfs/bangumi/p.jpg",
                        "history": {"oid": 333, "business": "pgc"}
                    },
                    {"kid": 1}
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .history_preview()
            .await
            .expect("history");
        assert_eq!(page.items.len(), 3);
        assert!(page.items[0].playable());
        assert_eq!(page.items[0].input, BV);
        assert_eq!(page.items[0].live_room, None);
        assert_eq!(page.items[1].live_room, Some(23929781));
        assert!(!page.items[1].playable());
        assert!(!page.items[2].playable());
        assert_eq!(page.items[2].pgc, None);
        assert_eq!(
            page.items[0].cover,
            "https://i0.hdslb.com/bfs/archive/v.jpg"
        );
    }

    #[tokio::test]
    async fn history_preview_empty_and_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": []
            }))))
            .mount(&server)
            .await;
        let empty = mock_client(&server)
            .await
            .history_preview()
            .await
            .expect("empty");
        assert!(empty.items.is_empty());

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .history_preview()
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn));
    }

    #[tokio::test]
    async fn toview_preview_parses_signed_page() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/v2/history/toview/web"))
            .and(query_param("pn", "1"))
            .and(query_param("ps", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "count": 1,
                "list": [
                    {
                        "title": "待看",
                        "pic": "http://i0.hdslb.com/bfs/archive/t.jpg",
                        "bvid": BV,
                        "aid": 9
                    }
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .toview_preview()
            .await
            .expect("toview");
        assert_eq!(page.count, 1);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].input, BV);
        assert!(page.items[0].playable());
        assert_eq!(
            page.items[0].cover,
            "https://i0.hdslb.com/bfs/archive/t.jpg"
        );

        let reqs = server.received_requests().await.expect("recorded");
        let toview = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v2/history/toview/web")
            .expect("toview request");
        let query = toview.url.query().unwrap_or("");
        assert!(query.contains("wts="), "toview must be WBI-signed");
        assert!(query.contains("w_rid="), "toview must be WBI-signed");
    }

    #[tokio::test]
    async fn toview_preview_empty_and_not_logged_in() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/v2/history/toview/web"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "count": 0,
                "list": null
            }))))
            .mount(&server)
            .await;
        let empty = mock_client(&server)
            .await
            .toview_preview()
            .await
            .expect("empty");
        assert_eq!(empty.count, 0);
        assert!(empty.items.is_empty());

        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/v2/history/toview/web"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .toview_preview()
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn));
    }

    #[tokio::test]
    async fn damaged_json_is_decode() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav/stat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "message": "no code"
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .nav_stat()
            .await
            .expect_err("decode");
        assert!(matches!(err, Error::Decode { op: "get_json", .. }));
    }

    async fn mount_damaged(server: &MockServer, api_path: &str) {
        Mock::given(method("GET"))
            .and(path(api_path))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "message": "no code"
            })))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn fav_and_history_damaged_json_is_decode() {
        let server = MockServer::start().await;
        mount_damaged(&server, "/x/v3/fav/folder/created/list").await;
        let err = mock_client(&server)
            .await
            .fav_folders(1, 1)
            .await
            .expect_err("decode");
        assert!(matches!(err, Error::Decode { op: "get_json", .. }));

        let server = MockServer::start().await;
        mount_damaged(&server, "/x/web-interface/history/cursor").await;
        let err = mock_client(&server)
            .await
            .history_preview()
            .await
            .expect_err("decode");
        assert!(matches!(err, Error::Decode { op: "get_json", .. }));
    }

    #[tokio::test]
    async fn toview_damaged_json_is_decode() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount_damaged(&server, "/x/v2/history/toview/web").await;
        let err = mock_client(&server)
            .await
            .toview_preview()
            .await
            .expect_err("decode");
        assert!(matches!(
            err,
            Error::Decode {
                op: "get_signed",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn toview_parses_page_aid_and_signs() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/v2/history/toview/web"))
            .and(query_param("pn", "2"))
            .and(query_param("ps", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "count": "21",
                "list": [
                    {
                        "title": "待看",
                        "pic": "http://i0.hdslb.com/bfs/archive/t.jpg",
                        "bvid": BV,
                        "aid": "9"
                    },
                    {
                        "title": "无 id",
                        "pic": "http://i0.hdslb.com/bfs/archive/u.jpg",
                        "bvid": BV
                    }
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server).await.toview(2).await.expect("toview");
        assert_eq!(page.count, 21);
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].aid, 9);
        assert_eq!(page.items[0].input, BV);
        assert!(page.items[0].playable());
        assert_eq!(page.items[0].progress, 0);
        assert_eq!(page.items[0].duration, 0);
        assert_eq!(page.items[0].watch_state(), ToviewWatchState::Unseen);
        assert_eq!(page.items[1].aid, 0);
        assert!(page.items[1].playable());

        let reqs = server.received_requests().await.expect("recorded");
        let toview = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v2/history/toview/web")
            .expect("toview request");
        let query = toview.url.query().unwrap_or("");
        assert!(query.contains("wts="), "toview must be WBI-signed");
        assert!(query.contains("w_rid="), "toview must be WBI-signed");
        assert!(
            !query.contains("keyword="),
            "toview GET must not send keyword"
        );
        assert!(
            !query.contains("viewed="),
            "toview GET must not send viewed"
        );
        assert!(!query.contains("asc="), "toview GET must not send asc");
    }

    #[tokio::test]
    async fn toview_parses_progress_and_duration() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/v2/history/toview/web"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "count": 3,
                "list": [
                    {
                        "title": "已看完",
                        "pic": "http://i0.hdslb.com/bfs/archive/a.jpg",
                        "bvid": BV,
                        "aid": 1,
                        "progress": -1,
                        "duration": 100
                    },
                    {
                        "title": "正在看",
                        "pic": "http://i0.hdslb.com/bfs/archive/b.jpg",
                        "bvid": BV,
                        "aid": 2,
                        "progress": "50",
                        "duration": "100"
                    },
                    {
                        "title": "刚看完",
                        "pic": "http://i0.hdslb.com/bfs/archive/c.jpg",
                        "bvid": BV,
                        "aid": 3,
                        "progress": 100,
                        "duration": 100
                    }
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server).await.toview(1).await.expect("toview");
        assert_eq!(page.items[0].watch_state(), ToviewWatchState::Finished);
        assert_eq!(page.items[1].watch_state(), ToviewWatchState::Watching);
        assert_eq!(page.items[2].watch_state(), ToviewWatchState::Finished);
        assert_eq!(page.items[1].progress, 50);
        assert_eq!(page.items[1].duration, 100);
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
    async fn toview_del_posts_form_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/v2/dels"))
            .and(wiremock::matchers::body_string_contains("resources=9"))
            .and(wiremock::matchers::body_string_contains("csrf="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        logged_in_client(&server)
            .await
            .toview_del(9)
            .await
            .expect("del");

        let reqs = server.received_requests().await.expect("recorded");
        let del = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v2/history/toview/v2/dels")
            .expect("del request");
        let query = del.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "toview_del must not be WBI-signed"
        );
        assert!(!query.contains("wts="), "toview_del must not be WBI-signed");
    }

    #[tokio::test]
    async fn toview_del_maps_errors() {
        let err = mock_client(&MockServer::start().await)
            .await
            .toview_del(9)
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let err = mock_client(&MockServer::start().await)
            .await
            .toview_del(0)
            .await
            .expect_err("missing aid");
        assert!(matches!(
            err,
            Error::Decode {
                op: "toview_del",
                ..
            }
        ));

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/v2/dels"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .toview_del(9)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/v2/dels"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -111,
                "message": "csrf 校验失败",
                "data": null
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .toview_del(9)
            .await
            .expect_err("csrf");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn toview_add_posts_bvid_and_csrf_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/add"))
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
            .toview_add(BV)
            .await
            .expect("add");

        let reqs = server.received_requests().await.expect("recorded");
        let add = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v2/history/toview/add")
            .expect("add request");
        let query = add.url.query().unwrap_or("");
        assert!(!query.contains("w_rid="), "toview_add must not be signed");
        assert!(!query.contains("wts="), "toview_add must not be signed");
        let body = String::from_utf8_lossy(&add.body);
        let fields: Vec<&str> = body.split('&').collect();
        assert!(fields.contains(&format!("bvid={BV}").as_str()), "bvid");
        assert!(fields.contains(&"csrf=test-bili-jct"), "csrf");
    }

    #[tokio::test]
    async fn toview_add_rejects_without_sending() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/add"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(0)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .toview_add(BV)
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let err = logged_in_client(&server)
            .await
            .toview_add("  ")
            .await
            .expect_err("empty bvid");
        assert!(
            matches!(
                err,
                Error::Decode {
                    op: "toview_add",
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn toview_add_maps_errors() {
        async fn add_with(code: i64) -> Error {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/x/v2/history/toview/add"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code,
                    "message": "x",
                    "data": null
                })))
                .expect(1)
                .mount(&server)
                .await;
            logged_in_client(&server)
                .await
                .toview_add(BV)
                .await
                .expect_err("error code")
        }
        let err = add_with(-101).await;
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let err = add_with(-111).await;
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
        let err = add_with(90001).await;
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "toview_add",
                    code: 90001,
                    ..
                }
            ),
            "{err:?}"
        );
        let err = add_with(90003).await;
        assert!(matches!(err, Error::Api { code: 90003, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn toview_del_many_posts_comma_resources_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/v2/dels"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        logged_in_client(&server)
            .await
            .toview_del_many(&[9, 8])
            .await
            .expect("del");

        let reqs = server.received_requests().await.expect("recorded");
        let del = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v2/history/toview/v2/dels")
            .expect("del request");
        let query = del.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "toview_del must not be WBI-signed"
        );
        let body = String::from_utf8_lossy(&del.body);
        let resources = body
            .split('&')
            .find(|part| part.starts_with("resources="))
            .unwrap_or("");
        assert!(
            resources == "resources=9%2C8" || resources == "resources=9,8",
            "comma-separated aids"
        );
    }

    #[tokio::test]
    async fn toview_del_many_rejects_empty_or_illegal_without_sending() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/v2/dels"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(0)
            .mount(&server)
            .await;
        let client = logged_in_client(&server).await;
        let empty = client.toview_del_many(&[]).await.expect_err("empty");
        assert!(matches!(
            empty,
            Error::Decode {
                op: "toview_del",
                ..
            }
        ));
        let illegal = client.toview_del_many(&[9, 0]).await.expect_err("illegal");
        assert!(matches!(
            illegal,
            Error::Decode {
                op: "toview_del",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn toview_clear_posts_clean_type_zero_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/clear"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;
        logged_in_client(&server)
            .await
            .toview_clear()
            .await
            .expect("clear");
        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v2/history/toview/clear")
            .expect("clear request");
        let query = req.url.query().unwrap_or("");
        assert!(!query.contains("w_rid="), "toview_clear must not be signed");
        assert!(!query.contains("wts="), "toview_clear must not be signed");
        let body = String::from_utf8_lossy(&req.body);
        let fields: Vec<&str> = body.split('&').collect();
        assert!(fields.contains(&"clean_type=0"), "clean_type");
        assert!(fields.contains(&"csrf=test-bili-jct"), "csrf");
    }

    #[tokio::test]
    async fn toview_clear_maps_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/toview/clear"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(0)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .toview_clear()
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        for (code, csrf) in [(-101, false), (-111, true)] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/x/v2/history/toview/clear"))
                .respond_with(ResponseTemplate::new(200).set_body_json(err_body(code)))
                .expect(1)
                .mount(&server)
                .await;
            let err = logged_in_client(&server)
                .await
                .toview_clear()
                .await
                .expect_err("error code");
            if csrf {
                assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
            } else {
                assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
            }
        }
    }

    #[test]
    fn toview_watch_state_classifies_progress() {
        fn item(progress: i64, duration: i64) -> ToviewItem {
            ToviewItem {
                title: "t".into(),
                cover: String::new(),
                input: BV.into(),
                aid: 1,
                owner_name: String::new(),
                add_at: 0,
                progress,
                duration,
            }
        }
        assert_eq!(item(-1, 100).watch_state(), ToviewWatchState::Finished);
        assert_eq!(item(50, 100).watch_state(), ToviewWatchState::Watching);
        assert_eq!(item(0, 100).watch_state(), ToviewWatchState::Unseen);
        assert_eq!(item(100, 100).watch_state(), ToviewWatchState::Finished);
        assert_eq!(item(120, 100).watch_state(), ToviewWatchState::Finished);
        assert_eq!(item(10, 0).watch_state(), ToviewWatchState::Watching);
        assert_eq!(item(0, 0).watch_state(), ToviewWatchState::Unseen);
    }

    #[test]
    fn toview_parses_library_fields_defensively() {
        let item = toview_from_value(&json!({
            "title": "video",
            "owner": {"name": "  uploader  "},
            "add_at": "123",
            "duration": "-5",
            "progress": "-1"
        }))
        .expect("valid item");
        assert_eq!(item.owner_name, "uploader");
        assert_eq!(item.add_at, 123);
        assert_eq!(item.duration, 0);
        assert_eq!(item.progress, -1);

        let missing = toview_from_value(&json!({"title": "video"})).expect("valid item");
        assert_eq!(missing.owner_name, "");
        assert_eq!(missing.add_at, 0);
        assert_eq!(missing.duration, 0);
    }

    #[test]
    fn history_parses_library_fields_and_cover_fallback() {
        let item = history_from_value(&json!({
            "title": "article",
            "covers": ["//i.example/cover.jpg"],
            "author_name": "  author  ",
            "duration": "-4",
            "progress": "-1",
            "live_status": "0"
        }))
        .expect("valid item");
        assert_eq!(item.cover, "https://i.example/cover.jpg");
        assert_eq!(item.author_name, "author");
        assert_eq!(item.duration, 0);
        assert_eq!(item.progress, -1);
        assert_eq!(item.live_status, Some(0));
        assert_eq!(item.watch_state(), ToviewWatchState::Finished);

        let live = history_from_value(&json!({
            "title": "live",
            "live_status": 1
        }))
        .expect("valid item");
        assert_eq!(live.live_status, Some(1));
        let missing = history_from_value(&json!({"title": "video"})).expect("valid item");
        assert_eq!(missing.live_status, None);
        assert_eq!(missing.author_name, "");
    }

    #[test]
    fn history_delete_kid_requires_both_fields() {
        let item = HistoryItem {
            title: "t".into(),
            cover: String::new(),
            input: BV.into(),
            kid: 11,
            business: "archive".into(),
            oid: 11,
            view_at: 1,
            author_name: String::new(),
            duration: 0,
            progress: 0,
            live_status: None,
            pgc: None,
        };
        assert_eq!(item.delete_kid().as_deref(), Some("archive_11"));
        assert!(
            HistoryItem {
                kid: 0,
                ..item.clone()
            }
            .delete_kid()
            .is_none()
        );
        assert!(
            HistoryItem {
                business: String::new(),
                ..item
            }
            .delete_kid()
            .is_none()
        );
    }

    #[tokio::test]
    async fn history_pages_by_cursor_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .and(query_param("type", "all"))
            .and(query_param("ps", "20"))
            .and(query_param("max", "0"))
            .and(query_param("view_at", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": [
                    {
                        "title": "可播稿件",
                        "cover": "http://i0.hdslb.com/bfs/archive/v.jpg",
                        "kid": 11,
                        "view_at": 100,
                        "history": {"bvid": BV, "oid": 111, "business": "archive"}
                    },
                    {
                        "kid": 99,
                        "view_at": 50,
                        "history": {"oid": 999, "business": "archive"}
                    }
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .and(query_param("type", "all"))
            .and(query_param("max", "999"))
            .and(query_param("view_at", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": []
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .history(HistoryKind::All, &HistoryCursor::default())
            .await
            .expect("page 1");
        assert!(!page.ended);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].input, BV);
        assert!(page.items[0].playable());
        assert_eq!(page.items[0].kid, 11);
        assert_eq!(page.items[0].business, "archive");
        assert_eq!(page.items[0].oid, 111);
        assert_eq!(page.items[0].delete_kid().as_deref(), Some("archive_11"));
        assert_eq!(
            page.next.max, 999,
            "cursor must come from the raw last row, not the kept item"
        );
        assert_eq!(page.next.view_at, 50);
        assert!(page.next.business.is_empty(), "no data.cursor");

        let empty = client
            .history(HistoryKind::All, &page.next)
            .await
            .expect("page 2");
        assert!(empty.ended);
        assert!(empty.items.is_empty());

        let reqs = server.received_requests().await.expect("recorded");
        for req in reqs.iter().filter(|r| r.url.path().contains("history")) {
            let query = req.url.query().unwrap_or("");
            assert!(
                !query.contains("w_rid="),
                "history GET must not be WBI-signed"
            );
            assert!(
                !query.contains("wts="),
                "history GET must not be WBI-signed"
            );
        }
    }

    #[tokio::test]
    async fn history_kind_and_cursor_business_are_sent() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .and(query_param("type", "archive"))
            .and(query_param("max", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "cursor": {"max": 5, "view_at": 70, "business": "archive", "ps": 20},
                "list": [{
                    "title": "可播稿件",
                    "kid": 5,
                    "view_at": 70,
                    "history": {"bvid": BV, "oid": 5, "business": "archive"}
                }]
            }))))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .and(query_param("type", "archive"))
            .and(query_param("max", "5"))
            .and(query_param("view_at", "70"))
            .and(query_param("business", "archive"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": []
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let first = HistoryCursor::default();
        let page = client
            .history(HistoryKind::Archive, &first)
            .await
            .expect("page 1");
        assert_eq!(
            page.next,
            HistoryCursor {
                max: 5,
                view_at: 70,
                business: "archive".into()
            }
        );
        let end = client
            .history(HistoryKind::Archive, &page.next)
            .await
            .expect("page 2");
        assert!(end.ended);

        let reqs = server.received_requests().await.expect("recorded");
        assert!(
            !reqs[0].url.query().unwrap_or("").contains("business="),
            "empty business must not be sent"
        );
        assert_eq!(
            HistoryKind::ALL.map(HistoryKind::as_param),
            ["all", "archive", "live", "article"]
        );
        assert_eq!(
            HistoryKind::Archive.clear_businesses(),
            &[Some("archive"), Some("pgc"), Some("cheese")]
        );
        assert_eq!(HistoryKind::All.clear_businesses(), &[None]);
    }

    #[tokio::test]
    async fn history_clear_posts_business_only_when_given() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/clear"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(2)
            .mount(&server)
            .await;
        let client = logged_in_client(&server).await;
        client.history_clear(None).await.expect("clear all");
        client
            .history_clear(Some("live"))
            .await
            .expect("clear live");

        let reqs = server.received_requests().await.expect("recorded");
        let bodies: Vec<String> = reqs
            .iter()
            .filter(|r| r.url.path() == "/x/v2/history/clear")
            .map(|r| {
                let query = r.url.query().unwrap_or("");
                assert!(
                    !query.contains("w_rid="),
                    "history_clear must not be signed"
                );
                assert!(!query.contains("wts="), "history_clear must not be signed");
                String::from_utf8_lossy(&r.body).into_owned()
            })
            .collect();
        assert_eq!(bodies.len(), 2);
        let all: Vec<&str> = bodies[0].split('&').collect();
        assert!(all.contains(&"jsonp=jsonp"));
        assert!(all.contains(&"csrf=test-bili-jct"));
        assert!(
            !bodies[0].contains("business="),
            "clear-all sends no business"
        );
        let live: Vec<&str> = bodies[1].split('&').collect();
        assert!(live.contains(&"business=live"));
    }

    #[tokio::test]
    async fn history_pause_set_posts_switch() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v2/history/shadow/set"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(2)
            .mount(&server)
            .await;
        let client = logged_in_client(&server).await;
        client.history_pause_set(true).await.expect("pause");
        client.history_pause_set(false).await.expect("resume");
        let reqs = server.received_requests().await.expect("recorded");
        let bodies: Vec<String> = reqs
            .iter()
            .filter(|r| r.url.path() == "/x/v2/history/shadow/set")
            .map(|r| {
                assert!(!r.url.query().unwrap_or("").contains("w_rid="));
                String::from_utf8_lossy(&r.body).into_owned()
            })
            .collect();
        assert!(bodies[0].split('&').any(|f| f == "switch=true"));
        assert!(bodies[1].split('&').any(|f| f == "switch=false"));
        assert!(bodies[0].split('&').any(|f| f == "csrf=test-bili-jct"));
    }

    #[tokio::test]
    async fn history_writes_map_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(0)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let err = client.history_clear(None).await.expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let err = client.history_pause_set(true).await.expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        for (endpoint, code) in [
            ("/x/v2/history/clear", -101),
            ("/x/v2/history/clear", -111),
            ("/x/v2/history/shadow/set", -101),
            ("/x/v2/history/shadow/set", -111),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_json(err_body(code)))
                .expect(1)
                .mount(&server)
                .await;
            let client = logged_in_client(&server).await;
            let err = if endpoint.ends_with("clear") {
                client.history_clear(Some("archive")).await
            } else {
                client.history_pause_set(false).await
            }
            .expect_err("error code");
            if code == -111 {
                assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
            } else {
                assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
            }
        }
    }

    #[tokio::test]
    async fn history_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .history(HistoryKind::All, &HistoryCursor::default())
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn));
    }

    #[tokio::test]
    async fn history_del_posts_form_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/web-interface/history/delete"))
            .and(wiremock::matchers::body_string_contains("kid=archive_11"))
            .and(wiremock::matchers::body_string_contains("jsonp=jsonp"))
            .and(wiremock::matchers::body_string_contains("csrf="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        logged_in_client(&server)
            .await
            .history_del("archive_11")
            .await
            .expect("del");

        let reqs = server.received_requests().await.expect("recorded");
        let del = reqs
            .iter()
            .find(|r| r.url.path() == "/x/web-interface/history/delete")
            .expect("del request");
        let query = del.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "history_del must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "history_del must not be WBI-signed"
        );
    }

    #[tokio::test]
    async fn history_del_maps_errors() {
        let err = mock_client(&MockServer::start().await)
            .await
            .history_del("archive_11")
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let err = mock_client(&MockServer::start().await)
            .await
            .history_del("")
            .await
            .expect_err("missing kid");
        assert!(matches!(
            err,
            Error::Decode {
                op: "history_del",
                ..
            }
        ));

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/web-interface/history/delete"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .history_del("archive_11")
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/web-interface/history/delete"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -111,
                "message": "csrf 校验失败",
                "data": null
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .history_del("archive_11")
            .await
            .expect_err("csrf");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn history_search_pages_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/search"))
            .and(query_param("pn", "1"))
            .and(query_param("keyword", "稿件"))
            .and(query_param("business", "all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": [
                    {
                        "title": "可播稿件",
                        "cover": "http://i0.hdslb.com/bfs/archive/v.jpg",
                        "kid": 11,
                        "view_at": 100,
                        "history": {"bvid": BV, "oid": 111, "business": "archive"}
                    },
                    {
                        "title": "直播间",
                        "cover": "http://i0.hdslb.com/bfs/live/l.jpg",
                        "kid": 99,
                        "view_at": 50,
                        "history": {"oid": 23929781, "business": "live"}
                    }
                ],
                "page": {"total": "40"}
            }))))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/search"))
            .and(query_param("pn", "2"))
            .and(query_param("keyword", "稿件"))
            .and(query_param("business", "all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": [],
                "page": {"total": 40}
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .history_search("  稿件  ", 1)
            .await
            .expect("search page 1");
        assert_eq!(page.total, 40);
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].input, BV);
        assert!(page.items[0].playable());
        assert_eq!(page.items[0].kid, 11);
        assert_eq!(page.items[0].business, "archive");
        assert_eq!(page.items[0].delete_kid().as_deref(), Some("archive_11"));
        assert!(!page.items[1].playable(), "live oid must not become aid");
        assert_eq!(page.items[1].live_room(), Some(23_929_781));
        assert_eq!(page.items[1].delete_kid().as_deref(), Some("live_99"));

        let empty = client
            .history_search("稿件", 2)
            .await
            .expect("search page 2");
        assert_eq!(empty.total, 40);
        assert!(empty.items.is_empty());

        let reqs = server.received_requests().await.expect("recorded");
        let searches: Vec<_> = reqs
            .iter()
            .filter(|r| r.url.path() == "/x/web-interface/history/search")
            .collect();
        assert_eq!(searches.len(), 2);
        for req in searches {
            let query = req.url.query().unwrap_or("");
            assert!(
                !query.contains("w_rid="),
                "history_search must not be WBI-signed"
            );
            assert!(
                !query.contains("wts="),
                "history_search must not be WBI-signed"
            );
            assert!(!query.contains("ps="), "history_search must not send ps");
        }
    }

    #[tokio::test]
    async fn history_search_empty_keyword_does_not_send() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        for keyword in ["", "   "] {
            let err = client
                .history_search(keyword, 1)
                .await
                .expect_err("missing keyword");
            assert!(matches!(
                err,
                Error::Decode {
                    op: "history_search",
                    ..
                }
            ));
        }
    }

    #[tokio::test]
    async fn history_search_empty_list_and_missing_total() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": null
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .history_search("foo", 1)
            .await
            .expect("empty");
        assert!(page.items.is_empty());
        assert_eq!(page.total, 0);
    }

    #[tokio::test]
    async fn history_search_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .history_search("foo", 1)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn));
    }

    #[tokio::test]
    async fn fav_resources_del_posts_form_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/resource/batch-deal"))
            .and(wiremock::matchers::body_string_contains("resources=9"))
            .and(wiremock::matchers::body_string_contains("del_media_ids=77"))
            .and(wiremock::matchers::body_string_contains("add_media_ids="))
            .and(wiremock::matchers::body_string_contains("csrf="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        logged_in_client(&server)
            .await
            .fav_resources_del(77, 9, 2)
            .await
            .expect("del");

        let reqs = server.received_requests().await.expect("recorded");
        let del = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/resource/batch-deal")
            .expect("del request");
        let query = del.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "fav_resources_del must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "fav_resources_del must not be WBI-signed"
        );
        let body = String::from_utf8_lossy(&del.body);
        assert!(
            body.contains("resources=9%3A2") || body.contains("resources=9:2"),
            "resources must be aid:type"
        );
    }

    #[tokio::test]
    async fn fav_resources_del_maps_errors() {
        let err = mock_client(&MockServer::start().await)
            .await
            .fav_resources_del(77, 9, 2)
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/resource/batch-deal"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        for (media_id, aid, resource_type) in [(0, 9, 2), (77, 0, 2), (77, 9, 0)] {
            let err = client
                .fav_resources_del(media_id, aid, resource_type)
                .await
                .expect_err("illegal id");
            assert!(matches!(
                err,
                Error::Decode {
                    op: "fav_resources_del",
                    ..
                }
            ));
        }

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/resource/batch-deal"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_resources_del(77, 9, 2)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/resource/batch-deal"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -111,
                "message": "csrf 校验失败",
                "data": null
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_resources_del(77, 9, 2)
            .await
            .expect_err("csrf");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn fav_resources_copy_and_move_post_form_without_wbi() {
        let items = [
            FavResourceKey {
                id: 9,
                resource_type: 2,
            },
            FavResourceKey {
                id: 10,
                resource_type: 21,
            },
        ];
        for (is_copy, expected_path) in [
            (true, "/x/v3/fav/resource/copy"),
            (false, "/x/v3/fav/resource/move"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(expected_path))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0,
                    "message": "0"
                })))
                .expect(1)
                .mount(&server)
                .await;

            let client = logged_in_client(&server).await;
            if is_copy {
                client
                    .fav_resources_copy(77, 88, &items)
                    .await
                    .expect("copy");
            } else {
                client
                    .fav_resources_move(77, 88, &items)
                    .await
                    .expect("move");
            }

            let reqs = server.received_requests().await.expect("recorded");
            let req = reqs
                .iter()
                .find(|r| r.url.path() == expected_path)
                .expect("transfer request");
            let query = req.url.query().unwrap_or("");
            assert!(!query.contains("w_rid="), "must not be WBI-signed");
            assert!(!query.contains("wts="), "must not be WBI-signed");
            let body = String::from_utf8_lossy(&req.body);
            let pairs: Vec<(String, String)> = url::form_urlencoded::parse(&req.body)
                .into_owned()
                .collect();
            assert!(
                pairs.contains(&("src_media_id".into(), "77".into())),
                "{body}"
            );
            assert!(
                pairs.contains(&("tar_media_id".into(), "88".into())),
                "{body}"
            );
            assert!(pairs.contains(&("mid".into(), "12345".into())), "{body}");
            assert!(
                pairs.contains(&("resources".into(), "9:2,10:21".into())),
                "{body}"
            );
            assert!(pairs.contains(&("platform".into(), "web".into())), "{body}");
            assert!(
                pairs.contains(&("csrf".into(), "test-bili-jct".into())),
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn fav_resources_copy_and_move_validate_and_map_errors() {
        let valid = [FavResourceKey {
            id: 9,
            resource_type: 2,
        }];
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;

        let client = logged_in_client(&server).await;
        for bad in [
            client.fav_resources_copy(0, 88, &valid).await,
            client.fav_resources_copy(77, 0, &valid).await,
            client.fav_resources_copy(77, 77, &valid).await,
            client.fav_resources_copy(77, 88, &[]).await,
            client
                .fav_resources_copy(
                    77,
                    88,
                    &[FavResourceKey {
                        id: 0,
                        resource_type: 2,
                    }],
                )
                .await,
            client
                .fav_resources_move(
                    77,
                    88,
                    &[FavResourceKey {
                        id: 9,
                        resource_type: 0,
                    }],
                )
                .await,
            client.fav_resources_move(77, 77, &valid).await,
        ] {
            let err = bad.expect_err("invalid args");
            assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        }

        let no_cookies = mock_client(&server).await;
        assert!(matches!(
            no_cookies.fav_resources_copy(77, 88, &valid).await,
            Err(Error::NotLoggedIn)
        ));
        let no_mid = mock_client(&server).await;
        no_mid.insert_cookie("SESSDATA", "s");
        no_mid.insert_cookie("bili_jct", "c");
        assert!(matches!(
            no_mid.fav_resources_move(77, 88, &valid).await,
            Err(Error::NotLoggedIn)
        ));

        for (code, is_copy) in [(-101, true), (-111, false), (11010, true)] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code,
                    "message": "err",
                    "data": null
                })))
                .expect(1)
                .mount(&server)
                .await;
            let client = logged_in_client(&server).await;
            let err = if is_copy {
                client.fav_resources_copy(77, 88, &valid).await
            } else {
                client.fav_resources_move(77, 88, &valid).await
            }
            .expect_err("api error");
            match code {
                -101 => assert!(matches!(err, Error::NotLoggedIn), "{err:?}"),
                -111 => assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}"),
                11010 => assert!(matches!(err, Error::Api { code: 11010, .. }), "{err:?}"),
                _ => unreachable!(),
            }
        }
    }

    #[tokio::test]
    async fn fav_resources_batch_del_posts_comma_resources_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/resource/batch-deal"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        logged_in_client(&server)
            .await
            .fav_resources_batch_del(
                77,
                &[
                    FavResourceKey {
                        id: 9,
                        resource_type: 2,
                    },
                    FavResourceKey {
                        id: 10,
                        resource_type: 2,
                    },
                ],
            )
            .await
            .expect("batch del");

        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/resource/batch-deal")
            .expect("batch-deal request");
        assert!(!req.url.query().unwrap_or("").contains("w_rid="));
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(&req.body)
            .into_owned()
            .collect();
        assert!(pairs.contains(&("resources".into(), "9:2,10:2".into())));
        assert!(pairs.contains(&("add_media_ids".into(), String::new())));
        assert!(pairs.contains(&("del_media_ids".into(), "77".into())));
        assert!(pairs.contains(&("csrf".into(), "test-bili-jct".into())));
    }

    #[tokio::test]
    async fn fav_resources_clean_posts_form_without_wbi_and_maps_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/resource/clean"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        logged_in_client(&server)
            .await
            .fav_resources_clean(77)
            .await
            .expect("clean");
        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/resource/clean")
            .expect("clean request");
        assert!(!req.url.query().unwrap_or("").contains("w_rid="));
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(&req.body)
            .into_owned()
            .collect();
        assert!(pairs.contains(&("media_id".into(), "77".into())));
        assert!(pairs.contains(&("platform".into(), "web".into())));
        assert!(pairs.contains(&("csrf".into(), "test-bili-jct".into())));

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/resource/clean"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;
        assert!(matches!(
            logged_in_client(&server).await.fav_resources_clean(0).await,
            Err(Error::Decode {
                op: "fav_resources_clean",
                ..
            })
        ));
        assert!(matches!(
            mock_client(&server).await.fav_resources_clean(77).await,
            Err(Error::NotLoggedIn)
        ));
    }

    #[test]
    fn fav_folder_is_default_from_attr_bit() {
        let folder = |attr| FavFolder {
            id: 1,
            title: "t".into(),
            intro: String::new(),
            cover: String::new(),
            media_count: 0,
            attr,
            mtime: 0,
        };
        assert!(folder(0).is_default());
        assert!(folder(1).is_default());
        assert!(!folder(2).is_default());
        assert!(!folder(3).is_default());
        assert_eq!(folder(0).privacy(), 0);
        assert_eq!(folder(1).privacy(), 1);
        assert_eq!(folder(2).privacy(), 0);
        assert_eq!(folder(3).privacy(), 1);
        assert!(folder(0).is_public());
        assert!(!folder(1).is_public());
        assert!(folder(2).is_public());
        assert!(!folder(3).is_public());
    }

    #[test]
    fn fav_folder_info_is_public_from_attr_bit() {
        let info = |attr| FavFolderInfo {
            id: 1,
            title: "t".into(),
            intro: String::new(),
            cover: String::new(),
            media_count: 0,
            attr,
            upper_mid: 0,
            upper_name: String::new(),
            upper_face: String::new(),
            subscribed: false,
        };
        assert!(info(0).is_public());
        assert!(!info(1).is_public());
        assert!(info(2).is_public());
        assert!(!info(3).is_public());
        assert!(info(0).is_default());
        assert!(info(1).is_default());
        assert!(!info(2).is_default());
        assert!(!info(3).is_default());
        assert_eq!(info(0).privacy(), 0);
        assert_eq!(info(1).privacy(), 1);
        assert_eq!(info(2).privacy(), 0);
        assert_eq!(info(3).privacy(), 1);
    }

    #[tokio::test]
    async fn fav_folder_add_posts_form_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/add"))
            .and(wiremock::matchers::body_string_contains("title="))
            .and(wiremock::matchers::body_string_contains("intro="))
            .and(wiremock::matchers::body_string_contains("privacy=0"))
            .and(wiremock::matchers::body_string_contains("cover="))
            .and(wiremock::matchers::body_string_contains("csrf="))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "id": "88",
                "title": "新夹",
                "cover": "http://i0.hdslb.com/bfs/archive/n.jpg",
                "media_count": 0,
                "attr": "2"
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let folder = logged_in_client(&server)
            .await
            .fav_folder_add("  新夹  ")
            .await
            .expect("add");
        assert_eq!(folder.id, 88);
        assert_eq!(folder.title, "新夹");
        assert_eq!(folder.cover, "https://i0.hdslb.com/bfs/archive/n.jpg");
        assert_eq!(folder.intro, "");
        assert_eq!(folder.media_count, 0);
        assert_eq!(folder.attr, 2);
        assert_eq!(folder.mtime, 0, "a reply without mtime still parses");
        assert!(!folder.is_default());

        let reqs = server.received_requests().await.expect("recorded");
        let add = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/folder/add")
            .expect("add request");
        let query = add.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "fav_folder_add must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "fav_folder_add must not be WBI-signed"
        );
        let body = String::from_utf8_lossy(&add.body);
        assert!(
            body.contains("title=%E6%96%B0%E5%A4%B9") || body.contains("title=新夹"),
            "title must be trimmed"
        );
    }

    #[tokio::test]
    async fn fav_folder_add_maps_errors() {
        let err = mock_client(&MockServer::start().await)
            .await
            .fav_folder_add("夹")
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/add"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        for title in ["", "   "] {
            let err = client.fav_folder_add(title).await.expect_err("empty title");
            assert!(matches!(
                err,
                Error::Decode {
                    op: "fav_folder_add",
                    ..
                }
            ));
        }

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/add"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_folder_add("夹")
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/add"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -111,
                "message": "csrf 校验失败",
                "data": null
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_folder_add("夹")
            .await
            .expect_err("csrf");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/add"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_folder_add("夹")
            .await
            .expect_err("missing folder");
        assert!(matches!(
            err,
            Error::Decode {
                op: "fav_folder_add",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn fav_folder_edit_posts_form_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/edit"))
            .and(wiremock::matchers::body_string_contains("media_id=88"))
            .and(wiremock::matchers::body_string_contains("intro=keep-intro"))
            .and(wiremock::matchers::body_string_contains("cover=keep-cover"))
            .and(wiremock::matchers::body_string_contains("privacy=1"))
            .and(wiremock::matchers::body_string_contains("csrf="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        logged_in_client(&server)
            .await
            .fav_folder_edit(88, "改名", "keep-intro", "keep-cover", 1)
            .await
            .expect("edit");

        let reqs = server.received_requests().await.expect("recorded");
        let edit = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/folder/edit")
            .expect("edit request");
        let query = edit.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "fav_folder_edit must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "fav_folder_edit must not be WBI-signed"
        );
    }

    #[tokio::test]
    async fn fav_folder_edit_maps_errors() {
        let err = mock_client(&MockServer::start().await)
            .await
            .fav_folder_edit(88, "改名", "", "", 0)
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/edit"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        for (media_id, title, privacy) in [
            (0, "改名", 0),
            (88, "", 0),
            (88, "   ", 0),
            (88, "改名", -1),
            (88, "改名", 2),
        ] {
            let err = client
                .fav_folder_edit(media_id, title, "keep", "cover", privacy)
                .await
                .expect_err("illegal");
            assert!(matches!(
                err,
                Error::Decode {
                    op: "fav_folder_edit",
                    ..
                }
            ));
        }

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/edit"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_folder_edit(88, "改名", "", "", 0)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/edit"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -111,
                "message": "csrf 校验失败",
                "data": null
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_folder_edit(88, "改名", "", "", 0)
            .await
            .expect_err("csrf");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn fav_folder_del_posts_form_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/del"))
            .and(wiremock::matchers::body_string_contains("media_ids=88"))
            .and(wiremock::matchers::body_string_contains("platform=web"))
            .and(wiremock::matchers::body_string_contains("csrf="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;

        logged_in_client(&server)
            .await
            .fav_folder_del(88)
            .await
            .expect("del");

        let reqs = server.received_requests().await.expect("recorded");
        let del = reqs
            .iter()
            .find(|r| r.url.path() == "/x/v3/fav/folder/del")
            .expect("del request");
        let query = del.url.query().unwrap_or("");
        assert!(
            !query.contains("w_rid="),
            "fav_folder_del must not be WBI-signed"
        );
        assert!(
            !query.contains("wts="),
            "fav_folder_del must not be WBI-signed"
        );
    }

    #[tokio::test]
    async fn fav_folder_del_maps_errors() {
        let err = mock_client(&MockServer::start().await)
            .await
            .fav_folder_del(88)
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/del"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({}))))
            .expect(0)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .fav_folder_del(0)
            .await
            .expect_err("missing media_id");
        assert!(matches!(
            err,
            Error::Decode {
                op: "fav_folder_del",
                ..
            }
        ));

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/del"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_folder_del(88)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/v3/fav/folder/del"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -111,
                "message": "csrf 校验失败",
                "data": null
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = logged_in_client(&server)
            .await
            .fav_folder_del(88)
            .await
            .expect_err("csrf");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
    }

    #[test]
    fn history_pgc_projection_priority_and_malformed_cases() {
        let epid_wins = history_from_value(&json!({
            "title": "百妖谱",
            "cover": "http://i0.hdslb.com/bfs/bangumi/a.jpg",
            "uri": "https://www.bilibili.com/bangumi/play/ss26193",
            "kid": 26193,
            "view_at": 1592985807,
            "history": {"oid": 370908663, "epid": 326789, "bvid": "", "business": "pgc"}
        }))
        .expect("epid wins");
        assert!(!epid_wins.playable());
        assert_eq!(epid_wins.pgc, Some(PgcId::Episode(326789)));
        assert_eq!(epid_wins.delete_kid().as_deref(), Some("pgc_26193"));

        let epid_str = history_from_value(&json!({
            "title": "字符串 epid",
            "kid": 26193,
            "history": {"oid": 370908663, "epid": "606591", "business": "pgc"}
        }))
        .expect("string epid");
        assert_eq!(epid_str.pgc, Some(PgcId::Episode(606591)));

        let uri_ep = history_from_value(&json!({
            "title": "uri ep",
            "uri": "https://www.bilibili.com/bangumi/play/ep12345?t=99",
            "kid": 26193,
            "history": {"oid": 111, "epid": 0, "business": "pgc"}
        }))
        .expect("uri ep");
        assert_eq!(uri_ep.pgc, Some(PgcId::Episode(12345)));

        let uri_proto_rel = history_from_value(&json!({
            "title": "协议相对 uri",
            "uri": "//www.bilibili.com/bangumi/play/ss26193",
            "kid": 0,
            "history": {"oid": 111, "epid": "0", "business": "pgc"}
        }))
        .expect("protocol-relative uri");
        assert_eq!(uri_proto_rel.pgc, Some(PgcId::Season(26193)));

        let kid_fallback = history_from_value(&json!({
            "title": "kid 回退",
            "uri": "bilibili://pgc/season/26193",
            "kid": "42290",
            "history": {"oid": 111, "epid": null, "business": "pgc"}
        }))
        .expect("kid fallback");
        assert_eq!(kid_fallback.pgc, Some(PgcId::Season(42290)));

        for bad_epid in [
            json!(-1),
            json!(12.5),
            json!(0.0),
            json!("abc"),
            json!("18446744073709551616"),
        ] {
            let malformed = history_from_value(&json!({
                "title": "异常 epid",
                "uri": "https://www.bilibili.com/bangumi/play/ss26193",
                "kid": 26193,
                "history": {"oid": 111, "epid": bad_epid, "business": "pgc"}
            }))
            .expect("malformed row kept as unplayable");
            assert_eq!(
                malformed.pgc, None,
                "non-zero malformed epid must not fall back"
            );
            assert!(!malformed.playable());
        }

        let evil_uri = history_from_value(&json!({
            "title": "伪造域",
            "uri": "//evil.example/bangumi/play/ep1",
            "kid": 0,
            "history": {"oid": 999, "epid": 0, "business": "pgc"}
        }))
        .expect("evil uri");
        assert_eq!(evil_uri.pgc, None);

        let oid_only = history_from_value(&json!({
            "title": "仅 oid",
            "history": {"oid": 333, "business": "pgc"}
        }))
        .expect("oid only");
        assert_eq!(oid_only.pgc, None);
        assert!(!oid_only.playable());

        let pgc_with_bvid = history_from_value(&json!({
            "title": "带 bvid 的 pgc",
            "aid": 999,
            "kid": 42290,
            "history": {"oid": 999, "bvid": BV, "epid": 606591, "business": "pgc"}
        }))
        .expect("pgc with bvid");
        assert!(pgc_with_bvid.input.is_empty());
        assert!(!pgc_with_bvid.playable());
        assert_eq!(pgc_with_bvid.pgc, Some(PgcId::Episode(606591)));

        let cheese = history_from_value(&json!({
            "title": "课堂",
            "uri": "https://www.bilibili.com/bangumi/play/ep1",
            "kid": 55,
            "history": {"oid": 1, "epid": 2, "business": "cheese"}
        }))
        .expect("cheese");
        assert_eq!(cheese.pgc, None);
        assert!(!cheese.playable());

        let archive = history_from_value(&json!({
            "title": "普通稿件",
            "uri": "https://www.bilibili.com/bangumi/play/ep1",
            "kid": 11,
            "history": {"oid": 11, "bvid": BV, "business": "archive"}
        }))
        .expect("archive");
        assert!(archive.playable());
        assert_eq!(archive.input, BV);
        assert_eq!(archive.pgc, None);

        let preview = PreviewItem::from(epid_wins);
        assert_eq!(preview.pgc, Some(PgcId::Episode(326789)));
        assert!(!preview.playable());
        assert_eq!(preview.business, "pgc");

        let toview_preview = PreviewItem::from(ToviewItem {
            title: "待看".into(),
            cover: String::new(),
            input: BV.into(),
            aid: 1,
            owner_name: "UP主".into(),
            add_at: 1700000000,
            progress: 45,
            duration: 120,
        });
        assert_eq!(toview_preview.pgc, None);
        assert_eq!(toview_preview.author_name, "UP主");
        assert_eq!(toview_preview.duration, 120);
        assert_eq!(toview_preview.progress, 45);
        assert_eq!(toview_preview.view_at, 0);
        assert_eq!(toview_preview.business, "");
        assert_eq!(toview_preview.watch_state(), ToviewWatchState::Watching);
    }

    #[test]
    fn preview_item_preserves_display_fields_and_watch_state() {
        let hist = HistoryItem {
            title: "专栏".into(),
            cover: String::new(),
            input: String::new(),
            kid: 99,
            business: "article".into(),
            oid: 123,
            view_at: 1700001234,
            author_name: "作者A".into(),
            duration: 0,
            progress: -1,
            live_status: None,
            pgc: None,
        };
        let p = PreviewItem::from(hist);
        assert_eq!(p.author_name, "作者A");
        assert_eq!(p.view_at, 1700001234);
        assert_eq!(p.business, "article");
        assert_eq!(p.progress, -1);
        assert_eq!(p.watch_state(), ToviewWatchState::Finished);
        assert!(!p.playable());

        let unseen = PreviewItem::from(ToviewItem {
            title: "未看".into(),
            cover: String::new(),
            input: BV.into(),
            aid: 7,
            owner_name: "UPB".into(),
            add_at: 1,
            progress: 0,
            duration: 90,
        });
        assert_eq!(unseen.watch_state(), ToviewWatchState::Unseen);
    }

    #[tokio::test]
    async fn history_cursor_and_search_preserve_pgc_cursor_and_delete_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/cursor"))
            .and(query_param("type", "all"))
            .and(query_param("max", "0"))
            .and(query_param("view_at", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "cursor": {"max": 370908663, "view_at": 1592985807, "business": "pgc", "ps": 20},
                "list": [
                    {
                        "title": "普通稿件",
                        "cover": "http://i0.hdslb.com/bfs/archive/v.jpg",
                        "kid": 11,
                        "view_at": 1592990000,
                        "history": {"bvid": BV, "oid": 111, "business": "archive"}
                    },
                    {
                        "title": "百妖谱",
                        "cover": "http://i0.hdslb.com/bfs/bangumi/p.jpg",
                        "uri": "https://www.bilibili.com/bangumi/play/ss26193",
                        "kid": 26193,
                        "view_at": 1592985807,
                        "history": {"oid": 370908663, "epid": 326789, "bvid": "", "business": "pgc"}
                    }
                ]
            }))))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/history/search"))
            .and(query_param("pn", "1"))
            .and(query_param("keyword", "百妖谱"))
            .and(query_param("business", "all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope(json!({
                "list": [{
                    "title": "百妖谱",
                    "cover": "http://i0.hdslb.com/bfs/bangumi/p.jpg",
                    "uri": "https://www.bilibili.com/bangumi/play/ss26193",
                    "kid": 26193,
                    "view_at": 1592985807,
                    "history": {"oid": 370908663, "epid": 326789, "bvid": "", "business": "pgc"}
                }],
                "page": {"total": 1}
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let page = client
            .history(HistoryKind::All, &HistoryCursor::default())
            .await
            .expect("history cursor");
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].pgc, None);
        assert!(page.items[0].playable());
        assert_eq!(page.items[1].pgc, Some(PgcId::Episode(326789)));
        assert!(!page.items[1].playable());
        assert_eq!(page.items[1].delete_kid().as_deref(), Some("pgc_26193"));
        assert_eq!(
            page.next,
            HistoryCursor {
                max: 370908663,
                view_at: 1592985807,
                business: "pgc".into(),
            }
        );

        let preview = client.history_preview().await.expect("preview");
        assert_eq!(preview.items[1].pgc, Some(PgcId::Episode(326789)));

        let search = client.history_search("百妖谱", 1).await.expect("search");
        assert_eq!(search.items.len(), 1);
        assert_eq!(search.items[0].pgc, Some(PgcId::Episode(326789)));
        assert_eq!(search.items[0].delete_kid().as_deref(), Some("pgc_26193"));
    }
}
