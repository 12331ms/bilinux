//! Related archives (`GET /x/web-interface/archive/related`).
//!
//! Unsigned. `data` is a JSON array (not `{list:[]}`). WBI is not required
//! and must not be sent.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::Result;
use crate::feed::https_cover;

/// One related-archive card.
#[derive(Debug, Clone)]
pub struct RelatedItem {
    pub bvid: String,
    pub title: String,
    /// `https` cover URL.
    pub pic: String,
    pub duration: u32,
    pub owner_mid: i64,
    pub owner_name: String,
    pub view: u64,
    pub danmaku: u64,
}

#[derive(Deserialize, Default)]
struct RelatedRaw {
    #[serde(default)]
    bvid: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    pic: String,
    #[serde(default)]
    duration: u32,
    #[serde(default)]
    owner: OwnerRaw,
    #[serde(default)]
    stat: StatRaw,
}

#[derive(Deserialize, Default)]
struct OwnerRaw {
    #[serde(default)]
    mid: i64,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize, Default)]
struct StatRaw {
    #[serde(default)]
    view: u64,
    #[serde(default)]
    danmaku: u64,
}

impl Client {
    /// Related archives for `bvid`. Empty when the payload is an empty array.
    pub async fn related(&self, bvid: &str) -> Result<Vec<RelatedItem>> {
        let url = format!("{}/x/web-interface/archive/related", self.config().api_base);
        let values: Vec<Value> = self.get_json(&url, &[("bvid", bvid.to_owned())]).await?;
        Ok(values.into_iter().filter_map(item_from_value).collect())
    }
}

fn item_from_value(value: Value) -> Option<RelatedItem> {
    let raw: RelatedRaw = serde_json::from_value(value).ok()?;
    if raw.bvid.is_empty() {
        return None;
    }
    Some(RelatedItem {
        bvid: raw.bvid,
        title: raw.title,
        pic: https_cover(&raw.pic),
        duration: raw.duration,
        owner_mid: raw.owner.mid,
        owner_name: raw.owner.name,
        view: raw.stat.view,
        danmaku: raw.stat.danmaku,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn mount_related(server: &MockServer, body: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path("/x/web-interface/archive/related"))
            .and(query_param("bvid", "BV1GJ411x7h7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    fn item_body() -> serde_json::Value {
        json!({
            "bvid": "BV1xx411c7mD",
            "title": "相关稿件",
            "pic": "http://i0.hdslb.com/bfs/archive/a.jpg",
            "duration": 120,
            "owner": {"mid": 7, "name": "UP", "face": "http://i0.hdslb.com/bfs/face/u.jpg"},
            "stat": {"view": 100, "danmaku": 3, "reply": 1, "favorite": 2, "coin": 4, "share": 5, "like": 6}
        })
    }

    #[tokio::test]
    async fn related_parses_array() {
        let server = MockServer::start().await;
        mount_related(
            &server,
            json!({"code": 0, "message": "0", "data": [item_body()]}),
        )
        .await;
        let items = mock_client(&server)
            .await
            .related("BV1GJ411x7h7")
            .await
            .expect("related");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].bvid, "BV1xx411c7mD");
        assert_eq!(items[0].title, "相关稿件");
        assert_eq!(items[0].pic, "https://i0.hdslb.com/bfs/archive/a.jpg");
        assert_eq!(items[0].duration, 120);
        assert_eq!(items[0].owner_mid, 7);
        assert_eq!(items[0].owner_name, "UP");
        assert_eq!(items[0].view, 100);
        assert_eq!(items[0].danmaku, 3);

        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/web-interface/archive/related")
            .expect("related request");
        let query = req.url.query().unwrap_or("");
        assert!(query.contains("bvid=BV1GJ411x7h7"), "{query}");
        assert!(
            !query.contains("w_rid="),
            "related must be unsigned, got {query}"
        );
    }

    #[tokio::test]
    async fn related_empty_page() {
        let server = MockServer::start().await;
        mount_related(&server, json!({"code": 0, "message": "0", "data": []})).await;
        let items = mock_client(&server)
            .await
            .related("BV1GJ411x7h7")
            .await
            .expect("empty");
        assert!(items.is_empty());
    }

    #[tokio::test]
    async fn related_missing_optional_fields() {
        let server = MockServer::start().await;
        mount_related(
            &server,
            json!({
                "code": 0,
                "message": "0",
                "data": [{"bvid": "BV1only00001"}]
            }),
        )
        .await;
        let items = mock_client(&server)
            .await
            .related("BV1GJ411x7h7")
            .await
            .expect("sparse");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].bvid, "BV1only00001");
        assert_eq!(items[0].title, "");
        assert_eq!(items[0].pic, "");
        assert_eq!(items[0].duration, 0);
        assert_eq!(items[0].owner_mid, 0);
        assert_eq!(items[0].owner_name, "");
        assert_eq!(items[0].view, 0);
        assert_eq!(items[0].danmaku, 0);
    }

    #[tokio::test]
    async fn related_drops_items_without_bvid() {
        let server = MockServer::start().await;
        mount_related(
            &server,
            json!({
                "code": 0,
                "message": "0",
                "data": [
                    {"title": "no bvid"},
                    item_body()
                ]
            }),
        )
        .await;
        let items = mock_client(&server)
            .await
            .related("BV1GJ411x7h7")
            .await
            .expect("filtered");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].bvid, "BV1xx411c7mD");
    }

    #[tokio::test]
    async fn related_not_found_is_api_error() {
        let server = MockServer::start().await;
        mount_related(
            &server,
            json!({"code": -404, "message": "啥都木有", "data": null}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .related("BV1GJ411x7h7")
            .await
            .expect_err("404");
        match err {
            Error::Api { code: -404, .. } => {}
            other => panic!("unexpected {other}"),
        }
    }

    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn related_live() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        let items = client.related("BV1GJ411x7h7").await.expect("live related");
        assert!(!items.is_empty(), "expected related items for BV1GJ411x7h7");
        assert!(!items[0].bvid.is_empty());
        assert!(!items[0].title.is_empty());
    }
}
