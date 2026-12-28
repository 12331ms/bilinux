//! User search (`search/type`, `search_type=bili_user`).
//!
//! Past-the-end requests echo the page number unchanged and return an empty
//! `result`, so end detection is "empty result first, `numPages` precheck
//! second" — no clamp comparison (unlike the video endpoint).

use serde_json::Value;

use super::{
    bool_field, i64_field, page_u32, parse_duration_secs, parse_entries, str_field, u64_field,
    wrong_type,
};
use crate::client::Client;
use crate::error::Result;
use crate::feed::https_cover;
use crate::space::badge_code;

/// User result ordering (`order` + `order_sort`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UserOrder {
    /// Web default (relevance); no `order` parameter.
    #[default]
    Default,
    FansDesc,
    FansAsc,
    LevelDesc,
}

impl UserOrder {
    fn params(self) -> Vec<(&'static str, String)> {
        let (order, sort) = match self {
            UserOrder::Default => return Vec::new(),
            UserOrder::FansDesc => ("fans", "0"),
            UserOrder::FansAsc => ("fans", "1"),
            UserOrder::LevelDesc => ("level", "0"),
        };
        vec![("order", order.to_owned()), ("order_sort", sort.to_owned())]
    }
}

/// User type filter. Discriminants are the endpoint's `user_type` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum UserType {
    /// Not sent.
    #[default]
    All = 0,
    /// Uploaders only (`is_upuser = 1`).
    Up = 1,
    /// Verified (personal / organization) users.
    Verified = 3,
}

/// One of the UP's latest uploads carried in a user entry's `res[]`
/// (newest first, up to 3; titles carry no highlight).
#[derive(Debug, Clone, Default)]
pub struct UpVideo {
    pub bvid: String,
    pub title: String,
    /// `https` cover URL without a size suffix; see [`crate::cover_url`].
    pub cover: String,
    /// Seconds.
    pub duration: u32,
    pub view: u64,
    /// Unix seconds.
    pub pubdate: i64,
}

/// One user result (`search_type=bili_user` entries and the all/v2
/// `bili_user` group share the field shape).
#[derive(Clone)]
pub struct UserSearchItem {
    pub mid: i64,
    pub uname: String,
    /// User signature.
    pub usign: String,
    pub fans: u64,
    /// Upload count (`videos`).
    pub videos: u64,
    /// `https` avatar URL without a size suffix; see [`crate::cover_url`].
    pub avatar: String,
    pub level: i64,
    pub is_senior_member: bool,
    /// `official_verify.type`: 127 = none, 0 = personal, 1 = organization.
    pub official_type: i64,
    /// Latest uploads (`res[]`, server order, at most 3).
    pub recent: Vec<UpVideo>,
    /// Currently live (`is_live`).
    pub is_live: bool,
    /// Live room id; present even when not live, 0 when the user has none.
    pub room_id: i64,
}

impl Default for UserSearchItem {
    fn default() -> Self {
        Self {
            mid: 0,
            uname: String::new(),
            usign: String::new(),
            fans: 0,
            videos: 0,
            avatar: String::new(),
            level: 0,
            is_senior_member: false,
            official_type: 127,
            recent: Vec::new(),
            is_live: false,
            room_id: 0,
        }
    }
}

impl std::fmt::Debug for UserSearchItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserSearchItem")
            .field("mid", &self.mid)
            .field("level", &self.level)
            .finish_non_exhaustive()
    }
}

/// One page of user results plus the server's page count.
#[derive(Debug, Clone)]
pub struct UserSearchPage {
    pub items: Vec<UserSearchItem>,
    /// `numPages` from the response; 0 when absent (the precheck is skipped).
    /// Unlike the video endpoint this value tracks the real page count.
    pub num_pages: u32,
}

impl Client {
    /// Search users by keyword (1-based `page`). The WBI signature is
    /// mandatory: unsigned wbi-path requests answer `code 0` with an empty
    /// `result`. End detection is the caller's job: an empty `result` means
    /// the end, with `num_pages` as a secondary precheck.
    pub async fn search_users(
        &self,
        keyword: &str,
        page: u32,
        order: UserOrder,
        user_type: UserType,
    ) -> Result<UserSearchPage> {
        let mut extra = order.params();
        if user_type != UserType::All {
            extra.push(("user_type", (user_type as u8).to_string()));
        }
        let data = self.search_type("bili_user", keyword, page, extra).await?;
        let items = parse_entries("search_users", &data.result, user_from_value);
        let num_pages = page_u32(&data.num_pages);
        tracing::debug!(
            target: "bili_api",
            op = "search_users",
            page,
            num_pages,
            n = items.len(),
            "user search"
        );
        Ok(UserSearchPage { items, num_pages })
    }
}

pub(super) fn user_from_value(v: &Value) -> Option<UserSearchItem> {
    if wrong_type(v, "bili_user") {
        return None;
    }
    let mid = i64_field(v, "mid");
    let uname = str_field(v, "uname");
    if mid == 0 || uname.is_empty() {
        return None;
    }
    let recent = v
        .get("res")
        .and_then(Value::as_array)
        .map(|res| res.iter().filter_map(up_video_from_value).collect())
        .unwrap_or_default();
    Some(UserSearchItem {
        mid,
        uname: uname.to_owned(),
        usign: str_field(v, "usign").to_owned(),
        fans: u64_field(v, "fans"),
        videos: u64_field(v, "videos"),
        avatar: https_cover(str_field(v, "upic")),
        level: i64_field(v, "level"),
        is_senior_member: badge_code(&v["is_senior_member"]) == Some(1),
        official_type: badge_code(&v["official_verify"]["type"]).unwrap_or(127),
        recent,
        is_live: bool_field(v, "is_live"),
        room_id: i64_field(v, "room_id"),
    })
}

fn up_video_from_value(v: &Value) -> Option<UpVideo> {
    let bvid = str_field(v, "bvid");
    if bvid.is_empty() {
        return None;
    }
    Some(UpVideo {
        bvid: bvid.to_owned(),
        title: str_field(v, "title").to_owned(),
        cover: https_cover(str_field(v, "pic")),
        duration: parse_duration_secs(str_field(v, "duration")),
        // `play` is a string here ("1479480").
        view: u64_field(v, "play"),
        pubdate: i64_field(v, "pubdate"),
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub(in crate::search) fn user_entry(mid: i64, uname: &str) -> serde_json::Value {
        json!({
            "type": "bili_user",
            "mid": mid,
            "uname": uname,
            "usign": "签名",
            "fans": "8.9万",
            "videos": 61,
            "upic": "//i0.hdslb.com/bfs/face/abc.jpg",
            "level": 6,
            "official_verify": {"type": 0, "desc": "个人认证"},
            "is_live": 1,
            "room_id": 173551,
            "is_upuser": 1,
            "res": [
                {
                    "aid": 1, "bvid": "BV1r1", "title": "最新投稿",
                    "pubdate": 1795165200,
                    "pic": "//i0.hdslb.com/bfs/archive/r1.jpg",
                    "play": "1479480", "dm": 1307, "duration": "10:15"
                },
                {"aid": 2, "bvid": "", "title": "无 bvid"},
                {
                    "aid": 3, "bvid": "BV1r3", "title": "第二条",
                    "pubdate": 1794906000,
                    "pic": "//i1.hdslb.com/bfs/archive/r3.jpg",
                    "play": "924865", "duration": "1:33"
                }
            ]
        })
    }

    fn user_search_body(result: Vec<serde_json::Value>, num_pages: u32) -> serde_json::Value {
        json!({
            "code": 0,
            "message": "0",
            "data": {
                "page": 1,
                "pagesize": 20,
                "numResults": 3,
                "numPages": num_pages,
                "result": result
            }
        })
    }

    #[test]
    fn user_badges_handle_numeric_strings_and_unknown_flags() {
        let mut item = user_entry(42, "tester");
        assert!(!user_from_value(&item).expect("user").is_senior_member);
        assert_eq!(UserSearchItem::default().official_type, 127);
        for (flag, senior, official) in [
            (json!(1), true, 1),
            (json!("1"), true, 1),
            (json!(0), false, 0),
            (json!("0"), false, 0),
            (json!("invalid"), false, 127),
            (json!(null), false, 127),
        ] {
            item["is_senior_member"] = flag.clone();
            item["official_verify"]["type"] = flag;
            let user = user_from_value(&item).expect("user");
            assert_eq!(user.is_senior_member, senior);
            assert_eq!(user.official_type, official);
            assert!(!format!("{user:?}").contains("hdslb.com"));
        }
    }

    #[test]
    fn order_params() {
        assert!(UserOrder::Default.params().is_empty());
        assert_eq!(
            UserOrder::FansAsc.params(),
            [("order", "fans".to_owned()), ("order_sort", "1".to_owned())]
        );
        assert_eq!(UserOrder::LevelDesc.params()[0].1, "level");
    }

    #[test]
    fn recent_uploads_parse_and_drop_bvid_less() {
        let u = user_from_value(&user_entry(42, "UP")).expect("user");
        assert!(u.is_live);
        assert_eq!(u.room_id, 173_551);
        assert_eq!(u.recent.len(), 2, "bvid-less upload dropped");
        let r = &u.recent[0];
        assert_eq!(r.bvid, "BV1r1");
        assert_eq!(r.title, "最新投稿");
        assert_eq!(r.view, 1_479_480);
        assert_eq!(r.duration, 615);
        assert_eq!(r.pubdate, 1_795_165_200);
        assert_eq!(r.cover, "https://i0.hdslb.com/bfs/archive/r1.jpg");
        assert_eq!(u.recent[1].bvid, "BV1r3");

        let bare = user_from_value(&json!({"mid": 7, "uname": "x"})).expect("user");
        assert!(bare.recent.is_empty());
        assert!(!bare.is_live);
        assert_eq!(bare.room_id, 0);
        assert_eq!(bare.official_type, 127);
    }

    #[tokio::test]
    async fn search_users_parses_entries_and_numpages() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "bili_user"))
            .and(query_param("keyword", "测试"))
            .and(query_param("page", "1"))
            .and(query_param_is_missing("order"))
            .and(query_param_is_missing("user_type"))
            .respond_with(ResponseTemplate::new(200).set_body_json(user_search_body(
                vec![
                    user_entry(42, "测试UP主"),
                    json!({"type": "bili_user", "uname": "无 mid"}),
                    json!({"type": "bili_user", "mid": 7, "uname": ""}),
                    json!({"type": "video", "bvid": "BV1v", "title": "视频条目"}),
                ],
                3,
            )))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_users("测试", 1, UserOrder::Default, UserType::All)
            .await
            .expect("user search");
        assert_eq!(page.num_pages, 3);
        assert_eq!(page.items.len(), 1, "mid-less, name-less, non-user drop");
        let u = &page.items[0];
        assert_eq!(u.mid, 42);
        assert_eq!(u.uname, "测试UP主");
        assert_eq!(u.usign, "签名");
        assert_eq!(u.fans, 89_000);
        assert_eq!(u.videos, 61);
        assert_eq!(u.avatar, "https://i0.hdslb.com/bfs/face/abc.jpg");
        assert_eq!(u.level, 6);
        assert_eq!(u.official_type, 0);
        assert_eq!(u.recent.len(), 2);
    }

    #[tokio::test]
    async fn search_users_sends_order_and_type() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("search_type", "bili_user"))
            .and(query_param("order", "fans"))
            .and(query_param("order_sort", "0"))
            .and(query_param("user_type", "3"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(user_search_body(vec![user_entry(1, "a")], 1)),
            )
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_users("测试", 1, UserOrder::FansDesc, UserType::Verified)
            .await
            .expect("user search");
        assert_eq!(page.items.len(), 1);
    }

    #[tokio::test]
    async fn search_users_empty_result_is_the_end() {
        // Past-the-end pages echo the page number unchanged and carry an
        // empty result — unlike the video endpoint, no clamp comparison.
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .and(query_param("page", "9"))
            .respond_with(ResponseTemplate::new(200).set_body_json(user_search_body(vec![], 3)))
            .mount(&server)
            .await;
        let page = mock_client(&server)
            .await
            .search_users("测试", 9, UserOrder::Default, UserType::All)
            .await
            .expect("user search");
        assert!(page.items.is_empty());
    }

    #[tokio::test]
    async fn search_users_minus_1200_maps_to_api_error() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/type"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -1200,
                "message": "被降级过滤的请求"
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .search_users("测试", 1, UserOrder::Default, UserType::All)
            .await
            .expect_err("-1200");
        assert!(matches!(err, Error::Api { code: -1200, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn search_users_v_voucher_maps_to_risk_verification() {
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
            .search_users("测试", 1, UserOrder::Default, UserType::All)
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }
}
