//! PGC v2 streams and current-stream access, independent of season badges.

use std::fmt;

use serde_json::Value;

use super::PgcMediaTarget;
use super::decode::{array, media_url, object, optional_number, positive};
use crate::{Client, Dash, Error, PlayUrl, Result, SupportFormat};

const OP: &str = "pgc_playurl";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownAccess {
    PreviewFlag,
    DrmFlag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedMedia {
    Drm,
    Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Full,
    Preview,
    Unknown(UnknownAccess),
    Unsupported(UnsupportedMedia),
}

#[derive(Clone)]
pub struct PgcSegment {
    pub order: u64,
    pub length_ms: u64,
    pub url: String,
    pub backup_urls: Vec<String>,
}

impl PgcSegment {
    pub fn length_s(&self) -> f64 {
        self.length_ms as f64 / 1000.0
    }
}

impl fmt::Debug for PgcSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcSegment")
            .field("order", &self.order)
            .field("length_ms", &self.length_ms)
            .field("urls", &(1 + self.backup_urls.len()))
            .finish()
    }
}

#[derive(Clone)]
pub enum PgcMedia {
    Dash(PlayUrl),
    Segments {
        quality: u32,
        segments: Vec<PgcSegment>,
    },
}

impl fmt::Debug for PgcMedia {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dash(play) => f
                .debug_struct("Dash")
                .field("video", &play.dash.as_ref().map_or(0, |d| d.video.len()))
                .field(
                    "audio",
                    &play
                        .dash
                        .as_ref()
                        .and_then(|d| d.audio.as_ref())
                        .map_or(0, Vec::len),
                )
                .finish(),
            Self::Segments { quality, segments } => f
                .debug_struct("Segments")
                .field("quality", quality)
                .field("segments", segments)
                .finish(),
        }
    }
}

/// Watch progress reported by `/pgc/player/web/v2/playurl` (milliseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgcWatchProgress {
    pub last_ep_id: Option<u64>,
    pub current_ms: i64,
    pub last_time_ms: i64,
}

#[derive(Debug, Clone)]
pub struct PgcPlayback {
    pub target: PgcMediaTarget,
    pub access: Access,
    pub media: Option<PgcMedia>,
    /// Service-reported total duration; not a preview boundary.
    pub reported_duration_ms: Option<u64>,
    /// Segment sum, or full DASH duration. Preview DASH has no verified range.
    pub playable_duration_ms: Option<u64>,
    pub watch_progress: Option<PgcWatchProgress>,
    pub user_followed: Option<bool>,
    /// Advertising only; available_qns still describes the returned media.
    pub support_formats: Vec<SupportFormat>,
}

impl PgcPlayback {
    pub fn playable_duration_s(&self) -> Option<f64> {
        self.playable_duration_ms.map(|ms| ms as f64 / 1000.0)
    }

    /// Only representations returned in this stream, never `accept_quality`.
    pub fn available_qns(&self) -> Vec<u32> {
        let mut qns = match &self.media {
            Some(PgcMedia::Dash(play)) => play
                .dash
                .as_ref()
                .map(|d| d.video.iter().map(|v| v.id).collect())
                .unwrap_or_default(),
            Some(PgcMedia::Segments { quality, .. }) => vec![*quality],
            None => Vec::new(),
        };
        qns.sort_unstable();
        qns.dedup();
        qns
    }
}

impl Client {
    pub async fn pgc_playurl(&self, target: &PgcMediaTarget, qn: u32) -> Result<PgcPlayback> {
        if qn == 0 {
            return Err(Error::decode(OP, ".request.qn"));
        }
        let url = format!("{}/pgc/player/web/v2/playurl", self.config().api_base);
        let params = [
            ("ep_id", target.ep_id().to_string()),
            ("cid", target.cid().to_string()),
            ("qn", qn.to_string()),
            ("fnval", "4048".into()),
            ("fnver", "0".into()),
            ("fourk", "1".into()),
        ];
        let value: Value = self.get_signed_result(OP, &url, &params).await?;
        let playback = decode_playback(target, &value)?;
        let (media_kind, segments) = match &playback.media {
            Some(PgcMedia::Dash(_)) => ("dash", 0usize),
            Some(PgcMedia::Segments { segments, .. }) => ("segments", segments.len()),
            None => ("none", 0usize),
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            ep_id = target.ep_id(),
            cid = target.cid(),
            access = ?playback.access,
            media = media_kind,
            segments,
            playable_ms = playback.playable_duration_ms,
            current_ms = playback.watch_progress.map(|w| w.current_ms),
            "ok"
        );
        Ok(playback)
    }
}

fn decode_playback(target: &PgcMediaTarget, value: &Value) -> Result<PgcPlayback> {
    object(value, OP, ".result")?;
    let video = object(&value["video_info"], OP, ".result.video_info")?;
    let support_formats = crate::playurl::support_formats(&video["support_formats"]);
    validate_identity(target, video, ".result.video_info")?;
    let mut episode_info_verified = false;
    let mut watch_progress = None;
    let mut user_followed = None;
    if let Some(business) = value
        .get("play_view_business_info")
        .filter(|v| !v.is_null())
    {
        object(business, OP, ".result.play_view_business_info")?;
        if let Some(episode) = business.get("episode_info").filter(|v| !v.is_null()) {
            object(episode, OP, ".result.play_view_business_info.episode_info")?;
            validate_identity(
                target,
                episode,
                ".result.play_view_business_info.episode_info",
            )?;
            episode_info_verified = episode.get("ep_id").is_some() && episode.get("cid").is_some();
        }
        if let Some(season) = business.get("season_info").filter(|v| !v.is_null()) {
            object(season, OP, ".result.play_view_business_info.season_info")?;
            validate_number(
                season,
                "season_id",
                target.season_id(),
                ".result.play_view_business_info.season_info",
            )?;
        }
        watch_progress =
            decode_watch_progress(business.get("user_status"))?.filter(|_| episode_info_verified);
        user_followed = decode_playurl_user_followed(business.get("user_status"))?;
    }
    let reported_duration_ms =
        optional_number(video.get("timelength"), OP, ".result.video_info.timelength")?;
    let access = match video.get("is_drm") {
        Some(Value::Bool(true)) => Access::Unsupported(UnsupportedMedia::Drm),
        Some(Value::Bool(false)) => match video.get("is_preview").and_then(Value::as_u64) {
            Some(0) => Access::Full,
            Some(1) => Access::Preview,
            _ => Access::Unknown(UnknownAccess::PreviewFlag),
        },
        _ => Access::Unknown(UnknownAccess::DrmFlag),
    };
    // Do not retain DRM URLs or invent a decryption/ordinary-playurl fallback.
    if access == Access::Unsupported(UnsupportedMedia::Drm) {
        return Ok(PgcPlayback {
            target: target.clone(),
            access,
            media: None,
            reported_duration_ms,
            playable_duration_ms: None,
            watch_progress: None,
            user_followed,
            support_formats,
        });
    }
    let (media, playable_duration_ms) =
        if let Some(dash) = video.get("dash").filter(|v| !v.is_null()) {
            let dash = decode_dash(dash)?;
            let duration = (access == Access::Full)
                .then_some(reported_duration_ms)
                .flatten();
            (
                PgcMedia::Dash(PlayUrl {
                    dash: Some(dash),
                    support_formats: support_formats.clone(),
                }),
                duration,
            )
        } else if let Some(durl) = video.get("durl").filter(|v| !v.is_null()) {
            let segments = decode_segments(durl)?;
            let quality = positive(&video["quality"], OP, ".result.video_info.quality")?;
            let quality = u32::try_from(quality)
                .map_err(|_| Error::decode(OP, ".result.video_info.quality"))?;
            let total = segments
                .iter()
                .try_fold(0u64, |sum, segment| sum.checked_add(segment.length_ms))
                .ok_or_else(|| Error::decode(OP, ".result.video_info.durl.length"))?;
            (PgcMedia::Segments { quality, segments }, Some(total))
        } else {
            // A future format is not the same as a successful empty stream.
            if video
                .get("format")
                .and_then(Value::as_str)
                .is_some_and(|s| !matches!(s, "dash" | "mp4" | "flv"))
            {
                return Ok(PgcPlayback {
                    target: target.clone(),
                    access: Access::Unsupported(UnsupportedMedia::Format),
                    media: None,
                    reported_duration_ms,
                    playable_duration_ms: None,
                    watch_progress: None,
                    user_followed,
                    support_formats,
                });
            }
            return Err(Error::decode(OP, ".result.video_info.media"));
        };
    Ok(PgcPlayback {
        target: target.clone(),
        access,
        media: Some(media),
        reported_duration_ms,
        playable_duration_ms,
        watch_progress,
        user_followed,
        support_formats,
    })
}

fn optional_i64(value: Option<&Value>, op: &'static str, path: &str) -> Result<Option<i64>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| Error::decode(op, path)),
    }
}

fn decode_watch_progress(value: Option<&Value>) -> Result<Option<PgcWatchProgress>> {
    let Some(user_status) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    object(
        user_status,
        OP,
        ".result.play_view_business_info.user_status",
    )?;
    let Some(wp) = user_status.get("watch_progress").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    object(
        wp,
        OP,
        ".result.play_view_business_info.user_status.watch_progress",
    )?;
    let last_ep_id = optional_number(
        wp.get("last_ep_id"),
        OP,
        ".result.play_view_business_info.user_status.watch_progress.last_ep_id",
    )?
    .filter(|id| *id > 0);
    let current_ms = optional_i64(
        wp.get("current_watch_progress"),
        OP,
        ".result.play_view_business_info.user_status.watch_progress.current_watch_progress",
    )?
    .unwrap_or(0);
    let last_time_ms = optional_i64(
        wp.get("last_time"),
        OP,
        ".result.play_view_business_info.user_status.watch_progress.last_time",
    )?
    .unwrap_or(0);
    Ok(Some(PgcWatchProgress {
        last_ep_id,
        current_ms,
        last_time_ms,
    }))
}

fn decode_playurl_user_followed(value: Option<&Value>) -> Result<Option<bool>> {
    let Some(user_status) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    object(
        user_status,
        OP,
        ".result.play_view_business_info.user_status",
    )?;
    let is_login = optional_number(
        user_status.get("is_login"),
        OP,
        ".result.play_view_business_info.user_status.is_login",
    )?;
    let Some(fi) = user_status.get("follow_info").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    object(
        fi,
        OP,
        ".result.play_view_business_info.user_status.follow_info",
    )?;
    let follow = optional_number(
        fi.get("follow"),
        OP,
        ".result.play_view_business_info.user_status.follow_info.follow",
    )?;
    if is_login != Some(1) {
        return Ok(None);
    }
    match follow {
        None => Ok(None),
        Some(1) => Ok(Some(true)),
        Some(0) => Ok(Some(false)),
        Some(_) => Err(Error::decode(
            OP,
            ".result.play_view_business_info.user_status.follow_info.follow",
        )),
    }
}

fn validate_number(value: &Value, field: &str, expected: u64, path: &str) -> Result<()> {
    if let Some(number) = value.get(field)
        && positive(number, OP, &format!("{path}.{field}"))? != expected
    {
        return Err(Error::decode(OP, format!("{path}.{field}")));
    }
    Ok(())
}

fn validate_identity(target: &PgcMediaTarget, value: &Value, path: &str) -> Result<()> {
    for (field, number) in [
        ("ep_id", target.ep_id()),
        ("aid", target.aid()),
        ("cid", target.cid()),
        ("season_id", target.season_id()),
    ] {
        validate_number(value, field, number, path)?;
    }
    if let Some(bvid) = value.get("bvid") {
        let bvid = bvid
            .as_str()
            .ok_or_else(|| Error::decode(OP, format!("{path}.bvid")))?;
        if bvid.len() != 12
            || crate::video_ref::exact_bvid(bvid).is_none()
            || target.bvid().is_some_and(|expected| bvid != expected)
        {
            return Err(Error::decode(OP, format!("{path}.bvid")));
        }
    }
    Ok(())
}

fn decode_dash(value: &Value) -> Result<Dash> {
    object(value, OP, ".result.video_info.dash")?;
    let mut dash: Dash = serde_json::from_value(value.clone())
        .map_err(|_| Error::decode(OP, ".result.video_info.dash"))?;
    if dash.video.is_empty() {
        return Err(Error::decode(OP, ".result.video_info.dash.video"));
    }
    for (kind, items) in [
        ("video", dash.video.as_mut_slice()),
        ("audio", dash.audio.as_deref_mut().unwrap_or(&mut [])),
    ] {
        for (i, item) in items.iter_mut().enumerate() {
            let path = format!(".result.video_info.dash.{kind}[{i}]");
            // The reusable DashItem Debug includes frame_rate. Keep valid
            // numeric metadata, not arbitrary response text or signed URLs.
            if item.frame_rate.as_deref().is_some_and(|rate| {
                crate::parse_frame_rate(rate).is_none_or(|fps| !fps.is_finite() || fps <= 0.0)
            }) {
                item.frame_rate = None;
            }
            if item.id == 0 {
                return Err(Error::decode(OP, format!("{path}.id")));
            }
            media_url(
                &Value::String(item.base_url.clone()),
                OP,
                &format!("{path}.base_url"),
            )?;
            for (j, backup) in item.backup_url.as_deref().unwrap_or(&[]).iter().enumerate() {
                media_url(
                    &Value::String(backup.clone()),
                    OP,
                    &format!("{path}.backup_url[{j}]"),
                )?;
            }
        }
    }
    Ok(dash)
}

fn decode_segments(value: &Value) -> Result<Vec<PgcSegment>> {
    let values = array(Some(value), OP, ".result.video_info.durl")?;
    if values.is_empty() {
        return Err(Error::decode(OP, ".result.video_info.durl"));
    }
    values
        .iter()
        .enumerate()
        .map(|(i, segment)| {
            let path = format!(".result.video_info.durl[{i}]");
            object(segment, OP, &path)?;
            let order = positive(&segment["order"], OP, &format!("{path}.order"))?;
            if order != i as u64 + 1 {
                return Err(Error::decode(OP, format!("{path}.order")));
            }
            let length_ms = positive(&segment["length"], OP, &format!("{path}.length"))?;
            let url = media_url(&segment["url"], OP, &format!("{path}.url"))?;
            let backup_urls = array(segment.get("backup_url"), OP, &format!("{path}.backup_url"))?
                .iter()
                .enumerate()
                .map(|(j, v)| media_url(v, OP, &format!("{path}.backup_url[{j}]")))
                .collect::<Result<Vec<_>>>()?;
            Ok(PgcSegment {
                order,
                length_ms,
                url,
                backup_urls,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::pgc::PgcId;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn optional_support_formats_never_expand_available_streams() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        let season: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/pgc_season.json"))
                .expect("sanitized season");
        Mock::given(method("GET"))
            .and(path("/pgc/view/web/season"))
            .respond_with(ResponseTemplate::new(200).set_body_json(season))
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let target = client
            .pgc_season(PgcId::Episode(3001))
            .await
            .expect("season")
            .media_target(3001)
            .expect("target");
        for formats in [
            None,
            Some(Value::Null),
            Some(json!([
                {"quality": 120, "need_vip": true}, {"quality": 64, "need_login": 1},
                {"new_description": "incomplete"}, {"quality": 0}, "invalid"
            ])),
        ] {
            let mut body: Value =
                serde_json::from_str(include_str!("../../tests/fixtures/pgc_dash.json"))
                    .expect("sanitized DASH");
            if let Some(formats) = &formats {
                body["result"]["video_info"]["support_formats"] = formats.clone();
            }
            let playback = decode_playback(&target, &body["result"]).expect("playback");
            assert_eq!(playback.available_qns(), [16, 32]);
            let expected = usize::from(formats.as_ref().is_some_and(Value::is_array)) * 2;
            assert_eq!(playback.support_formats.len(), expected);
            if expected > 0 {
                assert!(playback.support_formats[0].need_vip);
                assert!(playback.support_formats[1].need_login);
            }
            let Some(PgcMedia::Dash(play)) = playback.media else {
                panic!("DASH");
            };
            assert_eq!(play.support_formats.len(), expected);
            assert_eq!(
                crate::select(&play, &crate::Preference::default())
                    .expect("actual stream")
                    .qn,
                32
            );
        }
    }
}
