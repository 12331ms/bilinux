//! Image uploads via `POST /x/dynamic/feed/draw/upload_bfs`, a
//! `multipart/form-data` body (`file_up`, `biz`, optional `category`,
//! `csrf` = cookie `bili_jct`), cookie auth, not WBI-signed, never retried.
//!
//! - [`Client::upload_bfs`] uploads comment images (`biz=new_dyn`, `category=daily`).
//! - [`Client::upload_im_image`] uploads private-message images (`biz=im`, no `category`,
//!   `message.bilibili.com` `Referer`/`Origin`, JPEG/PNG ≤ 20 MiB, GIF ≤ 1 MiB).
//!
//! Image URLs and bytes are never logged (sizes / dimensions only).

use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};

/// Maximum byte size for non-GIF whisper images (`image/jpeg`, `image/png`).
pub const IM_IMAGE_MAX_BYTES: usize = 20 * 1024 * 1024;
/// Maximum byte size for GIF whisper images (`image/gif`).
pub const IM_GIF_MAX_BYTES: usize = 1024 * 1024;

const MESSAGE_REFERER: &str = "https://message.bilibili.com/";
const MESSAGE_ORIGIN: &str = "https://message.bilibili.com";

#[derive(Clone, Copy)]
enum UploadBiz {
    NewDyn,
    Im,
}

/// One uploaded image, as `upload_bfs` answered (`image_url`,
/// `image_width`, `image_height`, `img_size`). `url` is kept as sent
/// (`http://i0.hdslb.com/bfs/new_dyn/…` or `…/bfs/im/…`): callers pass it back
/// verbatim.
#[derive(Clone, PartialEq)]
pub struct UploadedPic {
    pub url: String,
    pub width: u32,
    pub height: u32,
    /// Size in KB, fractional (`6.261`); sent back as is.
    pub size_kb: f64,
}

/// No URL: it identifies the user's upload.
impl std::fmt::Debug for UploadedPic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadedPic")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("size_kb", &self.size_kb)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Upload one image for a comment. `mime` is `image/jpeg` or
    /// `image/png` (the caller sniffs the bytes); the file name sent is
    /// `image.jpg` / `image.png`, never a local name. No `bili_jct` →
    /// [`Error::NotLoggedIn`] without a request.
    pub async fn upload_bfs(&self, bytes: Vec<u8>, mime: &'static str) -> Result<UploadedPic> {
        self.upload_bfs_with_biz(UploadBiz::NewDyn, bytes, mime)
            .await
    }

    /// Upload one image for a private message (`biz=im`, no `category`,
    /// `message.bilibili.com` `Referer`/`Origin`). Accepts `image/jpeg`
    /// (`image.jpg`), `image/png` (`image.png`), or `image/gif` (`image.gif`)
    /// with local size bounds (GIF ≤ 1 MiB, JPEG/PNG ≤ 20 MiB). Missing
    /// `bili_jct` returns [`Error::NotLoggedIn`] before hitting the network.
    pub async fn upload_im_image(&self, bytes: Vec<u8>, mime: &'static str) -> Result<UploadedPic> {
        self.upload_bfs_with_biz(UploadBiz::Im, bytes, mime).await
    }

    async fn upload_bfs_with_biz(
        &self,
        biz: UploadBiz,
        bytes: Vec<u8>,
        mime: &'static str,
    ) -> Result<UploadedPic> {
        let op = match biz {
            UploadBiz::NewDyn => "upload_bfs",
            UploadBiz::Im => "upload_im_image",
        };
        let csrf = self.csrf()?;
        let len = bytes.len();
        let file_name = match biz {
            UploadBiz::NewDyn => {
                if mime == "image/png" {
                    "image.png"
                } else {
                    "image.jpg"
                }
            }
            UploadBiz::Im => {
                let (name, max_bytes) = match mime {
                    "image/jpeg" => ("image.jpg", IM_IMAGE_MAX_BYTES),
                    "image/png" => ("image.png", IM_IMAGE_MAX_BYTES),
                    "image/gif" => ("image.gif", IM_GIF_MAX_BYTES),
                    _ => return Err(Error::decode(op, "unsupported mime")),
                };
                if bytes.is_empty() {
                    return Err(Error::decode(op, "empty image"));
                }
                if len > max_bytes {
                    return Err(Error::decode(op, "image exceeds size limit"));
                }
                name
            }
        };
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(file_name)
            .mime_str(mime)
            .map_err(|_| Error::decode(op, "invalid mime"))?;
        let mut form = reqwest::multipart::Form::new().part("file_up", part);
        form = match biz {
            UploadBiz::NewDyn => form
                .text("biz", "new_dyn")
                .text("category", "daily")
                .text("csrf", csrf),
            UploadBiz::Im => form.text("biz", "im").text("csrf", csrf),
        };
        let url = format!("{}/x/dynamic/feed/draw/upload_bfs", self.config().api_base);
        let data = match biz {
            UploadBiz::NewDyn => self.post_multipart_data(op, &url, form).await?,
            UploadBiz::Im => {
                self.post_multipart_data_with(
                    op,
                    &url,
                    form,
                    Some(MESSAGE_REFERER),
                    Some(MESSAGE_ORIGIN),
                )
                .await?
            }
        };
        let pic = parse_uploaded(op, &data)?;
        tracing::debug!(
            target: "bili_api",
            op,
            bytes = len,
            width = pic.width,
            height = pic.height,
            "ok"
        );
        Ok(pic)
    }
}

/// `data` of `upload_bfs`. A missing / empty `image_url` or a zero
/// dimension is [`Error::Decode`] (field path only).
fn parse_uploaded(op: &'static str, data: &Value) -> Result<UploadedPic> {
    let url = data
        .get("image_url")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Error::decode(op, "missing .data.image_url"))?;
    let dim = |key: &str| -> u32 {
        match data.get(key) {
            Some(Value::Number(n)) => n
                .as_u64()
                .or_else(|| n.as_f64().filter(|f| *f > 0.0).map(|f| f as u64))
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0),
            Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
            _ => 0,
        }
    };
    let (width, height) = (dim("image_width"), dim("image_height"));
    if width == 0 || height == 0 {
        return Err(Error::decode(op, "missing .data.image_width/height"));
    }
    let size_kb = match data.get("img_size") {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    };
    Ok(UploadedPic {
        url: url.to_owned(),
        width,
        height,
        size_kb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PATH: &str = "/x/dynamic/feed/draw/upload_bfs";
    const FIXTURE: &str = include_str!("../tests/fixtures/upload_bfs.json");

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

    async fn mount(server: &MockServer, body: Value) {
        Mock::given(method("POST"))
            .and(path(PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    /// Text of a multipart field named `name` in `body` (fields are small
    /// ASCII / UTF-8; the file part is checked separately).
    fn text_field(body: &str, name: &str) -> Option<String> {
        let head = format!("name=\"{name}\"\r\n\r\n");
        let start = body.find(&head)? + head.len();
        let end = body[start..].find("\r\n")? + start;
        Some(body[start..end].to_owned())
    }

    #[tokio::test]
    async fn upload_sends_multipart_and_parses() {
        let server = MockServer::start().await;
        mount(&server, serde_json::from_str(FIXTURE).expect("fixture")).await;
        let png = b"\x89PNG\r\n\x1a\nfixture-bytes".to_vec();
        let pic = logged_in(&server)
            .await
            .upload_bfs(png, "image/png")
            .await
            .expect("upload");
        assert_eq!(
            pic,
            UploadedPic {
                url: "http://i0.hdslb.com/bfs/new_dyn/fixture-upload.png".into(),
                width: 640,
                height: 480,
                size_kb: 6.261,
            }
        );

        let reqs = server.received_requests().await.expect("recorded");
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        let q = req.url.query().unwrap_or("");
        assert!(!q.contains("w_rid=") && !q.contains("wts="), "unsigned");
        let ctype = req
            .headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(ctype.starts_with("multipart/form-data"), "{ctype}");
        let body = String::from_utf8_lossy(&req.body);
        assert_eq!(text_field(&body, "biz").as_deref(), Some("new_dyn"));
        assert_eq!(text_field(&body, "category").as_deref(), Some("daily"));
        assert_eq!(text_field(&body, "csrf").as_deref(), Some("test-bili-jct"));
        assert!(
            body.contains("name=\"file_up\"; filename=\"image.png\""),
            "{body}"
        );
        assert!(body.contains("Content-Type: image/png"));
        assert!(body.contains("fixture-bytes"));
    }

    #[tokio::test]
    async fn jpeg_file_name_follows_mime() {
        let server = MockServer::start().await;
        mount(&server, serde_json::from_str(FIXTURE).expect("fixture")).await;
        logged_in(&server)
            .await
            .upload_bfs(vec![0xFF, 0xD8, 0xFF, 0xE0], "image/jpeg")
            .await
            .expect("upload");
        let reqs = server.received_requests().await.expect("recorded");
        let body = String::from_utf8_lossy(&reqs[0].body);
        assert!(body.contains("filename=\"image.jpg\""), "{body}");
        assert!(body.contains("Content-Type: image/jpeg"));
    }

    #[tokio::test]
    async fn missing_url_or_size_is_decode() {
        for data in [
            json!({"image_width": 10, "image_height": 10, "img_size": 1.0}),
            json!({"image_url": "", "image_width": 10, "image_height": 10}),
            json!({"image_url": "http://i0.hdslb.com/bfs/new_dyn/fixture.png", "image_width": 0, "image_height": 10}),
            json!(null),
        ] {
            let server = MockServer::start().await;
            mount(&server, json!({"code": 0, "message": "0", "data": data})).await;
            let err = logged_in(&server)
                .await
                .upload_bfs(vec![1], "image/png")
                .await
                .expect_err("decode");
            assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        }
        // String numbers are accepted.
        let pic = parse_uploaded(
            "upload_bfs",
            &json!({
                "image_url": "http://i0.hdslb.com/bfs/new_dyn/fixture.png",
                "image_width": "12", "image_height": "34", "img_size": "0.5"
            }),
        )
        .expect("strings");
        assert_eq!((pic.width, pic.height, pic.size_kb), (12, 34, 0.5));
    }

    #[tokio::test]
    async fn logged_out_sends_nothing_and_minus_101_maps() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": -101})))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .upload_bfs(vec![1], "image/png")
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(server.received_requests().await.expect("rec").is_empty());

        let err = logged_in(&server)
            .await
            .upload_bfs(vec![1], "image/png")
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        mount(&server, json!({"code": 4_100_001, "message": "参数错误"})).await;
        let err = logged_in(&server)
            .await
            .upload_bfs(vec![1], "image/png")
            .await
            .expect_err("api");
        assert!(
            matches!(
                err,
                Error::Api {
                    code: 4_100_001,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn debug_has_no_url() {
        let pic = UploadedPic {
            url: "http://i0.hdslb.com/bfs/new_dyn/fixture-secret.png".into(),
            width: 1,
            height: 2,
            size_kb: 0.1,
        };
        let text = format!("{pic:?}");
        assert!(
            !text.contains("hdslb") && !text.contains("fixture"),
            "{text}"
        );
        assert!(text.contains("width: 1"));
    }

    #[test]
    fn default_upload_timeout_is_120s() {
        assert_eq!(
            crate::client::ClientConfig::default().upload_timeout,
            std::time::Duration::from_secs(120)
        );
    }

    #[tokio::test]
    async fn upload_respects_per_request_timeout() {
        use std::time::Duration;

        let make_client = |base: String, upload_timeout: Duration| {
            let client = Client::new(crate::client::ClientConfig {
                api_base: base.clone(),
                www_base: base,
                upload_timeout,
                persist_session: false,
                ..crate::client::ClientConfig::default()
            })
            .expect("client");
            client.load_session(&crate::session::Session::new(
                crate::session::Secret::new("test-sessdata"),
                crate::session::Secret::new("test-bili-jct"),
                "2222".into(),
                "test-ckmd5".into(),
                None,
                crate::session::Secret::new("test-refresh-token"),
            ));
            client
        };

        // Delay inside upload_timeout succeeds.
        let fast = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(40))
                    .set_body_json(serde_json::from_str::<Value>(FIXTURE).expect("fixture")),
            )
            .mount(&fast)
            .await;
        let ok = make_client(fast.uri(), Duration::from_millis(400))
            .upload_bfs(vec![1], "image/png")
            .await;
        assert!(ok.is_ok(), "{ok:?}");

        // Delay exceeding upload_timeout returns Error::Network with is_timeout() == true.
        let slow = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(400))
                    .set_body_json(serde_json::from_str::<Value>(FIXTURE).expect("fixture")),
            )
            .mount(&slow)
            .await;
        let err = make_client(slow.uri(), Duration::from_millis(60))
            .upload_bfs(vec![1], "image/png")
            .await
            .expect_err("timeout");
        assert!(matches!(err, Error::Network { .. }), "{err:?}");
        assert!(err.is_timeout(), "expected timeout error, got {err:?}");
    }

    #[tokio::test]
    async fn upload_im_image_sends_biz_im_without_category_and_message_headers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(PATH))
            .and(wiremock::matchers::header("referer", MESSAGE_REFERER))
            .and(wiremock::matchers::header("origin", MESSAGE_ORIGIN))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {
                    "image_url": "http://i0.hdslb.com/bfs/im/fixture-im.gif",
                    "image_width": 200,
                    "image_height": 150,
                    "img_size": 12.345
                }
            })))
            .expect(3)
            .mount(&server)
            .await;

        let client = logged_in(&server).await;
        for (mime, want_name, payload) in [
            ("image/gif", "image.gif", b"GIF89a-payload".to_vec()),
            ("image/jpeg", "image.jpg", vec![0xFF, 0xD8, 0xFF, 0xE0]),
            (
                "image/png",
                "image.png",
                b"\x89PNG\r\n\x1a\npayload".to_vec(),
            ),
        ] {
            let pic = client
                .upload_im_image(payload, mime)
                .await
                .expect("im upload");
            assert_eq!(pic.url, "http://i0.hdslb.com/bfs/im/fixture-im.gif");
            assert_eq!((pic.width, pic.height, pic.size_kb), (200, 150, 12.345));

            let reqs = server.received_requests().await.expect("recorded");
            let req = reqs.last().expect("last req");
            let q = req.url.query().unwrap_or("");
            assert!(!q.contains("w_rid=") && !q.contains("wts="), "unsigned");
            let body = String::from_utf8_lossy(&req.body);
            assert_eq!(text_field(&body, "biz").as_deref(), Some("im"));
            assert_eq!(
                text_field(&body, "category"),
                None,
                "im upload must omit category: {body}"
            );
            assert_eq!(text_field(&body, "csrf").as_deref(), Some("test-bili-jct"));
            assert!(
                body.contains(&format!("name=\"file_up\"; filename=\"{want_name}\"")),
                "{body}"
            );
            assert!(body.contains(&format!("Content-Type: {mime}")), "{body}");
        }
    }

    #[tokio::test]
    async fn upload_im_image_enforces_csrf_mime_and_size_bounds_before_network() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0})))
            .expect(0)
            .mount(&server)
            .await;

        // Missing csrf -> NotLoggedIn without sending a request.
        let err = mock_client(&server)
            .await
            .upload_im_image(vec![1, 2, 3], "image/png")
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let client = logged_in(&server).await;

        // Unsupported mime.
        let err = client
            .upload_im_image(vec![1, 2, 3], "image/webp")
            .await
            .expect_err("bad mime");
        assert!(
            matches!(
                err,
                Error::Decode {
                    op: "upload_im_image",
                    ..
                }
            ),
            "{err:?}"
        );

        // Empty bytes.
        let err = client
            .upload_im_image(Vec::new(), "image/png")
            .await
            .expect_err("empty");
        assert!(
            matches!(
                err,
                Error::Decode {
                    op: "upload_im_image",
                    ..
                }
            ),
            "{err:?}"
        );

        // GIF > 1 MiB.
        let err = client
            .upload_im_image(vec![0u8; IM_GIF_MAX_BYTES + 1], "image/gif")
            .await
            .expect_err("gif too large");
        assert!(
            matches!(
                err,
                Error::Decode {
                    op: "upload_im_image",
                    ..
                }
            ),
            "{err:?}"
        );

        // JPEG/PNG > 20 MiB.
        let err = client
            .upload_im_image(vec![0u8; IM_IMAGE_MAX_BYTES + 1], "image/jpeg")
            .await
            .expect_err("jpeg too large");
        assert!(
            matches!(
                err,
                Error::Decode {
                    op: "upload_im_image",
                    ..
                }
            ),
            "{err:?}"
        );

        assert!(server.received_requests().await.expect("rec").is_empty());
    }
}
