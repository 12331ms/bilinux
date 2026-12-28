//! Live Super Chat snapshot: `GET av/v1/SuperChat/getMessageList`.
//!
//! No cookie, WBI or csrf. Real-time SCs come from the danmaku websocket
//! (`bili-live`); this is only the list that was already on screen when the
//! room was opened.

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::Result;
use crate::feed::https_cover;

/// One Super Chat from the snapshot.
///
/// `Debug` only prints `id`, `price` and `end_time`: the message, user name,
/// uid and avatar URL never reach logs.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveSuperChatItem {
    pub id: u64,
    pub uid: u64,
    /// May be empty.
    pub uname: String,
    /// Avatar URL (`https`); may be empty.
    pub face: String,
    /// Yuan.
    pub price: u32,
    /// Non-empty.
    pub message: String,
    /// UNIX seconds.
    pub start_time: i64,
    /// UNIX seconds. The snapshot's `time` is the *remaining* seconds (the
    /// websocket's is the total duration), so only `end_time` is used.
    pub end_time: i64,
}

impl std::fmt::Debug for LiveSuperChatItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSuperChatItem")
            .field("id", &self.id)
            .field("price", &self.price)
            .field("end_time", &self.end_time)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize, Default)]
struct ListData {
    #[serde(default)]
    list: Option<Vec<Value>>,
}

fn lenient_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn lenient_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Required: `id`, `price`, `end_time`, non-empty `message`; anything else
/// missing is defaulted. A missing `start_time` becomes `end_time`.
fn item(v: &Value) -> Option<LiveSuperChatItem> {
    let id = lenient_u64(v.get("id")?)?;
    let price = u32::try_from(lenient_u64(v.get("price")?)?).ok()?;
    let end_time = lenient_i64(v.get("end_time")?)?;
    let message = v.get("message")?.as_str()?;
    if message.is_empty() {
        return None;
    }
    let user = v.get("user_info");
    let text = |key: &str| {
        user.and_then(|u| u.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    Some(LiveSuperChatItem {
        id,
        uid: v.get("uid").and_then(lenient_u64).unwrap_or(0),
        uname: text("uname").to_owned(),
        face: https_cover(text("face")),
        price,
        message: message.to_owned(),
        start_time: v
            .get("start_time")
            .and_then(lenient_i64)
            .unwrap_or(end_time),
        end_time,
    })
}

impl Client {
    /// `GET av/v1/SuperChat/getMessageList?room_id=<long id>`: the room's
    /// current Super Chats. `data.list: null` is an empty list; malformed
    /// entries are skipped instead of failing the batch.
    pub async fn live_super_chats(&self, room_id: u64) -> Result<Vec<LiveSuperChatItem>> {
        let base = &self.config().live_api_base;
        let url = format!("{base}/av/v1/SuperChat/getMessageList?room_id={room_id}");
        let data: Option<ListData> = self.get_envelope("live_super_chats", &url).await?;
        let raw = data.and_then(|d| d.list).unwrap_or_default();
        let items: Vec<_> = raw.iter().filter_map(item).collect();
        tracing::debug!(
            target: "bili_api",
            room_id,
            count = items.len(),
            skipped = raw.len() - items.len(),
            "live super chat snapshot"
        );
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use crate::error::Error;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Shape from research E5 / E6, values replaced.
    fn sc(id: Value, price: Value, remaining: i64) -> Value {
        json!({
            "id": id,
            "uid": 1000,
            "price": price,
            "message": "醒目留言",
            "message_font_color": "#A3F6FF",
            "background_bottom_color": "#2A60B2",
            "start_time": 1_700_000_000,
            "end_time": 1_700_000_060,
            "time": remaining,
            "ts": 1_700_000_000,
            "user_info": {"uname": "测试用户", "face": "http://i0.hdslb.com/bfs/face/f.jpg", "face_frame": ""}
        })
    }

    async fn serve(body: Value) -> (MockServer, Client) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/av/v1/SuperChat/getMessageList"))
            .and(query_param("room_id", "7734200"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        (server, client)
    }

    #[tokio::test]
    async fn live_super_chat_snapshot_parses_and_uses_end_time() {
        let mut no_start = sc(json!(3), json!(100), 5);
        no_start.as_object_mut().expect("obj").remove("start_time");
        let (server, client) = serve(json!({
            "code": 0, "message": "0",
            "data": {"list": [
                sc(json!(1), json!(30), 12),
                sc(json!("2"), json!("50"), 40),
                {"id": 9, "price": 30},
                {"id": 10, "price": 30, "end_time": 1, "message": ""},
                "x",
                no_start
            ]}
        }))
        .await;
        let got = client.live_super_chats(7734200).await.expect("snapshot");
        assert_eq!(got.len(), 3, "malformed entries skipped");
        assert_eq!(
            got[0],
            LiveSuperChatItem {
                id: 1,
                uid: 1000,
                uname: "测试用户".into(),
                face: "https://i0.hdslb.com/bfs/face/f.jpg".into(),
                price: 30,
                message: "醒目留言".into(),
                start_time: 1_700_000_000,
                // `time` (remaining seconds) is ignored.
                end_time: 1_700_000_060,
            }
        );
        assert_eq!((got[1].id, got[1].price), (2, 50));
        assert_eq!(got[2].start_time, got[2].end_time);
        let req = &server.received_requests().await.expect("requests")[0];
        assert!(req.url.query().is_some_and(|q| !q.contains("w_rid")));
    }

    #[tokio::test]
    async fn live_super_chat_null_or_missing_list_is_empty() {
        for data in [json!({"list": null}), json!({}), json!(null)] {
            let (_server, client) = serve(json!({"code": 0, "message": "0", "data": data})).await;
            let got = client.live_super_chats(7734200).await.expect("snapshot");
            assert!(got.is_empty());
        }
    }

    #[tokio::test]
    async fn live_super_chat_api_error() {
        let (_server, client) = serve(json!({"code": 1, "message": "错误"})).await;
        let err = client.live_super_chats(7734200).await.expect_err("api");
        assert!(matches!(err, Error::Api { code: 1, .. }), "{err:?}");
    }

    #[test]
    fn live_super_chat_debug_is_redacted() {
        let it = item(&sc(json!(42), json!(30), 1)).expect("item");
        let d = format!("{it:?}");
        assert!(d.contains("42"), "{d}");
        for needle in ["醒目留言", "测试用户", "1000", "hdslb"] {
            assert!(!d.contains(needle), "{needle} in {d}");
        }
    }
}
