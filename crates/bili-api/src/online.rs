//! Current audience for an archive part or PGC episode.

use serde::Deserialize;

use crate::{Client, Result, VideoId};

#[derive(Deserialize)]
struct OnlineData {
    #[serde(default)]
    total: Option<String>,
}

impl Client {
    /// `GET /x/player/online/total`. Keeps server-formatted counts intact;
    /// unavailable values never become a misleading zero audience.
    pub async fn video_online_total(&self, id: &VideoId, cid: u64) -> Result<Option<String>> {
        let url = format!("{}/x/player/online/total", self.config().api_base);
        let identity = match id {
            VideoId::Bvid(bvid) => ("bvid", bvid.clone()),
            VideoId::Aid(aid) => ("aid", aid.to_string()),
        };
        let data: OnlineData = self
            .get_json(&url, &[identity, ("cid", cid.to_string())])
            .await?;
        Ok(data.total.as_deref().and_then(normalize_total))
    }
}

fn normalize_total(raw: &str) -> Option<String> {
    let total = raw.trim();
    (!matches!(total, "" | "-" | "0")).then(|| total.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn video_online_total_bvid_and_formatted_values() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;
        for (raw, expected) in [
            (Some("1"), Some("1")),
            (Some(" 54 "), Some("54")),
            (Some("1000+"), Some("1000+")),
            (Some("1.2万+"), Some("1.2万+")),
            (Some(""), None),
            (Some("  "), None),
            (Some(" - "), None),
            (Some("0"), None),
            (None, None),
        ] {
            let mock = Mock::given(method("GET"))
                .and(path("/x/player/online/total"))
                .and(query_param("bvid", "BV1test000001"))
                .and(query_param("cid", "22"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 0, "data": {"total": raw}
                })))
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let total = client
                .video_online_total(&VideoId::Bvid("BV1test000001".into()), 22)
                .await
                .unwrap();
            assert_eq!(total.as_deref(), expected);
            let requests = server.received_requests().await.unwrap();
            let query: Vec<_> = requests.last().unwrap().url.query_pairs().collect();
            assert_eq!(query.len(), 2);
            assert!(!query.iter().any(|(key, _)| key == "aid"));
            drop(mock);
        }
    }

    #[tokio::test]
    async fn video_online_total_aid_for_pgc() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/player/online/total"))
            .and(query_param("aid", "11"))
            .and(query_param("cid", "33"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "data": {"total": "128"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let total = mock_client(&server)
            .await
            .video_online_total(&VideoId::Aid(11), 33)
            .await
            .unwrap();
        assert_eq!(total.as_deref(), Some("128"));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests[0].url.query_pairs().count(), 2);
        assert!(!requests[0].url.query_pairs().any(|(key, _)| key == "bvid"));
    }

    #[tokio::test]
    async fn video_online_total_api_errors() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;
        for code in [-400, -404, -101] {
            let _mock = Mock::given(path("/x/player/online/total"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code, "message": "unavailable"
                })))
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let error = client
                .video_online_total(&VideoId::Aid(11), 22)
                .await
                .unwrap_err();
            match code {
                -101 => assert!(matches!(error, Error::NotLoggedIn)),
                _ => assert!(matches!(error, Error::Api { code: actual, .. } if actual == code)),
            }
        }
    }
}
