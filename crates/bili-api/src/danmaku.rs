//! `GET /x/v2/dm/wbi/web/seg.so` — one 6-minute protobuf segment.

use prost::Message;

use crate::client::Client;
use crate::error::{Error, Result};

/// One danmaku element from a segment. Unknown protobuf fields are dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmElem {
    pub id: i64,
    pub progress_ms: u32,
    pub mode: i32,
    pub fontsize: i32,
    pub color: u32,
    pub content: String,
    pub weight: i32,
    /// Sender: lowercase hex CRC32 of the mid's decimal string, not
    /// zero-padded (6–8 digits). Empty when absent.
    pub mid_hash: String,
    /// Attribute bits (bit 18 = sent by the logged-in user).
    pub attr: i32,
}

#[derive(Clone, PartialEq, Message)]
struct DmSegMobileReply {
    #[prost(message, repeated, tag = "1")]
    elems: Vec<DanmakuElem>,
}

#[derive(Clone, PartialEq, Message)]
struct DanmakuElem {
    #[prost(int64, tag = "1")]
    id: i64,
    #[prost(int32, tag = "2")]
    progress: i32,
    #[prost(int32, tag = "3")]
    mode: i32,
    #[prost(int32, tag = "4")]
    fontsize: i32,
    #[prost(uint32, tag = "5")]
    color: u32,
    #[prost(string, tag = "6")]
    mid_hash: String,
    #[prost(string, tag = "7")]
    content: String,
    #[prost(int32, tag = "9")]
    weight: i32,
    #[prost(int32, tag = "13")]
    attr: i32,
}

impl From<DanmakuElem> for DmElem {
    fn from(elem: DanmakuElem) -> Self {
        Self {
            id: elem.id,
            progress_ms: u32::try_from(elem.progress).unwrap_or(0),
            mode: elem.mode,
            fontsize: elem.fontsize,
            color: elem.color,
            content: elem.content,
            weight: elem.weight,
            mid_hash: elem.mid_hash,
            attr: elem.attr,
        }
    }
}

impl Client {
    /// Fetch one danmaku segment. HTTP 304 or an empty body yields an empty list.
    pub async fn dm_segment(&self, cid: u64, segment_index: u32) -> Result<Vec<DmElem>> {
        let url = format!("{}/x/v2/dm/wbi/web/seg.so", self.config().api_base);
        let params = [
            ("type", "1".into()),
            ("oid", cid.to_string()),
            ("segment_index", segment_index.to_string()),
        ];
        let Some(bytes) = self.get_signed_bytes("dm_segment", &url, &params).await? else {
            tracing::debug!(
                target: "bili_api",
                op = "dm_segment",
                cid,
                segment = segment_index,
                n = 0,
                "segment"
            );
            return Ok(Vec::new());
        };
        let reply =
            DmSegMobileReply::decode(bytes).map_err(|_| Error::decode("dm_segment", "protobuf"))?;
        let elems: Vec<DmElem> = reply.elems.into_iter().map(DmElem::from).collect();
        tracing::debug!(
            target: "bili_api",
            op = "dm_segment",
            cid,
            segment = segment_index,
            n = elems.len(),
            "segment"
        );
        Ok(elems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use prost::Message;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample_elem() -> DanmakuElem {
        DanmakuElem {
            id: 42,
            progress: 1_234,
            mode: 1,
            fontsize: 25,
            color: 16_777_215,
            content: "hello".into(),
            weight: 10,
            mid_hash: "d2b24dbe".into(),
            attr: 1 << 18,
        }
    }

    fn encode_seg(elems: Vec<DanmakuElem>) -> Vec<u8> {
        let reply = DmSegMobileReply { elems };
        let mut buf = Vec::new();
        reply.encode(&mut buf).expect("encode");
        buf
    }

    async fn mount_seg(server: &MockServer, template: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/x/v2/dm/wbi/web/seg.so"))
            .respond_with(template)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn dm_segment_decodes_fields() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        let mut late = sample_elem();
        late.id = 7;
        late.progress = -5;
        late.mode = 5;
        late.content = "top".into();
        mount_seg(
            &server,
            ResponseTemplate::new(200).set_body_raw(
                encode_seg(vec![sample_elem(), late]),
                "application/octet-stream",
            ),
        )
        .await;
        let elems = mock_client(&server)
            .await
            .dm_segment(137_649_199, 1)
            .await
            .expect("segment");
        assert_eq!(elems.len(), 2);
        assert_eq!(elems[0].id, 42);
        assert_eq!(elems[0].progress_ms, 1_234);
        assert_eq!(elems[0].mode, 1);
        assert_eq!(elems[0].fontsize, 25);
        assert_eq!(elems[0].color, 16_777_215);
        assert_eq!(elems[0].content, "hello");
        assert_eq!(elems[0].weight, 10);
        assert_eq!(elems[0].mid_hash, "d2b24dbe");
        assert_eq!(elems[0].attr, 1 << 18);
        assert_eq!(elems[1].progress_ms, 0);
        assert_eq!(elems[1].mode, 5);
    }

    /// Elements without tag 6 / 13 (older fixtures) decode to empty / 0.
    #[test]
    fn missing_mid_hash_and_attr_default() {
        #[derive(Clone, PartialEq, Message)]
        struct OldElem {
            #[prost(int64, tag = "1")]
            id: i64,
            #[prost(string, tag = "7")]
            content: String,
        }
        #[derive(Clone, PartialEq, Message)]
        struct OldReply {
            #[prost(message, repeated, tag = "1")]
            elems: Vec<OldElem>,
        }
        let mut buf = Vec::new();
        OldReply {
            elems: vec![OldElem {
                id: 3,
                content: "x".into(),
            }],
        }
        .encode(&mut buf)
        .expect("encode");
        let reply = DmSegMobileReply::decode(buf.as_slice()).expect("decode");
        let elem = DmElem::from(reply.elems[0].clone());
        assert_eq!(elem.id, 3);
        assert_eq!(elem.mid_hash, "");
        assert_eq!(elem.attr, 0);
    }

    #[tokio::test]
    async fn dm_segment_304_is_empty() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount_seg(&server, ResponseTemplate::new(304)).await;
        let elems = mock_client(&server)
            .await
            .dm_segment(1, 2)
            .await
            .expect("304");
        assert!(elems.is_empty());
    }

    #[tokio::test]
    async fn dm_segment_empty_body_is_empty() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount_seg(
            &server,
            ResponseTemplate::new(200).set_body_raw(Vec::<u8>::new(), "application/octet-stream"),
        )
        .await;
        let elems = mock_client(&server)
            .await
            .dm_segment(1, 1)
            .await
            .expect("empty");
        assert!(elems.is_empty());
    }

    #[tokio::test]
    async fn dm_segment_412_is_blocked() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/v2/dm/wbi/web/seg.so"))
            .respond_with(ResponseTemplate::new(412).set_body_string("<html>blocked</html>"))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let first = client.dm_segment(1, 1).await;
        assert!(
            matches!(first, Err(Error::Blocked { op: "dm_segment" })),
            "{first:?}"
        );
        let second = client.dm_segment(1, 1).await;
        assert!(matches!(second, Err(Error::Blocked { .. })), "{second:?}");
    }

    #[tokio::test]
    async fn dm_segment_bad_protobuf_is_decode() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        // Field 1, length-delimited, claims 127 bytes but the body ends immediately.
        mount_seg(
            &server,
            ResponseTemplate::new(200).set_body_raw(vec![0x0a, 0x7f], "application/octet-stream"),
        )
        .await;
        let err = mock_client(&server)
            .await
            .dm_segment(1, 1)
            .await
            .expect_err("bad protobuf");
        match &err {
            Error::Decode {
                op: "dm_segment",
                detail,
            } => assert_eq!(detail, "protobuf"),
            other => panic!("unexpected {other}"),
        }
        let text = err.to_string();
        assert!(!text.contains("0x0a"), "{text}");
    }

    #[tokio::test]
    async fn dm_segment_json_error_envelope() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount_seg(
            &server,
            ResponseTemplate::new(200).set_body_json(json!({
                "code": -404,
                "message": "啥都木有",
                "data": null
            })),
        )
        .await;
        let err = mock_client(&server)
            .await
            .dm_segment(1, 1)
            .await
            .expect_err("json envelope");
        match err {
            Error::Api {
                op: "dm_segment",
                code: -404,
                ..
            } => {}
            other => panic!("unexpected {other}"),
        }
    }

    #[tokio::test]
    async fn dm_segment_retries_once_on_minus_352() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/x/v2/dm/wbi/web/seg.so"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -352,
                "message": "风控",
                "data": {}
            })))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/v2/dm/wbi/web/seg.so"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(encode_seg(vec![sample_elem()]), "application/octet-stream"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let elems = mock_client(&server)
            .await
            .dm_segment(1, 1)
            .await
            .expect("retry succeeded");
        assert_eq!(elems.len(), 1);
        assert_eq!(elems[0].id, 42);
    }

    #[tokio::test]
    #[ignore = "live Bilibili API"]
    async fn dm_segment_live() {
        let client = Client::new(crate::client::ClientConfig::default()).expect("client");
        client.init().await.expect("init");
        let elems = client
            .dm_segment(137_649_199, 1)
            .await
            .expect("live segment");
        assert!(
            elems.len() > 1000,
            "expected >1000 comments, got {}",
            elems.len()
        );
        let mut scroll = 0usize;
        let mut top = 0usize;
        let mut bottom = 0usize;
        let mut other = 0usize;
        for elem in &elems {
            match elem.mode {
                1..=3 => scroll += 1,
                4 => bottom += 1,
                5 => top += 1,
                _ => other += 1,
            }
        }
        eprintln!(
            "dm_segment_live n={} scroll={scroll} top={top} bottom={bottom} other={other}",
            elems.len()
        );
        assert!(scroll > 0, "missing Scroll");
        assert!(top > 0, "missing Top");
        assert!(bottom > 0, "missing Bottom");
    }
}
