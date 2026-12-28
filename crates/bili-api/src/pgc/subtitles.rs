//! PGC subtitle tracks and danmaku sender permissions from `/x/player/wbi/v2`
//! with all four PGC identity parameters; never exposes `LastPlay`.

use std::fmt;

use serde_json::Value;

use super::PgcMediaTarget;
use super::decode::positive;
use crate::progress::VideoChapter;
use crate::subtitle::RawSubtitleList;
use crate::{Client, Error, Result, SubtitleTrack};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgcSubtitles {
    pub target: PgcMediaTarget,
    pub tracks: Vec<SubtitleTrack>,
}

/// PGC `/x/player/wbi/v2` metadata shared by subtitles and `DanmakuSender`.
#[derive(Clone, PartialEq, Eq)]
pub struct PgcPlayerInfo {
    pub target: PgcMediaTarget,
    pub tracks: Vec<SubtitleTrack>,
    pub chapters: Vec<VideoChapter>,
    pub level: Option<i64>,
    pub permission: Option<String>,
    pub block_time: i64,
    pub login_mid_hash: String,
}

impl fmt::Debug for PgcPlayerInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print raw permission codes, login_mid_hash, or subtitle URLs.
        f.debug_struct("PgcPlayerInfo")
            .field("target", &self.target)
            .field("tracks", &self.tracks.len())
            .field("chapters", &self.chapters.len())
            .field("level", &self.level)
            .field("has_permission", &self.permission.is_some())
            .field("blocked", &(self.block_time > 0))
            .field("has_login_mid_hash", &(!self.login_mid_hash.is_empty()))
            .finish()
    }
}

impl Client {
    /// Four-parameter WBI `GET /x/player/wbi/v2` returning validated subtitle
    /// tracks plus danmaku sender rights (without `LastPlay`).
    pub async fn pgc_player_info(&self, target: &PgcMediaTarget) -> Result<PgcPlayerInfo> {
        self.pgc_player_info_inner(target, "pgc_player_info").await
    }

    /// Read-only subtitle track projection backed by the same 4-param request.
    pub async fn pgc_subtitles(&self, target: &PgcMediaTarget) -> Result<PgcSubtitles> {
        let info = self.pgc_player_info_inner(target, "pgc_subtitles").await?;
        Ok(PgcSubtitles {
            target: info.target,
            tracks: info.tracks,
        })
    }

    async fn pgc_player_info_inner(
        &self,
        target: &PgcMediaTarget,
        op: &'static str,
    ) -> Result<PgcPlayerInfo> {
        let url = format!("{}/x/player/wbi/v2", self.config().api_base);
        let params = [
            ("aid", target.aid().to_string()),
            ("cid", target.cid().to_string()),
            ("season_id", target.season_id().to_string()),
            ("ep_id", target.ep_id().to_string()),
        ];
        let data: Value = self
            .get_signed(&url, &params)
            .await
            .map_err(super::read_error)?;
        if !data.is_object() {
            return Err(Error::decode(op, ".data"));
        }
        for (field, expected) in [("aid", target.aid()), ("cid", target.cid())] {
            if let Some(value) = data.get(field)
                && positive(value, op, &format!(".data.{field}"))? != expected
            {
                return Err(Error::decode(op, format!(".data.{field}")));
            }
        }
        let tracks = match data.get("subtitle") {
            None | Some(Value::Null) => Vec::new(),
            Some(sub) => serde_json::from_value::<RawSubtitleList>(sub.clone())
                .map_err(|_| Error::decode(op, ".data.subtitle"))?
                .into_validated_tracks(),
        };
        let chapters = crate::progress::parse_view_points(data.get("view_points"));
        let level = data
            .get("level_info")
            .and_then(|v| v.get("current_level"))
            .and_then(Value::as_i64)
            .or_else(|| data.get("level").and_then(Value::as_i64));
        let permission = data.get("permission").and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
        let block_time = data.get("block_time").and_then(Value::as_i64).unwrap_or(0);
        let login_mid_hash = data
            .get("login_mid_hash")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default();
        tracing::debug!(
            target: "bili_api",
            op,
            tracks = tracks.len(),
            chapters = chapters.len(),
            level,
            has_permission = permission.is_some(),
            blocked = block_time > 0,
            "ok"
        );
        Ok(PgcPlayerInfo {
            target: target.clone(),
            tracks,
            chapters,
            level,
            permission,
            block_time,
            login_mid_hash,
        })
    }
}
