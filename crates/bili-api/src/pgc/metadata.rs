//! `GET /pgc/view/web/season`: real PGC directory and validated media targets.

use std::fmt;

use serde_json::Value;

use super::PgcId;
use super::decode::{array, object, optional_number, positive, text};
use crate::feed::https_cover;
use crate::video_ref::exact_bvid;
use crate::{Client, Error, Result};

const OP: &str = "pgc_season";

/// Season-level last watched progress from `result.user_status.progress` (seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgcSeasonProgress {
    pub last_ep_id: u64,
    pub last_time_s: i64,
}

/// Optional PGC publisher / official account (`result.up_info`).
#[derive(Clone, PartialEq, Eq)]
pub struct PgcUpInfo {
    pub mid: i64,
    pub name: String,
    pub avatar: String,
}

impl fmt::Debug for PgcUpInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Publisher name and avatar URL never enter debug output.
        f.debug_struct("PgcUpInfo").field("mid", &self.mid).finish()
    }
}

/// Optional season-wide statistics (`result.stat`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PgcSeasonStat {
    pub views: u64,
    pub danmakus: u64,
    pub likes: u64,
    pub coins: u64,
    pub favorite: u64,
    pub favorites: u64,
    pub reply: u64,
    pub share: u64,
}

/// A displayable directory entry may lack a playable archive/cid tuple.
#[derive(Clone)]
pub struct PgcEpisode {
    pub ep_id: u64,
    pub title: String,
    pub long_title: String,
    pub duration_ms: Option<u64>,
    pub badge: String,
    pub status: Option<u64>,
    pub cover: String,
    media: Option<EpisodeMedia>,
}

#[derive(Debug, Clone)]
struct EpisodeMedia {
    aid: u64,
    bvid: Option<String>,
    cid: u64,
}

impl PgcEpisode {
    pub fn is_playable(&self) -> bool {
        self.media.is_some()
    }

    pub fn duration_s(&self) -> Option<f64> {
        self.duration_ms.map(|ms| ms as f64 / 1000.0)
    }
}

impl fmt::Debug for PgcEpisode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Metadata strings can contain links too; expose identities/counts only.
        f.debug_struct("PgcEpisode")
            .field("ep_id", &self.ep_id)
            .field("duration_ms", &self.duration_ms)
            .field("status", &self.status)
            .field("playable", &self.is_playable())
            .finish()
    }
}

/// Additional episodes (PV, OP/ED, extras), never used as a default main episode.
#[derive(Clone)]
pub struct PgcSection {
    pub id: Option<u64>,
    pub title: String,
    pub episodes: Vec<PgcEpisode>,
}

impl fmt::Debug for PgcSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcSection")
            .field("id", &self.id)
            .field("episodes", &self.episodes)
            .finish()
    }
}

#[derive(Clone)]
pub struct PgcSeason {
    pub season_id: u64,
    pub media_id: u64,
    pub season_type: u64,
    pub title: String,
    pub evaluate: String,
    pub cover: String,
    pub episodes: Vec<PgcEpisode>,
    pub sections: Vec<PgcSection>,
    pub user_progress: Option<PgcSeasonProgress>,
    pub up_info: Option<PgcUpInfo>,
    pub stat: Option<PgcSeasonStat>,
}

impl fmt::Debug for PgcSeason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcSeason")
            .field("season_id", &self.season_id)
            .field("media_id", &self.media_id)
            .field("season_type", &self.season_type)
            .field("episodes", &self.episodes)
            .field("sections", &self.sections)
            .field("user_progress", &self.user_progress)
            .field("up_info", &self.up_info)
            .field("stat", &self.stat)
            .finish()
    }
}

/// Constructed only from a validated member of a PGC season.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgcMediaTarget {
    season_id: u64,
    season_type: u64,
    ep_id: u64,
    aid: u64,
    bvid: Option<String>,
    cid: u64,
}

impl PgcMediaTarget {
    pub fn season_id(&self) -> u64 {
        self.season_id
    }
    pub fn season_type(&self) -> u64 {
        self.season_type
    }
    pub fn ep_id(&self) -> u64 {
        self.ep_id
    }
    pub fn aid(&self) -> u64 {
        self.aid
    }
    pub fn bvid(&self) -> Option<&str> {
        self.bvid.as_deref()
    }
    pub fn cid(&self) -> u64 {
        self.cid
    }
}

impl PgcSeason {
    pub fn episode(&self, ep_id: u64) -> Option<&PgcEpisode> {
        self.episodes
            .iter()
            .chain(self.sections.iter().flat_map(|s| &s.episodes))
            .find(|ep| ep.ep_id == ep_id)
    }

    pub fn first_main_episode(&self) -> Option<&PgcEpisode> {
        self.episodes.first()
    }

    /// Missing media is a failure for this episode, not permission to skip it.
    pub fn media_target(&self, ep_id: u64) -> Result<PgcMediaTarget> {
        let ep = self
            .episode(ep_id)
            .ok_or_else(|| Error::decode(OP, ".result.episodes.ep_id"))?;
        let media = ep.media.as_ref().ok_or(Error::Unsupported {
            op: "pgc_media_target",
        })?;
        if self.season_id == 0 || self.season_type == 0 {
            return Err(Error::decode(OP, ".result.season_id"));
        }
        Ok(PgcMediaTarget {
            season_id: self.season_id,
            season_type: self.season_type,
            ep_id: ep.ep_id,
            aid: media.aid,
            bvid: media.bvid.clone(),
            cid: media.cid,
        })
    }
}

impl Client {
    pub async fn pgc_season(&self, id: PgcId) -> Result<PgcSeason> {
        let (key, number) = match id {
            PgcId::Season(id) => ("season_id", id),
            PgcId::Episode(id) => ("ep_id", id),
        };
        if number == 0 {
            return Err(Error::decode(OP, ".request.id"));
        }
        let url = format!("{}/pgc/view/web/season", self.config().api_base);
        let value: Value = self
            .get_json_result(OP, &url, &[(key, number.to_string())])
            .await?;
        decode_season(id, &value)
    }
}

fn decode_season(id: PgcId, value: &Value) -> Result<PgcSeason> {
    object(value, OP, ".result")?;
    let season_id = positive(&value["season_id"], OP, ".result.season_id")?;
    if matches!(id, PgcId::Season(wanted) if wanted != season_id) {
        return Err(Error::decode(OP, ".result.season_id"));
    }
    let media_id = positive(&value["media_id"], OP, ".result.media_id")?;
    let season_type = positive(&value["type"], OP, ".result.type")?;
    let episodes = decode_episodes(value.get("episodes"), ".result.episodes")?;
    let mut sections = Vec::new();
    for (i, section) in array(value.get("section"), OP, ".result.section")?
        .iter()
        .enumerate()
    {
        let path = format!(".result.section[{i}]");
        object(section, OP, &path)?;
        sections.push(PgcSection {
            id: optional_number(section.get("id"), OP, &format!("{path}.id"))?,
            title: text(section.get("title")),
            episodes: decode_episodes(section.get("episodes"), &format!("{path}.episodes"))?,
        });
    }
    let user_status = value.get("user_status");
    let user_progress = decode_user_progress(user_status)?;
    let up_info = decode_up_info(value.get("up_info"));
    let stat = decode_season_stat(value.get("stat"));
    let season = PgcSeason {
        season_id,
        media_id,
        season_type,
        title: text(value.get("title")),
        evaluate: text(value.get("evaluate")),
        cover: https_cover(&text(value.get("cover"))),
        episodes,
        sections,
        user_progress,
        up_info,
        stat,
    };
    if matches!(id, PgcId::Episode(wanted) if season.episode(wanted).is_none()) {
        return Err(Error::decode(OP, ".result.episodes.ep_id"));
    }
    Ok(season)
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

fn decode_user_progress(value: Option<&Value>) -> Result<Option<PgcSeasonProgress>> {
    let Some(user_status) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    object(user_status, OP, ".result.user_status")?;
    let Some(progress) = user_status.get("progress").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    object(progress, OP, ".result.user_status.progress")?;
    let Some(last_ep_id) = optional_number(
        progress.get("last_ep_id"),
        OP,
        ".result.user_status.progress.last_ep_id",
    )?
    .filter(|id| *id > 0) else {
        return Ok(None);
    };
    let last_time_s = optional_i64(
        progress.get("last_time"),
        OP,
        ".result.user_status.progress.last_time",
    )?
    .unwrap_or(0);
    Ok(Some(PgcSeasonProgress {
        last_ep_id,
        last_time_s,
    }))
}

fn decode_up_info(value: Option<&Value>) -> Option<PgcUpInfo> {
    let obj = value.filter(|v| v.is_object())?;
    let mid = obj.get("mid").and_then(Value::as_i64).filter(|m| *m > 0)?;
    let name = obj
        .get("uname")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let avatar = https_cover(&text(obj.get("avatar")));
    Some(PgcUpInfo { mid, name, avatar })
}

fn decode_season_stat(value: Option<&Value>) -> Option<PgcSeasonStat> {
    let obj = value.filter(|v| v.is_object())?;
    let get = |k: &str| {
        obj.get(k)
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_i64().map(|i| i.max(0) as u64))
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .unwrap_or(0)
    };
    Some(PgcSeasonStat {
        views: get("views"),
        danmakus: get("danmakus"),
        likes: get("likes"),
        coins: get("coins"),
        favorite: get("favorite"),
        favorites: get("favorites"),
        reply: get("reply"),
        share: get("share"),
    })
}

fn decode_episodes(value: Option<&Value>, path: &str) -> Result<Vec<PgcEpisode>> {
    array(value, OP, path)?
        .iter()
        .enumerate()
        .map(|(i, ep)| {
            let path = format!("{path}[{i}]");
            object(ep, OP, &path)?;
            let primary = optional_number(ep.get("ep_id"), OP, &format!("{path}.ep_id"))?;
            let alias = optional_number(ep.get("id"), OP, &format!("{path}.id"))?;
            if primary.is_some() && alias.is_some() && primary != alias {
                return Err(Error::decode(OP, format!("{path}.ep_id")));
            }
            let ep_id = primary
                .or(alias)
                .filter(|id| *id > 0)
                .ok_or_else(|| Error::decode(OP, format!("{path}.ep_id")))?;
            let aid =
                optional_number(ep.get("aid"), OP, &format!("{path}.aid"))?.filter(|n| *n > 0);
            let cid =
                optional_number(ep.get("cid"), OP, &format!("{path}.cid"))?.filter(|n| *n > 0);
            let bvid = match ep.get("bvid") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.is_empty() => None,
                Some(Value::String(s)) if s.len() == 12 && exact_bvid(s).is_some() => {
                    Some(s.clone())
                }
                _ => return Err(Error::decode(OP, format!("{path}.bvid"))),
            };
            let media = aid
                .zip(cid)
                .map(|(aid, cid)| EpisodeMedia { aid, bvid, cid });
            Ok(PgcEpisode {
                ep_id,
                title: text(ep.get("title")),
                long_title: text(ep.get("long_title")),
                duration_ms: optional_number(ep.get("duration"), OP, &format!("{path}.duration"))?,
                badge: text(ep.get("badge")),
                status: optional_number(ep.get("status"), OP, &format!("{path}.status"))?,
                cover: https_cover(&text(ep.get("cover"))),
                media,
            })
        })
        .collect()
}
