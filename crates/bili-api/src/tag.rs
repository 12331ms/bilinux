//! Video tags (`GET /x/web-interface/view/detail/tag`).
//!
//! Unsigned and anonymous. `data` is a JSON array (or `null`); entries
//! without a name are dropped.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};

/// One tag shown under a video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoTag {
    pub id: i64,
    pub name: String,
    /// Raw `tag_type` (e.g. `old_channel`, `topic`). The UI does not
    /// distinguish kinds; every tag opens a keyword search.
    pub kind: String,
}

#[derive(Deserialize, Default)]
struct TagRaw {
    #[serde(default)]
    tag_id: i64,
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    tag_type: String,
}

impl Client {
    /// Tags of `bvid` in server order. `data: null` is an empty list. An
    /// empty `bvid` is [`Error::Decode`] and nothing is sent.
    pub async fn video_tags(&self, bvid: &str) -> Result<Vec<VideoTag>> {
        if bvid.trim().is_empty() {
            return Err(Error::decode("video_tags", "missing bvid"));
        }
        let url = format!("{}/x/web-interface/view/detail/tag", self.config().api_base);
        let values: Option<Vec<Value>> = self.get_json(&url, &[("bvid", bvid.to_owned())]).await?;
        let values = values.unwrap_or_default();
        let total = values.len();
        let tags: Vec<VideoTag> = values.into_iter().filter_map(tag_from_value).collect();
        if tags.len() != total {
            tracing::debug!(
                target: "bili_api",
                op = "video_tags",
                dropped = total - tags.len(),
                "dropped tags"
            );
        }
        Ok(tags)
    }
}

fn tag_from_value(value: Value) -> Option<VideoTag> {
    let raw: TagRaw = serde_json::from_value(value).ok()?;
    let name = raw.tag_name.trim();
    if name.is_empty() {
        return None;
    }
    Some(VideoTag {
        id: raw.tag_id,
        name: name.to_owned(),
        kind: raw.tag_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const BV: &str = "BV1GJ411x7h7";

    async fn mount_tags(server: &MockServer, template: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view/detail/tag"))
            .and(query_param("bvid", BV))
            .respond_with(template)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn video_tags_parses_array_in_order_without_wbi() {
        let server = MockServer::start().await;
        mount_tags(
            &server,
            ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": [
                    {"tag_id": 1, "tag_name": "音乐", "tag_type": "old_channel",
                     "jump_url": ""},
                    {"tag_id": 2, "tag_name": "  ", "tag_type": "old_channel"},
                    {"tag_id": 3, "tag_name": "BV1xx411c7mD", "tag_type": "topic",
                     "jump_url": "https://www.bilibili.com/v/topic/detail?topic_id=3"},
                    "garbage"
                ]
            })),
        )
        .await;
        let tags = mock_client(&server)
            .await
            .video_tags(BV)
            .await
            .expect("tags");
        assert_eq!(
            tags,
            vec![
                VideoTag {
                    id: 1,
                    name: "音乐".into(),
                    kind: "old_channel".into()
                },
                VideoTag {
                    id: 3,
                    name: "BV1xx411c7mD".into(),
                    kind: "topic".into()
                },
            ]
        );
        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs
            .iter()
            .find(|r| r.url.path() == "/x/web-interface/view/detail/tag")
            .expect("tag request");
        let query = req.url.query().unwrap_or("");
        assert!(!query.contains("w_rid="), "video_tags must be unsigned");
        assert!(!query.contains("wts="), "video_tags must be unsigned");
    }

    #[tokio::test]
    async fn video_tags_null_data_is_empty() {
        let server = MockServer::start().await;
        mount_tags(
            &server,
            ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "0", "data": null
            })),
        )
        .await;
        let tags = mock_client(&server)
            .await
            .video_tags(BV)
            .await
            .expect("null");
        assert!(tags.is_empty());
    }

    #[tokio::test]
    async fn video_tags_broken_json_is_error() {
        let server = MockServer::start().await;
        mount_tags(
            &server,
            ResponseTemplate::new(200).set_body_json(json!({"message": "0", "data": []})),
        )
        .await;
        let err = mock_client(&server)
            .await
            .video_tags(BV)
            .await
            .expect_err("missing code");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");

        let server = MockServer::start().await;
        mount_tags(
            &server,
            ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "0", "data": {"not": "an array"}
            })),
        )
        .await;
        let err = mock_client(&server)
            .await
            .video_tags(BV)
            .await
            .expect_err("object data");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn video_tags_api_error_and_empty_bvid() {
        let server = MockServer::start().await;
        mount_tags(
            &server,
            ResponseTemplate::new(200).set_body_json(json!({
                "code": -404, "message": "啥都木有", "data": null
            })),
        )
        .await;
        let client = mock_client(&server).await;
        let err = client.video_tags(BV).await.expect_err("404");
        assert!(matches!(err, Error::Api { code: -404, .. }), "{err:?}");

        let err = client.video_tags(" ").await.expect_err("empty");
        assert!(
            matches!(
                err,
                Error::Decode {
                    op: "video_tags",
                    ..
                }
            ),
            "{err:?}"
        );
        let reqs = server.received_requests().await.expect("recorded");
        assert_eq!(
            reqs.iter()
                .filter(|r| r.url.path() == "/x/web-interface/view/detail/tag")
                .count(),
            1,
            "empty bvid must not send"
        );
    }

    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn video_tags_live() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        let tags = client.video_tags(BV).await.expect("live tags");
        assert!(!tags.is_empty(), "expected tags for {BV}");
    }
}
