//! Live rooms: `room/v1/Room/get_info`, `xlive/.../getRoomPlayInfo`, and
//! picking one muxed stream from the protocol → format → codec tree.
//!
//! Stream URLs carry signatures; they only leave this crate inside
//! [`LiveStream::urls`], and `Debug` prints the candidate count instead.

use std::fmt;

use serde::Deserialize;
use url::Url;

use crate::client::Client;
use crate::error::{Error, Result};

/// A live room as typed by the user. Short ids are accepted; the long id
/// returned by [`Client::live_room`] is authoritative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveRoomRef {
    pub room_id: u64,
}

/// `live_status`: 0 offline, 1 live, 2 round (replaying recordings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveStatus {
    Offline,
    Live,
    Round,
}

impl LiveStatus {
    fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Live,
            2 => Self::Round,
            _ => Self::Offline,
        }
    }
}

/// Room metadata for the live page header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRoom {
    /// Long room id (short ids are resolved by the server).
    pub room_id: u64,
    pub title: String,
    /// Room cover URL (`user_cover`, falling back to `keyframe`; empty when absent).
    pub cover: String,
    /// Streamer name from `live_user/v1/Master/info`; `None` if that
    /// best-effort lookup failed.
    pub uname: Option<String>,
    pub uid: u64,
    /// Popularity score from get_info, not a concurrent viewer count.
    pub online: Option<u64>,
    pub status: LiveStatus,
    /// `live_time` as sent (`YYYY-MM-DD hh:mm:ss`); `None` when not live.
    pub live_time: Option<String>,
}

/// `protocol_name`: `http_stream` (FLV) or `http_hls`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveProtocol {
    HttpStream,
    HttpHls,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveFormat {
    Flv,
    Fmp4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveCodec {
    Avc,
    Hevc,
}

/// One selected muxed stream. `urls` are CDN candidates in `url_info` order.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveStream {
    /// Quality actually served (`current_qn`).
    pub qn: u32,
    /// Union of every entry's `accept_qn` and `current_qn`, descending.
    pub accept_qn: Vec<u32>,
    pub protocol: LiveProtocol,
    pub format: LiveFormat,
    pub codec: LiveCodec,
    pub urls: Vec<String>,
}

impl fmt::Debug for LiveStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveStream")
            .field("qn", &self.qn)
            .field("accept_qn", &self.accept_qn)
            .field("protocol", &self.protocol)
            .field("format", &self.format)
            .field("codec", &self.codec)
            .field("urls", &self.urls.len())
            .finish()
    }
}

/// Result of [`Client::live_stream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LivePlay {
    Live(LiveStream),
    /// `live_status != 1`: the server gives no live stream.
    NotLive(LiveStatus),
}

impl Client {
    /// `GET room/v1/Room/get_info` plus a best-effort streamer name lookup.
    pub async fn live_room(&self, room: &LiveRoomRef) -> Result<LiveRoom> {
        let base = &self.config().live_api_base;
        let url = format!("{base}/room/v1/Room/get_info?room_id={}", room.room_id);
        let info: RoomInfo = self.get_envelope("live_room", &url).await?;
        let uname = if info.uid == 0 {
            None
        } else {
            let url = format!("{base}/live_user/v1/Master/info?uid={}", info.uid);
            match self.get_envelope::<MasterInfo>("live_master", &url).await {
                Ok(m) => Some(m.info.uname).filter(|s| !s.is_empty()),
                Err(e) => {
                    tracing::debug!(target: "bili_api", error = %e, "live streamer name unavailable");
                    None
                }
            }
        };
        let status = LiveStatus::from_code(info.live_status);
        let cover = info
            .user_cover
            .filter(|s| !s.is_empty())
            .or_else(|| info.keyframe.filter(|s| !s.is_empty()))
            .unwrap_or_default();
        Ok(LiveRoom {
            room_id: if info.room_id != 0 {
                info.room_id
            } else {
                room.room_id
            },
            title: info.title,
            cover,
            uname,
            uid: info.uid,
            online: (info.online > 0).then_some(info.online),
            status,
            live_time: info
                .live_time
                .filter(|t| status == LiveStatus::Live && !t.starts_with("0000")),
        })
    }

    /// `GET xlive/web-room/v2/index/getRoomPlayInfo` (no WBI) and
    /// [`select_stream`]. `max_qn` defaults to the highest known tier; the
    /// server may still serve a lower one.
    pub async fn live_stream(&self, room_id: u64, max_qn: Option<u32>) -> Result<LivePlay> {
        let qn = max_qn.unwrap_or(QN_MAX);
        let url = format!(
            "{}/xlive/web-room/v2/index/getRoomPlayInfo?room_id={room_id}\
             &protocol=0,1&format=0,2&codec=0,1&qn={qn}&platform=web&ptype=8",
            self.config().live_api_base
        );
        let info: PlayInfo = self.get_envelope("live_playurl", &url).await?;
        let status = LiveStatus::from_code(info.live_status);
        if status != LiveStatus::Live {
            return Ok(LivePlay::NotLive(status));
        }
        let tree = info
            .playurl_info
            .map(|p| p.playurl)
            .ok_or_else(|| Error::decode("live_playurl", "missing playurl_info"))?;
        select_stream(&tree, max_qn)
            .map(LivePlay::Live)
            .ok_or_else(|| Error::decode("live_playurl", "no playable live stream"))
    }
}

/// Highest tier in `g_qn_desc` (30000 Dolby) as of 2026-10-25.
const QN_MAX: u32 = 30000;

#[derive(Deserialize)]
struct RoomInfo {
    #[serde(default)]
    room_id: u64,
    #[serde(default)]
    uid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    user_cover: Option<String>,
    #[serde(default)]
    keyframe: Option<String>,
    #[serde(default)]
    live_status: i64,
    #[serde(default)]
    online: u64,
    #[serde(default)]
    live_time: Option<String>,
}

#[derive(Deserialize)]
struct MasterInfo {
    info: MasterUser,
}

#[derive(Deserialize)]
struct MasterUser {
    #[serde(default)]
    uname: String,
}

#[derive(Deserialize)]
struct PlayInfo {
    #[serde(default)]
    live_status: i64,
    #[serde(default)]
    playurl_info: Option<PlayurlInfo>,
}

#[derive(Deserialize)]
struct PlayurlInfo {
    playurl: StreamTree,
}

/// `playurl_info.playurl`: protocol → format → codec.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct StreamTree {
    #[serde(default)]
    stream: Vec<ProtocolNode>,
}

#[derive(Debug, Deserialize)]
struct ProtocolNode {
    #[serde(default)]
    protocol_name: String,
    #[serde(default)]
    format: Vec<FormatNode>,
}

#[derive(Debug, Deserialize)]
struct FormatNode {
    #[serde(default)]
    format_name: String,
    #[serde(default)]
    codec: Vec<CodecNode>,
}

#[derive(Debug, Deserialize)]
struct CodecNode {
    #[serde(default)]
    codec_name: String,
    #[serde(default)]
    current_qn: u32,
    #[serde(default)]
    accept_qn: Vec<u32>,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    url_info: Vec<UrlInfo>,
    /// DRM entries need a CDM; mpv cannot play them.
    #[serde(default)]
    drm: bool,
}

#[derive(Debug, Deserialize)]
struct UrlInfo {
    #[serde(default)]
    host: String,
    #[serde(default)]
    extra: String,
}

/// Rank of a (protocol, format, codec) triple; lower is better. `None` for
/// combinations we never pick (TS, AV1, unknown names).
fn kind_rank(
    protocol: &str,
    format: &str,
    codec: &str,
) -> Option<(u8, LiveProtocol, LiveFormat, LiveCodec)> {
    let (base, protocol, format) = match (protocol, format) {
        ("http_stream", "flv") => (0, LiveProtocol::HttpStream, LiveFormat::Flv),
        ("http_hls", "fmp4") => (2, LiveProtocol::HttpHls, LiveFormat::Fmp4),
        _ => return None,
    };
    let (step, codec) = match codec {
        "avc" => (0, LiveCodec::Avc),
        "hevc" => (1, LiveCodec::Hevc),
        _ => return None,
    };
    Some((base + step, protocol, format, codec))
}

/// Validate without normalizing the signed candidate's original bytes.
fn valid_stream_url(raw: &str) -> bool {
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    // Url drops empty userinfo (`https://@host`); reject that too. Only
    // inspect the raw authority, not an @ in the path or signed query.
    let authority = raw
        .split_once(':')
        .map(|(_, rest)| rest.trim_start_matches(['/', '\\']))
        .and_then(|rest| rest.split(['/', '\\', '?', '#']).next());
    !authority.is_some_and(|a| a.contains('@'))
}

/// Picks the served tier: the highest `current_qn <= max_qn` (any tier when
/// `max_qn` is `None`); if every tier is above `max_qn`, the lowest one.
/// Within the tier: FLV AVC > FLV HEVC > HLS fMP4 AVC > HLS fMP4 HEVC.
/// Entries without a usable URL candidate are skipped.
pub(crate) fn select_stream(tree: &StreamTree, max_qn: Option<u32>) -> Option<LiveStream> {
    let mut accept_qn = Vec::new();
    // (qn, rank, protocol, format, codec, urls)
    let mut usable = Vec::new();
    for p in &tree.stream {
        for f in &p.format {
            for c in &f.codec {
                accept_qn.extend(c.accept_qn.iter().copied());
                if c.current_qn != 0 {
                    accept_qn.push(c.current_qn);
                }
                let Some((rank, protocol, format, codec)) =
                    kind_rank(&p.protocol_name, &f.format_name, &c.codec_name)
                else {
                    continue;
                };
                if c.drm || c.current_qn == 0 || c.base_url.is_empty() {
                    continue;
                }
                let urls: Vec<String> = c
                    .url_info
                    .iter()
                    .filter(|u| !u.host.is_empty())
                    .map(|u| format!("{}{}{}", u.host, c.base_url, u.extra))
                    .filter(|url| valid_stream_url(url))
                    .collect();
                if urls.is_empty() {
                    continue;
                }
                usable.push((c.current_qn, rank, protocol, format, codec, urls));
            }
        }
    }
    let within = |qn: u32| max_qn.is_none_or(|m| qn <= m);
    let qn = usable
        .iter()
        .map(|u| u.0)
        .filter(|qn| within(*qn))
        .max()
        .or_else(|| usable.iter().map(|u| u.0).min())?;
    let (qn, _, protocol, format, codec, urls) = usable
        .into_iter()
        .filter(|u| u.0 == qn)
        .min_by_key(|u| u.1)?;
    accept_qn.sort_unstable_by(|a, b| b.cmp(a));
    accept_qn.dedup();
    Some(LiveStream {
        qn,
        accept_qn,
        protocol,
        format,
        codec,
        urls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ClientConfig;
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn entry(codec: &str, qn: u32, tag: &str) -> Value {
        json!({
            "codec_name": codec,
            "current_qn": qn,
            "accept_qn": [10000, 400, qn],
            // Real shape: `base_url` ends with `?`, `extra` is the query.
            "base_url": format!("/live/{tag}.x?"),
            "url_info": [
                {"host": "https://cdn-a.example.test", "extra": "expires=1&sig=fake-sig-a"},
                {"host": "https://cdn-b.example.test", "extra": "expires=1&sig=fake-sig-b"},
            ],
        })
    }

    fn tree(v: Value) -> StreamTree {
        serde_json::from_value(v).expect("tree")
    }

    fn proto(name: &str, formats: Value) -> Value {
        json!({"protocol_name": name, "format": formats})
    }

    fn fmt(name: &str, codecs: Vec<Value>) -> Value {
        json!({"format_name": name, "codec": codecs})
    }

    fn full_tree() -> StreamTree {
        tree(json!({"stream": [
            proto("http_stream", json!([fmt("flv", vec![entry("hevc", 250, "flv-hevc"), entry("avc", 250, "flv-avc")])])),
            proto("http_hls", json!([
                fmt("ts", vec![entry("avc", 250, "ts-avc")]),
                fmt("fmp4", vec![entry("hevc", 250, "fmp4-hevc"), entry("avc", 250, "fmp4-avc"), entry("av1", 250, "fmp4-av1")]),
            ])),
        ]}))
    }

    #[test]
    fn flv_avc_first_and_urls_in_order() {
        let s = select_stream(&full_tree(), None).expect("stream");
        assert_eq!(
            (s.qn, s.protocol, s.format, s.codec),
            (
                250,
                LiveProtocol::HttpStream,
                LiveFormat::Flv,
                LiveCodec::Avc
            )
        );
        assert_eq!(
            s.urls,
            vec![
                "https://cdn-a.example.test/live/flv-avc.x?expires=1&sig=fake-sig-a",
                "https://cdn-b.example.test/live/flv-avc.x?expires=1&sig=fake-sig-b",
            ]
        );
        assert_eq!(s.accept_qn, vec![10000, 400, 250]);
    }

    #[test]
    fn flv_hevc_when_no_flv_avc() {
        let t = tree(json!({"stream": [
            proto("http_hls", json!([fmt("fmp4", vec![entry("avc", 250, "fmp4-avc")])])),
            proto("http_stream", json!([fmt("flv", vec![entry("hevc", 250, "flv-hevc")])])),
        ]}));
        let s = select_stream(&t, None).expect("stream");
        assert_eq!((s.format, s.codec), (LiveFormat::Flv, LiveCodec::Hevc));
    }

    #[test]
    fn hls_fmp4_fallback_skips_ts_and_av1() {
        let t = tree(json!({"stream": [
            proto("http_hls", json!([
                fmt("ts", vec![entry("avc", 250, "ts-avc")]),
                fmt("fmp4", vec![entry("av1", 250, "fmp4-av1"), entry("hevc", 250, "fmp4-hevc"), entry("avc", 250, "fmp4-avc")]),
            ])),
        ]}));
        let s = select_stream(&t, None).expect("stream");
        assert_eq!(
            (s.protocol, s.format, s.codec),
            (LiveProtocol::HttpHls, LiveFormat::Fmp4, LiveCodec::Avc)
        );
        assert!(s.urls[0].contains("fmp4-avc"));
    }

    #[test]
    fn only_ts_or_av1_is_unplayable() {
        let t = tree(json!({"stream": [
            proto("http_hls", json!([
                fmt("ts", vec![entry("avc", 250, "ts-avc")]),
                fmt("fmp4", vec![entry("av1", 250, "fmp4-av1")]),
            ])),
        ]}));
        assert_eq!(select_stream(&t, None), None);
    }

    #[test]
    fn higher_qn_beats_preferred_protocol() {
        let t = tree(json!({"stream": [
            proto("http_stream", json!([fmt("flv", vec![entry("avc", 150, "flv-avc")])])),
            proto("http_hls", json!([fmt("fmp4", vec![entry("hevc", 250, "fmp4-hevc")])])),
        ]}));
        let s = select_stream(&t, None).expect("stream");
        assert_eq!((s.qn, s.format), (250, LiveFormat::Fmp4));
    }

    #[test]
    fn max_qn_caps_and_falls_back_to_lowest() {
        let t = tree(json!({"stream": [
            proto("http_stream", json!([fmt("flv", vec![entry("avc", 150, "flv-avc")])])),
            proto("http_hls", json!([fmt("fmp4", vec![entry("hevc", 250, "fmp4-hevc")])])),
        ]}));
        assert_eq!(select_stream(&t, Some(200)).expect("capped").qn, 150);
        assert_eq!(select_stream(&t, Some(250)).expect("exact").qn, 250);
        // Every served tier is above the cap: take the lowest one.
        assert_eq!(select_stream(&t, Some(80)).expect("lowest").qn, 150);
    }

    #[test]
    fn missing_candidates_are_skipped() {
        let mut no_urls = entry("avc", 250, "flv-avc");
        no_urls["url_info"] = json!([]);
        let mut empty_host = entry("hevc", 250, "flv-hevc");
        empty_host["url_info"] = json!([{"host": "", "extra": "sig=x"}]);
        let mut drm = entry("avc", 250, "fmp4-avc");
        drm["drm"] = json!(true);
        let t = tree(json!({"stream": [
            proto("http_stream", json!([fmt("flv", vec![no_urls, empty_host])])),
            proto("http_hls", json!([fmt("fmp4", vec![drm, entry("hevc", 250, "fmp4-hevc")])])),
        ]}));
        let s = select_stream(&t, None).expect("stream");
        assert_eq!((s.format, s.codec), (LiveFormat::Fmp4, LiveCodec::Hevc));

        let mut bare = entry("avc", 250, "flv-avc");
        bare["url_info"] = json!([]);
        let t = tree(json!({"stream": [proto("http_stream", json!([fmt("flv", vec![bare])]))]}));
        assert_eq!(select_stream(&t, None), None);
    }

    #[test]
    fn invalid_final_url_candidates_are_skipped() {
        // Invalid data can occur in any of the three concatenated pieces.
        let cases = [
            ("https://[broken", "/live/fixture.x?", "sig=fake"),
            ("https://cdn.example.test:bad", "/live/x?", "sig=fake"),
            ("ftp://cdn.example.test", "/live/x?", "sig=fake"),
            ("//cdn.example.test", "/live/x?", "sig=fake"),
            ("mailto:fixture", "/live/x?", "sig=fake"),
            ("https://", "?sig=fake", ""),
            ("https://user@cdn.example.test", "/live/x?", "sig=fake"),
            ("https://user:pass@cdn.example.test", "/live/x?", "sig=fake"),
            ("https://@cdn.example.test", "/live/x?", "sig=fake"),
            ("https://:pass@cdn.example.test", "/live/x?", "sig=fake"),
            ("https://cdn.example.test\n", "/live/x?", "sig=fake"),
            ("https://cdn.example.test", "/live/\0x?", "sig=fake"),
            ("https://cdn.example.test", "/live/x?", "sig=fake\u{7f}"),
            ("https://cdn.example.test", "/live/x?", "sig=fake\u{80}"),
            ("https://cdn.example.test ", "/live/x?", "sig=fake"),
            ("https://cdn.example.test", "/live/x ?", "sig=fake"),
            ("https://cdn.example.test", "/live/x?", "sig=fake\t"),
            ("https://cdn.example.test", "/live/\u{a0}x?", "sig=fake"),
            ("https://cdn.example.test", "/live/x?", "sig=fake\u{2003}"),
        ];
        for (i, (host, base, extra)) in cases.into_iter().enumerate() {
            let mut candidate = entry("avc", 250, "invalid");
            candidate["base_url"] = json!(base);
            candidate["url_info"] = json!([{"host": host, "extra": extra}]);
            let t = tree(json!({"stream": [
                proto("http_stream", json!([fmt("flv", vec![candidate])])),
            ]}));
            // Do not include the rejected candidate in failure output.
            assert!(select_stream(&t, None).is_none(), "case {i}");
        }
    }

    #[test]
    fn valid_candidates_keep_original_bytes_and_order() {
        let mut candidate = entry("avc", 250, "mixed");
        candidate["base_url"] = json!("/live/../fixture%2fx?");
        let query = "sig=fake%2fsig%2Bencoded&dup=1&dup=2&plus=a+b&email=x@y";
        candidate["url_info"] = json!([
            {"host": "https://[broken", "extra": query},
            {"host": "HTTPS://CDN-B.example.test:443", "extra": query},
            {"host": "https://user@cdn.example.test", "extra": query},
            {"host": "http://cdn-a.example.test:80", "extra": "sig=fake%2FSIG&empty="},
            {"host": "https://cdn-c.example.test", "extra": "sig=bad query"},
        ]);
        let t = tree(json!({"stream": [
            proto("http_stream", json!([fmt("flv", vec![candidate])])),
        ]}));
        let s = select_stream(&t, None).expect("valid candidates");
        // Normalizing with Url::to_string would change case, default
        // ports and dot segments. Candidate order is not hostname order.
        assert_eq!(
            s.urls,
            vec![
                format!("HTTPS://CDN-B.example.test:443/live/../fixture%2fx?{query}"),
                "http://cdn-a.example.test:80/live/../fixture%2fx?sig=fake%2FSIG&empty=".to_owned(),
            ]
        );
        let debug = format!("{s:?}");
        assert!(debug.contains("urls: 2"));
        assert!(!debug.contains("fake"));
        assert!(!debug.contains("example.test"));
    }

    #[test]
    fn invalid_flv_falls_back_to_valid_hls() {
        let mut bad_flv = entry("avc", 10000, "flv");
        bad_flv["url_info"] = json!([
            {"host": "https://user@cdn.example.test", "extra": "sig=fake"},
            {"host": "ftp://cdn.example.test", "extra": "sig=fake"},
        ]);
        let t = tree(json!({"stream": [
            proto("http_stream", json!([fmt("flv", vec![bad_flv])])),
            proto("http_hls", json!([fmt("fmp4", vec![entry("avc", 250, "hls")])])),
        ]}));
        let s = select_stream(&t, None).expect("HLS fallback");
        assert_eq!(
            (s.qn, s.protocol, s.format),
            (250, LiveProtocol::HttpHls, LiveFormat::Fmp4)
        );
        assert_eq!(s.urls.len(), 2);
    }

    #[test]
    fn debug_hides_urls() {
        let s = select_stream(&full_tree(), None).expect("stream");
        let d = format!("{s:?}");
        assert!(!d.contains("fake-sig"), "{d}");
        assert!(!d.contains("example.test"), "{d}");
        assert!(d.contains("urls: 2"), "{d}");
    }

    fn client(server: &MockServer) -> Client {
        Client::new(ClientConfig {
            live_api_base: server.uri(),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client")
    }

    fn ok(data: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0", "data": data}))
    }

    async fn mount_room(server: &MockServer, live_status: i64, live_time: &str) {
        Mock::given(method("GET"))
            .and(path("/room/v1/Room/get_info"))
            .and(query_param("room_id", "6"))
            .respond_with(ok(json!({
                "room_id": 7734200, "short_id": 6, "uid": 42,
                "title": "test room", "live_status": live_status,
                "online": 1234, "live_time": live_time,
                "user_cover": "https://i0.hdslb.com/bfs/live/user_cover.jpg",
                "keyframe": "https://i0.hdslb.com/bfs/live/keyframe.jpg",
            })))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn live_room_resolves_short_id_and_name() {
        let server = MockServer::start().await;
        mount_room(&server, 1, "2026-11-10 17:43:18").await;
        Mock::given(method("GET"))
            .and(path("/live_user/v1/Master/info"))
            .and(query_param("uid", "42"))
            .respond_with(ok(json!({"info": {"uid": 42, "uname": "anchor"}})))
            .mount(&server)
            .await;
        let room = client(&server)
            .live_room(&LiveRoomRef { room_id: 6 })
            .await
            .expect("room");
        assert_eq!(
            room,
            LiveRoom {
                room_id: 7734200,
                title: "test room".into(),
                cover: "https://i0.hdslb.com/bfs/live/user_cover.jpg".into(),
                uname: Some("anchor".into()),
                uid: 42,
                online: Some(1234),
                status: LiveStatus::Live,
                live_time: Some("2026-11-10 17:43:18".into()),
            }
        );
    }

    #[tokio::test]
    async fn live_room_cover_falls_back_to_keyframe_and_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/room/v1/Room/get_info"))
            .and(query_param("room_id", "10"))
            .respond_with(ok(json!({
                "room_id": 10, "uid": 0, "title": "kf", "live_status": 1,
                "user_cover": "",
                "keyframe": "https://i0.hdslb.com/bfs/live/keyframe.jpg",
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/room/v1/Room/get_info"))
            .and(query_param("room_id", "11"))
            .respond_with(ok(json!({
                "room_id": 11, "uid": 0, "title": "none", "live_status": 0,
            })))
            .mount(&server)
            .await;
        let c = client(&server);
        let kf = c.live_room(&LiveRoomRef { room_id: 10 }).await.expect("kf");
        assert_eq!(kf.cover, "https://i0.hdslb.com/bfs/live/keyframe.jpg");
        let empty = c
            .live_room(&LiveRoomRef { room_id: 11 })
            .await
            .expect("empty");
        assert_eq!(empty.cover, "");
    }

    #[tokio::test]
    async fn live_room_cover_accepts_null_fields() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/room/v1/Room/get_info"))
            .and(query_param("room_id", "12"))
            .respond_with(ok(json!({
                "room_id": 12, "uid": 0, "title": "both null", "live_status": 0,
                "user_cover": null,
                "keyframe": null,
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/room/v1/Room/get_info"))
            .and(query_param("room_id", "13"))
            .respond_with(ok(json!({
                "room_id": 13, "uid": 0, "title": "null user_cover", "live_status": 1,
                "user_cover": null,
                "keyframe": "https://i0.hdslb.com/bfs/live/keyframe-fallback.jpg",
            })))
            .mount(&server)
            .await;
        let c = client(&server);
        let both_null = c
            .live_room(&LiveRoomRef { room_id: 12 })
            .await
            .expect("both null");
        assert_eq!(both_null.cover, "");
        let fallback = c
            .live_room(&LiveRoomRef { room_id: 13 })
            .await
            .expect("fallback");
        assert_eq!(
            fallback.cover,
            "https://i0.hdslb.com/bfs/live/keyframe-fallback.jpg"
        );
    }

    #[tokio::test]
    async fn live_room_offline_without_name() {
        let server = MockServer::start().await;
        mount_room(&server, 0, "0000-00-00 00:00:00").await;
        Mock::given(method("GET"))
            .and(path("/live_user/v1/Master/info"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let room = client(&server)
            .live_room(&LiveRoomRef { room_id: 6 })
            .await
            .expect("room");
        assert_eq!(room.status, LiveStatus::Offline);
        assert_eq!(room.uname, None);
        assert_eq!(room.live_time, None);
    }

    #[tokio::test]
    async fn live_room_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/room/v1/Room/get_info"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": 1, "message": "房间不存在", "data": null})),
            )
            .mount(&server)
            .await;
        let err = client(&server)
            .live_room(&LiveRoomRef { room_id: 6 })
            .await
            .expect_err("api error");
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "live_room",
                    code: 1,
                    ..
                }
            ),
            "{err}"
        );
    }

    #[tokio::test]
    async fn live_stream_request_params_and_selection() {
        let server = MockServer::start().await;
        let data = json!({
            "room_id": 23929781, "live_status": 1,
            "playurl_info": {"playurl": {"stream": [
                proto("http_stream", json!([fmt("flv", vec![entry("hevc", 250, "flv-hevc"), entry("avc", 250, "flv-avc")])])),
                proto("http_hls", json!([fmt("fmp4", vec![entry("avc", 250, "fmp4-avc")])])),
            ]}},
        });
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v2/index/getRoomPlayInfo"))
            .and(query_param("room_id", "23929781"))
            .and(query_param("protocol", "0,1"))
            .and(query_param("format", "0,2"))
            .and(query_param("codec", "0,1"))
            .and(query_param("qn", "400"))
            .and(query_param("platform", "web"))
            .and(query_param("ptype", "8"))
            .respond_with(ok(data))
            .expect(1)
            .mount(&server)
            .await;
        let play = client(&server)
            .live_stream(23929781, Some(400))
            .await
            .expect("stream");
        let LivePlay::Live(s) = play else {
            panic!("expected live stream, got {play:?}");
        };
        assert_eq!(
            (s.format, s.codec, s.qn),
            (LiveFormat::Flv, LiveCodec::Avc, 250)
        );
        assert_eq!(s.urls.len(), 2);
        assert!(!format!("{s:?}").contains("fake-sig"));
    }

    #[tokio::test]
    async fn live_stream_defaults_to_max_qn() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v2/index/getRoomPlayInfo"))
            .and(query_param("qn", "30000"))
            .respond_with(ok(
                json!({"live_status": 1, "playurl_info": {"playurl": {"stream": [
                    proto("http_stream", json!([fmt("flv", vec![entry("avc", 250, "flv-avc")])])),
                ]}}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let play = client(&server).live_stream(1, None).await.expect("stream");
        assert!(matches!(play, LivePlay::Live(LiveStream { qn: 250, .. })));
    }

    #[tokio::test]
    async fn live_stream_not_live() {
        let server = MockServer::start().await;
        for (room, status) in [("1", 0), ("2", 2)] {
            Mock::given(method("GET"))
                .and(path("/xlive/web-room/v2/index/getRoomPlayInfo"))
                .and(query_param("room_id", room))
                .respond_with(ok(json!({"live_status": status, "playurl_info": null})))
                .mount(&server)
                .await;
        }
        let c = client(&server);
        assert_eq!(
            c.live_stream(1, None).await.expect("offline"),
            LivePlay::NotLive(LiveStatus::Offline)
        );
        assert_eq!(
            c.live_stream(2, None).await.expect("round"),
            LivePlay::NotLive(LiveStatus::Round)
        );
    }

    #[tokio::test]
    async fn live_stream_without_candidates_is_an_error() {
        let server = MockServer::start().await;
        let mut bare = entry("avc", 250, "flv-avc");
        bare["url_info"] = json!([]);
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v2/index/getRoomPlayInfo"))
            .respond_with(ok(
                json!({"live_status": 1, "playurl_info": {"playurl": {"stream": [
                    proto("http_stream", json!([fmt("flv", vec![bare])])),
                ]}}}),
            ))
            .mount(&server)
            .await;
        let err = client(&server)
            .live_stream(1, None)
            .await
            .expect_err("no candidates");
        assert!(
            matches!(
                err,
                Error::Decode {
                    op: "live_playurl",
                    ..
                }
            ),
            "{err}"
        );
        assert!(!err.to_string().contains("example.test"), "{err}");
    }

    #[tokio::test]
    async fn live_stream_all_invalid_candidates_is_a_redacted_error() {
        let server = MockServer::start().await;
        let mut invalid = entry("avc", 250, "invalid");
        invalid["url_info"] = json!([
            {"host": "https://user:pass@cdn.example.test", "extra": "sig=fake"},
            {"host": "https://[broken", "extra": "sig=fake"},
        ]);
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v2/index/getRoomPlayInfo"))
            .respond_with(ok(
                json!({"live_status": 1, "playurl_info": {"playurl": {"stream": [
                    proto("http_stream", json!([fmt("flv", vec![invalid.clone()])])),
                    proto("http_hls", json!([fmt("fmp4", vec![invalid])])),
                ]}}}),
            ))
            .mount(&server)
            .await;
        let err = client(&server)
            .live_stream(1, None)
            .await
            .expect_err("all candidates invalid");
        assert!(matches!(
            err,
            Error::Decode {
                op: "live_playurl",
                ..
            }
        ));
        for output in [err.to_string(), format!("{err:?}")] {
            assert!(output.contains("no playable live stream"));
            for sensitive in ["example.test", "sig=fake", "user", "pass", "https://"] {
                assert!(!output.contains(sensitive));
            }
        }
    }

    #[tokio::test]
    async fn live_stream_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v2/index/getRoomPlayInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"code": 19002000, "message": "获取直播间信息失败", "data": null}),
            ))
            .mount(&server)
            .await;
        let err = client(&server)
            .live_stream(1, None)
            .await
            .expect_err("api error");
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "live_playurl",
                    code: 19002000,
                    ..
                }
            ),
            "{err}"
        );
    }

    /// Shape check against the real API (room 23929781). Asserts structure
    /// only and never prints a stream URL.
    #[tokio::test]
    #[ignore = "network: hits api.live.bilibili.com"]
    async fn real_room_23929781() {
        let c = Client::new(ClientConfig {
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        let room = c
            .live_room(&LiveRoomRef { room_id: 23929781 })
            .await
            .expect("room");
        assert_eq!(room.room_id, 23929781);
        assert_ne!(room.uid, 0);
        match c.live_stream(room.room_id, None).await.expect("stream") {
            LivePlay::Live(s) => {
                assert_eq!(room.status, LiveStatus::Live);
                assert!(!s.urls.is_empty());
                assert!(s.urls.iter().all(|u| u.starts_with("https://")));
                assert!(s.accept_qn.contains(&s.qn));
                println!("{s:?}");
            }
            LivePlay::NotLive(status) => assert_ne!(status, LiveStatus::Live),
        }
    }
}
