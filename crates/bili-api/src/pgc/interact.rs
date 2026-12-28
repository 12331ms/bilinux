//! PGC episode-level interactions (state read, coin limit, one-tap triple,
//! and favourite folders / deal). None of these endpoints are WBI-signed, and
//! write endpoints read `bili_jct` from the cookie jar and are never retried.

use serde::Deserialize;
use serde_json::Value;

use super::decode::positive;
use crate::client::Client;
use crate::error::{Error, Result};
use crate::interact::{FavFolderState, TripleResult};
use crate::mine::fav_from_value;

/// Favourite `type` for PGC (`ogv/video2` live web contract).
const FAV_TYPE_PGC: u32 = 42;

/// Per-episode statistics from `GET /pgc/season/episode/web/info`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PgcEpisodeStat {
    pub view: u64,
    pub dm: u64,
    pub like: u64,
    pub coin: u64,
    pub favorite: u64,
    pub reply: u64,
    pub share: u64,
}

/// Logged-in user's state on one PGC episode (`user_community`).
/// Missing `is_original` conservatively defaults to `false` (1 coin limit).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PgcEpisodeCommunity {
    pub like: bool,
    pub coin: u32,
    pub favorite: bool,
    pub is_original: bool,
}

impl PgcEpisodeCommunity {
    /// Original PGC (`is_original == 1`) allows 2 coins; non-original or
    /// missing allows 1 coin. Server `34005` remains the backstop.
    pub fn coin_limit(&self) -> u32 {
        if self.is_original { 2 } else { 1 }
    }
}

/// Episode-level stats and user interaction state from
/// `GET /pgc/season/episode/web/info`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PgcEpisodeWebInfo {
    pub ep_id: u64,
    pub stat: PgcEpisodeStat,
    pub community: PgcEpisodeCommunity,
}

#[derive(Deserialize, Default)]
struct ListAllRaw {
    #[serde(default)]
    list: Option<Vec<Value>>,
}

impl Client {
    /// `GET /pgc/season/episode/web/info?ep_id=` (unsigned, `data` envelope).
    /// Callers must gate on login state: Bilibili also returns `code=0` with
    /// zeroed `user_community` when logged out.
    pub async fn pgc_episode_web_info(&self, ep_id: u64) -> Result<PgcEpisodeWebInfo> {
        const OP: &str = "pgc_episode_web_info";
        if ep_id == 0 {
            return Err(Error::decode(OP, ".request.ep_id"));
        }
        let url = format!("{}/pgc/season/episode/web/info", self.config().api_base);
        let data: Value = self
            .get_json(&url, &[("ep_id", ep_id.to_string())])
            .await
            .map_err(super::read_error)?;
        if !data.is_object() {
            return Err(Error::decode(OP, ".data"));
        }
        if positive(&data["episode_id"], OP, ".data.episode_id")? != ep_id {
            return Err(Error::decode(OP, ".data.episode_id"));
        }
        let stat = decode_episode_stat(data.get("stat"));
        let community = decode_episode_community(data.get("user_community"));
        tracing::debug!(
            target: "bili_api",
            op = OP,
            ep_id,
            like = community.like,
            coin = community.coin,
            favorite = community.favorite,
            is_original = community.is_original,
            "ok"
        );
        Ok(PgcEpisodeWebInfo {
            ep_id,
            stat,
            community,
        })
    }

    /// `POST /pgc/season/episode/like/triple` (unsigned, `is_follow=0`).
    /// Sends main-site `Origin` and `bangumi/play/ep{ep_id}` `Referer`.
    pub async fn pgc_like_triple(&self, ep_id: u64) -> Result<TripleResult> {
        const OP: &str = "pgc_like_triple";
        if ep_id == 0 {
            return Err(Error::decode(OP, ".request.ep_id"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/pgc/season/episode/like/triple", self.config().api_base);
        let referer = format!("https://www.bilibili.com/bangumi/play/ep{ep_id}");
        let form = [
            ("ep_id", ep_id.to_string()),
            ("is_follow", "0".to_owned()),
            ("csrf", csrf),
        ];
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
            fav: field("favorite"),
            multiply: data.get("coin_number").map(value_u32).unwrap_or(0),
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            ep_id,
            like = result.like,
            coin = result.coin,
            fav = result.fav,
            multiply = result.multiply,
            "ok"
        );
        Ok(result)
    }

    /// Created favourite folders with membership (`fav_state == 1`) for a
    /// PGC episode's `aid` (`type=42`, `rid=aid`). Requires `SESSDATA` and
    /// positive `DedeUserID`, otherwise [`Error::NotLoggedIn`] without a request.
    pub async fn pgc_fav_folders_for(&self, aid: u64) -> Result<Vec<FavFolderState>> {
        const OP: &str = "pgc_fav_folders_for";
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
            ("type", FAV_TYPE_PGC.to_string()),
            ("rid", aid.to_string()),
        ];
        let data: Option<ListAllRaw> = self
            .get_json(&url, &params)
            .await
            .map_err(super::read_error)?;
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

    /// Add `aid` to `add` folders and remove it from `del` folders via
    /// `POST /x/v3/fav/resource/deal` (`type=42`, `rid=aid`, `platform=web`).
    /// Both empty is `Ok` without a request; folder id `<= 0` or `aid == 0`
    /// is [`Error::Decode`] without a request.
    pub async fn pgc_fav_deal(&self, aid: u64, add: &[i64], del: &[i64]) -> Result<()> {
        const OP: &str = "pgc_fav_deal";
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
        let url = format!("{}/x/v3/fav/resource/deal", self.config().api_base);
        let form = [
            ("rid", aid.to_string()),
            ("type", FAV_TYPE_PGC.to_string()),
            ("add_media_ids", join_ids(add)),
            ("del_media_ids", join_ids(del)),
            ("platform", "web".to_owned()),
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
}

fn decode_episode_stat(value: Option<&Value>) -> PgcEpisodeStat {
    let Some(obj) = value.filter(|v| v.is_object()) else {
        return PgcEpisodeStat::default();
    };
    let get = |k: &str| obj.get(k).map(value_u64).unwrap_or(0);
    PgcEpisodeStat {
        view: get("view"),
        dm: get("dm"),
        like: get("like"),
        coin: get("coin"),
        favorite: get("favorite"),
        reply: get("reply"),
        share: get("share"),
    }
}

fn decode_episode_community(value: Option<&Value>) -> PgcEpisodeCommunity {
    let Some(obj) = value.filter(|v| v.is_object()) else {
        return PgcEpisodeCommunity::default();
    };
    PgcEpisodeCommunity {
        like: obj.get("like").is_some_and(value_bool),
        coin: obj.get("coin_number").map(value_u32).unwrap_or(0),
        favorite: obj.get("favorite").is_some_and(value_bool),
        is_original: obj.get("is_original").is_some_and(value_bool),
    }
}

fn join_ids(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

fn value_bool(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => matches!(s.trim(), "1" | "true"),
        _ => false,
    }
}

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

fn value_u64(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().map(|i| i.max(0) as u64))
            .unwrap_or(0),
        Value::String(s) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}
