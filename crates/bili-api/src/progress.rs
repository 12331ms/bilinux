//! Watch progress: the web player's heartbeat (which also writes the
//! watch history), whether the user paused their watch history, and the
//! archive's last watch position plus the part's subtitle tracks from
//! `/x/player/wbi/v2` (the only WBI-signed one). The heartbeat reads
//! `bili_jct` from the cookie jar as `csrf` and is never retried. When to send is the app's business.

use std::fmt;

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, Result};
use crate::subtitle::{RawSubtitleList, SubtitleTrack};

/// Heartbeat `play_type` (web player numbering).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayType {
    /// Periodic beat while playing.
    Playing = 0,
    Start = 1,
    Pause = 2,
    Resume = 3,
    /// Finished or left the page.
    End = 4,
}

impl PlayType {
    pub fn code(self) -> u8 {
        self as u8
    }
}

/// Target identity for `/x/click-interface/web/heartbeat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeartbeatTarget {
    Archive {
        aid: u64,
        bvid: String,
        cid: u64,
    },
    Pgc {
        aid: u64,
        bvid: Option<String>,
        cid: u64,
        season_id: u64,
        ep_id: u64,
        season_type: u64,
    },
}

impl HeartbeatTarget {
    /// Supported PGC `season_type` values (`1`=bangumi, `2`=movie, `3`=doc,
    /// `4`=guochuang, `5`=tv, `7`=variety).
    pub fn is_supported_pgc_season_type(season_type: u64) -> bool {
        matches!(season_type, 1 | 2 | 3 | 4 | 5 | 7)
    }

    /// Construct a PGC heartbeat target from a validated member when its
    /// `season_type` is whitelisted.
    pub fn from_pgc(target: &crate::pgc::PgcMediaTarget) -> Option<Self> {
        Self::is_supported_pgc_season_type(target.season_type()).then(|| Self::Pgc {
            aid: target.aid(),
            bvid: target.bvid().map(str::to_owned),
            cid: target.cid(),
            season_id: target.season_id(),
            ep_id: target.ep_id(),
            season_type: target.season_type(),
        })
    }
}

/// One heartbeat for an archive (`type=3`) or PGC episode (`type=4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heartbeat {
    pub target: HeartbeatTarget,
    /// Position in seconds; `-1` means watched to the end.
    pub played_time: i64,
    /// Seconds actually played this session (pauses and stalls excluded).
    pub real_played_time: u64,
    /// Wall-clock seconds since this session started.
    pub realtime: u64,
    /// Unix seconds when this session started.
    pub start_ts: i64,
    pub play_type: PlayType,
}

/// Where the logged-in user last stopped in an archive. Both fields are 0
/// when logged out or never watched; `time_ms` is `-1` when watched to the
/// end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LastPlay {
    /// The part (`cid`) the position belongs to.
    pub cid: u64,
    /// Position in **milliseconds**.
    pub time_ms: i64,
}

/// One video chapter / highlight point from `/x/player/wbi/v2`'s `data.view_points`.
#[derive(Clone, PartialEq, Eq)]
pub struct VideoChapter {
    pub from_s: u64,
    pub to_s: u64,
    pub title: String,
    pub img_url: String,
    pub kind: i32,
}

impl fmt::Debug for VideoChapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print chapter text or thumbnail URLs.
        f.debug_struct("VideoChapter")
            .field("from_s", &self.from_s)
            .field("to_s", &self.to_s)
            .field("kind", &self.kind)
            .field("title_len", &self.title.len())
            .field("has_img", &(!self.img_url.is_empty()))
            .finish()
    }
}

fn parse_non_neg_secs(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 && f <= (u64::MAX as f64) {
        Some(f.floor() as u64)
    } else {
        None
    }
}

fn normalize_chapter_img_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return String::new();
    }
    let upgraded = if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("//") {
        format!("https://{rest}")
    } else if trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else {
        return String::new();
    };
    if upgraded.len() <= "https://".len() || upgraded.chars().any(char::is_whitespace) {
        String::new()
    } else {
        upgraded
    }
}

/// Parses `/x/player/wbi/v2`'s `data.view_points`. Prefers `type == 2`
/// (official video chapters) when any exist, otherwise keeps the remaining
/// valid items; sorts stably by `from_s` and drops adjacent duplicate
/// `(from_s, title)` pairs.
pub(crate) fn parse_view_points(raw: Option<&Value>) -> Vec<VideoChapter> {
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(from_s) = parse_non_neg_secs(obj.get("from")) else {
            continue;
        };
        let to_s = parse_non_neg_secs(obj.get("to"))
            .filter(|&t| t >= from_s)
            .unwrap_or(from_s);
        let raw_title = match obj.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => continue,
        };
        if raw_title.contains('\0') {
            continue;
        }
        let title = raw_title.replace(['\r', '\n'], " ").trim().to_owned();
        if title.is_empty() {
            continue;
        }
        let kind = obj
            .get("type")
            .and_then(Value::as_i64)
            .and_then(|k| i32::try_from(k).ok())
            .unwrap_or(0);
        let img_url = obj
            .get("imgUrl")
            .or_else(|| obj.get("img_url"))
            .and_then(Value::as_str)
            .map(normalize_chapter_img_url)
            .unwrap_or_default();
        parsed.push(VideoChapter {
            from_s,
            to_s,
            title,
            img_url,
            kind,
        });
    }
    if parsed.iter().any(|c| c.kind == 2) {
        parsed.retain(|c| c.kind == 2);
    }
    parsed.sort_by_key(|c| c.from_s);
    parsed.dedup_by(|b, a| a.from_s == b.from_s && a.title == b.title);
    parsed
}

/// What `/x/player/wbi/v2` reports for one part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayerInfo {
    /// Archive-level last watch position.
    pub last: LastPlay,
    /// The requested part's CC / AI subtitle tracks, in response order;
    /// empty when logged out or none.
    pub subtitles: Vec<SubtitleTrack>,
    /// Video chapters / highlight points (`data.view_points`), sorted by `from_s`.
    pub chapters: Vec<VideoChapter>,
    /// Viewer's account level (`data.level`); `None` when the response
    /// does not carry it.
    pub level: Option<i64>,
    /// Danmaku role codes (`data.permission`, comma-separated, e.g.
    /// `"10000,1001"`); `None` when absent. An empty string is kept as is
    /// (the web player treats it as muted).
    pub permission: Option<String>,
    /// `data.block_time`: `> 0` while the account is banned; 0 when absent.
    pub block_time: i64,
    /// The viewer's own sender `midHash` (`data.login_mid_hash`); empty when
    /// logged out or absent.
    pub login_mid_hash: String,
}

#[derive(Deserialize)]
struct PlayerV2 {
    /// Logged-in responses carry the level here (`level_info.current_level`);
    /// a top-level `level` is kept only as a fallback.
    #[serde(default)]
    level_info: Option<PlayerLevelInfo>,
    #[serde(default)]
    level: Option<i64>,
    #[serde(default)]
    permission: Option<Value>,
    #[serde(default)]
    block_time: Option<i64>,
    #[serde(default)]
    login_mid_hash: Option<String>,
    #[serde(default)]
    last_play_cid: u64,
    #[serde(default)]
    last_play_time: i64,
    #[serde(default)]
    subtitle: Option<RawSubtitleList>,
    #[serde(default)]
    view_points: Option<Value>,
}

#[derive(Deserialize)]
struct PlayerLevelInfo {
    #[serde(default)]
    current_level: Option<i64>,
}

impl Client {
    /// `GET /x/player/wbi/v2` (WBI-signed): the archive-level last watch
    /// position and the part's subtitle tracks. Unlike playurl's
    /// `last_play_*`, which only report the requested part's own progress,
    /// this names the last-watched part whichever `cid` is asked for.
    pub async fn player_info(&self, aid: u64, cid: u64) -> Result<PlayerInfo> {
        const OP: &str = "player_v2";
        let url = format!("{}/x/player/wbi/v2", self.config().api_base);
        let params = [("aid", aid.to_string()), ("cid", cid.to_string())];
        let data: PlayerV2 = self.get_signed(&url, &params).await?;
        let info = PlayerInfo {
            last: LastPlay {
                cid: data.last_play_cid,
                time_ms: data.last_play_time,
            },
            subtitles: data
                .subtitle
                .map(RawSubtitleList::into_tracks)
                .unwrap_or_default(),
            chapters: parse_view_points(data.view_points.as_ref()),
            level: data.level_info.and_then(|l| l.current_level).or(data.level),
            permission: data.permission.and_then(|v| match v {
                Value::String(s) => Some(s),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            }),
            block_time: data.block_time.unwrap_or(0),
            login_mid_hash: data.login_mid_hash.unwrap_or_default(),
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            last_cid = info.last.cid,
            last_ms = info.last.time_ms,
            subtitles = info.subtitles.len(),
            chapters = info.chapters.len(),
            level = info.level,
            has_permission = info.permission.is_some(),
            blocked = info.block_time > 0,
            "ok"
        );
        Ok(info)
    }

    /// `POST /x/click-interface/web/heartbeat`. Invalid target ids or an
    /// unknown PGC `season_type` return [`Error::Decode`] without a request.
    pub async fn heartbeat(&self, beat: &Heartbeat) -> Result<()> {
        const OP: &str = "heartbeat";
        let mut form = Vec::with_capacity(16);
        let (beat_type, sub_type) = match &beat.target {
            HeartbeatTarget::Archive { aid, bvid, cid } => {
                let bvid = bvid.trim();
                if (*aid == 0 && bvid.is_empty()) || *cid == 0 {
                    return Err(Error::decode(OP, "missing aid or cid"));
                }
                if *aid != 0 {
                    form.push(("aid", aid.to_string()));
                }
                if !bvid.is_empty() {
                    form.push(("bvid", bvid.to_owned()));
                }
                form.push(("cid", cid.to_string()));
                ("3", "0".to_owned())
            }
            HeartbeatTarget::Pgc {
                aid,
                bvid,
                cid,
                season_id,
                ep_id,
                season_type,
            } => {
                if *aid == 0 {
                    return Err(Error::decode(OP, "pgc.aid"));
                }
                if *cid == 0 {
                    return Err(Error::decode(OP, "pgc.cid"));
                }
                if *season_id == 0 {
                    return Err(Error::decode(OP, "pgc.season_id"));
                }
                if *ep_id == 0 {
                    return Err(Error::decode(OP, "pgc.ep_id"));
                }
                if !HeartbeatTarget::is_supported_pgc_season_type(*season_type) {
                    return Err(Error::decode(OP, "pgc.season_type"));
                }
                form.push(("aid", aid.to_string()));
                if let Some(raw) = bvid.as_deref() {
                    let bvid = raw.trim();
                    if bvid.len() != 12 || crate::video_ref::exact_bvid(bvid).is_none() {
                        return Err(Error::decode(OP, "pgc.bvid"));
                    }
                    form.push(("bvid", bvid.to_owned()));
                }
                form.push(("cid", cid.to_string()));
                form.push(("epid", ep_id.to_string()));
                form.push(("sid", season_id.to_string()));
                ("4", season_type.to_string())
            }
        };
        let csrf = self.csrf()?;
        let url = format!("{}/x/click-interface/web/heartbeat", self.config().api_base);
        if let Some(mid) = self.cookie_value("DedeUserID").filter(|m| !m.is_empty()) {
            form.push(("mid", mid));
        }
        form.extend([
            ("played_time", beat.played_time.to_string()),
            ("real_played_time", beat.real_played_time.to_string()),
            ("realtime", beat.realtime.to_string()),
            ("start_ts", beat.start_ts.to_string()),
            ("type", beat_type.to_owned()),
            ("sub_type", sub_type),
            ("dt", "2".to_owned()),
            ("play_type", beat.play_type.code().to_string()),
            ("csrf", csrf),
        ]);
        self.post_form_with(OP, &url, &form, None, None).await?;
        match &beat.target {
            HeartbeatTarget::Archive { aid, cid, .. } => tracing::debug!(
                target: "bili_api",
                op = OP,
                aid = *aid,
                cid = *cid,
                play_type = beat.play_type.code(),
                played_time = beat.played_time,
                "ok"
            ),
            HeartbeatTarget::Pgc {
                aid,
                cid,
                season_id,
                ep_id,
                season_type,
                ..
            } => tracing::debug!(
                target: "bili_api",
                op = OP,
                aid = *aid,
                cid = *cid,
                season_id = *season_id,
                ep_id = *ep_id,
                season_type = *season_type,
                play_type = beat.play_type.code(),
                played_time = beat.played_time,
                "ok"
            ),
        }
        Ok(())
    }

    /// `GET /x/v2/history/shadow`: `true` when the user paused their watch
    /// history. Any `data` other than `true` (including none) is `false`.
    pub async fn history_paused(&self) -> Result<bool> {
        const OP: &str = "history_shadow";
        let url = format!("{}/x/v2/history/shadow", self.config().api_base);
        let data: Value = self.get_envelope(OP, &url).await?;
        let paused = data.as_bool() == Some(true);
        tracing::debug!(target: "bili_api", op = OP, paused, "ok");
        Ok(paused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const HEARTBEAT: &str = "/x/click-interface/web/heartbeat";
    const SHADOW: &str = "/x/v2/history/shadow";
    const PLAYER_V2: &str = "/x/player/wbi/v2";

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

    async fn mount(server: &MockServer, verb: &str, p: &str, body: Value) {
        Mock::given(method(verb))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn requests(server: &MockServer) -> Vec<Request> {
        server.received_requests().await.expect("recorded")
    }

    fn form(req: &Request) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn field(form: &[(String, String)], key: &str) -> Option<String> {
        form.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn beat(play_type: PlayType, played_time: i64) -> Heartbeat {
        Heartbeat {
            target: HeartbeatTarget::Archive {
                aid: 1000,
                bvid: "BV1xx411c7mD".into(),
                cid: 3003,
            },
            played_time,
            real_played_time: 45,
            realtime: 60,
            start_ts: 1_700_000_000,
            play_type,
        }
    }

    fn pgc_beat(play_type: PlayType, played_time: i64, season_type: u64) -> Heartbeat {
        Heartbeat {
            target: HeartbeatTarget::Pgc {
                aid: 4001,
                bvid: Some("BV1GJ411x7h7".into()),
                cid: 5001,
                season_id: 1000,
                ep_id: 3001,
                season_type,
            },
            played_time,
            real_played_time: 45,
            realtime: 60,
            start_ts: 1_700_000_000,
            play_type,
        }
    }

    #[tokio::test]
    async fn heartbeat_posts_full_form_unsigned() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            HEARTBEAT,
            json!({"code": 0, "message": "0", "ttl": 1}),
        )
        .await;
        logged_in(&server)
            .await
            .heartbeat(&beat(PlayType::Playing, 75))
            .await
            .expect("heartbeat");
        let reqs = requests(&server).await;
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        let q = req.url.query().unwrap_or("");
        assert!(
            !q.contains("w_rid=") && !q.contains("wts="),
            "unsigned: {q}"
        );
        let f = form(req);
        for (k, v) in [
            ("aid", "1000"),
            ("bvid", "BV1xx411c7mD"),
            ("cid", "3003"),
            ("mid", "2222"),
            ("played_time", "75"),
            ("real_played_time", "45"),
            ("realtime", "60"),
            ("start_ts", "1700000000"),
            ("type", "3"),
            ("sub_type", "0"),
            ("dt", "2"),
            ("play_type", "0"),
            ("csrf", "test-bili-jct"),
        ] {
            assert_eq!(field(&f, k).as_deref(), Some(v), "field {k}");
        }
    }

    #[tokio::test]
    async fn heartbeat_end_sends_minus_one() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            HEARTBEAT,
            json!({"code": 0, "message": "0"}),
        )
        .await;
        logged_in(&server)
            .await
            .heartbeat(&beat(PlayType::End, -1))
            .await
            .expect("heartbeat");
        let f = form(&requests(&server).await[0]);
        assert_eq!(field(&f, "played_time").as_deref(), Some("-1"));
        assert_eq!(field(&f, "play_type").as_deref(), Some("4"));
    }

    #[tokio::test]
    async fn heartbeat_without_csrf_sends_nothing() {
        let server = MockServer::start().await;
        mount(&server, "POST", HEARTBEAT, json!({"code": 0})).await;
        let err = mock_client(&server)
            .await
            .heartbeat(&beat(PlayType::Start, 0))
            .await
            .expect_err("logged out");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(requests(&server).await.is_empty());
    }

    #[tokio::test]
    async fn heartbeat_missing_ids_sends_nothing() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        let mut b = beat(PlayType::Start, 0);
        b.target = HeartbeatTarget::Archive {
            aid: 1000,
            bvid: "BV1xx411c7mD".into(),
            cid: 0,
        };
        assert!(matches!(
            client.heartbeat(&b).await,
            Err(Error::Decode { .. })
        ));
        let mut b = beat(PlayType::Start, 0);
        b.target = HeartbeatTarget::Archive {
            aid: 0,
            bvid: " ".into(),
            cid: 3003,
        };
        assert!(matches!(
            client.heartbeat(&b).await,
            Err(Error::Decode { .. })
        ));
        assert!(requests(&server).await.is_empty());
    }

    #[tokio::test]
    async fn pgc_heartbeat_posts_type4_sub_type_epid_sid_and_optional_bvid() {
        for season_type in [1, 2, 3, 4, 5, 7] {
            let server = MockServer::start().await;
            mount(
                &server,
                "POST",
                HEARTBEAT,
                json!({"code": 0, "message": "0"}),
            )
            .await;
            logged_in(&server)
                .await
                .heartbeat(&pgc_beat(PlayType::Playing, 83, season_type))
                .await
                .expect("pgc heartbeat");
            let reqs = requests(&server).await;
            assert_eq!(reqs.len(), 1);
            let q = reqs[0].url.query().unwrap_or("");
            assert!(!q.contains("w_rid=") && !q.contains("wts="), "{q}");
            let f = form(&reqs[0]);
            for (k, v) in [
                ("aid", "4001"),
                ("bvid", "BV1GJ411x7h7"),
                ("cid", "5001"),
                ("epid", "3001"),
                ("sid", "1000"),
                ("mid", "2222"),
                ("played_time", "83"),
                ("real_played_time", "45"),
                ("realtime", "60"),
                ("start_ts", "1700000000"),
                ("type", "4"),
                ("sub_type", &season_type.to_string()),
                ("dt", "2"),
                ("play_type", "0"),
                ("csrf", "test-bili-jct"),
            ] {
                assert_eq!(field(&f, k).as_deref(), Some(v), "field {k}");
            }
        }

        // Optional bvid omitted when None.
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            HEARTBEAT,
            json!({"code": 0, "message": "0"}),
        )
        .await;
        let mut without_bvid = pgc_beat(PlayType::End, 120, 1);
        if let HeartbeatTarget::Pgc { bvid, .. } = &mut without_bvid.target {
            *bvid = None;
        }
        logged_in(&server)
            .await
            .heartbeat(&without_bvid)
            .await
            .expect("pgc heartbeat without bvid");
        let f = form(&requests(&server).await[0]);
        assert_eq!(field(&f, "bvid"), None);
        assert_eq!(field(&f, "type").as_deref(), Some("4"));
        assert_eq!(field(&f, "epid").as_deref(), Some("3001"));
        assert_eq!(field(&f, "sid").as_deref(), Some("1000"));
        assert_eq!(field(&f, "played_time").as_deref(), Some("120"));
    }

    #[tokio::test]
    async fn pgc_heartbeat_rejects_invalid_ids_unknown_season_type_and_never_retries() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        for target in [
            HeartbeatTarget::Pgc {
                aid: 0,
                bvid: Some("BV1GJ411x7h7".into()),
                cid: 5001,
                season_id: 1000,
                ep_id: 3001,
                season_type: 1,
            },
            HeartbeatTarget::Pgc {
                aid: 4001,
                bvid: Some("BV1GJ411x7h7".into()),
                cid: 0,
                season_id: 1000,
                ep_id: 3001,
                season_type: 1,
            },
            HeartbeatTarget::Pgc {
                aid: 4001,
                bvid: Some("BV1GJ411x7h7".into()),
                cid: 5001,
                season_id: 0,
                ep_id: 3001,
                season_type: 1,
            },
            HeartbeatTarget::Pgc {
                aid: 4001,
                bvid: Some("BV1GJ411x7h7".into()),
                cid: 5001,
                season_id: 1000,
                ep_id: 0,
                season_type: 1,
            },
            HeartbeatTarget::Pgc {
                aid: 4001,
                bvid: Some("BV1GJ411x7h7".into()),
                cid: 5001,
                season_id: 1000,
                ep_id: 3001,
                season_type: 0,
            },
            HeartbeatTarget::Pgc {
                aid: 4001,
                bvid: Some("BV1GJ411x7h7".into()),
                cid: 5001,
                season_id: 1000,
                ep_id: 3001,
                season_type: 6,
            },
            HeartbeatTarget::Pgc {
                aid: 4001,
                bvid: Some("BV1GJ411x7h7".into()),
                cid: 5001,
                season_id: 1000,
                ep_id: 3001,
                season_type: 99,
            },
            HeartbeatTarget::Pgc {
                aid: 4001,
                bvid: Some("not-a-bvid".into()),
                cid: 5001,
                season_id: 1000,
                ep_id: 3001,
                season_type: 1,
            },
        ] {
            let b = Heartbeat {
                target,
                played_time: 10,
                real_played_time: 10,
                realtime: 10,
                start_ts: 1_700_000_000,
                play_type: PlayType::Start,
            };
            assert!(
                matches!(client.heartbeat(&b).await, Err(Error::Decode { .. })),
                "invalid PGC target must fail decode"
            );
        }
        assert!(requests(&server).await.is_empty());

        // Missing csrf -> NotLoggedIn, no request.
        let err = mock_client(&server)
            .await
            .heartbeat(&pgc_beat(PlayType::Start, 0, 1))
            .await
            .expect_err("no csrf");
        assert!(matches!(err, Error::NotLoggedIn));
        assert!(requests(&server).await.is_empty());

        // HTTP 500 is never retried.
        Mock::given(method("POST"))
            .and(path(HEARTBEAT))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let err = client
            .heartbeat(&pgc_beat(PlayType::Playing, 15, 1))
            .await
            .expect_err("500");
        assert!(matches!(err, Error::Http { status: 500, .. }));
        assert_eq!(requests(&server).await.len(), 1);
    }

    #[tokio::test]
    async fn heartbeat_maps_login_and_csrf_errors() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            HEARTBEAT,
            json!({"code": -101, "message": "账号未登录"}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .heartbeat(&beat(PlayType::Start, 0))
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");

        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            HEARTBEAT,
            json!({"code": -111, "message": "csrf 校验失败"}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .heartbeat(&beat(PlayType::Start, 0))
            .await
            .expect_err("-111");
        assert!(matches!(err, Error::CsrfInvalid { .. }), "{err:?}");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains("test-bili-jct"), "{shown}");
    }

    #[tokio::test]
    async fn history_paused_reads_data() {
        for (data, want) in [
            (json!({"code": 0, "message": "0", "data": true}), true),
            (json!({"code": 0, "message": "0", "data": false}), false),
            (json!({"code": 0, "message": "0"}), false),
        ] {
            let server = MockServer::start().await;
            mount(&server, "GET", SHADOW, data).await;
            let got = logged_in(&server)
                .await
                .history_paused()
                .await
                .expect("shadow");
            assert_eq!(got, want);
            let reqs = requests(&server).await;
            assert_eq!(reqs.len(), 1);
            assert!(!reqs[0].url.query().unwrap_or("").contains("w_rid="));
        }
    }

    #[tokio::test]
    async fn history_paused_maps_not_logged_in() {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            SHADOW,
            json!({"code": -101, "message": "账号未登录"}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .history_paused()
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn player_info_is_signed_and_parses() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount(
            &server,
            "GET",
            PLAYER_V2,
            json!({"code": 0, "message": "0", "data": {
                "aid": 1001,
                "cid": 2001,
                "last_play_cid": 3003,
                "last_play_time": 125_000,
                "subtitle": {"subtitles": []}
            }}),
        )
        .await;
        let got = logged_in(&server)
            .await
            .player_info(1001, 2001)
            .await
            .expect("player v2");
        assert_eq!(
            got.last,
            LastPlay {
                cid: 3003,
                time_ms: 125_000
            }
        );
        assert!(got.subtitles.is_empty());
        let reqs = requests(&server).await;
        let v2: Vec<_> = reqs.iter().filter(|r| r.url.path() == PLAYER_V2).collect();
        assert_eq!(v2.len(), 1);
        let query = v2[0].url.query().unwrap_or("");
        assert!(query.contains("w_rid="), "{query}");
        assert!(query.contains("wts="), "{query}");
        assert!(query.contains("aid=1001"), "{query}");
        assert!(query.contains("cid=2001"), "{query}");
    }

    #[tokio::test]
    async fn player_info_parses_danmaku_rights() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount(
            &server,
            "GET",
            PLAYER_V2,
            json!({"code": 0, "message": "0", "data": {
                "aid": 1001,
                "cid": 2001,
                "level_info": {"current_level": 4, "current_min": 4500, "current_exp": 9000, "next_exp": 10800},
                "permission": "10000,1001",
                "block_time": 0,
                "login_mid_hash": "d2b24dbe"
            }}),
        )
        .await;
        let got = logged_in(&server)
            .await
            .player_info(1001, 2001)
            .await
            .expect("player v2");
        assert_eq!(got.level, Some(4));
        assert_eq!(got.permission.as_deref(), Some("10000,1001"));
        assert_eq!(got.block_time, 0);
        assert_eq!(got.login_mid_hash, "d2b24dbe");

        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount(
            &server,
            "GET",
            PLAYER_V2,
            json!({"code": 0, "message": "0", "data": {
                "level": 1, "permission": 5000, "block_time": 1_700_000_000
            }}),
        )
        .await;
        let got = logged_in(&server)
            .await
            .player_info(1001, 2001)
            .await
            .expect("player v2");
        assert_eq!(got.permission.as_deref(), Some("5000"));
        assert_eq!(got.block_time, 1_700_000_000);
        assert!(got.login_mid_hash.is_empty());
    }

    #[tokio::test]
    async fn player_info_missing_fields_are_zero() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount(
            &server,
            "GET",
            PLAYER_V2,
            json!({"code": 0, "message": "0", "data": {"aid": 1001, "cid": 2001}}),
        )
        .await;
        let got = mock_client(&server)
            .await
            .player_info(1001, 2001)
            .await
            .expect("player v2");
        assert_eq!(got, PlayerInfo::default());
    }

    #[tokio::test]
    async fn player_info_maps_not_logged_in() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount(
            &server,
            "GET",
            PLAYER_V2,
            json!({"code": -101, "message": "账号未登录"}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .player_info(1001, 2001)
            .await
            .expect_err("-101");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
    }

    #[tokio::test]
    async fn player_info_parses_subtitles() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount(
            &server,
            "GET",
            PLAYER_V2,
            json!({"code": 0, "message": "0", "data": {
                "aid": 1001,
                "cid": 2001,
                "subtitle": {
                    "allow_submit": false,
                    "lan": "",
                    "lan_doc": "",
                    "subtitles": [
                        {"id": 1, "lan": "zh-CN", "lan_doc": "中文（中国）", "is_lock": false,
                         "subtitle_url": "//i0.hdslb.com/bfs/subtitle/a.json", "type": 0,
                         "id_str": "1", "ai_type": 0, "ai_status": 0},
                        {"id": 2, "lan": "ai-zh", "lan_doc": "中文（自动生成）", "is_lock": false,
                         "subtitle_url": "//aisubtitle.hdslb.com/bfs/ai_subtitle/prod/b?auth_key=x",
                         "type": 1, "id_str": "2", "ai_type": 0, "ai_status": 2}
                    ]
                }
            }}),
        )
        .await;
        let got = logged_in(&server)
            .await
            .player_info(1001, 2001)
            .await
            .expect("player v2");
        let tracks: Vec<(&str, &str, bool)> = got
            .subtitles
            .iter()
            .map(|t| (t.lan.as_str(), t.lan_doc.as_str(), t.ai))
            .collect();
        assert_eq!(
            tracks,
            [
                ("zh-CN", "中文（中国）", false),
                ("ai-zh", "中文（自动生成）", true)
            ]
        );
        let shown = format!("{got:?}");
        assert!(
            !shown.contains("auth_key") && !shown.contains("hdslb"),
            "{shown}"
        );
    }

    #[tokio::test]
    async fn player_info_parses_and_redacts_view_points() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        mount(
            &server,
            "GET",
            PLAYER_V2,
            json!({"code": 0, "message": "0", "data": {
                "aid": 1001,
                "cid": 2001,
                "view_points": [
                    {"type": 1, "from": 5, "to": 10, "content": "ignored-highlight", "imgUrl": "http://i0.hdslb.com/hi.jpg"},
                    {"type": 2, "from": 60.9, "to": 120.2, "content": "  第二章\n副标 ", "imgUrl": "//i0.hdslb.com/bfs/vchapter/c2.jpg"},
                    {"type": 2, "from": 0, "to": 60, "content": "序章", "imgUrl": "http://i0.hdslb.com/bfs/vchapter/c1.jpg"},
                    {"type": 2, "from": 0, "to": 60, "content": "序章", "imgUrl": "https://dup.example.test/dup.jpg"},
                    {"type": 2, "from": 120, "to": 90, "content": "坏时间", "imgUrl": "ftp://bad.example.test/x.jpg"},
                    {"type": 2, "from": -5, "to": 10, "content": "负起点"},
                    {"type": 2, "from": 150, "to": 160, "content": "   "},
                    {"type": 2, "from": 160, "to": 170, "content": "nul\u{0}bad"},
                    {"type": 2, "from": 180, "to": 200, "content": "坏图", "imgUrl": "https://i0.hdslb.com/a\u{0}b.jpg"},
                    {"type": 2, "from": 200, "to": 220, "content": 42, "imgUrl": "https://i0.hdslb.com/num.jpg"}
                ]
            }}),
        )
        .await;
        let got = mock_client(&server)
            .await
            .player_info(1001, 2001)
            .await
            .expect("player v2");
        assert_eq!(got.chapters.len(), 5);
        assert_eq!(got.chapters[0].from_s, 0);
        assert_eq!(got.chapters[0].to_s, 60);
        assert_eq!(got.chapters[0].title, "序章");
        assert_eq!(
            got.chapters[0].img_url,
            "https://i0.hdslb.com/bfs/vchapter/c1.jpg"
        );
        assert_eq!(got.chapters[1].from_s, 60);
        assert_eq!(got.chapters[1].to_s, 120);
        assert_eq!(got.chapters[1].title, "第二章 副标");
        assert_eq!(
            got.chapters[1].img_url,
            "https://i0.hdslb.com/bfs/vchapter/c2.jpg"
        );
        assert_eq!(got.chapters[2].from_s, 120);
        assert_eq!(got.chapters[2].to_s, 120);
        assert!(got.chapters[2].img_url.is_empty());
        assert_eq!(got.chapters[3].from_s, 180);
        assert!(got.chapters[3].img_url.is_empty());
        assert_eq!(got.chapters[4].from_s, 200);
        assert_eq!(got.chapters[4].title, "42");
        assert_eq!(got.chapters[4].img_url, "https://i0.hdslb.com/num.jpg");

        let shown = format!("{got:?}");
        for secret in ["序章", "第二章", "vchapter", "hdslb", "dup.example"] {
            assert!(!shown.contains(secret), "{secret} leaked in {shown}");
        }

        // Fallback when no type == 2 entries exist.
        let fallback = parse_view_points(Some(&json!([
            {"type": 1, "from": 10, "to": 20, "content": "看点B", "imgUrl": "https://i0.hdslb.com/b.jpg"},
            {"from": 2, "to": 9, "content": "看点A"}
        ])));
        assert_eq!(fallback.len(), 2);
        assert_eq!(
            (
                fallback[0].from_s,
                fallback[0].title.as_str(),
                fallback[0].kind
            ),
            (2, "看点A", 0)
        );
        assert_eq!(
            (
                fallback[1].from_s,
                fallback[1].title.as_str(),
                fallback[1].kind
            ),
            (10, "看点B", 1)
        );
        assert!(parse_view_points(None).is_empty());
        assert!(parse_view_points(Some(&json!({"not": "array"}))).is_empty());
    }
}
