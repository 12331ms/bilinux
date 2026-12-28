//! Live discovery lists on `api.live.bilibili.com`: the live home
//! recommendation stream, the area table, per-area room lists and the
//! followed streamers who are live now.
//!
//! Every room list maps into [`LiveRoomItem`] one entry at a time, so a
//! malformed entry is dropped instead of failing the page. Only the
//! recommendation stream is WBI-signed (unsigned it returns -352); the
//! others must not be signed. The unified client picks the live Referer for
//! this host by itself.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::feed::https_cover;
use crate::search::{LiveRoomItem, i64_field, str_field, u64_field};

/// Page size of [`Client::live_recommend`] and [`Client::live_area_rooms`]
/// (the recommendation endpoint caps it at 30).
pub const LIVE_PAGE_SIZE: u32 = 30;
/// Page size of [`Client::live_followed`] (the web sidebar's value).
pub const LIVE_FOLLOW_PS: u32 = 10;

/// One batch of live rooms.
#[derive(Debug, Clone, Default)]
pub struct LiveRoomBatch {
    pub items: Vec<LiveRoomItem>,
    /// Another page may follow.
    pub more: bool,
}

/// One parent live area with its sub-areas (server order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveArea {
    pub id: u32,
    pub name: String,
    pub subs: Vec<LiveSubArea>,
}

/// One sub-area of a [`LiveArea`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSubArea {
    pub id: u32,
    pub name: String,
}

/// Room order of [`Client::live_area_rooms`]. Only these two work on every
/// area (see `core/live-discover-api.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LiveAreaSort {
    /// 最热: viewer count, descending.
    #[default]
    Online,
    /// 最新开播.
    LiveTime,
}

impl LiveAreaSort {
    fn param(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::LiveTime => "live_time",
        }
    }
}

#[derive(Deserialize, Default)]
struct ListData {
    #[serde(default)]
    list: Vec<Value>,
    #[serde(default)]
    has_more: Value,
    #[serde(default)]
    count: Value,
}

#[derive(Deserialize)]
struct AreaRaw {
    #[serde(default)]
    id: Value,
    #[serde(default)]
    name: String,
    #[serde(default)]
    list: Vec<Value>,
}

impl Client {
    /// Live home recommendations, 1-based `page`. Anonymous sessions get
    /// -101 from page 10 on; that is the end of the stream here (empty
    /// batch, `more == false`), not an error.
    pub async fn live_recommend(&self, page: u32) -> Result<LiveRoomBatch> {
        let url = format!(
            "{}/xlive/web-interface/v1/second/getUserRecommend",
            self.config().live_api_base
        );
        let params = [
            ("page", page.to_string()),
            ("page_size", LIVE_PAGE_SIZE.to_string()),
            ("platform", "web".to_owned()),
            ("web_location", "444.253".to_owned()),
        ];
        let data: Option<ListData> = match self.get_signed(&url, &params).await {
            Ok(data) => data,
            Err(Error::NotLoggedIn) => {
                tracing::debug!(
                    target: "bili_api",
                    op = "live_recommend",
                    page,
                    "not logged in: end of the anonymous stream"
                );
                return Ok(LiveRoomBatch::default());
            }
            Err(e) => return Err(e),
        };
        let data = data.unwrap_or_default();
        let items = parse_rooms("live_recommend", &data.list);
        let more = !data.list.is_empty() && truthy(&data.has_more);
        tracing::debug!(
            target: "bili_api",
            op = "live_recommend",
            page,
            n = items.len(),
            more,
            "live recommend"
        );
        Ok(LiveRoomBatch { items, more })
    }

    /// Parent areas and their sub-areas, in server order. Sub-area ids are
    /// strings on the wire; entries that do not parse are dropped.
    pub async fn live_areas(&self) -> Result<Vec<LiveArea>> {
        let url = format!("{}/room/v1/Area/getList", self.config().live_api_base);
        let data: Option<Vec<Value>> = self.get_envelope("live_areas", &url).await?;
        let mut dropped = 0u32;
        let mut areas = Vec::new();
        for value in data.unwrap_or_default() {
            let Ok(raw) = serde_json::from_value::<AreaRaw>(value) else {
                dropped += 1;
                continue;
            };
            let Some(id) = id_u32(&raw.id) else {
                dropped += 1;
                continue;
            };
            let subs = raw
                .list
                .iter()
                .filter_map(|sub| {
                    let id = id_u32(sub.get("id")?)?;
                    let name = str_field(sub, "name");
                    (!name.is_empty()).then(|| LiveSubArea {
                        id,
                        name: name.to_owned(),
                    })
                })
                .collect::<Vec<_>>();
            dropped += (raw.list.len() - subs.len()) as u32;
            if raw.name.is_empty() {
                dropped += 1;
                continue;
            }
            areas.push(LiveArea {
                id,
                name: raw.name,
                subs,
            });
        }
        if dropped > 0 {
            tracing::debug!(target: "bili_api", op = "live_areas", dropped, "dropped malformed areas");
        }
        Ok(areas)
    }

    /// Rooms live in one area (`area == 0`: the whole parent; `parent == 0`
    /// too: all-site), 1-based `page`. `more` is false on an empty page or
    /// once `page * LIVE_PAGE_SIZE` reaches the server's `count`.
    pub async fn live_area_rooms(
        &self,
        parent: u32,
        area: u32,
        sort: LiveAreaSort,
        page: u32,
    ) -> Result<LiveRoomBatch> {
        let url = format!(
            "{}/room/v3/area/getRoomList?platform=web&parent_area_id={parent}&area_id={area}&sort_type={}&page={page}&page_size={LIVE_PAGE_SIZE}",
            self.config().live_api_base,
            sort.param(),
        );
        let data: Option<ListData> = self.get_envelope("live_area_rooms", &url).await?;
        let data = data.unwrap_or_default();
        let items = parse_rooms("live_area_rooms", &data.list);
        let count = u64_value(&data.count);
        let more = !data.list.is_empty() && u64::from(page) * u64::from(LIVE_PAGE_SIZE) < count;
        tracing::debug!(
            target: "bili_api",
            op = "live_area_rooms",
            parent,
            area,
            sort = sort.param(),
            page,
            count,
            n = items.len(),
            more,
            "live area rooms"
        );
        Ok(LiveRoomBatch { items, more })
    }

    /// Followed streamers who are live now, 1-based `page` of
    /// [`LIVE_FOLLOW_PS`]. A short page is the last one. Needs a session
    /// (-101 → [`Error::NotLoggedIn`]).
    pub async fn live_followed(&self, page: u32) -> Result<LiveRoomBatch> {
        let url = format!(
            "{}/xlive/web-ucenter/v1/xfetter/GetWebList?page={page}&page_size={LIVE_FOLLOW_PS}",
            self.config().live_api_base
        );
        let data: Option<Value> = self.get_envelope("live_followed", &url).await?;
        let data = data.unwrap_or(Value::Null);
        // The logged-in shape is only documented: accept `rooms` or `list`.
        let entries: &[Value] = ["rooms", "list"]
            .into_iter()
            .find_map(|k| data.get(k).and_then(Value::as_array))
            .map_or(&[], Vec::as_slice);
        let items = parse_rooms("live_followed", entries);
        let more = entries.len() >= LIVE_FOLLOW_PS as usize;
        // Field names, counts and `more` only, never values (personal data).
        let top_keys: Vec<&str> = data
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let entry_keys: Vec<&str> = entries
            .first()
            .and_then(Value::as_object)
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        tracing::debug!(
            target: "bili_api",
            op = "live_followed",
            page,
            data_keys = ?top_keys,
            entry_keys = ?entry_keys,
            raw = entries.len(),
            n = items.len(),
            more,
            "live followed"
        );
        Ok(LiveRoomBatch { items, more })
    }
}

/// Map every entry, logging how many were dropped.
fn parse_rooms(op: &'static str, entries: &[Value]) -> Vec<LiveRoomItem> {
    let items: Vec<LiveRoomItem> = entries.iter().filter_map(room_from_value).collect();
    let dropped = entries.len() - items.len();
    if dropped > 0 {
        tracing::debug!(target: "bili_api", op, dropped, "dropped malformed rooms");
    }
    items
}

/// One room entry. `roomid` (lists) or `room_id` (followed); a present
/// `live_status` other than 1 is not live and dropped.
fn room_from_value(v: &Value) -> Option<LiveRoomItem> {
    if !v.is_object() {
        return None;
    }
    let room_id = match i64_field(v, "roomid") {
        0 => i64_field(v, "room_id"),
        id => id,
    };
    if room_id <= 0 {
        return None;
    }
    if v.get("live_status").is_some() && i64_field(v, "live_status") != 1 {
        return None;
    }
    let first = |keys: &[&str]| -> String {
        keys.iter()
            .map(|k| str_field(v, k))
            .find(|s| !s.is_empty())
            .map(https_cover)
            .unwrap_or_default()
    };
    let area = [str_field(v, "area_v2_name"), str_field(v, "area_name")]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("");
    Some(LiveRoomItem {
        room_id,
        uid: i64_field(v, "uid"),
        uname: str_field(v, "uname").to_owned(),
        title: str_field(v, "title").to_owned(),
        cover: first(&[
            "user_cover",
            "cover_from_user",
            "cover",
            "system_cover",
            "keyframe",
        ]),
        area: area.to_owned(),
        online: u64_field(v, "online"),
        face: first(&["face"]),
    })
}

/// `1` / `true` / `"1"` are true.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().is_some_and(|n| n != 0),
        Value::String(s) => s.trim().parse::<i64>().is_ok_and(|n| n != 0),
        _ => false,
    }
}

fn u64_value(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Positive id from an int or a numeric string.
fn id_u32(v: &Value) -> Option<u32> {
    let id = match v {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    u32::try_from(id).ok().filter(|id| *id > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Entries trimmed from research/evidence (names / ids replaced).
    fn room(roomid: i64, uname: &str) -> Value {
        json!({
            "roomid": roomid,
            "uid": 1000 + roomid,
            "title": format!("标题{roomid}"),
            "uname": uname,
            "online": 12345,
            "user_cover": "https://i0.hdslb.com/bfs/live/user.jpg",
            "system_cover": "https://i0.hdslb.com/bfs/live-key-frame/k.jpg",
            "cover": "https://i0.hdslb.com/bfs/live/user.jpg",
            "face": "https://i1.hdslb.com/bfs/face/f.jpg",
            "area_v2_parent_name": "网游",
            "area_v2_name": "英雄联盟",
            "area_name": "英雄联盟",
            "watched_show": {"num": 12345, "text_large": "1.2万人气"}
        })
    }

    fn ok(data: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "code": 0, "message": "OK", "ttl": 1, "data": data
        }))
    }

    #[tokio::test]
    async fn live_recommend_is_signed_and_reads_has_more() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        let mut no_user_cover = room(3, "C");
        no_user_cover["user_cover"] = json!("");
        no_user_cover["cover"] = json!("");
        Mock::given(method("GET"))
            .and(path("/xlive/web-interface/v1/second/getUserRecommend"))
            .and(query_param("page", "1"))
            .and(query_param("page_size", "30"))
            .and(query_param("platform", "web"))
            .and(query_param("web_location", "444.253"))
            .respond_with(ok(json!({
                "list": [room(1, "A"), {"roomid": 0, "uname": "bad"}, "x", no_user_cover],
                "has_more": 1
            })))
            .mount(&server)
            .await;
        let batch = mock_client(&server)
            .await
            .live_recommend(1)
            .await
            .expect("recommend");
        assert!(batch.more);
        assert_eq!(batch.items.len(), 2, "malformed entries dropped");
        let r = &batch.items[0];
        assert_eq!(r.room_id, 1);
        assert_eq!(r.uid, 1001);
        assert_eq!(r.uname, "A");
        assert_eq!(r.title, "标题1");
        assert_eq!(r.area, "英雄联盟");
        assert_eq!(r.online, 12345);
        assert_eq!(r.cover, "https://i0.hdslb.com/bfs/live/user.jpg");
        assert_eq!(r.face, "https://i1.hdslb.com/bfs/face/f.jpg");
        assert_eq!(
            batch.items[1].cover, "https://i0.hdslb.com/bfs/live-key-frame/k.jpg",
            "no room cover: keyframe"
        );
        let requests = server.received_requests().await.expect("recorded");
        let req = requests
            .iter()
            .find(|r| r.url.path().ends_with("getUserRecommend"))
            .expect("sent");
        let query = req.url.query().unwrap_or("");
        assert!(
            query.contains("w_rid=") && query.contains("wts="),
            "{query}"
        );
    }

    #[tokio::test]
    async fn live_recommend_has_more_zero_ends() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-interface/v1/second/getUserRecommend"))
            .respond_with(ok(json!({"list": [room(1, "A")], "has_more": 0})))
            .mount(&server)
            .await;
        let batch = mock_client(&server)
            .await
            .live_recommend(3)
            .await
            .expect("recommend");
        assert!(!batch.more);
        assert_eq!(batch.items.len(), 1);
    }

    #[tokio::test]
    async fn live_recommend_anonymous_minus_101_is_the_end() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        // research/evidence/second-getUserRecommend.p10-anon.json
        Mock::given(method("GET"))
            .and(path("/xlive/web-interface/v1/second/getUserRecommend"))
            .and(query_param("page", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101, "message": "账号未登录", "ttl": 1,
                "data": {"list": [], "has_more": 0, "cover_source": 0}
            })))
            .mount(&server)
            .await;
        let batch = mock_client(&server)
            .await
            .live_recommend(10)
            .await
            .expect("-101 is not an error here");
        assert!(batch.items.is_empty());
        assert!(!batch.more);
    }

    #[tokio::test]
    async fn live_areas_parse_string_ids_and_drop_bad_ones() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/room/v1/Area/getList"))
            .and(query_param_is_missing("w_rid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "msg": "success", "message": "success",
                "data": [
                    {"id": 2, "name": "网游", "list": [
                        {"id": "86", "parent_id": "2", "name": "英雄联盟", "lock_status": "0"},
                        {"id": "abc", "name": "坏 id"},
                        {"id": "0", "name": "零"},
                        {"id": "329", "parent_id": "2", "name": "无畏契约"}
                    ]},
                    {"id": "3", "name": "手游", "list": []},
                    {"id": "x", "name": "坏父分区", "list": []},
                    {"id": 9, "name": "", "list": []}
                ]
            })))
            .mount(&server)
            .await;
        let areas = mock_client(&server)
            .await
            .live_areas()
            .await
            .expect("areas");
        assert_eq!(areas.len(), 2);
        assert_eq!(areas[0].id, 2);
        assert_eq!(areas[0].name, "网游");
        assert_eq!(
            areas[0].subs,
            vec![
                LiveSubArea {
                    id: 86,
                    name: "英雄联盟".into()
                },
                LiveSubArea {
                    id: 329,
                    name: "无畏契约".into()
                },
            ]
        );
        assert_eq!(areas[1].id, 3, "string parent id");
        assert!(areas[1].subs.is_empty());
    }

    #[tokio::test]
    async fn live_area_rooms_end_on_count() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/room/v3/area/getRoomList"))
            .and(query_param("platform", "web"))
            .and(query_param("parent_area_id", "2"))
            .and(query_param("area_id", "86"))
            .and(query_param("sort_type", "live_time"))
            .and(query_param("page", "1"))
            .and(query_param("page_size", "30"))
            .and(query_param_is_missing("w_rid"))
            .respond_with(ok(
                json!({"count": 31, "list": [room(1, "A"), room(2, "B")]}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/room/v3/area/getRoomList"))
            .and(query_param("page", "2"))
            .respond_with(ok(json!({"count": 31, "list": [room(3, "C")]})))
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let p1 = client
            .live_area_rooms(2, 86, LiveAreaSort::LiveTime, 1)
            .await
            .expect("p1");
        assert_eq!(p1.items.len(), 2);
        assert!(p1.more, "30 < 31");
        let p2 = client
            .live_area_rooms(2, 86, LiveAreaSort::LiveTime, 2)
            .await
            .expect("p2");
        assert!(!p2.more, "60 >= 31");
    }

    #[tokio::test]
    async fn live_area_rooms_empty_page_ends() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/room/v3/area/getRoomList"))
            .and(query_param("sort_type", "online"))
            .respond_with(ok(json!({"count": 9999, "list": []})))
            .mount(&server)
            .await;
        let batch = mock_client(&server)
            .await
            .live_area_rooms(0, 0, LiveAreaSort::Online, 11)
            .await
            .expect("empty");
        assert!(batch.items.is_empty());
        assert!(!batch.more);
    }

    #[tokio::test]
    async fn live_area_rooms_unknown_area_is_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/room/v3/area/getRoomList"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 404, "msg": "这个分区不存在啦", "message": "这个分区不存在啦", "data": []
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .live_area_rooms(2, 99999, LiveAreaSort::Online, 1)
            .await
            .expect_err("404");
        assert!(matches!(err, Error::Api { code: 404, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn live_followed_reads_both_room_id_spellings() {
        let server = MockServer::start().await;
        let documented = json!({
            "room_id": 11, "roomid": 0, "uid": 21, "uname": "D",
            "title": "t", "face": "http://i0.hdslb.com/bfs/face/d.jpg",
            "cover_from_user": "https://i0.hdslb.com/bfs/live/c.jpg",
            "keyframe": "https://i0.hdslb.com/bfs/live-key-frame/k.jpg",
            "area_v2_name": "虚拟主播", "online": 0, "live_status": 1
        });
        let offline = json!({"room_id": 12, "live_status": 0, "uname": "off"});
        let rooms = vec![room(5, "A"), documented, offline];
        Mock::given(method("GET"))
            .and(path("/xlive/web-ucenter/v1/xfetter/GetWebList"))
            .and(query_param("page", "1"))
            .and(query_param("page_size", "10"))
            .and(query_param_is_missing("w_rid"))
            .respond_with(ok(json!({"rooms": rooms, "count": 3})))
            .mount(&server)
            .await;
        let batch = mock_client(&server)
            .await
            .live_followed(1)
            .await
            .expect("followed");
        assert!(!batch.more, "short page is the last");
        let ids: Vec<i64> = batch.items.iter().map(|r| r.room_id).collect();
        assert_eq!(ids, vec![5, 11], "offline entry dropped");
        let d = &batch.items[1];
        assert_eq!(d.cover, "https://i0.hdslb.com/bfs/live/c.jpg");
        assert_eq!(
            d.face, "https://i0.hdslb.com/bfs/face/d.jpg",
            "https upgrade"
        );
        assert_eq!(d.area, "虚拟主播");
        assert_eq!(d.online, 0);
    }

    #[tokio::test]
    async fn live_followed_full_page_has_more() {
        let server = MockServer::start().await;
        let rooms: Vec<Value> = (1..=10).map(|i| room(i, "x")).collect();
        Mock::given(method("GET"))
            .and(path("/xlive/web-ucenter/v1/xfetter/GetWebList"))
            .respond_with(ok(json!({"rooms": rooms})))
            .mount(&server)
            .await;
        let batch = mock_client(&server)
            .await
            .live_followed(1)
            .await
            .expect("followed");
        assert!(batch.more);
        assert_eq!(batch.items.len(), 10);
    }

    #[tokio::test]
    async fn live_followed_minus_101_is_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-ucenter/v1/xfetter/GetWebList"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101, "message": "账号未登录", "ttl": 1, "data": null
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .live_followed(1)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }
}
