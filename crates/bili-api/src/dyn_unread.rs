//! New-dynamics checks: the unread count behind the header's dynamics
//! entrance (`GET /x/web-interface/dynamic/entrance`) and the "N new
//! dynamics since the baseline" count of the dynamics page
//! (`GET /x/polymer/web-dynamic/v1/feed/all/update`).
//!
//! Both are login-only (`code -101` → [`crate::Error::NotLoggedIn`]),
//! unsigned like `feed/all`, and read-only: the server-side read position
//! only moves when the first `feed/all` page is fetched (task probe
//! 2026-11-24). Counts are read leniently (number or numeric string); a
//! missing count is 0. Logs carry the op and the count only — never the
//! URL, baseline or mid.

use serde_json::Value;

use crate::client::Client;
use crate::dynamics::{DynFeedType, u64_field};
use crate::error::Result;

impl Client {
    /// Unread dynamics count of the header entrance
    /// (`data.update_info.item.count`). The three read-baseline offsets the
    /// web client keeps in cookies are always sent as 0.
    pub async fn dyn_unread_count(&self) -> Result<u32> {
        let url = format!(
            "{}/x/web-interface/dynamic/entrance",
            self.config().api_base
        );
        let params = [
            ("alltype_offset", "0".to_owned()),
            ("video_offset", "0".to_owned()),
            ("article_offset", "0".to_owned()),
        ];
        let data: Value = self.get_json(&url, &params).await?;
        let count = data
            .get("update_info")
            .and_then(|u| u.get("item"))
            .map_or(0, |item| clamp(u64_field(item, "count")));
        tracing::debug!(target: "bili_api", op = "dyn_unread_count", count, "dynamics unread");
        Ok(count)
    }

    /// Number of dynamics of `kind` newer than `baseline` (a first page's
    /// [`crate::DynamicsPage::update_baseline`]), `data.update_num`.
    pub async fn feed_update_num(&self, kind: DynFeedType, baseline: &str) -> Result<u32> {
        let url = format!(
            "{}/x/polymer/web-dynamic/v1/feed/all/update",
            self.config().api_base
        );
        let params = [
            ("type", kind.as_param().to_owned()),
            ("update_baseline", baseline.to_owned()),
        ];
        let data: Value = self.get_json(&url, &params).await?;
        let n = clamp(u64_field(&data, "update_num"));
        tracing::debug!(target: "bili_api", op = "feed_update_num", n, "dynamics update");
        Ok(n)
    }
}

fn clamp(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ENTRANCE: &str = "/x/web-interface/dynamic/entrance";
    const UPDATE: &str = "/x/polymer/web-dynamic/v1/feed/all/update";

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

    fn entrance_body(count: Value) -> Value {
        json!({
            "code": 0,
            "message": "0",
            "data": {
                "entrance": {"type": "dyn", "mid": 0},
                "update_info": {"type": 1, "item": {"count": count}}
            }
        })
    }

    async fn unread_of(body: Value) -> u32 {
        let server = server_with(ENTRANCE, body).await;
        mock_client(&server)
            .await
            .dyn_unread_count()
            .await
            .expect("count")
    }

    async fn update_of(body: Value) -> u32 {
        let server = server_with(UPDATE, body).await;
        mock_client(&server)
            .await
            .feed_update_num(DynFeedType::All, "1000000000000000001")
            .await
            .expect("update_num")
    }

    async fn query_of(server: &MockServer, route: &str) -> String {
        let requests = server.received_requests().await.expect("requests");
        let req = requests
            .iter()
            .find(|r| r.url.path() == route)
            .expect("request sent");
        req.url.query().unwrap_or("").to_owned()
    }

    #[tokio::test]
    async fn dyn_unread_count_reads_number_and_string() {
        assert_eq!(unread_of(entrance_body(json!(7))).await, 7);
        assert_eq!(unread_of(entrance_body(json!("12"))).await, 12);
    }

    #[tokio::test]
    async fn dyn_unread_count_missing_is_zero() {
        let body = json!({"code": 0, "message": "0", "data": {"entrance": {"type": "none"}}});
        assert_eq!(unread_of(body).await, 0);
        let body = json!({"code": 0, "message": "0", "data": {"update_info": {"item": {}}}});
        assert_eq!(unread_of(body).await, 0);
        assert_eq!(unread_of(entrance_body(json!(null))).await, 0);
    }

    #[tokio::test]
    async fn dyn_unread_count_sends_zero_offsets() {
        let server = server_with(ENTRANCE, entrance_body(json!(0))).await;
        mock_client(&server)
            .await
            .dyn_unread_count()
            .await
            .expect("count");
        let query = query_of(&server, ENTRANCE).await;
        for p in ["alltype_offset=0", "video_offset=0", "article_offset=0"] {
            assert!(query.split('&').any(|q| q == p), "{p} missing in {query}");
        }
        assert!(!query.contains("w_rid"), "unsigned, got {query}");
    }

    #[tokio::test]
    async fn dyn_unread_count_minus_101_maps_to_not_logged_in() {
        let server = server_with(
            ENTRANCE,
            json!({"code": -101, "message": "账号未登录", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .dyn_unread_count()
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn feed_update_num_reads_number_and_string() {
        let body = |n: Value| json!({"code": 0, "message": "0", "data": {"update_num": n}});
        assert_eq!(update_of(body(json!(3))).await, 3);
        assert_eq!(update_of(body(json!("5"))).await, 5);
        assert_eq!(update_of(body(json!(0))).await, 0);
        assert_eq!(
            update_of(json!({"code": 0, "message": "0", "data": {}})).await,
            0
        );
    }

    #[tokio::test]
    async fn feed_update_num_sends_type_and_baseline() {
        let body = json!({"code": 0, "message": "0", "data": {"update_num": 0}});
        let server = server_with(UPDATE, body).await;
        mock_client(&server)
            .await
            .feed_update_num(DynFeedType::Video, "1000000000000000001")
            .await
            .expect("update_num");
        let query = query_of(&server, UPDATE).await;
        assert!(query.split('&').any(|q| q == "type=video"), "{query}");
        assert!(
            query
                .split('&')
                .any(|q| q == "update_baseline=1000000000000000001"),
            "{query}"
        );
        assert!(!query.contains("w_rid"), "unsigned, got {query}");
    }

    #[tokio::test]
    async fn feed_update_num_minus_101_maps_to_not_logged_in() {
        let server = server_with(
            UPDATE,
            json!({"code": -101, "message": "账号未登录", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .feed_update_num(DynFeedType::All, "1")
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }
}
