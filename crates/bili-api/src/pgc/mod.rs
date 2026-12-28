//! PGC identities, metadata and v2 media decoding; no player or account state.

mod decode;
mod discover;
mod follow;
mod interact;
mod metadata;
mod playback;
mod related;
mod select;
mod subtitles;

pub(crate) use decode::positive_id;
pub use discover::{
    BANGUMI_CATEGORIES, CINEMA_CATEGORIES, PGC_INDEX_PS, PgcCardItem, PgcCategory, PgcChannel,
    PgcIndexOrder, PgcIndexPage, PgcRecommendPage,
};
pub use follow::{PGC_FOLLOW_PRIVATE_CODE, PGC_FOLLOW_PS, PgcFollowItem, PgcFollowPage};
pub use interact::{PgcEpisodeCommunity, PgcEpisodeStat, PgcEpisodeWebInfo};
pub use metadata::{
    PgcEpisode, PgcMediaTarget, PgcSeason, PgcSeasonProgress, PgcSeasonStat, PgcSection, PgcUpInfo,
};
pub use playback::{
    Access, PgcMedia, PgcPlayback, PgcSegment, PgcWatchProgress, UnknownAccess, UnsupportedMedia,
};
pub use related::PgcRelatedItem;
pub use select::{SegmentChoice, SegmentSelection, SelectedMedia, select_pgc};
pub use subtitles::{PgcPlayerInfo, PgcSubtitles};

/// PGC read errors cannot echo untrusted display text or signed addresses.
/// Keep the shared transport's error kind/code/retry behavior unchanged.
fn read_error(error: crate::Error) -> crate::Error {
    match error {
        crate::Error::Api { op, code, .. } => crate::Error::Api {
            op,
            code,
            message: "request rejected".into(),
        },
        other => other,
    }
}

/// Season and episode ids are separate from archive aid/cid identities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgcId {
    Season(u64),
    Episode(u64),
}

/// Explicit opening intent. `Some(0.0)` is an explicit start, not a default.
#[derive(Debug, Clone, PartialEq)]
pub struct PgcRef {
    pub id: PgcId,
    pub start: Option<f64>,
}

#[cfg(test)]
mod tests;
