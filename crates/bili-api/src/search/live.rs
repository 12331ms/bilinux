//! Live search (`search/type`, `search_type=live_room` and `live_user`).
//!
//! - `live_room`: 40 rooms per page.
//! - `live_user`: 30 streamers per page (both live and offline).
//!
//! Past-the-end pages echo the page number and return an empty `result`
//! (same end rule as the user search: empty first, `numPages` precheck
//! second).

use serde_json::Value;

use super::{
    bool_field, i64_field, page_u32, parse_entries, str_field, strip_highlight, u64_field,
    wrong_type,
};
use crate::client::Client;
use crate::error::Result;
use crate::feed::https_cover;

/// One live room result.
#[derive(Debug, Clone)]
pub struct LiveRoomItem {
    pub room_id: i64,
    /// Streamer mid.
    pub uid: i64,
    pub uname: String,
    /// Highlight tags stripped.
    pub title: String,
    /// `https` keyframe cover (falls back to the room's own cover).
    pub cover: String,
    /// Area name (`cate_name`), highlight tags stripped.
    pub area: String,
    /// Viewer count (`online`).
    pub online: u64,
    /// Streamer avatar (`https`); empty for search results (unused there).
    pub face: String,
}

/// One page of live rooms plus the server's page count.
#[derive(Debug, Clone)]
pub struct LiveRoomPage {
    pub items: Vec<LiveRoomItem>,
    /// `numPages`; 0 when absent (the precheck is skipped).
    pub num_pages: u32,
}

/// One live streamer result (`search_type=live_user`).
#[derive(Debug, Clone)]
pub struct LiveUserItem {
    pub uid: i64,
    /// Highlight tags stripped.
    pub uname: String,
    /// Streamer avatar (`https`).
    pub face: String,
    /// Live room id (may be 0 when none).
    pub room_id: i64,
    /// Currently live (`is_live` or `live_status == 1`).
    pub is_live: bool,
    /// Follower count (`attentions`).
    pub attentions: u64,
    /// Area name (`cate_name`), highlight tags stripped.
    pub area: String,
}

/// One page of live streamers plus the server's page count.
#[derive(Debug, Clone)]
pub struct LiveUserPage {
    pub items: Vec<LiveUserItem>,
    /// `numPages`; 0 when absent (the precheck is skipped).
    pub num_pages: u32,
}

impl Client {
    /// Search live rooms by keyword (1-based `page`, web-default order).
    pub async fn search_live_rooms(&self, keyword: &str, page: u32) -> Result<LiveRoomPage> {
        let data = self
            .search_type("live_room", keyword, page, Vec::new())
            .await?;
        let items = parse_entries("search_live_rooms", &data.result, live_room_from_value);
        let num_pages = page_u32(&data.num_pages);
        tracing::debug!(
            target: "bili_api",
            op = "search_live_rooms",
            page,
            num_pages,
            n = items.len(),
            "live room search"
        );
        Ok(LiveRoomPage { items, num_pages })
    }

    /// Search live streamers by keyword (1-based `page`).
    pub async fn search_live_users(&self, keyword: &str, page: u32) -> Result<LiveUserPage> {
        let data = self
            .search_type("live_user", keyword, page, Vec::new())
            .await?;
        let items = parse_entries("search_live_users", &data.result, live_user_from_value);
        let num_pages = page_u32(&data.num_pages);
        tracing::debug!(
            target: "bili_api",
            op = "search_live_users",
            page,
            num_pages,
            n = items.len(),
            "live user search"
        );
        Ok(LiveUserPage { items, num_pages })
    }
}

fn live_room_from_value(v: &Value) -> Option<LiveRoomItem> {
    if wrong_type(v, "live_room") {
        return None;
    }
    let room_id = i64_field(v, "roomid");
    if room_id <= 0 {
        return None;
    }
    let cover = ["cover", "pic", "user_cover"]
        .into_iter()
        .map(|k| str_field(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    Some(LiveRoomItem {
        room_id,
        uid: i64_field(v, "uid"),
        uname: strip_highlight(str_field(v, "uname")),
        title: strip_highlight(str_field(v, "title")),
        cover: https_cover(cover),
        area: strip_highlight(str_field(v, "cate_name")),
        online: u64_field(v, "online"),
        face: String::new(),
    })
}

fn live_user_from_value(v: &Value) -> Option<LiveUserItem> {
    if wrong_type(v, "live_user") {
        return None;
    }
    let uid = i64_field(v, "uid");
    if uid <= 0 {
        return None;
    }
    Some(LiveUserItem {
        uid,
        uname: strip_highlight(str_field(v, "uname")),
        face: https_cover(str_field(v, "uface")),
        room_id: i64_field(v, "roomid"),
        is_live: bool_field(v, "is_live") || i64_field(v, "live_status") == 1,
        attentions: u64_field(v, "attentions"),
        area: strip_highlight(str_field(v, "cate_name")),
    })
}

#[cfg(test)]
mod tests {
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn room(roomid: serde_json::Value, title: &str) -> serde_json::Value {
        json!({
            "type": "live_room",
            "roomid": roomid,
            "uid": "1001",
            "uname": "主播",
            "uface": "//i0.hdslb.com/bfs/face/u.jpg",
            "title": title,
            "cover": "//i0.hdslb.com/bfs/live-key-frame/k.jpg",
            "user_cover": "https://i0.hdslb.com/bfs/live/c.jpg",
            "cate_name": "<em class=\"keyword\">英雄联盟</em>",
            "online": 2002,
            "live_status": 1
        })
    }

    fn body(page: u32, num_pages: u32, result: serde_json::Value) -> serde_json::Value {
        json!({
            "code": 0,
            "message": "0",
            "data": {"page": page, "pagesize": 40, "numPages": num_pages, "result": result}
        })
    }

    #[tokio::test]
    async fn search_live_rooms_parses_and_drops_bad_entries() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        let mut no_cover = room(json!(3), "无关键帧");
        no_cover["cover"] = json!("");
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "live_room"))
            .and(query_param("keyword", "英雄联盟"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body(
                1,
                10,
                json!([
                    room(json!(23232888), "点进主页"),
                    {"type": "live_room", "title": "无房间号"},
                    room(json!(0), "零房间号"),
                    {"type": "live_user", "roomid": 5, "uname": "主播条目"},
                    no_cover
                ]),
            )))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_live_rooms("英雄联盟", 1)
            .await
            .expect("live");
        assert_eq!(page.num_pages, 10);
        assert_eq!(page.items.len(), 2);
        let r = &page.items[0];
        assert_eq!(r.room_id, 23_232_888);
        assert_eq!(r.uid, 1001);
        assert_eq!(r.uname, "主播");
        assert_eq!(r.title, "点进主页");
        assert_eq!(r.area, "英雄联盟");
        assert_eq!(r.online, 2002);
        assert_eq!(r.cover, "https://i0.hdslb.com/bfs/live-key-frame/k.jpg");
        assert_eq!(
            page.items[1].cover, "https://i0.hdslb.com/bfs/live/c.jpg",
            "empty keyframe falls back to the room cover"
        );
    }

    #[tokio::test]
    async fn search_live_rooms_past_the_end_is_empty() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("page", "11"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body(11, 10, json!([]))))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_live_rooms("英雄联盟", 11)
            .await
            .expect("live");
        assert!(page.items.is_empty());
        assert_eq!(page.num_pages, 10);
    }

    #[tokio::test]
    async fn search_live_rooms_v_voucher_maps_to_risk_verification() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"v_voucher": "voucher-1"}
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .search_live_rooms("x", 1)
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }

    fn live_user(
        uid: serde_json::Value,
        uname: &str,
        is_live: serde_json::Value,
        live_status: serde_json::Value,
    ) -> serde_json::Value {
        json!({
            "type": "live_user",
            "uid": uid,
            "uname": uname,
            "uface": "//i0.hdslb.com/bfs/face/u.jpg",
            "roomid": 23232888,
            "is_live": is_live,
            "live_status": live_status,
            "attentions": 12345,
            "cate_name": "<em class=\"keyword\">英雄联盟</em>"
        })
    }

    #[tokio::test]
    async fn search_live_users_parses_strips_highlights_and_drops_bad_entries() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "live_user"))
            .and(query_param("keyword", "英雄联盟"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body(
                1,
                34,
                json!([
                    live_user(json!(1001), "<em class=\"keyword\">英雄</em>主播", json!(true), json!(1)),
                    live_user(json!(1002), "状态开播", json!(false), json!(1)),
                    live_user(json!(1003), "数字开播", json!(1), json!(0)),
                    live_user(json!(1004), "未开播", json!(false), json!(0)),
                    live_user(json!(0), "零 uid", json!(true), json!(1)),
                    {"type": "live_user", "uname": "无 uid"},
                    {"type": "live_room", "uid": 1005, "roomid": 5, "uname": "直播间条目"}
                ]),
            )))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .search_live_users("英雄联盟", 1)
            .await
            .expect("live_user");
        assert_eq!(page.num_pages, 34);
        assert_eq!(page.items.len(), 4);

        let u0 = &page.items[0];
        assert_eq!(u0.uid, 1001);
        assert_eq!(u0.uname, "英雄主播");
        assert_eq!(u0.face, "https://i0.hdslb.com/bfs/face/u.jpg");
        assert_eq!(u0.room_id, 23_232_888);
        assert!(u0.is_live);
        assert_eq!(u0.attentions, 12_345);
        assert_eq!(u0.area, "英雄联盟");

        assert!(page.items[1].is_live, "live_status == 1 counts as live");
        assert!(page.items[2].is_live, "is_live == 1 counts as live");
        assert!(!page.items[3].is_live, "both false/0 means offline");
    }

    #[tokio::test]
    async fn search_live_users_past_the_end_is_empty() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "live_user"))
            .and(query_param("page", "35"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body(35, 34, json!([]))))
            .mount(&server)
            .await;

        let page = mock_client(&server)
            .await
            .search_live_users("英雄联盟", 35)
            .await
            .expect("live_user");
        assert!(page.items.is_empty());
        assert_eq!(page.num_pages, 34);
    }

    #[tokio::test]
    async fn search_live_users_v_voucher_maps_to_risk_verification() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "live_user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"v_voucher": "voucher-1"}
            })))
            .mount(&server)
            .await;

        let err = mock_client(&server)
            .await
            .search_live_users("x", 1)
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }
}
