//! Video-page interactions for the logged-in user: read the current
//! like / coin / favourite state, like or unlike, add coins, one-tap
//! triple, list created folders with this video's membership, and move
//! the video between folders. None of these endpoints are WBI-signed.
//! Write endpoints read `bili_jct` from the cookie jar as `csrf` and are
//! never retried.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::mine::{FavFolder, fav_from_value};

/// Favourite `type` for an ordinary archive.
const FAV_TYPE_ARCHIVE: u32 = 2;

/// The current user's state on one archive (`archive/relation`).
/// Missing fields are `false` / 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveRelation {
    pub like: bool,
    /// Coins this user already gave the archive.
    pub coin: u32,
    pub favorite: bool,
    /// The user subscribed to the UGC season this archive belongs to.
    /// `false` when the archive is in no season.
    pub season_fav: bool,
}

/// Result of [`Client::coin_add`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoinResult {
    /// The bundled like succeeded (`false` when not requested or already
    /// liked).
    pub liked: bool,
}

/// Result of [`Client::like_triple`]: which parts the server completed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TripleResult {
    pub like: bool,
    pub coin: bool,
    pub fav: bool,
    /// Coins given by this triple (do not assume 2).
    pub multiply: u32,
}

/// One created folder plus whether the queried archive is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FavFolderState {
    pub folder: FavFolder,
    pub faved: bool,
}

#[derive(Deserialize, Default)]
struct RelationRaw {
    #[serde(default)]
    like: Value,
    #[serde(default)]
    coin: Value,
    #[serde(default)]
    favorite: Value,
    #[serde(default)]
    season_fav: Value,
}

#[derive(Deserialize, Default)]
struct ListAllRaw {
    #[serde(default)]
    list: Option<Vec<Value>>,
}

impl Client {
    /// `GET /x/web-interface/archive/relation` (unsigned). Sends `aid` when
    /// non-zero and `bvid` when non-empty; both missing is
    /// [`Error::Decode`] without a request.
    pub async fn archive_relation(&self, aid: u64, bvid: &str) -> Result<ArchiveRelation> {
        let bvid = bvid.trim();
        if aid == 0 && bvid.is_empty() {
            return Err(Error::decode("archive_relation", "missing aid"));
        }
        let url = format!(
            "{}/x/web-interface/archive/relation",
            self.config().api_base
        );
        let mut params = Vec::new();
        if aid != 0 {
            params.push(("aid", aid.to_string()));
        }
        if !bvid.is_empty() {
            params.push(("bvid", bvid.to_owned()));
        }
        let data: Option<RelationRaw> = self.get_json(&url, &params).await?;
        let data = data.unwrap_or_default();
        let rel = ArchiveRelation {
            like: value_bool(&data.like),
            coin: value_u32(&data.coin),
            favorite: value_bool(&data.favorite),
            season_fav: value_bool(&data.season_fav),
        };
        tracing::debug!(
            target: "bili_api",
            op = "archive_relation",
            aid,
            like = rel.like,
            coin = rel.coin,
            favorite = rel.favorite,
            season_fav = rel.season_fav,
            "ok"
        );
        Ok(rel)
    }

    /// Like (`like = true`) or unlike an archive. `65006` (already liked)
    /// on like and `65004` (not liked) on unlike are idempotent success.
    pub async fn archive_like(&self, aid: u64, like: bool) -> Result<()> {
        const OP: &str = "archive_like";
        if aid == 0 {
            return Err(Error::decode(OP, "missing aid"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/web-interface/archive/like", self.config().api_base);
        let form = [
            ("aid", aid.to_string()),
            ("like", if like { "1" } else { "2" }.to_owned()),
            ("csrf", csrf),
        ];
        match self.post_form_with(OP, &url, &form, None, None).await {
            Ok(()) => {}
            Err(Error::Api { code, .. }) if (like && code == 65006) || (!like && code == 65004) => {
                tracing::debug!(
                    target: "bili_api",
                    op = OP,
                    aid,
                    code,
                    "already in target state; treated as success"
                );
            }
            Err(e) => return Err(e),
        }
        tracing::debug!(target: "bili_api", op = OP, aid, like, "ok");
        Ok(())
    }

    /// Add `multiply` coins (1 or 2; anything else is [`Error::Decode`]
    /// without a request). `select_like` also likes the archive. Coin
    /// business codes (`-104`, `34002`..`34005`) stay [`Error::Api`].
    pub async fn coin_add(&self, aid: u64, multiply: u8, select_like: bool) -> Result<CoinResult> {
        const OP: &str = "coin_add";
        if aid == 0 {
            return Err(Error::decode(OP, "missing aid"));
        }
        if !(1..=2).contains(&multiply) {
            return Err(Error::decode(OP, "invalid multiply"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/web-interface/coin/add", self.config().api_base);
        let form = [
            ("aid", aid.to_string()),
            ("multiply", multiply.to_string()),
            ("select_like", u8::from(select_like).to_string()),
            ("csrf", csrf),
        ];
        let data = self.post_form_data(OP, &url, &form, None, None).await?;
        let result = CoinResult {
            liked: data.get("like").is_some_and(value_bool),
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            aid,
            multiply,
            liked = result.liked,
            "ok"
        );
        Ok(result)
    }

    /// One-tap like + coin + favourite. Sends the web `Origin` and the
    /// video page `Referer` (PiliPlus does the same). Only the returned
    /// flags say what completed.
    pub async fn like_triple(&self, aid: u64, bvid: &str) -> Result<TripleResult> {
        const OP: &str = "like_triple";
        if aid == 0 {
            return Err(Error::decode(OP, "missing aid"));
        }
        let csrf = self.csrf()?;
        let url = format!(
            "{}/x/web-interface/archive/like/triple",
            self.config().api_base
        );
        let referer = format!("https://www.bilibili.com/video/{}", bvid.trim());
        let form = [("aid", aid.to_string()), ("csrf", csrf)];
        let data = self
            .post_form_data(
                OP,
                &url,
                &form,
                Some(&referer),
                Some("https://www.bilibili.com"),
            )
            .await?;
        let field = |k: &str| data.get(k).is_some_and(value_bool);
        let result = TripleResult {
            like: field("like"),
            coin: field("coin"),
            fav: field("fav"),
            multiply: data.get("multiply").map(value_u32).unwrap_or(0),
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            aid,
            like = result.like,
            coin = result.coin,
            fav = result.fav,
            multiply = result.multiply,
            "ok"
        );
        Ok(result)
    }

    /// All folders the logged-in user created, each with whether `aid` is
    /// in it (`fav_state == 1`). `up_mid` comes from the `DedeUserID`
    /// cookie; without it (or without `SESSDATA`) this is
    /// [`Error::NotLoggedIn`] and no request is sent. `null` data / list
    /// is an empty result; malformed rows are dropped.
    pub async fn fav_folders_for(&self, aid: u64) -> Result<Vec<FavFolderState>> {
        const OP: &str = "fav_folders_for";
        if aid == 0 {
            return Err(Error::decode(OP, "missing aid"));
        }
        let up_mid = self.session_mid()?;
        let url = format!(
            "{}/x/v3/fav/folder/created/list-all",
            self.config().api_base
        );
        let params = [
            ("up_mid", up_mid.to_string()),
            ("type", FAV_TYPE_ARCHIVE.to_string()),
            ("rid", aid.to_string()),
        ];
        let data: Option<ListAllRaw> = self.get_json(&url, &params).await?;
        let mut folders = Vec::new();
        let mut dropped = 0u32;
        for value in data.and_then(|d| d.list).unwrap_or_default() {
            match fav_from_value(&value) {
                Some(folder) => folders.push(FavFolderState {
                    folder,
                    faved: value.get("fav_state").map(value_u32) == Some(1),
                }),
                None => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = OP,
                dropped,
                "dropped malformed fav folders"
            );
        }
        tracing::debug!(
            target: "bili_api",
            op = OP,
            aid,
            n = folders.len(),
            faved = folders.iter().filter(|f| f.faved).count(),
            "ok"
        );
        Ok(folders)
    }

    /// All folders the logged-in user created (`created/list-all` without
    /// `type` or `rid`, unsigned). Requires `SESSDATA` and positive
    /// `DedeUserID`, otherwise [`Error::NotLoggedIn`] without a request.
    pub async fn fav_created_folders_all(&self) -> Result<Vec<FavFolder>> {
        const OP: &str = "fav_created_folders_all";
        let up_mid = self.session_mid()?;
        let url = format!(
            "{}/x/v3/fav/folder/created/list-all",
            self.config().api_base
        );
        let params = [("up_mid", up_mid.to_string())];
        let data: Option<ListAllRaw> = self.get_json(&url, &params).await?;
        let mut folders = Vec::new();
        let mut dropped = 0u32;
        for value in data.and_then(|d| d.list).unwrap_or_default() {
            match fav_from_value(&value) {
                Some(folder) => folders.push(folder),
                None => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::debug!(
                target: "bili_api",
                op = OP,
                dropped,
                "dropped malformed fav folders"
            );
        }
        tracing::debug!(target: "bili_api", op = OP, n = folders.len(), "ok");
        Ok(folders)
    }

    /// Add `aid` to the `add` folders and remove it from the `del` folders
    /// in one `batch-deal`. Both empty is `Ok` without a request; any
    /// folder id `<= 0` is [`Error::Decode`] without a request.
    pub async fn fav_deal(&self, aid: u64, add: &[i64], del: &[i64]) -> Result<()> {
        const OP: &str = "fav_deal";
        if add.is_empty() && del.is_empty() {
            tracing::debug!(target: "bili_api", op = OP, aid, "no change; not sent");
            return Ok(());
        }
        if aid == 0 {
            return Err(Error::decode(OP, "missing aid"));
        }
        if add.iter().chain(del).any(|id| *id <= 0) {
            return Err(Error::decode(OP, "invalid media_id"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/v3/fav/resource/batch-deal", self.config().api_base);
        let form = [
            ("resources", format!("{aid}:{FAV_TYPE_ARCHIVE}")),
            ("add_media_ids", join_ids(add)),
            ("del_media_ids", join_ids(del)),
            ("csrf", csrf),
        ];
        self.post_form_data(OP, &url, &form, None, None).await?;
        tracing::debug!(
            target: "bili_api",
            op = OP,
            aid,
            added = add.len(),
            removed = del.len(),
            "ok"
        );
        Ok(())
    }

    /// Positive `DedeUserID` with `SESSDATA` present, or [`Error::NotLoggedIn`].
    pub(crate) fn session_mid(&self) -> Result<u64> {
        if !self.has_cookie("SESSDATA") {
            return Err(Error::NotLoggedIn);
        }
        self.cookie_value("DedeUserID")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|mid| *mid > 0)
            .ok_or(Error::NotLoggedIn)
    }

    /// `bili_jct` from the cookie jar, or [`Error::NotLoggedIn`].
    pub(crate) fn csrf(&self) -> Result<String> {
        self.cookie_value("bili_jct").ok_or(Error::NotLoggedIn)
    }
}

fn join_ids(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

/// `true`, non-zero numbers, and `"1"` / `"true"` are true.
fn value_bool(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => matches!(s.trim(), "1" | "true"),
        _ => false,
    }
}

/// int / float / numeric string → `u32`; negative or junk → 0.
fn value_u32(v: &Value) -> u32 {
    let f = match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    };
    if f.is_finite() && f > 0.0 {
        f.min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const AID: u64 = 1000;
    const BV: &str = "BV1xx411c7mD";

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

    fn form(req: &Request) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn field(form: &[(String, String)], key: &str) -> Option<String> {
        form.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn assert_unsigned(req: &Request) {
        let q = req.url.query().unwrap_or("");
        assert!(
            !q.contains("w_rid=") && !q.contains("wts="),
            "must not be WBI-signed"
        );
    }

    async fn mount_post(server: &MockServer, p: &str, body: Value) {
        Mock::given(method("POST"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn archive_relation_parses_state() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/archive/relation"))
            .and(query_param("aid", "1000"))
            .and(query_param("bvid", BV))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "attention": false,
                "favorite": true,
                "season_fav": false,
                "like": true,
                "dislike": false,
                "coin": 1
            }))))
            .expect(1)
            .mount(&server)
            .await;
        let rel = logged_in(&server)
            .await
            .archive_relation(AID, BV)
            .await
            .expect("relation");
        assert_eq!(
            rel,
            ArchiveRelation {
                like: true,
                coin: 1,
                favorite: true,
                season_fav: false,
            }
        );
        assert_unsigned(&only_request(&server).await);
    }

    #[tokio::test]
    async fn archive_relation_parses_season_fav() {
        for (raw, expected) in [
            (Some(json!(true)), true),
            (Some(json!(1)), true),
            (Some(json!("true")), true),
            (Some(json!(false)), false),
            (Some(json!(0)), false),
            (Some(Value::Null), false),
            (None, false),
        ] {
            let mut data = json!({"like": false, "coin": 0, "favorite": false});
            if let Some(v) = raw.clone() {
                data["season_fav"] = v;
            }
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/web-interface/archive/relation"))
                .respond_with(ResponseTemplate::new(200).set_body_json(ok(data)))
                .mount(&server)
                .await;
            let rel = logged_in(&server)
                .await
                .archive_relation(AID, BV)
                .await
                .expect("relation");
            assert_eq!(rel.season_fav, expected, "season_fav {raw:?}");
            assert!(!rel.like && !rel.favorite && rel.coin == 0);
        }
    }

    #[tokio::test]
    async fn archive_relation_defaults_missing_fields() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/archive/relation"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({"coin": "2.0"}))))
            .mount(&server)
            .await;
        let rel = logged_in(&server)
            .await
            .archive_relation(AID, "")
            .await
            .expect("relation");
        assert_eq!(
            rel,
            ArchiveRelation {
                like: false,
                coin: 2,
                favorite: false,
                season_fav: false,
            }
        );
        let req = only_request(&server).await;
        assert!(!req.url.query().unwrap_or("").contains("bvid="));
    }

    #[tokio::test]
    async fn archive_relation_maps_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/archive/relation"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(-101)))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .archive_relation(AID, BV)
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn archive_like_posts_form() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/web-interface/archive/like", err_body(0)).await;
        logged_in(&server)
            .await
            .archive_like(AID, true)
            .await
            .expect("like");
        let req = only_request(&server).await;
        assert_unsigned(&req);
        let f = form(&req);
        assert_eq!(field(&f, "aid").as_deref(), Some("1000"));
        assert_eq!(field(&f, "like").as_deref(), Some("1"));
        assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));

        let server = MockServer::start().await;
        mount_post(&server, "/x/web-interface/archive/like", err_body(0)).await;
        logged_in(&server)
            .await
            .archive_like(AID, false)
            .await
            .expect("unlike");
        let f = form(&only_request(&server).await);
        assert_eq!(field(&f, "like").as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn archive_like_idempotent_codes() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/web-interface/archive/like", err_body(65006)).await;
        let client = logged_in(&server).await;
        client.archive_like(AID, true).await.expect("65006 on like");
        let err = client
            .archive_like(AID, false)
            .await
            .expect_err("65006 on unlike");
        assert!(matches!(err, Error::Api { code: 65006, .. }), "{err:?}");

        let server = MockServer::start().await;
        mount_post(&server, "/x/web-interface/archive/like", err_body(65004)).await;
        let client = logged_in(&server).await;
        client
            .archive_like(AID, false)
            .await
            .expect("65004 on unlike");
        let err = client
            .archive_like(AID, true)
            .await
            .expect_err("65004 on like");
        assert!(matches!(err, Error::Api { code: 65004, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn writes_without_csrf_send_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(0)))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({"list": []}))))
            .expect(0)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let errs = [
            client.archive_like(AID, true).await.expect_err("like"),
            client.coin_add(AID, 1, true).await.expect_err("coin"),
            client.like_triple(AID, BV).await.expect_err("triple"),
            client.fav_deal(AID, &[1], &[]).await.expect_err("fav_deal"),
            client.fav_folders_for(AID).await.expect_err("list-all"),
        ];
        for err in errs {
            assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        }
        assert!(server.received_requests().await.expect("rec").is_empty());
    }

    #[tokio::test]
    async fn write_maps_csrf_invalid() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/web-interface/archive/like", err_body(-111)).await;
        mount_post(&server, "/x/web-interface/coin/add", err_body(-111)).await;
        let client = logged_in(&server).await;
        let err = client.archive_like(AID, true).await.expect_err("like");
        assert!(
            matches!(err, Error::CsrfInvalid { op: "archive_like" }),
            "{err:?}"
        );
        let err = client.coin_add(AID, 1, false).await.expect_err("coin");
        assert!(
            matches!(err, Error::CsrfInvalid { op: "coin_add" }),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn coin_add_posts_form_and_parses_like() {
        let server = MockServer::start().await;
        mount_post(
            &server,
            "/x/web-interface/coin/add",
            ok(json!({"like": true})),
        )
        .await;
        let result = logged_in(&server)
            .await
            .coin_add(AID, 2, true)
            .await
            .expect("coin");
        assert!(result.liked);
        let req = only_request(&server).await;
        assert_unsigned(&req);
        let f = form(&req);
        assert_eq!(field(&f, "aid").as_deref(), Some("1000"));
        assert_eq!(field(&f, "multiply").as_deref(), Some("2"));
        assert_eq!(field(&f, "select_like").as_deref(), Some("1"));
        assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));

        let server = MockServer::start().await;
        mount_post(
            &server,
            "/x/web-interface/coin/add",
            ok(json!({"like": false})),
        )
        .await;
        let result = logged_in(&server)
            .await
            .coin_add(AID, 1, false)
            .await
            .expect("coin");
        assert!(!result.liked);
        let f = form(&only_request(&server).await);
        assert_eq!(field(&f, "select_like").as_deref(), Some("0"));
    }

    #[tokio::test]
    async fn coin_add_keeps_business_codes_as_api() {
        let server = MockServer::start().await;
        mount_post(&server, "/x/web-interface/coin/add", err_body(34005)).await;
        let err = logged_in(&server)
            .await
            .coin_add(AID, 1, true)
            .await
            .expect_err("limit");
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "coin_add",
                    code: 34005,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn coin_add_rejects_bad_multiply_without_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({}))))
            .expect(0)
            .mount(&server)
            .await;
        let client = logged_in(&server).await;
        for m in [0u8, 3] {
            let err = client
                .coin_add(AID, m, false)
                .await
                .expect_err("bad multiply");
            assert!(
                matches!(err, Error::Decode { op: "coin_add", .. }),
                "{err:?}"
            );
        }
    }

    #[tokio::test]
    async fn like_triple_sends_origin_referer_and_parses() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/web-interface/archive/like/triple"))
            .and(header("Origin", "https://www.bilibili.com"))
            .and(header(
                "Referer",
                "https://www.bilibili.com/video/BV1xx411c7mD",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "like": true,
                "coin": false,
                "fav": true,
                "multiply": 0
            }))))
            .expect(1)
            .mount(&server)
            .await;
        let result = logged_in(&server)
            .await
            .like_triple(AID, BV)
            .await
            .expect("triple");
        assert_eq!(
            result,
            TripleResult {
                like: true,
                coin: false,
                fav: true,
                multiply: 0
            }
        );
        let req = only_request(&server).await;
        assert_unsigned(&req);
        let f = form(&req);
        assert_eq!(field(&f, "aid").as_deref(), Some("1000"));
        assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));
    }

    #[tokio::test]
    async fn fav_folders_for_parses_fav_state() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list-all"))
            .and(query_param("up_mid", "2222"))
            .and(query_param("type", "2"))
            .and(query_param("rid", "1000"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "count": 3,
                "list": [
                    {"id": 11, "fid": 1, "mid": 2222, "attr": 0, "title": "默认收藏夹",
                     "fav_state": 1, "media_count": 5},
                    {"id": "12", "fid": 2, "mid": 2222, "attr": 2, "title": "测试夹",
                     "fav_state": 0, "media_count": "3"},
                    {"id": 13, "attr": 2, "title": "", "fav_state": 1}
                ],
                "season": null
            }))))
            .expect(1)
            .mount(&server)
            .await;
        let folders = logged_in(&server)
            .await
            .fav_folders_for(AID)
            .await
            .expect("list-all");
        assert_eq!(folders.len(), 2, "untitled row without cover is dropped");
        assert_eq!(folders[0].folder.id, 11);
        assert_eq!(folders[0].folder.title, "默认收藏夹");
        assert!(folders[0].folder.is_default());
        assert_eq!(folders[0].folder.mtime, 0, "list-all carries no mtime");
        assert!(folders[0].faved);
        assert_eq!(folders[1].folder.id, 12);
        assert_eq!(folders[1].folder.media_count, 3);
        assert!(!folders[1].folder.is_default());
        assert!(!folders[1].faved);
        assert_unsigned(&only_request(&server).await);
    }

    #[tokio::test]
    async fn fav_folders_for_null_list_and_data_are_empty() {
        for data in [json!({"count": 0, "list": null}), Value::Null] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/x/v3/fav/folder/created/list-all"))
                .respond_with(ResponseTemplate::new(200).set_body_json(ok(data)))
                .expect(1)
                .mount(&server)
                .await;
            let folders = logged_in(&server)
                .await
                .fav_folders_for(AID)
                .await
                .expect("list-all");
            assert!(folders.is_empty());
        }
    }

    #[tokio::test]
    async fn fav_deal_posts_batch_form() {
        let server = MockServer::start().await;
        mount_post(
            &server,
            "/x/v3/fav/resource/batch-deal",
            ok(json!({"prompt": false, "toast_msg": "", "success_num": 0})),
        )
        .await;
        logged_in(&server)
            .await
            .fav_deal(AID, &[11, 12], &[13])
            .await
            .expect("deal");
        let req = only_request(&server).await;
        assert_unsigned(&req);
        let f = form(&req);
        assert_eq!(field(&f, "resources").as_deref(), Some("1000:2"));
        assert_eq!(field(&f, "add_media_ids").as_deref(), Some("11,12"));
        assert_eq!(field(&f, "del_media_ids").as_deref(), Some("13"));
        assert_eq!(field(&f, "csrf").as_deref(), Some("test-bili-jct"));

        let server = MockServer::start().await;
        mount_post(&server, "/x/v3/fav/resource/batch-deal", err_body(0)).await;
        logged_in(&server)
            .await
            .fav_deal(AID, &[], &[13])
            .await
            .expect("del only");
        let f = form(&only_request(&server).await);
        assert_eq!(field(&f, "add_media_ids").as_deref(), Some(""));
        assert_eq!(field(&f, "del_media_ids").as_deref(), Some("13"));
    }

    #[tokio::test]
    async fn fav_deal_empty_or_invalid_sends_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(err_body(0)))
            .expect(0)
            .mount(&server)
            .await;
        let client = logged_in(&server).await;
        client.fav_deal(AID, &[], &[]).await.expect("empty is ok");
        let err = client.fav_deal(AID, &[0], &[]).await.expect_err("bad id");
        assert!(
            matches!(err, Error::Decode { op: "fav_deal", .. }),
            "{err:?}"
        );
        let err = client.fav_deal(0, &[1], &[]).await.expect_err("bad aid");
        assert!(
            matches!(err, Error::Decode { op: "fav_deal", .. }),
            "{err:?}"
        );
    }

    #[test]
    fn value_helpers_accept_drift() {
        assert!(value_bool(&json!(true)));
        assert!(value_bool(&json!(1)));
        assert!(value_bool(&json!("1")));
        assert!(!value_bool(&json!(0)));
        assert!(!value_bool(&Value::Null));
        assert_eq!(value_u32(&json!(2)), 2);
        assert_eq!(value_u32(&json!("1")), 1);
        assert_eq!(value_u32(&json!(1.5)), 1);
        assert_eq!(value_u32(&json!(-1)), 0);
        assert_eq!(value_u32(&Value::Null), 0);
    }

    #[tokio::test]
    async fn fav_created_folders_all_omits_rid_and_type() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list-all"))
            .and(query_param("up_mid", "2222"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "count": 2,
                "list": [
                    {"id": 11, "attr": 0, "title": "默认收藏夹", "media_count": 5},
                    {"id": 12, "attr": 3, "title": "私密夹", "media_count": "8"}
                ]
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let folders = logged_in(&server)
            .await
            .fav_created_folders_all()
            .await
            .expect("list-all");
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].id, 11);
        assert!(folders[0].is_default());
        assert_eq!(folders[1].id, 12);
        assert!(!folders[1].is_public());
        let req = only_request(&server).await;
        assert_unsigned(&req);
        let q = req.url.query().unwrap_or("");
        assert!(!q.contains("rid="), "must not send rid");
        assert!(!q.contains("type="), "must not send type");
    }

    #[tokio::test]
    async fn fav_created_folders_all_requires_session_and_handles_null() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list-all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(Value::Null)))
            .expect(0)
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .fav_created_folders_all()
            .await
            .expect_err("no cookies");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let client = mock_client(&server).await;
        client.insert_cookie("SESSDATA", "test-sessdata");
        let err = client
            .fav_created_folders_all()
            .await
            .expect_err("no DedeUserID");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/v3/fav/folder/created/list-all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "count": 0,
                "list": null
            }))))
            .expect(1)
            .mount(&server)
            .await;
        let empty = logged_in(&server)
            .await
            .fav_created_folders_all()
            .await
            .expect("empty");
        assert!(empty.is_empty());
    }
}
