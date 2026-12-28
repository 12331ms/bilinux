//! Typed media selection and bounded recovery, independent of page content.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bili_api::pgc::{
    Access, PgcEpisode, PgcId, PgcMedia, PgcMediaTarget, PgcPlayback, PgcRef, PgcSeason,
    PgcWatchProgress, SelectedMedia, select_pgc,
};
use bili_api::{Client, Codec, PlayUrl, Preference, Selection, SupportFormat, select};
use player::{MediaSegment, MediaSource, StreamSource};

pub(super) const PLAYURL_TTL: Duration = Duration::from_secs(7000);
pub(super) const RETRY_WINDOW: Duration = Duration::from_secs(10);
pub(super) const RETRY_MAX: usize = 3;
const REFERER: &str = "https://www.bilibili.com/";

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum PlaybackIdentity {
    Archive { bvid: String, cid: u64 },
    Pgc(PgcMediaTarget),
}

impl fmt::Debug for PlaybackIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Archive { cid, .. } => f.debug_struct("Archive").field("cid", cid).finish(),
            Self::Pgc(target) => target.fmt(f),
        }
    }
}

/// The complete response projection. Unknown access retains its reason but
/// has no selected media. Segment codecs/dimensions are deliberately unknown.
#[derive(Debug, Clone)]
pub(crate) struct PlaybackSelection {
    identity: PlaybackIdentity,
    media: Option<SelectedMedia>,
    pub(super) qns: Vec<u32>,
    pub(super) support_formats: Vec<SupportFormat>,
    pub(super) codecs: Option<Vec<Codec>>,
    access: Option<Access>,
    playable_duration_s: Option<f64>,
}

impl PlaybackSelection {
    /// Pure conversion, called only AFTER the archive's existing resume choice.
    pub(super) fn archive(
        identity: PlaybackIdentity,
        play: &PlayUrl,
        pref: &Preference,
    ) -> Result<Self> {
        let dash = play.dash.as_ref().context("playurl returned no dash")?;
        let mut qns: Vec<_> = dash.video.iter().map(|v| v.id).collect();
        qns.sort_unstable();
        qns.dedup();
        let codecs = dash_codecs(play);
        let selected = select(play, pref).context("no playable stream")?;
        Ok(Self {
            identity,
            media: Some(SelectedMedia::Dash(selected)),
            qns,
            support_formats: play.support_formats.clone(),
            codecs: Some(codecs),
            access: None,
            playable_duration_s: None,
        })
    }

    fn pgc(play: PgcPlayback, pref: &Preference) -> Self {
        let codecs = match &play.media {
            Some(PgcMedia::Dash(dash)) => Some(dash_codecs(dash)),
            _ => None,
        };
        Self {
            identity: PlaybackIdentity::Pgc(play.target.clone()),
            media: select_pgc(&play, pref),
            qns: play.available_qns(),
            support_formats: play.support_formats.clone(),
            codecs,
            access: Some(play.access),
            playable_duration_s: play.playable_duration_s(),
        }
    }

    pub(crate) fn dash(&self) -> Option<&Selection> {
        match &self.media {
            Some(SelectedMedia::Dash(selection)) => Some(selection),
            _ => None,
        }
    }

    pub(crate) fn qn(&self) -> Option<u32> {
        match &self.media {
            Some(SelectedMedia::Dash(s)) => Some(s.qn),
            Some(SelectedMedia::Segments(s)) => Some(s.qn),
            None => None,
        }
    }

    fn validate_start(&self, start: Option<f64>) -> Result<()> {
        if self.media.is_none() {
            return Err(match self.access {
                Some(access @ (Access::Unknown(_) | Access::Unsupported(_))) => {
                    PlaybackError::Access(access)
                }
                Some(Access::Full | Access::Preview) | None => PlaybackError::NoMedia,
            }
            .into());
        }
        if let PlaybackIdentity::Pgc(_) = self.identity {
            if !matches!(self.access, Some(Access::Full | Access::Preview)) {
                return Err(PlaybackError::NoMedia.into());
            }
            let pos = start.unwrap_or(0.0);
            if !pos.is_finite() || pos < 0.0 {
                return Err(PlaybackError::Start.into());
            }
            match self.playable_duration_s {
                Some(end) if !end.is_finite() || end <= 0.0 || pos >= end => {
                    return Err(PlaybackError::Start.into());
                }
                None if pos > 0.0 => return Err(PlaybackError::UnknownExtent.into()),
                _ => {}
            }
        }
        Ok(())
    }
}

fn dash_codecs(play: &PlayUrl) -> Vec<Codec> {
    let mut codecs: Vec<_> = play
        .dash
        .iter()
        .flat_map(|d| &d.video)
        .filter_map(|v| Codec::from_codecid(v.codecid))
        .collect();
    codecs.sort_by_key(|c| c.codecid());
    codecs.dedup();
    codecs
}

pub(crate) async fn fetch_playback(
    client: &Client,
    identity: &PlaybackIdentity,
    pref: &Preference,
) -> Result<PlaybackSelection> {
    match identity {
        PlaybackIdentity::Archive { bvid, cid } => {
            PlaybackSelection::archive(identity.clone(), &client.playurl(bvid, *cid).await?, pref)
        }
        PlaybackIdentity::Pgc(target) => Ok(PlaybackSelection::pgc(
            client
                .pgc_playurl(target, pref.max_qn.unwrap_or(127))
                .await?,
            pref,
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaybackError {
    Access(Access),
    NoMedia,
    Start,
    UnknownExtent,
    Identity,
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(access) => write!(f, "PGC access does not permit playback: {access:?}"),
            Self::NoMedia => f.write_str("no playable media"),
            Self::Start => f.write_str("start must be finite and within the playable range"),
            Self::UnknownExtent => f.write_str("nonzero start requires a verified playable range"),
            Self::Identity => f.write_str("playback response identity mismatch"),
        }
    }
}

impl std::error::Error for PlaybackError {}

/// Real PGC content plus the unique shared media session.
pub(crate) struct PreparedPgc {
    pub season: PgcSeason,
    pub current: PgcEpisode,
    pub session: PlaybackSession,
    pub start: Option<f64>,
    pub user_followed: Option<bool>,
}

pub(crate) struct PgcResumeOutcome {
    pub pos: Option<f64>,
}

pub(crate) struct PreparedPgcWithProgress {
    pub prepared: PreparedPgc,
    pub resume: Option<PgcResumeOutcome>,
    pub report: bool,
}

pub(crate) fn resume_pos_for_extent(last_ms: i64, playable_duration_s: Option<f64>) -> Option<f64> {
    let duration = playable_duration_s.filter(|d| d.is_finite() && *d > 30.0)?;
    if last_ms <= 0 {
        return None;
    }
    let pos = last_ms as f64 / 1000.0;
    (pos.is_finite() && pos >= 5.0 && pos < duration - 5.0).then_some(pos)
}

/// Clamp a local PGC tab-resume position against the current stream's verified
/// playable extent (full episode or preview cap). Out-of-range or unknown
/// extents fall back safely to `0.0` so switching back never fails validation.
pub(crate) fn clamp_pgc_local_start(pos: f64, playable_duration_s: Option<f64>) -> f64 {
    if !pos.is_finite() || pos <= 0.0 {
        return 0.0;
    }
    match playable_duration_s {
        Some(end) if end.is_finite() && end > 1.0 && pos < end - 1.0 => pos,
        _ => 0.0,
    }
}

fn pgc_resume_ms(
    access: Access,
    wp: Option<PgcWatchProgress>,
    fallback_ms: Option<i64>,
) -> Option<i64> {
    if let Some(wp) = wp
        && wp.current_ms != 0
    {
        return Some(wp.current_ms);
    }
    let zero_or_absent =
        wp.is_none_or(|w| w.current_ms == 0 && w.last_ep_id.is_none() && w.last_time_ms == 0);
    if access == Access::Preview && zero_or_absent {
        return fallback_ms;
    }
    wp.map(|w| w.current_ms)
}

#[cfg(test)]
pub(crate) async fn prepare_pgc(
    client: Client,
    intent: &PgcRef,
    pref: Preference,
) -> Result<PreparedPgc> {
    let season = client.pgc_season(intent.id).await?;
    let ep = match intent.id {
        PgcId::Episode(ep) => ep,
        PgcId::Season(_) => {
            season
                .first_main_episode()
                .context("PGC season has no main episode")?
                .ep_id
        }
    };
    let target = season.media_target(ep)?;
    let current = season
        .episode(ep)
        .context("PGC episode is not a member")?
        .clone();
    let selected = fetch_playback(&client, &PlaybackIdentity::Pgc(target), &pref).await?;
    selected.validate_start(intent.start)?;
    let session = PlaybackSession::new(client, selected, pref);
    Ok(PreparedPgc {
        season,
        current,
        session,
        start: intent.start.map(|s| if s == 0.0 { 0.0 } else { s }),
        user_followed: None,
    })
}

pub(crate) async fn prepare_pgc_with_progress(
    client: Client,
    intent: &PgcRef,
    pref: Preference,
    progress: bool,
) -> Result<PreparedPgcWithProgress> {
    let check_progress = progress && client.has_cookie("bili_jct");
    let (season, history_ok_and_unpaused) = if check_progress {
        let (season_res, paused_res) =
            tokio::join!(client.pgc_season(intent.id), client.history_paused());
        let season = season_res?;
        let ok = match paused_res {
            Ok(true) => {
                tracing::debug!("watch history paused; no PGC cloud resume or heartbeats");
                false
            }
            Ok(false) => true,
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    "PGC history pause state unknown; continuing without cloud resume or heartbeats"
                );
                false
            }
        };
        (season, ok)
    } else {
        (client.pgc_season(intent.id).await?, false)
    };

    let can_cloud_resume = history_ok_and_unpaused && intent.start.is_none();
    let qn = pref.max_qn.unwrap_or(127);

    let (ep_id, play, switched_episode, fallback_ms, play_user_followed) = match intent.id {
        PgcId::Episode(ep) => {
            let target = season.media_target(ep)?;
            let play = client.pgc_playurl(&target, qn).await?;
            let uf = play.user_followed;
            let fallback_ms = season
                .user_progress
                .filter(|u| u.last_ep_id == ep)
                .and_then(|u| u.last_time_s.checked_mul(1000));
            (ep, play, false, fallback_ms, uf)
        }
        PgcId::Season(_) => {
            let first_ep = season
                .first_main_episode()
                .context("PGC season has no main episode")?
                .ep_id;
            if can_cloud_resume {
                if let Some(up) = season.user_progress
                    && season
                        .episode(up.last_ep_id)
                        .is_some_and(PgcEpisode::is_playable)
                {
                    let target = season.media_target(up.last_ep_id)?;
                    let play = client.pgc_playurl(&target, qn).await?;
                    let uf = play.user_followed;
                    (
                        up.last_ep_id,
                        play,
                        up.last_ep_id != first_ep,
                        up.last_time_s.checked_mul(1000),
                        uf,
                    )
                } else {
                    let first_target = season.media_target(first_ep)?;
                    let first_play = client.pgc_playurl(&first_target, qn).await?;
                    let first_uf = first_play.user_followed;
                    if let Some(wp) = first_play.watch_progress
                        && let Some(other_ep) = wp.last_ep_id
                        && other_ep != first_ep
                        && season
                            .episode(other_ep)
                            .is_some_and(PgcEpisode::is_playable)
                    {
                        let other_target = season.media_target(other_ep)?;
                        let other_play = client.pgc_playurl(&other_target, qn).await?;
                        let uf = other_play.user_followed.or(first_uf);
                        (other_ep, other_play, true, Some(wp.last_time_ms), uf)
                    } else {
                        (first_ep, first_play, false, None, first_uf)
                    }
                }
            } else {
                let target = season.media_target(first_ep)?;
                let play = client.pgc_playurl(&target, qn).await?;
                let uf = play.user_followed;
                (first_ep, play, false, None, uf)
            }
        }
    };

    let (start, resume) = if intent.start.is_some() {
        (intent.start.map(|s| if s == 0.0 { 0.0 } else { s }), None)
    } else if can_cloud_resume {
        let pos = pgc_resume_ms(play.access, play.watch_progress, fallback_ms)
            .and_then(|ms| resume_pos_for_extent(ms, play.playable_duration_s()));
        let resume = (switched_episode || pos.is_some()).then_some(PgcResumeOutcome { pos });
        (pos, resume)
    } else {
        (None, None)
    };

    let selected = PlaybackSelection::pgc(play, &pref);
    selected.validate_start(start)?;
    let user_followed = match play_user_followed {
        Some(v) => Some(v),
        None if progress && client.has_cookie("bili_jct") && client.has_cookie("SESSDATA") => {
            match client.pgc_season_user_followed(season.season_id).await {
                Ok(v) => v,
                Err(e) => {
                    tracing::debug!(
                        season_id = season.season_id,
                        error = %e,
                        "PGC season user/status fallback failed"
                    );
                    None
                }
            }
        }
        None => None,
    };
    let current = season
        .episode(ep_id)
        .context("PGC episode is not a member")?
        .clone();
    let report = history_ok_and_unpaused
        && bili_api::HeartbeatTarget::is_supported_pgc_season_type(season.season_type);
    Ok(PreparedPgcWithProgress {
        prepared: PreparedPgc {
            season,
            current,
            session: PlaybackSession::new(client, selected, pref),
            start,
            user_followed,
        },
        resume,
        report,
    })
}

/// Prepare a PGC tab returning from a local snapshot: keeps the snapped
/// episode & position (clamped safely to the playable extent), skips cloud
/// resume override, and emits no `ResumeNote`.
pub(crate) async fn prepare_pgc_local_snapshot(
    client: Client,
    season_id: u64,
    ep_id: Option<u64>,
    start_pos: f64,
    pref: Preference,
    progress: bool,
) -> Result<PreparedPgcWithProgress> {
    let fetch_id = match ep_id.filter(|&e| e > 0) {
        Some(ep) => PgcId::Episode(ep),
        None => PgcId::Season(season_id),
    };
    let check_progress = progress && client.has_cookie("bili_jct");
    let (season, history_ok_and_unpaused) = if check_progress {
        let (season_res, paused_res) =
            tokio::join!(client.pgc_season(fetch_id), client.history_paused());
        let season = season_res?;
        let ok = match paused_res {
            Ok(true) => false,
            Ok(false) => true,
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    "PGC history pause state unknown; continuing without heartbeats"
                );
                false
            }
        };
        (season, ok)
    } else {
        (client.pgc_season(fetch_id).await?, false)
    };

    let resolved_ep = ep_id
        .filter(|&ep| season.episode(ep).is_some_and(PgcEpisode::is_playable))
        .or_else(|| season.first_main_episode().map(|e| e.ep_id))
        .context("PGC season has no playable episode")?;
    let target = season.media_target(resolved_ep)?;
    let qn = pref.max_qn.unwrap_or(127);
    let play = client.pgc_playurl(&target, qn).await?;
    let play_user_followed = play.user_followed;
    let safe_start = clamp_pgc_local_start(start_pos, play.playable_duration_s());
    let start = Some(safe_start);
    let selected = PlaybackSelection::pgc(play, &pref);
    selected.validate_start(start)?;
    let user_followed = match play_user_followed {
        Some(v) => Some(v),
        None if progress && client.has_cookie("bili_jct") && client.has_cookie("SESSDATA") => {
            match client.pgc_season_user_followed(season.season_id).await {
                Ok(v) => v,
                Err(e) => {
                    tracing::debug!(
                        season_id = season.season_id,
                        error = %e,
                        "PGC season user/status fallback failed"
                    );
                    None
                }
            }
        }
        None => None,
    };
    let current = season
        .episode(resolved_ep)
        .context("PGC episode is not a member")?
        .clone();
    let report = history_ok_and_unpaused
        && bili_api::HeartbeatTarget::is_supported_pgc_season_type(season.season_type);
    Ok(PreparedPgcWithProgress {
        prepared: PreparedPgc {
            season,
            current,
            session: PlaybackSession::new(client, selected, pref),
            start,
            user_followed,
        },
        resume: None,
        report,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestKind {
    Quality,
    Refresh,
}

/// The nonce belongs to one session instance, not merely one media identity.
/// A same-identity restream, duplicate response or intervening load rejects it.
#[derive(Clone)]
pub(crate) struct RequestTicket {
    owner: Arc<()>,
    generation: u64,
    entry: Option<i64>,
    pub(crate) identity: PlaybackIdentity,
    pub(crate) pref: Preference,
    kind: RequestKind,
}

impl fmt::Debug for RequestTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestTicket")
            .field("generation", &self.generation)
            .field("entry", &self.entry)
            .field("identity", &self.identity)
            .field("kind", &self.kind)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Commit {
    Applied,
    Unchanged,
    Stale,
    Blocked,
    Failed,
}

/// Blocks retain a typed failure and current response access, never old Full
/// authorization. No loadfile/FileLoaded success is implied by a commit.
struct BlockedPlayback {
    access: Option<Access>,
    error: anyhow::Error,
}

pub(crate) struct PlaybackSession {
    client: Client,
    identity: PlaybackIdentity,
    pref: Preference,
    selected: Option<PlaybackSelection>,
    blocked: Option<BlockedPlayback>,
    pub(super) playurl_at: Instant,
    pub(super) video_idx: usize,
    pub(super) audio_idx: usize,
    pub(super) retries: VecDeque<Instant>,
    current_entry: Option<i64>,
    refreshed_without_play: bool,
    owner: Arc<()>,
    generation: u64,
    pending: bool,
}

impl fmt::Debug for PlaybackSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlaybackSession")
            .field("identity", &self.identity)
            .field("selected", &self.selected)
            .field("blocked_access", &self.blocked.as_ref().map(|b| b.access))
            .field("blocked", &self.blocked.is_some())
            .field("generation", &self.generation)
            .finish()
    }
}

impl PlaybackSession {
    pub(super) fn new(client: Client, selected: PlaybackSelection, pref: Preference) -> Self {
        Self {
            client,
            identity: selected.identity.clone(),
            pref,
            selected: Some(selected),
            blocked: None,
            playurl_at: Instant::now(),
            video_idx: 0,
            audio_idx: 0,
            retries: VecDeque::new(),
            current_entry: None,
            refreshed_without_play: false,
            owner: Arc::new(()),
            generation: 0,
            pending: false,
        }
    }

    pub(crate) fn begin_request(&mut self, kind: RequestKind, pref: Preference) -> RequestTicket {
        match self.generation.checked_add(1) {
            Some(next) => self.generation = next,
            None => {
                self.owner = Arc::new(());
                self.generation = 0;
            }
        }
        self.pending = true;
        RequestTicket {
            owner: Arc::clone(&self.owner),
            generation: self.generation,
            entry: self.current_entry,
            identity: self.identity.clone(),
            pref,
            kind,
        }
    }

    pub(crate) fn accepts(&self, ticket: &RequestTicket) -> bool {
        self.pending
            && Arc::ptr_eq(&self.owner, &ticket.owner)
            && self.generation == ticket.generation
            && self.current_entry == ticket.entry
            && self.identity == ticket.identity
    }

    pub(crate) fn invalidate_requests(&mut self) {
        self.pending = false;
    }

    pub(crate) fn commit(
        &mut self,
        ticket: &RequestTicket,
        result: Result<PlaybackSelection>,
        start: Option<f64>,
    ) -> Commit {
        if !self.accepts(ticket) {
            return Commit::Stale;
        }
        self.pending = false;
        let mut response_access = None;
        let result = result.and_then(|selected| {
            if selected.identity != self.identity {
                return Err(PlaybackError::Identity.into());
            }
            response_access = selected.access;
            selected.validate_start(start)?;
            Ok(selected)
        });
        let selected = match result {
            Ok(selected) => selected,
            Err(error) => {
                // No new authorization was received on a transport failure.
                // Consume the ticket but keep the usable current selection.
                if matches!(
                    error.downcast_ref::<bili_api::Error>(),
                    Some(
                        bili_api::Error::Network { .. }
                            | bili_api::Error::Http { .. }
                            | bili_api::Error::Blocked { .. }
                            | bili_api::Error::RateLimited { .. }
                            | bili_api::Error::RiskVerification { .. }
                    )
                ) {
                    return Commit::Failed;
                }
                if matches!(self.identity, PlaybackIdentity::Pgc(_)) {
                    self.selected = None;
                    // The rejected result cannot retain an old load as current.
                    // Late EndFile errors must not overwrite this typed reason.
                    self.current_entry = None;
                    self.blocked = Some(BlockedPlayback {
                        access: response_access,
                        error,
                    });
                    return Commit::Blocked;
                }
                // Preserve the archive's existing failed-request behavior.
                return Commit::Failed;
            }
        };
        // Ordinary quality fallback to the currently playing qn/codec is a
        // no-op, including its preference/TTL/retry state. PGC MUST commit
        // even at equal qn/codec, since access and extent can have changed.
        if ticket.kind == RequestKind::Quality
            && matches!(self.identity, PlaybackIdentity::Archive { .. })
            && self
                .selected
                .as_ref()
                .and_then(PlaybackSelection::dash)
                .zip(selected.dash())
                .is_some_and(|(old, new)| old.qn == new.qn && old.codec == new.codec)
        {
            return Commit::Unchanged;
        }
        self.replace_selection(selected, ticket.kind, ticket.pref.clone());
        Commit::Applied
    }

    pub(super) fn replace_selection(
        &mut self,
        selected: PlaybackSelection,
        kind: RequestKind,
        pref: Preference,
    ) {
        self.invalidate_requests();
        self.selected = Some(selected);
        self.blocked = None;
        self.playurl_at = Instant::now();
        self.video_idx = 0;
        self.audio_idx = 0;
        match kind {
            RequestKind::Refresh => self.refreshed_without_play = true,
            RequestKind::Quality => {
                self.pref = pref;
                self.retries.clear();
                self.refreshed_without_play = false;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn selection(&self) -> &PlaybackSelection {
        self.selected
            .as_ref()
            .expect("archive facade always has a selection")
    }

    pub(crate) fn blocked_error(&self) -> Option<&anyhow::Error> {
        self.blocked.as_ref().map(|b| &b.error)
    }

    pub(super) fn selected(&self) -> Option<&PlaybackSelection> {
        self.selected.as_ref()
    }

    pub(crate) fn playable_duration_s(&self) -> Option<f64> {
        self.selected.as_ref().and_then(|s| s.playable_duration_s)
    }

    pub(crate) fn pgc_target(&self) -> Option<&PgcMediaTarget> {
        match &self.identity {
            PlaybackIdentity::Pgc(target) => Some(target),
            PlaybackIdentity::Archive { .. } => None,
        }
    }

    pub(super) fn access(&self) -> Option<Access> {
        self.selected
            .as_ref()
            .and_then(|s| s.access)
            .or_else(|| self.blocked.as_ref().and_then(|b| b.access))
    }

    /// A synchronous load failure cannot leave the previous entry current.
    pub(super) fn fail_load(&mut self, error: anyhow::Error) {
        let access = self.access();
        self.selected = None;
        self.blocked = Some(BlockedPlayback { access, error });
        self.current_entry = None;
        self.invalidate_requests();
    }

    pub(super) fn client(&self) -> Client {
        self.client.clone()
    }

    pub(super) fn identity(&self) -> &PlaybackIdentity {
        &self.identity
    }

    pub(super) fn pref(&self) -> Preference {
        self.pref.clone()
    }

    pub(super) fn source(&self, title: &str, start: Option<f64>) -> Result<PlaybackSource> {
        let selected = self.selected.as_ref().ok_or(PlaybackError::NoMedia)?;
        selected.validate_start(start)?;
        match selected.media.as_ref().ok_or(PlaybackError::NoMedia)? {
            SelectedMedia::Dash(dash) => Ok(PlaybackSource::Dash(StreamSource {
                video_url: dash
                    .video
                    .get(self.video_idx)
                    .context("no video candidate")?
                    .clone(),
                audio_url: dash.audio.get(self.audio_idx).cloned(),
                title: title.to_owned(),
                start,
                user_agent: bili_api::DESKTOP_USER_AGENT.to_owned(),
                referrer: REFERER.to_owned(),
                extra_opts: None,
            })),
            SelectedMedia::Segments(segments) => {
                let segments = segments
                    .segments
                    .iter()
                    .map(|segment| {
                        MediaSegment::new(
                            segment.current_url().context("no segment candidate")?,
                            segment.length_s(),
                        )
                        .map_err(anyhow::Error::from)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let source = MediaSource {
                    segments,
                    title: title.to_owned(),
                    start,
                    user_agent: bili_api::DESKTOP_USER_AGENT.to_owned(),
                    referrer: REFERER.to_owned(),
                    extra_opts: None,
                };
                let end = source.duration_s()?;
                if start.is_some_and(|p| !p.is_finite() || p < 0.0 || p >= end) {
                    return Err(PlaybackError::Start.into());
                }
                Ok(PlaybackSource::Segments(source))
            }
        }
    }

    pub(super) fn note_load(&mut self, entry: i64) {
        self.current_entry = Some(entry);
        self.invalidate_requests();
    }

    pub(super) fn is_current_entry(&self, entry: i64) -> bool {
        self.current_entry == Some(entry)
    }

    pub(super) fn loaded_is_current(&self, event_entry: Option<i64>) -> bool {
        self.selected.is_some() && event_entry.is_some() && self.current_entry == event_entry
    }

    pub(super) fn mark_playing(&mut self) {
        self.refreshed_without_play = false;
    }

    pub(super) fn bump_after_error(&mut self) -> Retry {
        // A new current-entry failure supersedes any in-flight selection,
        // including when the retry budget now gives up rather than loads.
        self.invalidate_requests();
        let now = Instant::now();
        self.retries
            .retain(|t| now.duration_since(*t) < RETRY_WINDOW);
        if self.retries.len() >= RETRY_MAX {
            return Retry::GiveUp("playback failed (too many retries)");
        }
        self.retries.push_back(now);
        let Some(selected) = &mut self.selected else {
            return Retry::GiveUp("playback failed");
        };
        if self.playurl_at.elapsed() < PLAYURL_TTL {
            match selected.media.as_mut() {
                Some(SelectedMedia::Dash(dash)) => {
                    let video_done = self.video_idx + 1 >= dash.video.len();
                    let audio_done =
                        dash.audio.is_empty() || self.audio_idx + 1 >= dash.audio.len();
                    if !video_done {
                        self.video_idx += 1;
                        return Retry::NextUrl;
                    }
                    if !audio_done {
                        self.audio_idx += 1;
                        self.video_idx = 0;
                        return Retry::NextUrl;
                    }
                }
                Some(SelectedMedia::Segments(segments)) => {
                    if segments.advance_candidates() {
                        return Retry::NextUrl;
                    }
                }
                _ => {}
            }
        }
        if self.refreshed_without_play {
            Retry::GiveUp("playback failed")
        } else {
            Retry::NeedRefresh
        }
    }
}

pub(crate) enum PlaybackSource {
    Dash(StreamSource),
    Segments(MediaSource),
}

impl fmt::Debug for PlaybackSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // StreamSource's legacy Debug shows its title/header strings; do not
        // expose them through the new shared boundary.
        match self {
            Self::Dash(source) => f
                .debug_struct("DashSource")
                .field("start", &source.start)
                .finish(),
            Self::Segments(source) => source.fmt(f),
        }
    }
}

pub enum Retry {
    NextUrl,
    NeedRefresh,
    GiveUp(&'static str),
}

#[cfg(test)]
pub(super) fn test_archive_selection(
    identity: PlaybackIdentity,
    selection: Selection,
) -> PlaybackSelection {
    PlaybackSelection {
        identity,
        qns: vec![selection.qn],
        support_formats: Vec::new(),
        codecs: Some(vec![selection.codec]),
        media: Some(SelectedMedia::Dash(selection)),
        access: None,
        playable_duration_s: None,
    }
}

#[cfg(test)]
pub(crate) mod tests;
