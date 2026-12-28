//! Real detail content, separate from the identity used to fetch media.

use bili_api::VideoInfo;
use bili_api::pgc::{PgcEpisode, PgcSeason};

use super::OwnerRef;

#[derive(Clone)]
pub enum VodContent {
    Archive(VideoInfo),
    Pgc {
        season: PgcSeason,
        current: PgcEpisode,
    },
}

impl VodContent {
    /// The genuine current episode member, never a fabricated archive.
    pub fn pgc_target(&self) -> Option<bili_api::pgc::PgcMediaTarget> {
        match self {
            Self::Pgc { season, current } => season.media_target(current.ep_id).ok(),
            Self::Archive(_) => None,
        }
    }

    pub fn archive(&self) -> Option<&VideoInfo> {
        match self {
            Self::Archive(info) => Some(info),
            Self::Pgc { .. } => None,
        }
    }

    pub fn is_pgc(&self) -> bool {
        matches!(self, Self::Pgc { .. })
    }

    pub fn owner(&self) -> Option<OwnerRef> {
        match self {
            Self::Archive(info) => Some(OwnerRef {
                mid: info.owner_mid,
                name: info.owner_name.clone(),
                face: info.owner_face.clone(),
            }),
            Self::Pgc { season, .. } => season.up_info.as_ref().map(|up| OwnerRef {
                mid: up.mid,
                name: up.name.clone(),
                face: up.avatar.clone(),
            }),
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Archive(info) => info.title.clone(),
            Self::Pgc { season, current } => {
                format!("{} · {}", season.title, episode_title(current))
            }
        }
    }

    /// Archive dimensions retain the original part/fallback rule. PGC
    /// dimensions come only from an actual selected DASH representation.
    pub fn dimensions(&self, cid: u64, media_size: Option<(u32, u32)>) -> Option<(u32, u32)> {
        match self {
            Self::Archive(info) => info
                .pages
                .iter()
                .find(|p| p.cid == cid)
                .or_else(|| info.pages.first())
                .map(|p| (p.width, p.height)),
            Self::Pgc { .. } => media_size,
        }
    }
}

pub fn episode_title(ep: &PgcEpisode) -> String {
    match (ep.title.is_empty(), ep.long_title.is_empty()) {
        (false, false) => format!("{} {}", ep.title, ep.long_title),
        (false, true) => ep.title.clone(),
        (true, false) => ep.long_title.clone(),
        (true, true) => format!("ep{}", ep.ep_id),
    }
}
