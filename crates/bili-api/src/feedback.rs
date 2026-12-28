//! Home-feed "not interested" feedback (`POST /x/web-interface/feedback/dislike`
//! and `/cancel`).
//!
//! Form POST with `csrf` (`bili_jct`), not WBI-signed, never retried.
//! Parameters follow the www.bilibili.com home bundle (captured 2026-11-23);
//! `code=0` on success was confirmed on a real account the same day.

use crate::client::Client;
use crate::error::{Error, Result};
use crate::feed::DislikeTarget;

/// `reason_id` for 「内容不感兴趣」.
pub const DISLIKE_REASON_CONTENT: u8 = 1;
/// `reason_id` for 「不想看此UP主」.
pub const DISLIKE_REASON_UP: u8 = 4;

impl Client {
    /// Mark a home-feed card as not interesting. Without a csrf cookie the
    /// request is not sent ([`Error::NotLoggedIn`]); `aid <= 0` is
    /// [`Error::Decode`] and not sent. `-101` → `NotLoggedIn`, `-111` →
    /// `CsrfInvalid`, other codes stay `Api`.
    pub async fn feed_dislike(&self, target: &DislikeTarget, reason_id: u8) -> Result<()> {
        self.post_dislike(
            "feed_dislike",
            "/x/web-interface/feedback/dislike",
            target,
            reason_id,
        )
        .await
    }

    /// Undo [`Self::feed_dislike`] with the same target and reason. Same
    /// rules and error mapping.
    pub async fn feed_dislike_cancel(&self, target: &DislikeTarget, reason_id: u8) -> Result<()> {
        self.post_dislike(
            "feed_dislike_cancel",
            "/x/web-interface/feedback/dislike/cancel",
            target,
            reason_id,
        )
        .await
    }

    async fn post_dislike(
        &self,
        op: &'static str,
        endpoint: &str,
        target: &DislikeTarget,
        reason_id: u8,
    ) -> Result<()> {
        if target.aid <= 0 {
            return Err(Error::decode(op, "missing aid"));
        }
        let Some(csrf) = self.cookie_value("bili_jct") else {
            return Err(Error::NotLoggedIn);
        };
        let url = format!("{}{endpoint}", self.config().api_base);
        let form = [
            ("app_id", "100".to_owned()),
            ("platform", "5".to_owned()),
            ("from_spmid", String::new()),
            ("spmid", "333.1007.0.0".to_owned()),
            ("goto", target.goto.clone()),
            ("id", target.aid.to_string()),
            ("mid", target.mid.to_string()),
            ("track_id", target.track_id.clone()),
            ("feedback_page", "1".to_owned()),
            ("reason_id", reason_id.to_string()),
            ("csrf", csrf),
        ];
        self.post_form_with(op, &url, &form, None, None).await?;
        tracing::debug!(target: "bili_api", op, reason_id, "ok");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const DISLIKE: &str = "/x/web-interface/feedback/dislike";
    const CANCEL: &str = "/x/web-interface/feedback/dislike/cancel";

    fn target() -> DislikeTarget {
        DislikeTarget {
            aid: 115_000_001,
            goto: "av".into(),
            track_id: "web_pegasus_0.router-web-pegasus-1.17.x".into(),
            mid: 25_910_292,
        }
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

    async fn mount_ok(server: &MockServer, p: &str, expect: u64) {
        Mock::given(method("POST"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "ttl": 1
            })))
            .expect(expect)
            .mount(server)
            .await;
    }

    async fn form_of(server: &MockServer, p: &str) -> (String, Vec<(String, String)>) {
        let reqs = server.received_requests().await.expect("recorded");
        let req = reqs.iter().find(|r| r.url.path() == p).expect("request");
        let query = req.url.query().unwrap_or("").to_owned();
        let fields = url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        (query, fields)
    }

    fn expected_form(reason: &str) -> Vec<(String, String)> {
        [
            ("app_id", "100"),
            ("platform", "5"),
            ("from_spmid", ""),
            ("spmid", "333.1007.0.0"),
            ("goto", "av"),
            ("id", "115000001"),
            ("mid", "25910292"),
            ("track_id", "web_pegasus_0.router-web-pegasus-1.17.x"),
            ("feedback_page", "1"),
            ("reason_id", reason),
            ("csrf", "test-bili-jct"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
    }

    #[tokio::test]
    async fn feed_dislike_posts_full_form_with_csrf_without_wbi() {
        let server = MockServer::start().await;
        mount_ok(&server, DISLIKE, 1).await;
        logged_in_client(&server)
            .await
            .feed_dislike(&target(), DISLIKE_REASON_CONTENT)
            .await
            .expect("dislike");
        let (query, fields) = form_of(&server, DISLIKE).await;
        assert!(!query.contains("w_rid="), "must not be signed");
        assert!(!query.contains("wts="), "must not be signed");
        assert_eq!(fields, expected_form("1"));
    }

    #[tokio::test]
    async fn feed_dislike_cancel_posts_same_form() {
        let server = MockServer::start().await;
        mount_ok(&server, CANCEL, 1).await;
        logged_in_client(&server)
            .await
            .feed_dislike_cancel(&target(), DISLIKE_REASON_UP)
            .await
            .expect("cancel");
        let (query, fields) = form_of(&server, CANCEL).await;
        assert!(!query.contains("w_rid="), "must not be signed");
        assert_eq!(fields, expected_form("4"));
    }

    #[tokio::test]
    async fn feed_dislike_rejects_without_sending() {
        let server = MockServer::start().await;
        mount_ok(&server, DISLIKE, 0).await;
        mount_ok(&server, CANCEL, 0).await;
        let err = mock_client(&server)
            .await
            .feed_dislike(&target(), DISLIKE_REASON_CONTENT)
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let err = mock_client(&server)
            .await
            .feed_dislike_cancel(&target(), DISLIKE_REASON_CONTENT)
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let bad = DislikeTarget { aid: 0, ..target() };
        let err = logged_in_client(&server)
            .await
            .feed_dislike(&bad, DISLIKE_REASON_CONTENT)
            .await
            .expect_err("no aid");
        assert!(
            matches!(
                err,
                Error::Decode {
                    op: "feed_dislike",
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn feed_dislike_maps_errors() {
        async fn with(code: i64, cancel: bool) -> Error {
            let server = MockServer::start().await;
            let p = if cancel { CANCEL } else { DISLIKE };
            Mock::given(method("POST"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code,
                    "message": "x",
                    "data": null
                })))
                .expect(1)
                .mount(&server)
                .await;
            let client = logged_in_client(&server).await;
            let res = if cancel {
                client
                    .feed_dislike_cancel(&target(), DISLIKE_REASON_CONTENT)
                    .await
            } else {
                client.feed_dislike(&target(), DISLIKE_REASON_CONTENT).await
            };
            res.expect_err("error code")
        }
        assert!(matches!(with(-101, false).await, Error::NotLoggedIn));
        assert!(matches!(with(-111, false).await, Error::CsrfInvalid { .. }));
        let err = with(-400, false).await;
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "feed_dislike",
                    code: -400,
                    ..
                }
            ),
            "{err:?}"
        );
        let err = with(12345, true).await;
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "feed_dislike_cancel",
                    code: 12345,
                    ..
                }
            ),
            "{err:?}"
        );
    }
}
