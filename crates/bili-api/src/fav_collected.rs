//! Folders and seasons the logged-in user subscribed to
//! (`fav/folder/collected/list`), plus subscribing to / unsubscribing from
//! someone else's folder (`fav/folder/fav` / `unfav`) or season
//! (`fav/season/fav` / `unfav`). None of these endpoints are WBI-signed.
//! Write endpoints read `bili_jct` from the cookie jar as `csrf` and are
//! never retried.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::dynamics::value_bool;
use crate::error::{Error, Result};
use crate::feed::https_cover;
use crate::space::{i64_field, str_field, value_i64};
use crate::space_seasons::{CollectionKind, SpaceCollection};

/// Subscribed-list page size.
pub const COLLECTED_PS: u32 = 20;

/// Server `type` of a subscribed folder.
const TYPE_FOLDER: i64 = 11;
/// Server `type` of a subscribed season.
const TYPE_SEASON: i64 = 21;

/// What a subscribed entry is. Both kinds share one paged list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CollectedKind {
    /// Someone else's favourite folder (`type == 11`).
    Folder,
    /// A UGC season (`type == 21`).
    Season,
}

/// One subscribed folder or season.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedItem {
    pub kind: CollectedKind,
    /// Folder: full `media_id`. Season: `season_id`.
    pub id: i64,
    pub title: String,
    /// `https` cover URL without a size suffix; see [`crate::cover_url`].
    pub cover: String,
    pub intro: String,
    /// Creator mid: `upper.mid`, else the top-level `mid`; 0 when neither
    /// is usable.
    pub upper_mid: i64,
    pub upper_name: String,
    /// `https` creator avatar URL without a size suffix; empty when missing.
    pub upper_face: String,
    pub media_count: i64,
    /// Last update, Unix seconds; missing / negative is 0.
    pub mtime: i64,
    /// `state == 1`: no longer available (失效). The entry is still listed
    /// so it can be unsubscribed.
    pub invalid: bool,
}

impl CollectedItem {
    /// The season as a [`SpaceCollection`], so the season page can open it
    /// with [`Client::season_archives`]. `None` for folders and for seasons
    /// without a creator mid (the archives endpoint needs it).
    pub fn to_collection(&self) -> Option<SpaceCollection> {
        if self.kind != CollectedKind::Season || self.upper_mid <= 0 {
            return None;
        }
        Some(SpaceCollection {
            id: self.id,
            mid: self.upper_mid,
            kind: CollectionKind::Season,
            title: self.title.clone(),
            description: self.intro.clone(),
            cover: self.cover.clone(),
            total: u64::try_from(self.media_count).unwrap_or(0),
            updated_at: self.mtime,
        })
    }
}

/// One page of subscribed folders and seasons (`pn` / `ps = `
/// [`COLLECTED_PS`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedPage {
    /// Entries kept from this page, in server order. Dropped entries are
    /// only counted in the log, so this can be empty on a page that is not
    /// the last one.
    pub items: Vec<CollectedItem>,
    /// Folders plus seasons, as reported by the server.
    pub count: i64,
    /// Whether to request the next page: the end-of-list signal.
    /// `false` when the server says so or sent no entry at all. A missing
    /// or null server `has_more` counts as `true` while the page had
    /// entries, so such a reply ends the list on its first empty page
    /// instead of after one page. Do not stop on empty [`Self::items`]
    /// (every entry of a page may have been dropped) or on
    /// [`Self::count`] (dropped entries make pages shorter than `ps`).
    pub has_more: bool,
}

#[derive(Deserialize, Default)]
struct CollectedDataRaw {
    #[serde(default)]
    count: Value,
    #[serde(default)]
    has_more: Value,
    #[serde(default)]
    list: Option<Vec<Value>>,
}

impl Client {
    /// One page of the folders and seasons `up_mid` subscribed to
    /// (`GET /x/v3/fav/folder/collected/list`, unsigned). `platform=web`
    /// is required: without it the server leaves seasons out.
    /// `up_mid <= 0` or `page == 0` is [`Error::Decode`] and does not send
    /// a request. Null `data` / `list` is an empty last page, not an
    /// error. Only entries with an unknown `type` or a non-positive `id`
    /// are dropped: one without a title or a cover is kept, since every
    /// listed subscription has to stay removable. Page on
    /// [`CollectedPage::has_more`].
    pub async fn fav_collected(&self, up_mid: i64, page: u32) -> Result<CollectedPage> {
        const OP: &str = "fav_collected";
        if up_mid <= 0 {
            return Err(Error::decode(OP, "missing up_mid"));
        }
        if page == 0 {
            return Err(Error::decode(OP, "invalid page"));
        }
        let url = format!("{}/x/v3/fav/folder/collected/list", self.config().api_base);
        let params = [
            ("up_mid", up_mid.to_string()),
            ("pn", page.to_string()),
            ("ps", COLLECTED_PS.to_string()),
            ("platform", "web".to_owned()),
        ];
        let data: Option<CollectedDataRaw> = self.get_json(&url, &params).await?;
        let data = data.unwrap_or_default();
        let list = data.list.unwrap_or_default();
        let mut items = Vec::with_capacity(list.len());
        let mut dropped = 0u32;
        for value in &list {
            match collected_from_value(value) {
                Some(item) => items.push(item),
                None => dropped += 1,
            }
        }
        let count = value_i64(&data.count).max(0);
        // An empty server page ends the list whatever the flag says; a
        // reply without the flag keeps paging until that empty page.
        let has_more = !list.is_empty() && server_has_more(&data.has_more).unwrap_or(true);
        let seasons = items
            .iter()
            .filter(|item| item.kind == CollectedKind::Season)
            .count();
        tracing::debug!(
            target: "bili_api",
            op = OP,
            count,
            has_more,
            n = items.len(),
            folders = items.len() - seasons,
            seasons,
            dropped,
            "ok"
        );
        Ok(CollectedPage {
            items,
            count,
            has_more,
        })
    }

    /// Subscribe to (`true`) or unsubscribe from (`false`) someone else's
    /// favourite folder: `POST /x/v3/fav/folder/fav` or `/unfav`, form
    /// `media_id` + `csrf` (unsigned). `media_id <= 0` is
    /// [`Error::Decode`]; a missing csrf cookie is [`Error::NotLoggedIn`].
    /// Neither sends a request. Any success `data` is ignored. The
    /// endpoint's business codes are undocumented and stay [`Error::Api`]
    /// with the server message.
    pub async fn fav_folder_subscribe(&self, media_id: i64, subscribe: bool) -> Result<()> {
        const OP: &str = "fav_folder_subscribe";
        if media_id <= 0 {
            return Err(Error::decode(OP, "missing media_id"));
        }
        let csrf = self.csrf()?;
        let url = format!(
            "{}/x/v3/fav/folder/{}",
            self.config().api_base,
            subscribe_action(subscribe)
        );
        let form = [("media_id", media_id.to_string()), ("csrf", csrf)];
        self.post_form_with(OP, &url, &form, None, None).await?;
        tracing::debug!(target: "bili_api", op = OP, media_id, subscribe, "ok");
        Ok(())
    }

    /// Subscribe to (`true`) or unsubscribe from (`false`) a UGC season:
    /// `POST /x/v3/fav/season/fav` or `/unfav`, form `platform=web` +
    /// `season_id` + `csrf` (unsigned). Series cannot be subscribed.
    /// `season_id <= 0` is [`Error::Decode`]; a missing csrf cookie is
    /// [`Error::NotLoggedIn`]. Neither sends a request. Any success `data`
    /// is ignored. The endpoint's business codes are undocumented and stay
    /// [`Error::Api`] with the server message.
    pub async fn fav_season_subscribe(&self, season_id: i64, subscribe: bool) -> Result<()> {
        const OP: &str = "fav_season_subscribe";
        if season_id <= 0 {
            return Err(Error::decode(OP, "missing season_id"));
        }
        let csrf = self.csrf()?;
        let url = format!(
            "{}/x/v3/fav/season/{}",
            self.config().api_base,
            subscribe_action(subscribe)
        );
        let form = [
            ("platform", "web".to_owned()),
            ("season_id", season_id.to_string()),
            ("csrf", csrf),
        ];
        self.post_form_with(OP, &url, &form, None, None).await?;
        tracing::debug!(target: "bili_api", op = OP, season_id, subscribe, "ok");
        Ok(())
    }
}

fn subscribe_action(subscribe: bool) -> &'static str {
    if subscribe { "fav" } else { "unfav" }
}

/// The server's `has_more` flag; `None` when it is missing or null.
fn server_has_more(v: &Value) -> Option<bool> {
    match v {
        Value::Null => None,
        flag => Some(value_bool(flag)),
    }
}

fn collected_from_value(v: &Value) -> Option<CollectedItem> {
    let kind = match i64_field(v, "type") {
        TYPE_FOLDER => CollectedKind::Folder,
        TYPE_SEASON => CollectedKind::Season,
        _ => return None,
    };
    let id = i64_field(v, "id");
    if id <= 0 {
        return None;
    }
    let upper = v.get("upper").unwrap_or(&Value::Null);
    let upper_mid = match i64_field(upper, "mid") {
        mid if mid > 0 => mid,
        _ => i64_field(v, "mid").max(0),
    };
    Some(CollectedItem {
        kind,
        id,
        title: str_field(v, "title").to_owned(),
        cover: https_cover(str_field(v, "cover")),
        intro: str_field(v, "intro").to_owned(),
        upper_mid,
        upper_name: str_field(upper, "name").trim().to_owned(),
        upper_face: https_cover(str_field(upper, "face")),
        media_count: i64_field(v, "media_count"),
        mtime: i64_field(v, "mtime").max(0),
        invalid: i64_field(v, "state") == 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const LIST_PATH: &str = "/x/v3/fav/folder/collected/list";

    fn ok(data: Value) -> Value {
        json!({"code": 0, "message": "0", "ttl": 1, "data": data})
    }

    fn err_body(code: i64) -> Value {
        json!({"code": code, "message": "测试错误", "ttl": 1})
    }

    async fn logged_in(server: &MockServer) -> Client {
        let client = mock_client(server).await;
        client.load_session(&crate::session::Session::new(
            crate::session::Secret::new("test-sessdata"),
            crate::session::Secret::new("test-bili-jct"),
            "2222".into(),
            "test-ckmd5".into(),
            None,
            crate::session::Secret::new("test-refresh-token"),
        ));
        client
    }

    async fn only_request(server: &MockServer) -> Request {
        let mut reqs = server.received_requests().await.expect("recorded");
        assert_eq!(reqs.len(), 1, "exactly one request");
        reqs.remove(0)
    }

    async fn assert_nothing_sent(server: &MockServer) {
        let reqs = server.received_requests().await.expect("recorded");
        assert!(reqs.is_empty(), "no request may be sent");
    }

    fn form(req: &Request) -> Vec<(String, String)> {
        assert!(
            req.headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded")),
            "form body"
        );
        url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn assert_unsigned(req: &Request) {
        let q = req.url.query().unwrap_or("");
        assert!(
            !q.contains("w_rid=") && !q.contains("wts="),
            "must not be WBI-signed"
        );
    }

    async fn mount_list(server: &MockServer, body: Value) {
        Mock::given(method("GET"))
            .and(path(LIST_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    /// The page `data` produces, from a fresh server.
    async fn page_of(data: Value) -> CollectedPage {
        let server = MockServer::start().await;
        mount_list(&server, ok(data)).await;
        mock_client(&server)
            .await
            .fav_collected(42, 1)
            .await
            .expect("page")
    }

    /// A minimal entry the parser keeps.
    fn entry(id: i64, kind: i64) -> Value {
        json!({"id": id, "type": kind, "title": "条目", "mid": 7})
    }

    fn item(kind: CollectedKind, upper_mid: i64) -> CollectedItem {
        CollectedItem {
            kind,
            id: 5566,
            title: "标题".into(),
            cover: "https://i0.hdslb.com/bfs/archive/s.jpg".into(),
            intro: "简介".into(),
            upper_mid,
            upper_name: "UP".into(),
            upper_face: String::new(),
            media_count: 12,
            mtime: 1_700_000_000,
            invalid: false,
        }
    }

    #[tokio::test]
    async fn fav_collected_parses_mixed_page_without_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(LIST_PATH))
            .and(query_param("up_mid", "42"))
            .and(query_param("pn", "3"))
            .and(query_param("ps", "20"))
            .and(query_param("platform", "web"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "count": 37,
                "has_more": true,
                "list": [
                    {
                        "id": 1234567,
                        "fid": 12345,
                        "mid": 7,
                        "type": 11,
                        "title": "别人的夹",
                        "cover": "http://i0.hdslb.com/bfs/archive/a.jpg",
                        "intro": "夹简介",
                        "upper": {"mid": 7, "name": "  夹主  ", "face": "http://i0.hdslb.com/bfs/face/f.jpg"},
                        "media_count": 8,
                        "mtime": 1700000000,
                        "state": 0
                    },
                    {
                        "id": "998877",
                        "mid": "9",
                        "type": "21",
                        "title": "订阅的合集",
                        "cover": "//i0.hdslb.com/bfs/archive/b.jpg",
                        "upper": {"mid": "9", "name": "合集主"},
                        "media_count": "30",
                        "mtime": "1700000100",
                        "state": "1"
                    },
                    {
                        "id": 3,
                        "type": 12,
                        "title": "未知类型",
                        "cover": "http://i0.hdslb.com/bfs/archive/c.jpg"
                    },
                    {
                        "id": 0,
                        "type": 11,
                        "title": "没有 id",
                        "cover": "http://i0.hdslb.com/bfs/archive/d.jpg"
                    },
                    {"id": 4, "type": 21},
                    {
                        "id": 5,
                        "type": 21,
                        "title": "只有顶层 mid",
                        "mid": 55,
                        "mtime": -3
                    },
                    {
                        "id": 6,
                        "type": 11,
                        "title": "upper 无 mid",
                        "mid": 66,
                        "upper": {"name": "匿名"},
                        "state": 2
                    },
                    {
                        "id": 7,
                        "type": 11,
                        "title": "已失效的夹",
                        "mid": 77,
                        "upper": null,
                        "state": 1
                    },
                    {"id": -8, "type": 21, "title": "负 id"},
                    null,
                    "garbage"
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .fav_collected(42, 3)
            .await
            .expect("collected");
        assert_eq!(page.count, 37);
        assert!(page.has_more);
        assert_eq!(
            page.items.iter().map(|item| item.id).collect::<Vec<_>>(),
            [1_234_567, 998_877, 4, 5, 6, 7],
            "unknown type / bad id / non-object entries dropped, order kept"
        );

        let folder = &page.items[0];
        assert_eq!(folder.kind, CollectedKind::Folder);
        assert_eq!(folder.id, 1_234_567, "full media_id, not fid");
        assert_eq!(folder.title, "别人的夹");
        assert_eq!(folder.cover, "https://i0.hdslb.com/bfs/archive/a.jpg");
        assert_eq!(folder.intro, "夹简介");
        assert_eq!(folder.upper_mid, 7);
        assert_eq!(folder.upper_name, "夹主");
        assert_eq!(folder.upper_face, "https://i0.hdslb.com/bfs/face/f.jpg");
        assert_eq!(folder.media_count, 8);
        assert_eq!(folder.mtime, 1_700_000_000);
        assert!(!folder.invalid);

        let season = &page.items[1];
        assert_eq!(season.kind, CollectedKind::Season);
        assert_eq!(season.id, 998_877, "string id");
        assert_eq!(season.cover, "https://i0.hdslb.com/bfs/archive/b.jpg");
        assert_eq!(season.intro, "", "missing intro");
        assert_eq!(season.upper_mid, 9, "string mid");
        assert_eq!(season.upper_name, "合集主");
        assert_eq!(season.media_count, 30, "string media_count");
        assert_eq!(season.mtime, 1_700_000_100, "string mtime");
        assert!(season.invalid, "string state 1");

        let untitled = &page.items[2];
        assert_eq!(untitled.kind, CollectedKind::Season);
        assert_eq!(untitled.id, 4);
        assert_eq!(untitled.title, "", "kept without a title");
        assert_eq!(untitled.cover, "", "kept without a cover");
        assert_eq!(untitled.upper_mid, 0);
        assert!(!untitled.invalid);

        let bare = &page.items[3];
        assert_eq!(bare.kind, CollectedKind::Season);
        assert_eq!(bare.upper_mid, 55, "falls back to top-level mid");
        assert_eq!(bare.upper_name, "");
        assert_eq!(bare.cover, "");
        assert_eq!(bare.media_count, 0);
        assert_eq!(bare.mtime, 0, "negative mtime clamps to 0");
        assert!(!bare.invalid, "missing state is valid");

        let no_upper_mid = &page.items[4];
        assert_eq!(no_upper_mid.kind, CollectedKind::Folder);
        assert_eq!(no_upper_mid.upper_mid, 66, "upper without mid falls back");
        assert_eq!(no_upper_mid.upper_name, "匿名");
        assert!(!no_upper_mid.invalid, "only state 1 is invalid");

        let gone = &page.items[5];
        assert_eq!(gone.kind, CollectedKind::Folder);
        assert!(gone.invalid, "int state 1");
        assert_eq!(gone.upper_mid, 77, "null upper falls back");
        assert_eq!(gone.upper_name, "");

        assert_unsigned(&only_request(&server).await);
    }

    #[tokio::test]
    async fn fav_collected_null_list_and_null_data_are_empty_pages() {
        for data in [
            json!({"count": 0, "has_more": false, "list": null}),
            Value::Null,
            json!({}),
        ] {
            let page = page_of(data).await;
            assert!(page.items.is_empty());
            assert_eq!(page.count, 0);
            assert!(!page.has_more);
        }
    }

    #[tokio::test]
    async fn fav_collected_has_more_accepts_bool_number_and_string() {
        for (raw, expected) in [
            (json!(true), true),
            (json!(false), false),
            (json!(1), true),
            (json!(0), false),
            (json!("1"), true),
            (json!("true"), true),
            (json!("0"), false),
            (json!("false"), false),
        ] {
            let page = page_of(json!({
                "count": "21",
                "has_more": raw.clone(),
                "list": [entry(1, 11)]
            }))
            .await;
            assert_eq!(page.has_more, expected, "has_more {raw:?}");
            assert_eq!(page.count, 21, "string count");
            assert_eq!(page.items.len(), 1);
        }
    }

    /// A reply without `has_more` must not end the list after one page:
    /// paging goes on until the server sends an empty page.
    #[tokio::test]
    async fn fav_collected_missing_has_more_pages_until_the_server_is_empty() {
        for (data, expected) in [
            (json!({"count": 40, "list": [entry(1, 11)]}), true),
            (
                json!({"count": 40, "has_more": null, "list": [entry(1, 21)]}),
                true,
            ),
            (json!({"count": 40, "list": []}), false),
            (json!({"count": 40, "list": null}), false),
            (json!({"count": 40}), false),
        ] {
            let page = page_of(data.clone()).await;
            assert_eq!(page.has_more, expected, "{data}");
            assert_eq!(page.count, 40);
        }
    }

    /// The server sending no entry is the end even when it claims more.
    #[tokio::test]
    async fn fav_collected_empty_server_page_is_the_end() {
        for data in [
            json!({"count": 40, "has_more": true, "list": []}),
            json!({"count": 40, "has_more": true, "list": null}),
            json!({"count": 40, "has_more": 1}),
        ] {
            let page = page_of(data.clone()).await;
            assert!(page.items.is_empty());
            assert!(!page.has_more, "{data}");
        }
    }

    /// A page whose entries were all dropped is not the end: `has_more`
    /// still follows the server, so later pages stay reachable.
    #[tokio::test]
    async fn fav_collected_fully_dropped_page_keeps_has_more() {
        let dropped = json!([
            {"id": 3, "type": 12, "title": "未知类型"},
            {"id": 0, "type": 11, "title": "没有 id"},
            null
        ]);
        for (has_more, expected) in [
            (Some(json!(true)), true),
            (None, true),
            (Some(json!(false)), false),
        ] {
            let mut data = json!({"count": 40, "list": dropped.clone()});
            if let Some(flag) = has_more.clone() {
                data["has_more"] = flag;
            }
            let page = page_of(data).await;
            assert!(page.items.is_empty(), "every entry is dropped");
            assert_eq!(page.has_more, expected, "has_more {has_more:?}");
        }
    }

    /// Every listed subscription has to stay removable, so an entry the
    /// server sends without a title and a cover is kept as it is.
    #[tokio::test]
    async fn fav_collected_keeps_entries_without_title_or_cover() {
        let page = page_of(json!({
            "count": 3,
            "has_more": false,
            "list": [
                {"id": 11, "type": 11},
                {"id": 21, "type": 21, "title": "", "cover": "", "state": 1},
                {"id": 31, "type": 21, "title": null, "cover": null, "upper": {"mid": 9}}
            ]
        }))
        .await;
        assert_eq!(
            page.items
                .iter()
                .map(|item| (item.kind, item.id))
                .collect::<Vec<_>>(),
            [
                (CollectedKind::Folder, 11),
                (CollectedKind::Season, 21),
                (CollectedKind::Season, 31),
            ]
        );
        for item in &page.items {
            assert_eq!(item.title, "", "id {}", item.id);
            assert_eq!(item.cover, "", "id {}", item.id);
        }
        assert!(page.items[1].invalid);
        assert_eq!(page.items[2].upper_mid, 9);
        assert_eq!(page.count, 3);
        assert!(!page.has_more);
    }

    #[tokio::test]
    async fn fav_collected_rejects_bad_arguments_without_sending() {
        let server = MockServer::start().await;
        mount_list(&server, ok(json!({}))).await;
        let client = mock_client(&server).await;
        for bad in [
            client.fav_collected(0, 1).await,
            client.fav_collected(-5, 1).await,
            client.fav_collected(42, 0).await,
        ] {
            let err = bad.expect_err("invalid args");
            assert!(
                matches!(
                    err,
                    Error::Decode {
                        op: "fav_collected",
                        ..
                    }
                ),
                "{err:?}"
            );
        }
        assert_nothing_sent(&server).await;
    }

    #[tokio::test]
    async fn fav_collected_maps_not_logged_in() {
        let server = MockServer::start().await;
        mount_list(&server, err_body(-101)).await;
        let err = mock_client(&server)
            .await
            .fav_collected(42, 1)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[test]
    fn to_collection_maps_seasons_only() {
        let col = item(CollectedKind::Season, 9)
            .to_collection()
            .expect("season with a creator");
        assert_eq!(
            col,
            SpaceCollection {
                id: 5566,
                mid: 9,
                kind: CollectionKind::Season,
                title: "标题".into(),
                description: "简介".into(),
                cover: "https://i0.hdslb.com/bfs/archive/s.jpg".into(),
                total: 12,
                updated_at: 1_700_000_000,
            }
        );

        assert!(item(CollectedKind::Folder, 9).to_collection().is_none());
        assert!(item(CollectedKind::Season, 0).to_collection().is_none());

        let mut negative = item(CollectedKind::Season, 9);
        negative.media_count = -4;
        assert_eq!(
            negative.to_collection().expect("season").total,
            0,
            "negative media_count clamps to 0"
        );
    }

    #[tokio::test]
    async fn folder_subscribe_and_unsubscribe_post_form_without_wbi() {
        for (subscribe, expected_path) in [
            (true, "/x/v3/fav/folder/fav"),
            (false, "/x/v3/fav/folder/unfav"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(expected_path))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})),
                )
                .expect(1)
                .mount(&server)
                .await;
            logged_in(&server)
                .await
                .fav_folder_subscribe(1_234_567, subscribe)
                .await
                .expect("folder subscribe");

            let req = only_request(&server).await;
            assert_eq!(req.url.path(), expected_path);
            assert_unsigned(&req);
            assert_eq!(
                form(&req),
                vec![
                    ("media_id".to_owned(), "1234567".to_owned()),
                    ("csrf".to_owned(), "test-bili-jct".to_owned()),
                ],
                "unexpected form fields"
            );
        }
    }

    #[tokio::test]
    async fn season_subscribe_and_unsubscribe_post_form_without_wbi() {
        for (subscribe, expected_path) in [
            (true, "/x/v3/fav/season/fav"),
            (false, "/x/v3/fav/season/unfav"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(expected_path))
                .respond_with(ResponseTemplate::new(200).set_body_json(ok(Value::Null)))
                .expect(1)
                .mount(&server)
                .await;
            logged_in(&server)
                .await
                .fav_season_subscribe(998_877, subscribe)
                .await
                .expect("season subscribe");

            let req = only_request(&server).await;
            assert_eq!(req.url.path(), expected_path);
            assert_unsigned(&req);
            assert_eq!(
                form(&req),
                vec![
                    ("platform".to_owned(), "web".to_owned()),
                    ("season_id".to_owned(), "998877".to_owned()),
                    ("csrf".to_owned(), "test-bili-jct".to_owned()),
                ],
                "unexpected form fields"
            );
        }
    }

    #[tokio::test]
    async fn subscribe_writes_need_csrf_and_a_positive_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(Value::Null)))
            .mount(&server)
            .await;

        let anonymous = mock_client(&server).await;
        for subscribe in [true, false] {
            assert!(matches!(
                anonymous.fav_folder_subscribe(77, subscribe).await,
                Err(Error::NotLoggedIn)
            ));
            assert!(matches!(
                anonymous.fav_season_subscribe(77, subscribe).await,
                Err(Error::NotLoggedIn)
            ));
        }

        let client = logged_in(&server).await;
        for subscribe in [true, false] {
            for id in [0, -1] {
                let err = client
                    .fav_folder_subscribe(id, subscribe)
                    .await
                    .expect_err("bad media_id");
                assert!(
                    matches!(
                        err,
                        Error::Decode {
                            op: "fav_folder_subscribe",
                            ..
                        }
                    ),
                    "{err:?}"
                );
                let err = client
                    .fav_season_subscribe(id, subscribe)
                    .await
                    .expect_err("bad season_id");
                assert!(
                    matches!(
                        err,
                        Error::Decode {
                            op: "fav_season_subscribe",
                            ..
                        }
                    ),
                    "{err:?}"
                );
            }
        }
        // A bad id is rejected before the csrf lookup.
        assert!(matches!(
            anonymous.fav_folder_subscribe(0, true).await,
            Err(Error::Decode { .. })
        ));
        assert!(matches!(
            anonymous.fav_season_subscribe(0, false).await,
            Err(Error::Decode { .. })
        ));
        assert_nothing_sent(&server).await;
    }

    #[tokio::test]
    async fn subscribe_writes_map_error_codes() {
        for code in [-101, -111, 11201] {
            for (is_folder, subscribe) in
                [(true, true), (true, false), (false, true), (false, false)]
            {
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(err_body(code)))
                    .expect(1)
                    .mount(&server)
                    .await;
                let client = logged_in(&server).await;
                let err = if is_folder {
                    client.fav_folder_subscribe(77, subscribe).await
                } else {
                    client.fav_season_subscribe(77, subscribe).await
                }
                .expect_err("api error");
                match code {
                    -101 => assert!(matches!(err, Error::NotLoggedIn), "{err:?}"),
                    -111 => assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}"),
                    // Undocumented business codes reach the UI unchanged,
                    // with the server message to show.
                    _ => match err {
                        Error::Api { code, message, .. } => {
                            assert_eq!(code, 11201);
                            assert_eq!(message, "测试错误");
                        }
                        other => panic!("unexpected {other:?}"),
                    },
                }
            }
        }
    }
}
