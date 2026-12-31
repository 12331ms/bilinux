//! Fetch playurl, pick a stream, and retry the next CDN URL on error.

use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bili_api::{
    Client, ClientConfig, Codec, DmElem, ParsedInput, Preference, Resolved, Selection,
    SessionStore, VideoId, VideoInfo, VideoPage, VideoRef, parse_input,
};
use player::StreamSource;

mod content;
pub(crate) mod playback;
pub use content::{VodContent, episode_title};
pub use playback::Retry;
use playback::{
    Commit, PlaybackIdentity, PlaybackSelection, PlaybackSession, PlaybackSource, RequestKind,
    RequestTicket,
};

/// Longest an in-app open waits for the shell's startup session restore
/// (a locked keyring can prompt the user); after that it opens with
/// whatever session the shared client has.
const SESSION_WAIT: Duration = Duration::from_secs(10);

/// Becomes `true` once the app shell's startup `account::bootstrap` has
/// settled (success or failure), so in-app opens on the shared client do
/// not race the keyring restore and fetch a logged-out playurl.
static SHELL_SESSION: LazyLock<tokio::sync::watch::Sender<bool>> =
    LazyLock::new(|| tokio::sync::watch::Sender::new(false));

/// Called by the app shell when its startup session restore has finished.
pub fn shell_session_settled() {
    SHELL_SESSION.send_replace(true);
}

#[derive(Debug, Clone)]
pub struct VodRequest {
    pub input: String,
    pub qn: Option<u32>,
    pub codec: Option<Codec>,
    pub page: Option<u32>,
    /// Resume from and report watch progress (in-app opens). CLI and
    /// self-test opens pass `false`: they always start at 0 and never write
    /// the watch history.
    pub progress: bool,
}

impl VodRequest {
    /// An in-app open (list pages, search, articles): progress on, quality
    /// and codec from the saved playback settings. Main thread only (the
    /// settings live in a main-thread `thread_local`); CLI and self-test
    /// opens build their request themselves and never read the settings.
    pub fn in_app(input: impl Into<String>) -> Self {
        let s = crate::playback_mode::settings();
        Self {
            input: input.into(),
            qn: s.quality.max_qn(),
            codec: s.codec.codec(),
            page: None,
            progress: true,
        }
    }
}

/// Stream preference from the saved playback settings, for in-page
/// switches of an in-app detail page. Main thread only.
pub fn saved_preference() -> Preference {
    crate::playback_mode::settings().preference()
}

/// How an open may resume from the user's last watch position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// Progress disabled, or the link carries `?t=`.
    Off,
    /// The user picked the part: resume only if it is the last-watched one.
    SameCid,
    /// Only the archive was given: open the last-watched part (always, when
    /// it is another part of this archive) and resume within it.
    AnyPart,
}

/// Watch-progress handling for one open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressMode {
    /// Report heartbeats (when logged in and history is not paused).
    pub enabled: bool,
    pub resume: Resume,
}

impl ProgressMode {
    /// Mode for an in-page switch; `picked_part` when the user chose the
    /// part or episode (part row, season episode).
    pub fn switch(enabled: bool, picked_part: bool) -> Self {
        let resume = match (enabled, picked_part) {
            (false, _) => Resume::Off,
            (true, true) => Resume::SameCid,
            (true, false) => Resume::AnyPart,
        };
        Self { enabled, resume }
    }
}

/// Target label for a resumed open toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeTarget {
    None,
    ArchivePart(u32),
    PgcEpisode(String),
}

/// Playback resumed from the last watch position (shown as a toast).
#[derive(Debug, Clone, PartialEq)]
pub struct ResumeNote {
    pub target: ResumeTarget,
    /// Resumed position; `None` when the last-watched part/episode was
    /// opened from its start.
    pub pos: Option<f64>,
}

/// Video owner shown in the player's top bar; opens their upload list.
#[derive(Debug, Clone)]
pub struct OwnerRef {
    pub mid: i64,
    pub name: String,
    /// `https` avatar URL; may be empty (the avatar falls back to the
    /// name initial).
    pub face: String,
}

pub struct PreparedVod {
    pub session: VodSession,
    pub quality_line: String,
    pub pages: usize,
    pub qns: Vec<u32>,
    pub codecs: Option<Vec<Codec>>,
    pub owner: Option<OwnerRef>,
    pub content: VodContent,
    /// The start position's danmaku segment, requested before playurl;
    /// `None` when danmaku are off or the caller asked for no early fetch.
    pub dm_first: Option<DmFirst>,
    /// Set when playback starts from the last watch position.
    pub resume: Option<ResumeNote>,
    /// Send watch-progress heartbeats: logged in, progress enabled and the
    /// watch history not paused.
    pub report: bool,
    /// In-app settings/menus are enabled; independent of reporting capability.
    pub progress: bool,
    /// The opened part's CC / AI subtitle tracks (player/v2, logged-in
    /// progress opens only; empty otherwise or on failure).
    pub subtitles: Vec<bili_api::SubtitleTrack>,
    /// The opened part's video chapters (`view_points` from player/v2 for
    /// archives on in-app opens; PGC fills them after its 4-param read).
    pub chapters: Vec<bili_api::VideoChapter>,
    /// Where the viewer's danmaku rights come from: the open's player/v2
    /// (progress opens), deferred to the sender (logged in, progress off:
    /// the open does not wait for player/v2), or logged out.
    pub dm_rights: crate::danmaku_send::RightsSource,
    /// Decoded PGC follow state for the current logged-in account (from
    /// `v2/playurl` or `season/user/status` fallback), never from `/pgc/view/web/season`.
    pub pgc_user_followed: Option<bool>,
    /// 「播放全部」 queue this open starts (item 0); set by the list page
    /// after prepare, taken by the shell into `DetailOpen::queue`. `None`
    /// for every other open.
    pub queue: Option<crate::play_queue::PlayQueue>,
}

/// An in-flight `dm_segment` request for the segment playback starts in,
/// handed to the player page's danmaku layer. Dropping it unadopted (open
/// rejected, page gone, cid changed) aborts the request.
pub struct DmFirst {
    pub cid: u64,
    pub index: u32,
    handle: Option<tokio::task::JoinHandle<bili_api::Result<Vec<DmElem>>>>,
}

impl DmFirst {
    /// The request's handle; the caller now owns (and may abort) it.
    pub fn into_handle(mut self) -> tokio::task::JoinHandle<bili_api::Result<Vec<DmElem>>> {
        self.handle.take().expect("DmFirst handle taken once")
    }
}

impl Drop for DmFirst {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Page adapter. All media candidates, tickets and retry budgets live only
/// in PlaybackSession; content never becomes an archive-shaped placeholder.
pub struct VodSession {
    core: PlaybackSession,
    archive_aid: Option<u64>,
    pub last_pos: f64,
    title: String,
    logged_in: bool,
    state: LoadState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadState {
    Prepared,
    LoadSent,
    Loaded,
    Failed,
}

impl VodSession {
    pub fn qn(&self) -> Option<u32> {
        self.core.selected().and_then(PlaybackSelection::qn)
    }

    pub fn codec(&self) -> Option<Codec> {
        self.core
            .selected()
            .and_then(PlaybackSelection::dash)
            .map(|s| s.codec)
    }

    pub fn dimensions(&self) -> Option<(u32, u32)> {
        self.core
            .selected()
            .and_then(PlaybackSelection::dash)
            .map(|s| (s.width, s.height))
    }

    pub fn qns(&self) -> &[u32] {
        self.core.selected().map_or(&[], |s| s.qns.as_slice())
    }

    pub fn support_formats(&self) -> &[bili_api::SupportFormat] {
        self.core
            .selected()
            .map_or(&[], |s| s.support_formats.as_slice())
    }

    pub(crate) fn logged_in(&self) -> bool {
        self.logged_in
    }

    pub fn quality_menu_options(&self) -> Vec<crate::quality_menu::MenuOption> {
        quality_menu_options(self.qns(), self.support_formats(), self.logged_in)
    }

    /// Only full, untrimmed CID timelines can use BVC sample seconds.
    pub(crate) fn heatmap_target(&self) -> Option<(u64, u64)> {
        if self.is_failed() {
            return None;
        }
        let aid = if self.is_pgc() {
            if self.access() != Some(bili_api::pgc::Access::Full)
                || self.core.selected()?.dash().is_none()
            {
                return None;
            }
            self.pgc_target()?.aid()
        } else {
            self.archive_aid?
        };
        let cid = self.cid();
        (aid > 0 && cid > 0).then_some((aid, cid))
    }

    pub fn is_pgc(&self) -> bool {
        matches!(self.core.identity(), PlaybackIdentity::Pgc(_))
    }

    pub fn access(&self) -> Option<bili_api::pgc::Access> {
        self.core.access()
    }

    pub(crate) fn pgc_target(&self) -> Option<&bili_api::pgc::PgcMediaTarget> {
        self.core.pgc_target()
    }

    pub(crate) fn playback_extent(&self) -> Option<crate::watch_progress::PlaybackExtent> {
        if self.is_failed() {
            return None;
        }
        if !self.is_pgc() {
            return Some(crate::watch_progress::PlaybackExtent::Full);
        }
        match self.access()? {
            bili_api::pgc::Access::Full => Some(crate::watch_progress::PlaybackExtent::Full),
            bili_api::pgc::Access::Preview => {
                Some(crate::watch_progress::PlaybackExtent::Preview {
                    max_pos_s: self.core.playable_duration_s(),
                })
            }
            bili_api::pgc::Access::Unknown(_) | bili_api::pgc::Access::Unsupported(_) => None,
        }
    }

    pub fn allows_autoplay(&self) -> bool {
        !self.is_pgc() || (self.access() == Some(bili_api::pgc::Access::Full) && !self.is_failed())
    }

    pub fn playback_mode_unavailable_reason(&self) -> Option<&'static str> {
        if self.allows_autoplay() {
            None
        } else if !self.is_failed() && self.access() == Some(bili_api::pgc::Access::Preview) {
            Some("试看播完暂停")
        } else {
            Some("当前状态播完暂停")
        }
    }

    pub fn status_text(&self) -> String {
        if let Some(error) = self.core.blocked_error() {
            return format!("播放失败：{error}");
        }
        match self.access() {
            Some(bili_api::pgc::Access::Preview) => "试看".into(),
            Some(bili_api::pgc::Access::Full) => "完整播放".into(),
            Some(access) => format!("无法播放：{access:?}"),
            None => String::new(),
        }
    }

    pub(crate) fn playback_source(&self) -> Result<PlaybackSource> {
        let start = if self.is_pgc() {
            // Preserve explicit zero and validate the global position on every load.
            Some(self.last_pos)
        } else {
            (self.last_pos > 0.05).then_some(self.last_pos)
        };
        self.core.source(&self.title, start)
    }

    pub fn fps_label(&self) -> String {
        self.core
            .selected()
            .and_then(PlaybackSelection::dash)
            .and_then(|s| s.fps)
            .map(|f| format!("{f:.3}"))
            .unwrap_or_else(|| "-".into())
    }

    pub fn stream_source(&self) -> Option<StreamSource> {
        match self
            .core
            .source(&self.title, (self.last_pos > 0.05).then_some(self.last_pos))
            .ok()?
        {
            PlaybackSource::Dash(source) => Some(source),
            PlaybackSource::Segments(_) => None,
        }
    }

    pub fn note_load(&mut self, playlist_entry_id: i64) {
        self.core.note_load(playlist_entry_id);
        self.state = LoadState::LoadSent;
    }

    pub fn is_current_entry(&self, playlist_entry_id: i64) -> bool {
        self.core.is_current_entry(playlist_entry_id)
    }

    /// Only an identified event for this session's registered load is ready.
    pub fn loaded_is_current(&self, event_entry: Option<i64>) -> bool {
        self.accepts_loaded_event() && self.core.loaded_is_current(event_entry)
    }

    pub fn mark_playing(&mut self) {
        self.core.mark_playing();
        self.state = LoadState::Loaded;
    }

    pub fn bump_after_error(&mut self) -> Retry {
        self.core.bump_after_error()
    }

    pub fn client(&self) -> Client {
        self.core.client()
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn cid(&self) -> u64 {
        match self.core.identity() {
            PlaybackIdentity::Archive { cid, .. } => *cid,
            PlaybackIdentity::Pgc(target) => target.cid(),
        }
    }

    pub fn pref(&self) -> Preference {
        self.core.pref()
    }

    pub(crate) fn begin_request(&mut self, kind: RequestKind, pref: Preference) -> RequestTicket {
        self.core.begin_request(kind, pref)
    }

    pub(crate) fn accepts(&self, ticket: &RequestTicket) -> bool {
        self.core.accepts(ticket)
    }

    pub(crate) fn invalidate_requests(&mut self) {
        self.core.invalidate_requests();
    }

    pub(crate) fn commit(
        &mut self,
        ticket: &RequestTicket,
        result: Result<PlaybackSelection>,
        position: Option<f64>,
    ) -> Commit {
        let committed = self.core.commit(ticket, result, position);
        if committed == Commit::Blocked {
            self.state = LoadState::Failed;
        }
        if committed == Commit::Applied
            && let Some(pos) = position
        {
            self.last_pos = pos;
        }
        committed
    }

    pub fn quality_line(&self) -> String {
        if self.is_pgc() {
            let media = match (self.qn(), self.codec(), self.dimensions()) {
                (Some(qn), Some(codec), Some((w, h))) => {
                    format!("{} · {codec:?} · {w}×{h}", qn_name(qn))
                }
                (Some(qn), _, _) => qn_name(qn),
                _ => String::new(),
            };
            format!("{media} · {}", self.status_text())
        } else {
            self.core
                .selected()
                .and_then(PlaybackSelection::dash)
                .map(|s| quality_line(s, self.logged_in))
                .unwrap_or_else(|| self.status_text())
        }
    }

    pub(crate) fn fail_load(&mut self, error: anyhow::Error) {
        self.core.fail_load(error);
        self.state = LoadState::Failed;
    }

    pub(crate) fn accepts_loaded_event(&self) -> bool {
        matches!(self.state, LoadState::LoadSent | LoadState::Loaded)
    }

    pub(crate) fn is_failed(&self) -> bool {
        self.state == LoadState::Failed
    }

    pub(crate) fn is_loaded(&self) -> bool {
        self.state == LoadState::Loaded
    }

    #[cfg(test)]
    fn apply_refresh(&mut self, selection: Selection) {
        let selected = playback::test_archive_selection(self.core.identity().clone(), selection);
        self.core
            .replace_selection(selected, RequestKind::Refresh, self.pref());
    }

    #[cfg(test)]
    fn apply_quality(&mut self, selection: Selection, pref: Preference) {
        let selected = playback::test_archive_selection(self.core.identity().clone(), selection);
        self.core
            .replace_selection(selected, RequestKind::Quality, pref);
    }
}

/// Video, live room or article, after short links are resolved. An
/// article is only resolved here; the shell's reader page fetches it.
pub enum Opened {
    Vod(Box<PreparedVod>),
    Live(Box<crate::live::LiveSession>),
    Article(bili_api::ArticleRef),
}

/// `dm_early`: request the start position's danmaku segment alongside
/// playurl (off for `--dm-file` fixtures and self-tests that fetch their own).
pub async fn prepare(req: &VodRequest, dm_early: bool) -> Result<PreparedVod> {
    let client = standalone_client().await?;
    prepare_with(client, req, dm_early).await
}

/// CLI open: like [`prepare`], but a short link that leads to a live room
/// opens the room instead of failing.
pub async fn prepare_input(req: &VodRequest, dm_early: bool) -> Result<Opened> {
    let client = standalone_client().await?;
    prepare_any(client, req, dm_early).await
}

/// Own client for CLI / self-test opens: init plus the keyring session
/// (skipped in guest mode: the client stays logged out).
pub(crate) async fn standalone_client() -> Result<Client> {
    let client = Client::new(ClientConfig::default()).context("create bili-api client")?;
    if let Err(e) = client.init().await {
        tracing::warn!(error = %e, "client init reported an error; continuing");
    }
    if crate::guest_mode::current().enabled {
        tracing::info!("guest mode: standalone client without stored session");
        return Ok(client);
    }
    match SessionStore::load().await {
        Ok(Some(mut s)) => {
            client.load_session(&s);
            if let Err(e) = client.refresh_cookie_if_needed(&mut s, false).await {
                tracing::warn!(error = %e, "cookie refresh failed; using stored session");
            }
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "keyring load failed"),
    }
    Ok(client)
}

/// `prepare` on the app shell's shared, already initialized client: its
/// keyring session and cookie refresh are handled once at startup, so an
/// open only waits (bounded) for that startup restore to settle.
pub async fn prepare_on(client: Client, req: &VodRequest) -> Result<PreparedVod> {
    wait_shell_session().await;
    prepare_with(client, req, true).await
}

/// In-app open of any input `parse_input` recognizes (video, live room,
/// article, short link to any of them) on the shell's client. Live quality
/// depends on the login too, so it waits for the session restore like
/// [`prepare_on`].
pub async fn prepare_input_on(client: Client, req: &VodRequest) -> Result<Opened> {
    wait_shell_session().await;
    prepare_any(client, req, true).await
}

/// In-app PGC open from channels, search, or dynamics without string
/// re-parsing; waits for startup session restore like [`prepare_input_on`].
pub async fn prepare_pgc_on(
    client: Client,
    intent: bili_api::PgcRef,
    pref: Preference,
) -> Result<PreparedVod> {
    wait_shell_session().await;
    prepare_pgc_page(client, &intent, pref, true, true).await
}

async fn wait_shell_session() {
    let mut settled = SHELL_SESSION.subscribe();
    if tokio::time::timeout(SESSION_WAIT, settled.wait_for(|done| *done))
        .await
        .is_err()
    {
        tracing::warn!("session restore still pending; opening with the current session");
    }
}

async fn prepare_with(client: Client, req: &VodRequest, dm_early: bool) -> Result<PreparedVod> {
    crate::open_timing::mark("client ready");

    if !is_bilibili_input(&req.input) {
        bail!("not a Bilibili BV number or video URL");
    }
    // Live rooms (also behind short links) are not VOD; same error as above.
    let Resolved::Video(video_ref) = client.resolve(&req.input).await.context("parse/resolve")?
    else {
        bail!("not a Bilibili BV number or video URL");
    };
    prepare_ref(client, video_ref, req, dm_early).await
}

async fn prepare_any(client: Client, req: &VodRequest, dm_early: bool) -> Result<Opened> {
    crate::open_timing::mark("client ready");
    if parse_input(&req.input).is_none() {
        bail!("not a Bilibili BV number, video URL or live room");
    }
    match client.resolve(&req.input).await.context("parse/resolve")? {
        Resolved::Video(video_ref) => Ok(Opened::Vod(Box::new(
            prepare_ref(client, video_ref, req, dm_early).await?,
        ))),
        Resolved::Live(room) => Ok(Opened::Live(Box::new(
            crate::live::prepare(client, room).await?,
        ))),
        Resolved::Article(article) => Ok(Opened::Article(article)),
        Resolved::Pgc(intent) => Ok(Opened::Vod(Box::new(
            prepare_pgc_page(
                client,
                &intent,
                preference(req.codec, req.qn),
                req.progress,
                dm_early,
            )
            .await?,
        ))),
    }
}

async fn prepare_ref(
    client: Client,
    mut video_ref: VideoRef,
    req: &VodRequest,
    dm_early: bool,
) -> Result<PreparedVod> {
    if let Some(page) = req.page.filter(|p| *p >= 1) {
        video_ref.page = page;
    }

    let info = client.view(&video_ref.id).await.context("view")?;
    crate::open_timing::mark("view done");
    let page_idx = video_ref
        .page
        .checked_sub(1)
        .and_then(|i| usize::try_from(i).ok())
        .filter(|i| *i < info.pages.len())
        .unwrap_or(0);
    let page = info
        .pages
        .get(page_idx)
        .with_context(|| format!("no page {}", video_ref.page))?;
    let cid = page.cid;
    let last_pos = video_ref.start.unwrap_or(0.0);
    let pref = preference(req.codec, req.qn);
    let picked_part =
        req.page.is_some_and(|p| p >= 1) || video_ref.page > 1 || names_page(&req.input);
    let mode = if req.progress && video_ref.start.is_some() {
        ProgressMode {
            enabled: true,
            resume: Resume::Off,
        }
    } else {
        ProgressMode::switch(req.progress, picked_part)
    };
    assemble_from_info(client, info, cid, last_pos, pref, dm_early, mode).await
}

/// Whether the raw input's query names a valid part (`p=N`, N ≥ 1), so
/// `?p=1` counts as picked even though the parsed page defaults to 1. Keys
/// are matched exactly (`pp=` / `up=` do not count), the fragment is
/// ignored. A short link's target query is not seen here.
fn names_page(input: &str) -> bool {
    let Some((_, query)) = input.split_once('?') else {
        return false;
    };
    let query = query.split_once('#').map_or(query, |(q, _)| q);
    query.split('&').any(|pair| {
        pair.strip_prefix("p=")
            .and_then(|v| v.parse::<u32>().ok())
            .is_some_and(|n| n >= 1)
    })
}

/// Play a known archive on an existing client (same `Player`, new stream).
/// `cid` `None` picks the first page (or the last-watched one, see
/// [`Resume::AnyPart`]). Starts at 0 unless `mode` resumes.
pub async fn prepare_bvid(
    client: Client,
    bvid: &str,
    cid: Option<u64>,
    pref: Preference,
    mode: ProgressMode,
) -> Result<PreparedVod> {
    let info = client
        .view(&VideoId::Bvid(bvid.to_owned()))
        .await
        .context("view")?;
    let cid = cid
        .or_else(|| info.pages.first().map(|p| p.cid))
        .context("no cid")?;
    assemble_from_info(client, info, cid, 0.0, pref, true, mode).await
}

/// Clamp a local archive tab-resume position against the page duration.
pub(crate) fn clamp_archive_local_start(pos: f64, duration_s: u32) -> f64 {
    if !pos.is_finite() || pos <= 0.0 {
        return 0.0;
    }
    if duration_s > 0 && pos >= f64::from(duration_s) - 1.0 {
        return 0.0;
    }
    pos
}

/// Reload an archive tab from a local snapshot at `(cid, start_pos)`: skips
/// cloud resume override and emits no `ResumeNote`, while preserving in-app
/// progress reporting, subtitles, and danmaku rights.
pub async fn prepare_bvid_at(
    client: Client,
    bvid: &str,
    cid: Option<u64>,
    start_pos: f64,
    pref: Preference,
    progress: bool,
) -> Result<PreparedVod> {
    wait_shell_session().await;
    let info = client
        .view(&VideoId::Bvid(bvid.to_owned()))
        .await
        .context("view")?;
    let page = cid
        .and_then(|wanted| info.pages.iter().find(|p| p.cid == wanted))
        .or_else(|| info.pages.first())
        .context("no cid")?;
    let target_cid = page.cid;
    let safe_start = clamp_archive_local_start(start_pos, page.duration);
    assemble_from_info(
        client,
        info,
        target_cid,
        safe_start,
        pref,
        true,
        ProgressMode {
            enabled: progress,
            resume: Resume::Off,
        },
    )
    .await
}

/// Reload a PGC tab from a local snapshot at `(season_id, ep_id, start_pos)`:
/// clamps out-of-range positions to `0.0`, skips cloud resume, and emits no
/// `ResumeNote`.
pub async fn prepare_pgc_snapshot(
    client: Client,
    season_id: u64,
    ep_id: Option<u64>,
    start_pos: f64,
    pref: Preference,
) -> Result<PreparedVod> {
    wait_shell_session().await;
    let outcome =
        playback::prepare_pgc_local_snapshot(client, season_id, ep_id, start_pos, pref, true)
            .await?;
    finish_pgc_page(outcome, true, true)
}

/// Same archive, different cid (part / episode). Skips a second `view`.
pub async fn prepare_cid(
    client: Client,
    info: VideoInfo,
    cid: u64,
    pref: Preference,
    mode: ProgressMode,
) -> Result<PreparedVod> {
    assemble_from_info(client, info, cid, 0.0, pref, true, mode).await
}

/// Start position for a last watch position of `last_ms` milliseconds in a
/// part `duration_s` long, by the web player's rule: nothing for a finished
/// (`-1`) or missing position, under 5 s, within 5 s of the end, or for
/// parts of 30 s or less.
pub fn resume_pos(last_ms: i64, duration_s: u32) -> Option<f64> {
    if last_ms <= 0 || duration_s <= 30 {
        return None;
    }
    let pos = last_ms as f64 / 1000.0;
    let duration = f64::from(duration_s);
    (pos >= 5.0 && pos < duration - 5.0).then_some(pos)
}

/// Which part to open and where, from player/v2's last watch position.
/// `None`: start `cid` from the original position. Picking the part is
/// separate from the position rule: under [`Resume::AnyPart`] another
/// last-watched part of this archive is always opened, from
/// [`resume_pos`] or (`None` position) from 0. A finished part does not
/// advance to the next one.
fn resume_target(
    pages: &[VideoPage],
    cid: u64,
    resume: Resume,
    last_ms: i64,
    last_cid: u64,
) -> Option<(u64, Option<f64>)> {
    let allowed = match resume {
        Resume::Off => false,
        Resume::SameCid => last_cid == cid,
        Resume::AnyPart => last_cid != 0,
    };
    if !allowed {
        return None;
    }
    let page = pages.iter().find(|p| p.cid == last_cid)?;
    let pos = resume_pos(last_ms, page.duration);
    if pos.is_none() && last_cid == cid {
        return None;
    }
    Some((last_cid, pos))
}

async fn assemble_from_info(
    client: Client,
    info: VideoInfo,
    cid: u64,
    last_pos: f64,
    pref: Preference,
    dm_early: bool,
    mode: ProgressMode,
) -> Result<PreparedVod> {
    let mut dm_first = dm_early
        .then(|| start_dm_first(&client, cid, last_pos))
        .flatten();
    let has_csrf = client.has_cookie("bili_jct");
    let logged_in = mode.enabled && has_csrf;
    // The quality label's login check is independent of playback metadata.
    // Guests have no session to validate. Keep nav off the serial open path.
    let login = async {
        client.self_uid().is_some() && client.nav().await.ok().is_some_and(|n| n.is_login)
    };
    // playurl's own `last_play_*` only cover the requested part (measured
    // 2026-11-21: 0 for any other part), so the archive-level position
    // comes from player/v2, which also lists the part's subtitles: it is
    // requested on every logged-in progress open, resume or not.
    let (play, history_paused, player_info, verified_login) = if logged_in {
        let (play, paused, info, verified) = tokio::join!(
            client.playurl(&info.bvid, cid),
            client.history_paused(),
            client.player_info(info.aid, cid),
            login
        );
        let paused = paused.unwrap_or_else(|e| {
            tracing::debug!(error = %e, "history pause state unknown; reporting");
            false
        });
        let info = info
            .inspect_err(
                |e| tracing::debug!(error = %e, "player info unknown; not resuming, no subtitles"),
            )
            .ok();
        (play, paused, info, verified)
    } else if mode.enabled {
        // Logged-out in-app open: fetch player/v2 solely for chapters
        // (view_points). Never enables resume, heartbeats, or subtitles.
        let (play, info, verified) = tokio::join!(
            client.playurl(&info.bvid, cid),
            client.player_info(info.aid, cid),
            login
        );
        let info = info
            .inspect_err(|e| tracing::debug!(error = %e, "player info unknown; no chapters"))
            .ok();
        (play, false, info, verified)
    } else {
        // CLI / progress-disabled opens never call player/v2 here.
        let (play, verified) = tokio::join!(client.playurl(&info.bvid, cid), login);
        (play, false, None, verified)
    };
    let mut play = play.context("playurl")?;
    crate::open_timing::mark("playurl done");
    use crate::danmaku_send::{DmRights, RightsPlan, RightsSource, rights_plan};
    let dm_rights = match rights_plan(has_csrf, mode.enabled) {
        RightsPlan::LoggedOut => RightsSource::LoggedOut,
        RightsPlan::WithOpen => {
            RightsSource::Known(player_info.as_ref().map(DmRights::from_player_info))
        }
        RightsPlan::Deferred => RightsSource::Deferred,
    };
    let (last_play, mut subtitles, mut chapters) = match player_info.filter(|_| mode.enabled) {
        Some(p) if logged_in => (
            (mode.resume != Resume::Off).then_some(p.last),
            p.subtitles,
            p.chapters,
        ),
        Some(p) => (None, Vec::new(), p.chapters),
        None => (None, Vec::new(), Vec::new()),
    };
    let mut cid = cid;
    let mut last_pos = last_pos;
    let mut resume = None;
    if let Some(last) = last_play
        && let Some((target, pos)) =
            resume_target(&info.pages, cid, mode.resume, last.time_ms, last.cid)
    {
        let switched = if target == cid {
            true
        } else {
            // The subtitles listed are the requested part's; the
            // last-watched part needs its own.
            let (other, other_info) = tokio::join!(
                client.playurl(&info.bvid, target),
                client.player_info(info.aid, target)
            );
            match other {
                Ok(other) => {
                    crate::open_timing::mark("resume part playurl done");
                    play = other;
                    cid = target;
                    let other_info = other_info
                        .inspect_err(
                            |e| tracing::debug!(error = %e, "last-watched part player info unknown"),
                        )
                        .ok();
                    subtitles = other_info
                        .as_ref()
                        .map(|p| p.subtitles.clone())
                        .unwrap_or_default();
                    chapters = other_info.map(|p| p.chapters).unwrap_or_default();
                    true
                }
                Err(e) => {
                    tracing::debug!(error = %e, "last-watched part playurl failed; not resuming");
                    false
                }
            }
        };
        if switched {
            last_pos = pos.unwrap_or(0.0);
            let page = (info.pages.len() > 1)
                .then(|| info.pages.iter().find(|p| p.cid == cid).map(|p| p.page))
                .flatten();
            let target = page.map_or(ResumeTarget::None, ResumeTarget::ArchivePart);
            resume = Some(ResumeNote { target, pos });
            tracing::debug!(cid, ?pos, ?page, "resuming from the last watch position");
            let index = crate::danmaku_layer::segment_at(last_pos);
            if dm_first
                .as_ref()
                .is_some_and(|d| d.cid != cid || d.index != index)
            {
                // Dropping the stale request aborts it.
                dm_first = start_dm_first(&client, cid, last_pos);
            }
        }
    }
    if !subtitles.is_empty() {
        let lans: Vec<&str> = subtitles.iter().map(|t| t.lan.as_str()).collect();
        tracing::debug!(cid, subtitles = ?lans, "subtitle tracks");
    }
    let report = logged_in && !history_paused;
    if logged_in && history_paused {
        tracing::debug!("watch history paused; no heartbeats");
    }
    let selected = PlaybackSelection::archive(
        PlaybackIdentity::Archive {
            bvid: info.bvid.clone(),
            cid,
        },
        &play,
        &pref,
    )?;
    let qns = selected.qns.clone();
    let codecs = selected.codecs.clone();
    let logged_in = verified_login;
    let quality_line = quality_line(selected.dash().expect("archive selection"), logged_in);
    let archive_aid = Some(info.aid);
    let content = VodContent::Archive(info);
    let owner = content.owner();
    Ok(PreparedVod {
        session: VodSession {
            core: PlaybackSession::new(client, selected, pref),
            archive_aid,
            last_pos,
            title: content.title(),
            logged_in,
            state: LoadState::Prepared,
        },
        quality_line,
        pages: content.archive().expect("archive assembly").pages.len(),
        qns,
        codecs,
        owner,
        content,
        dm_first,
        resume,
        report,
        progress: mode.enabled,
        subtitles,
        chapters,
        dm_rights,
        pgc_user_followed: None,
        queue: None,
    })
}

/// PGC page preparation with cloud resume, P3 pause-check fallback, and
/// Reporter capability. Early read-only danmaku belongs to the final tuple.
pub(crate) async fn prepare_pgc_page(
    client: Client,
    intent: &bili_api::pgc::PgcRef,
    pref: Preference,
    in_app: bool,
    dm_early: bool,
) -> Result<PreparedVod> {
    let outcome = playback::prepare_pgc_with_progress(client, intent, pref, in_app).await?;
    finish_pgc_page(outcome, in_app, dm_early)
}

fn finish_pgc_page(
    outcome: playback::PreparedPgcWithProgress,
    in_app: bool,
    dm_early: bool,
) -> Result<PreparedVod> {
    let prepared = outcome.prepared;
    let content = VodContent::Pgc {
        season: prepared.season,
        current: prepared.current,
    };
    if let VodContent::Pgc { season, .. } = &content {
        // GTK text setters require NUL-free strings. Reject the complete
        // displayed directory before a page or any early side job exists.
        let bad = season.title.contains('\0')
            || season.evaluate.contains('\0')
            || season
                .up_info
                .as_ref()
                .is_some_and(|up| up.name.contains('\0') || up.avatar.contains('\0'))
            || season.sections.iter().any(|s| s.title.contains('\0'))
            || season
                .episodes
                .iter()
                .chain(season.sections.iter().flat_map(|s| &s.episodes))
                .any(|ep| {
                    ep.title.contains('\0')
                        || ep.long_title.contains('\0')
                        || ep.badge.contains('\0')
                });
        if bad {
            bail!("PGC display text contains a NUL byte");
        }
    }
    let title = content.title();
    let resume = outcome.resume.map(|r| {
        let ep_title = match &content {
            VodContent::Pgc { current, .. } => episode_title(current),
            VodContent::Archive(_) => unreachable!("PGC preparation"),
        };
        ResumeNote {
            target: ResumeTarget::PgcEpisode(ep_title),
            pos: r.pos,
        }
    });
    let pages = match &content {
        VodContent::Pgc { season, .. } => {
            season.episodes.len()
                + season
                    .sections
                    .iter()
                    .map(|s| s.episodes.len())
                    .sum::<usize>()
        }
        VodContent::Archive(_) => unreachable!("PGC preparation"),
    };
    let session = VodSession {
        core: prepared.session,
        archive_aid: None,
        last_pos: prepared.start.unwrap_or(0.0),
        title,
        logged_in: false,
        state: LoadState::Prepared,
    };
    // Assemble before any side request so invalid input never leaves a job.
    session.playback_source()?;
    let dm_first = if dm_early {
        start_dm_first(&session.client(), session.cid(), session.last_pos)
    } else {
        None
    };
    let owner = content.owner();
    let dm_rights = if in_app
        && session.client().has_cookie("bili_jct")
        && session.client().has_cookie("SESSDATA")
    {
        crate::danmaku_send::RightsSource::Pending
    } else {
        crate::danmaku_send::RightsSource::LoggedOut
    };
    Ok(PreparedVod {
        quality_line: session.quality_line(),
        qns: session.qns().to_vec(),
        codecs: session.core.selected().and_then(|s| s.codecs.clone()),
        session,
        pages,
        owner,
        content,
        dm_first,
        resume,
        report: outcome.report,
        progress: in_app,
        subtitles: Vec::new(),
        chapters: Vec::new(),
        dm_rights,
        pgc_user_followed: prepared.user_followed,
        queue: None,
    })
}

/// Spawns the start segment's request when danmaku are on. Reads the
/// settings file (small, synchronous) like `DanmakuLayer::new` does.
fn start_dm_first(client: &Client, cid: u64, last_pos: f64) -> Option<DmFirst> {
    let settings = crate::danmaku_settings::load(&crate::danmaku_settings::settings_path());
    if !settings.enabled {
        return None;
    }
    let index = crate::danmaku_layer::segment_at(last_pos);
    let client = client.clone();
    let handle = crate::runtime::spawn(async move { client.dm_segment(cid, index).await });
    crate::open_timing::mark("danmaku segment requested");
    Some(DmFirst {
        cid,
        index,
        handle: Some(handle),
    })
}

fn preference(codec: Option<Codec>, max_qn: Option<u32>) -> Preference {
    let mut codecs = bili_api::DEFAULT_CODECS.to_vec();
    if let Some(first) = codec {
        codecs.retain(|c| *c != first);
        codecs.insert(0, first);
    }
    Preference { max_qn, codecs }
}

pub fn quality_line(sel: &Selection, logged_in: bool) -> String {
    let qn = qn_name(sel.qn);
    let codec = match sel.codec {
        Codec::Av1 => "AV1",
        Codec::Hevc => "HEVC",
        Codec::Avc => "AVC",
    };
    let fps = sel.fps.map(|f| format!(" · {f:.0}fps")).unwrap_or_default();
    let login = if logged_in {
        ""
    } else {
        " · 未登录，最高 480P"
    };
    format!("{qn} · {codec} · {}×{}{fps}{login}", sel.width, sel.height)
}

/// VOD quality menu choices from a stream's available qns: no HDR / Dolby
/// Vision, highest first, labelled like the quality line.
pub fn quality_options(qns: &[u32]) -> Vec<(u32, String)> {
    let mut qns: Vec<u32> = qns
        .iter()
        .copied()
        .filter(|qn| !bili_api::is_hdr_qn(*qn))
        .collect();
    qns.sort_unstable_by(|a, b| b.cmp(a));
    qns.dedup();
    qns.into_iter().map(|qn| (qn, qn_name(qn))).collect()
}

/// Merge display-only advertising, always preferring an actual representation.
pub fn quality_menu_options(
    available: &[u32],
    formats: &[bili_api::SupportFormat],
    logged_in: bool,
) -> Vec<crate::quality_menu::MenuOption> {
    use crate::quality_menu::MenuOption;
    let mut options: Vec<_> = quality_options(available)
        .into_iter()
        .map(|(id, label)| MenuOption::enabled(id, label))
        .collect();
    for format in formats {
        let id = format.quality;
        if bili_api::is_hdr_qn(id) || options.iter().any(|o| o.id == id) {
            continue;
        }
        let reason = if format.need_vip {
            "需要大会员"
        } else if format.need_login || (!logged_in && (64..112).contains(&id)) {
            "需要登录"
        } else if id >= 112 {
            "需要大会员"
        } else {
            continue;
        };
        options.push(MenuOption {
            id,
            label: qn_name(id),
            disabled_reason: Some(reason.into()),
        });
    }
    options.sort_unstable_by_key(|o| std::cmp::Reverse(o.id));
    options
}

pub fn qn_name(qn: u32) -> String {
    match qn {
        16 => "360P".into(),
        32 => "480P".into(),
        64 => "720P".into(),
        74 => "720P60".into(),
        80 => "1080P".into(),
        112 => "1080P+".into(),
        116 => "1080P60".into(),
        120 => "4K".into(),
        125 => "HDR".into(),
        126 => "DV".into(),
        127 => "8K".into(),
        other => format!("qn{other}"),
    }
}

pub fn codec_from_flag(s: &str) -> anyhow::Result<Codec> {
    match s {
        "av1" => Ok(Codec::Av1),
        "hevc" => Ok(Codec::Hevc),
        "avc" => Ok(Codec::Avc),
        other => bail!("unknown --codec {other:?} (av1|hevc|avc)"),
    }
}

/// BV / av / watch URL / short link. Live rooms are excluded: they are not
/// VOD input.
pub fn is_bilibili_input(s: &str) -> bool {
    matches!(
        parse_input(s),
        Some(ParsedInput::Video(_) | ParsedInput::Pgc(_) | ParsedInput::ShortLink(_))
    )
}

#[cfg(test)]
pub(crate) mod page_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::{Client, ClientConfig, Codec, Preference, Selection};
    use playback::PLAYURL_TTL;
    use std::time::Instant;

    #[test]
    fn osd_quality_metadata_merges_without_granting_access() {
        let format = |quality, need_vip, need_login| bili_api::SupportFormat {
            quality,
            need_vip,
            need_login,
            new_description: String::new(),
            display_desc: String::new(),
        };
        let formats = vec![
            format(120, true, true),
            format(80, false, false),
            format(64, false, true),
            format(32, true, false),
            format(16, false, false),
            format(125, true, false),
            format(126, true, false),
            format(120, false, true),
        ];
        let options = quality_menu_options(&[32, 32, 125], &formats, false);
        assert_eq!(
            options.iter().map(|o| o.id).collect::<Vec<_>>(),
            [120, 80, 64, 32]
        );
        assert_eq!(options[0].disabled_reason.as_deref(), Some("需要大会员"));
        assert_eq!(options[1].disabled_reason.as_deref(), Some("需要登录"));
        assert_eq!(options[2].disabled_reason.as_deref(), Some("需要登录"));
        assert!(options[3].disabled_reason.is_none(), "actual stream wins");
        assert!(
            !quality_menu_options(&[32], &formats, true)
                .iter()
                .any(|o| o.id == 80)
        );
        let options = quality_menu_options(&[120], &[format(112, false, false)], true);
        assert!(options[0].disabled_reason.is_none());
        assert_eq!(options[1].disabled_reason.as_deref(), Some("需要大会员"));
    }

    #[test]
    fn osd_optional_metadata_decodes_and_reaches_the_pgc_session() {
        use bili_api::pgc::PgcId;
        use playback::tests::{LocalMock, full_body, run, season_body};
        use serde_json::json;

        for value in [
            json!({"dash": null}),
            json!({"dash": null, "support_formats": null}),
        ] {
            let play: bili_api::PlayUrl = serde_json::from_value(value).expect("optional metadata");
            assert!(play.support_formats.is_empty());
        }
        let play: bili_api::PlayUrl = serde_json::from_value(json!({
            "dash": {"video": [{"id": 32, "codecid": 7, "base_url": "fixture-video"}]},
            "support_formats": [{"quality":120,"need_vip":true},{"quality":64,"need_login":1},
                {"new_description":"incomplete"}, null, {"quality":0}]
        }))
        .expect("ordinary decoder");
        assert_eq!(play.support_formats.len(), 2);
        assert_eq!(
            bili_api::select(&play, &Preference::default())
                .expect("actual stream")
                .qn,
            32
        );

        let mut body = full_body();
        body["result"]["video_info"]["support_formats"] = json!([
            {"quality":120,"need_vip":true}, {"quality":64,"need_login":true},
            {"new_description":"incomplete"}, null, {"quality":0}
        ]);
        let server = LocalMock::new(vec![
            ("/pgc/view/web/season", vec![season_body()]),
            ("/pgc/player/web/v2/playurl", vec![body]),
        ]);
        let client = server.client();
        let target = run(client.pgc_season(PgcId::Episode(3001)))
            .expect("season")
            .media_target(3001)
            .expect("target");
        let selected = run(playback::fetch_playback(
            &client,
            &PlaybackIdentity::Pgc(target),
            &Preference::default(),
        ))
        .expect("selection");
        let session = VodSession {
            core: PlaybackSession::new(client, selected, Preference::default()),
            archive_aid: None,
            last_pos: 0.0,
            title: "fixture".into(),
            logged_in: false,
            state: LoadState::Prepared,
        };
        assert_eq!(session.qns(), [16, 32]);
        assert_eq!(session.support_formats().len(), 2);
        let options = session.quality_menu_options();
        assert_eq!(
            options.iter().map(|o| o.id).collect::<Vec<_>>(),
            [120, 64, 32, 16]
        );
        assert_eq!(options[0].disabled_reason.as_deref(), Some("需要大会员"));
        assert_eq!(options[1].disabled_reason.as_deref(), Some("需要登录"));
        assert!(options[2..].iter().all(|o| o.disabled_reason.is_none()));
    }

    fn session(video: usize, audio: usize) -> VodSession {
        VodSession {
            archive_aid: Some(170001),
            core: PlaybackSession::new(
                Client::new(ClientConfig::default()).expect("client"),
                playback::test_archive_selection(
                    PlaybackIdentity::Archive {
                        bvid: "BV1test".into(),
                        cid: 1,
                    },
                    Selection {
                        qn: 32,
                        codec: Codec::Avc,
                        width: 640,
                        height: 480,
                        fps: None,
                        video: (0..video).map(|i| format!("v{i}")).collect(),
                        audio: (0..audio).map(|i| format!("a{i}")).collect(),
                    },
                ),
                Preference {
                    max_qn: None,
                    codecs: vec![Codec::Avc],
                },
            ),
            last_pos: 0.0,
            title: "t".into(),
            logged_in: true,
            state: LoadState::Prepared,
        }
    }

    fn fresh_selection(video: usize, audio: usize) -> Selection {
        Selection {
            qn: 32,
            codec: Codec::Avc,
            width: 640,
            height: 480,
            fps: None,
            video: (0..video).map(|i| format!("rv{i}")).collect(),
            audio: (0..audio).map(|i| format!("ra{i}")).collect(),
        }
    }

    #[test]
    fn heatmap_identity_uses_metadata_and_current_part_not_quality_ticket() {
        let mut s = session(2, 1);
        assert_eq!(s.heatmap_target(), Some((170001, 1)));
        let _ticket = s.begin_request(RequestKind::Quality, s.pref());
        assert_eq!(s.heatmap_target(), Some((170001, 1)));
        s.archive_aid = None;
        assert_eq!(s.heatmap_target(), None);
    }

    #[test]
    fn end_file_for_other_entry_is_ignored() {
        let mut s = session(2, 1);
        s.note_load(7);
        assert!(s.is_current_entry(7));
        assert!(!s.is_current_entry(8));
        assert!(!s.is_current_entry(1));
        let none = session(2, 1);
        assert!(!none.is_current_entry(7));
    }

    #[test]
    fn file_loaded_of_replaced_entry_is_not_current() {
        let mut s = session(2, 1);
        assert!(!s.loaded_is_current(None));
        assert!(!s.loaded_is_current(Some(3)));
        s.note_load(7);
        assert!(s.loaded_is_current(Some(7)));
        // Unknown or replaced notifications never identify this load.
        assert!(!s.loaded_is_current(None));
        assert!(!s.loaded_is_current(Some(6)));
        s.mark_playing();
        assert!(
            s.loaded_is_current(Some(7)),
            "normal UGC loaded state stays valid"
        );
        s.note_load(8);
        assert!(
            !s.loaded_is_current(Some(7)),
            "late UGC event cannot ready the next load"
        );
        assert!(s.loaded_is_current(Some(8)));
        s.fail_load(anyhow::anyhow!("fixture failure"));
        assert!(!s.loaded_is_current(Some(8)));
    }

    #[test]
    fn exhausted_video_moves_to_next_audio() {
        let mut s = session(2, 2);
        assert!(matches!(s.bump_after_error(), Retry::NextUrl));
        assert_eq!((s.core.video_idx, s.core.audio_idx), (1, 0));
        assert!(matches!(s.bump_after_error(), Retry::NextUrl));
        assert_eq!((s.core.video_idx, s.core.audio_idx), (0, 1));
    }

    #[test]
    fn exhausted_candidates_refresh_once_then_give_up() {
        let mut s = session(1, 0);
        assert!(matches!(s.bump_after_error(), Retry::NeedRefresh));
        s.apply_refresh(fresh_selection(1, 0));
        assert!(matches!(s.bump_after_error(), Retry::GiveUp(_)));
    }

    #[test]
    fn apply_quality_resets_indices_and_retry_state() {
        let mut s = session(2, 2);
        assert!(matches!(s.bump_after_error(), Retry::NextUrl));
        assert!(matches!(s.bump_after_error(), Retry::NextUrl));
        assert_eq!((s.core.video_idx, s.core.audio_idx), (0, 1));
        let mut picked = fresh_selection(3, 2);
        picked.qn = 64;
        s.apply_quality(
            picked,
            Preference {
                max_qn: Some(64),
                codecs: vec![Codec::Hevc],
            },
        );
        assert_eq!((s.core.video_idx, s.core.audio_idx), (0, 0));
        assert_eq!(s.qn(), Some(64));
        assert_eq!(s.pref().max_qn, Some(64));
        assert!(s.core.retries.is_empty());
        // After an unplayed refresh, a quality switch is not counted as
        // one: the next exhaustion refreshes instead of giving up.
        let mut s = session(1, 0);
        assert!(matches!(s.bump_after_error(), Retry::NeedRefresh));
        s.apply_refresh(fresh_selection(1, 0));
        s.apply_quality(fresh_selection(1, 0), s.pref());
        assert!(matches!(s.bump_after_error(), Retry::NeedRefresh));
        assert!(s.quality_line().starts_with("480P · AVC"));
    }

    #[test]
    fn quality_options_drop_hdr_and_sort_descending() {
        let opts = quality_options(&[16, 80, 126, 32, 125, 120, 80, 127]);
        let qns: Vec<u32> = opts.iter().map(|(q, _)| *q).collect();
        assert_eq!(qns, [127, 120, 80, 32, 16]);
        assert_eq!(opts[2].1, "1080P");
        assert!(quality_options(&[125, 126]).is_empty());
    }

    #[test]
    fn stale_playurl_refreshes_then_playing_allows_another() {
        let mut s = session(3, 1);
        s.core.playurl_at = Instant::now() - PLAYURL_TTL - Duration::from_secs(1);
        assert!(matches!(s.bump_after_error(), Retry::NeedRefresh));
        s.apply_refresh(fresh_selection(3, 1));
        s.core.playurl_at = Instant::now() - PLAYURL_TTL - Duration::from_secs(1);
        assert!(matches!(s.bump_after_error(), Retry::GiveUp(_)));
        s.mark_playing();
        s.core.playurl_at = Instant::now() - PLAYURL_TTL - Duration::from_secs(1);
        assert!(matches!(s.bump_after_error(), Retry::NeedRefresh));
    }

    #[test]
    fn three_retries_in_ten_seconds_give_up() {
        let mut s = session(8, 1);
        assert!(matches!(s.bump_after_error(), Retry::NextUrl));
        assert!(matches!(s.bump_after_error(), Retry::NextUrl));
        assert!(matches!(s.bump_after_error(), Retry::NextUrl));
        assert!(matches!(
            s.bump_after_error(),
            Retry::GiveUp("playback failed (too many retries)")
        ));
        assert_eq!(s.core.video_idx, 3);
    }

    #[test]
    fn local_snapshot_start_clamps_safely_for_archive_and_pgc() {
        assert_eq!(clamp_archive_local_start(45.5, 300), 45.5);
        assert_eq!(clamp_archive_local_start(299.0, 300), 0.0);
        assert_eq!(clamp_archive_local_start(350.0, 300), 0.0);
        assert_eq!(clamp_archive_local_start(-5.0, 300), 0.0);
        assert_eq!(clamp_archive_local_start(f64::NAN, 300), 0.0);
        assert_eq!(clamp_archive_local_start(12.0, 0), 12.0);

        assert_eq!(playback::clamp_pgc_local_start(45.5, Some(300.0)), 45.5);
        assert_eq!(playback::clamp_pgc_local_start(299.0, Some(300.0)), 0.0);
        assert_eq!(playback::clamp_pgc_local_start(400.0, Some(300.0)), 0.0);
        assert_eq!(playback::clamp_pgc_local_start(45.5, None), 0.0);
        assert_eq!(playback::clamp_pgc_local_start(-1.0, Some(300.0)), 0.0);
        assert_eq!(
            playback::clamp_pgc_local_start(f64::INFINITY, Some(300.0)),
            0.0
        );
    }

    #[test]
    fn resume_pos_follows_the_web_rule() {
        // Missing, finished (-1) or zero positions start over.
        assert_eq!(resume_pos(0, 600), None);
        assert_eq!(resume_pos(-1, 600), None);
        // Under 5 s starts over; 5 s resumes.
        assert_eq!(resume_pos(4_999, 600), None);
        assert_eq!(resume_pos(5_000, 600), Some(5.0));
        // Within 5 s of the end starts over.
        assert_eq!(resume_pos(594_999, 600), Some(594.999));
        assert_eq!(resume_pos(595_000, 600), None);
        assert_eq!(resume_pos(700_000, 600), None);
        // Parts of 30 s or less never resume.
        assert_eq!(resume_pos(10_000, 30), None);
        assert_eq!(resume_pos(10_000, 31), Some(10.0));
        assert_eq!(resume_pos(10_000, 0), None);
    }

    fn pages() -> Vec<VideoPage> {
        (1..=3)
            .map(|n| VideoPage {
                page: n,
                cid: 100 + u64::from(n),
                part: format!("P{n}"),
                duration: 600,
                width: 1920,
                height: 1080,
            })
            .collect()
    }

    #[test]
    fn resume_target_by_mode() {
        let pages = pages();
        // Off never resumes.
        assert_eq!(resume_target(&pages, 101, Resume::Off, 60_000, 101), None);
        // SameCid: only the opened part.
        assert_eq!(
            resume_target(&pages, 101, Resume::SameCid, 60_000, 101),
            Some((101, Some(60.0)))
        );
        // SameCid with a position that starts over: from 0, no note.
        assert_eq!(
            resume_target(&pages, 101, Resume::SameCid, 1_000, 101),
            None
        );
        assert_eq!(resume_target(&pages, 101, Resume::SameCid, -1, 101), None);
        assert_eq!(
            resume_target(&pages, 101, Resume::SameCid, 60_000, 103),
            None
        );
        // AnyPart moves to the last-watched part of this archive.
        assert_eq!(
            resume_target(&pages, 101, Resume::AnyPart, 60_000, 103),
            Some((103, Some(60.0)))
        );
        // Another part whose position starts over (just started, none,
        // finished, near the end) is still opened, from 0; a finished part
        // does not advance to the next one.
        for last_ms in [1_000, 0, -1, 596_000] {
            assert_eq!(
                resume_target(&pages, 101, Resume::AnyPart, last_ms, 103),
                Some((103, None)),
                "last_ms {last_ms}"
            );
        }
        // A short other part (<= 30 s) is opened from 0 as well.
        let mut short = pages.clone();
        short[2].duration = 20;
        assert_eq!(
            resume_target(&short, 101, Resume::AnyPart, 10_000, 103),
            Some((103, None))
        );
        // Last part == the opened one: resume, or start over silently.
        assert_eq!(
            resume_target(&pages, 101, Resume::AnyPart, 60_000, 101),
            Some((101, Some(60.0)))
        );
        assert_eq!(
            resume_target(&pages, 101, Resume::AnyPart, 1_000, 101),
            None
        );
        assert_eq!(resume_target(&pages, 101, Resume::AnyPart, -1, 101), None);
        // Unknown or foreign cid.
        assert_eq!(resume_target(&pages, 101, Resume::AnyPart, 60_000, 0), None);
        assert_eq!(
            resume_target(&pages, 101, Resume::AnyPart, 60_000, 999),
            None
        );
        assert_eq!(
            resume_target(&pages, 101, Resume::AnyPart, 1_000, 999),
            None
        );
    }

    #[test]
    fn progress_mode_for_switches_and_links() {
        assert_eq!(
            ProgressMode::switch(false, true),
            ProgressMode {
                enabled: false,
                resume: Resume::Off
            }
        );
        assert_eq!(ProgressMode::switch(true, true).resume, Resume::SameCid);
        assert_eq!(ProgressMode::switch(true, false).resume, Resume::AnyPart);
        assert!(names_page(
            "https://www.bilibili.com/video/BV1xx411c7mD?p=1"
        ));
        assert!(names_page(
            "https://www.bilibili.com/video/BV1xx411c7mD?t=3&p=1"
        ));
        assert!(names_page(
            "https://www.bilibili.com/video/BV1xx411c7mD?spm_id_from=333.1&p=2#reply1"
        ));
        assert!(!names_page("BV1xx411c7mD"));
        assert!(!names_page(
            "https://www.bilibili.com/video/BV1xx411c7mD?pp=1&up=2"
        ));
        assert!(!names_page(
            "https://www.bilibili.com/video/BV1xx411c7mD?p=0"
        ));
        assert!(!names_page(
            "https://www.bilibili.com/video/BV1xx411c7mD?p=abc"
        ));
        assert!(!names_page(
            "https://www.bilibili.com/video/BV1xx411c7mD?t=3#x&p=1"
        ));
    }

    #[test]
    fn dropping_unadopted_dm_first_aborts_the_request() {
        let handle = crate::runtime::spawn(async {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(Vec::new())
        });
        let abort = handle.abort_handle();
        drop(DmFirst {
            cid: 1,
            index: 1,
            handle: Some(handle),
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !abort.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(abort.is_finished());
    }

    #[test]
    fn vod_session_allows_autoplay_follows_pgc_access_and_load_state() {
        let archive = session(1, 1);
        assert!(archive.allows_autoplay());
        assert_eq!(archive.playback_mode_unavailable_reason(), None);

        let server = page_tests::mock();
        let mut full = page_tests::pgc(&server, None).session;
        assert!(full.allows_autoplay());
        assert_eq!(full.playback_mode_unavailable_reason(), None);

        // Transport failure on quality/refresh keeps the usable Full selection.
        let ticket = full.begin_request(RequestKind::Quality, Preference::default());
        assert_eq!(
            full.commit(
                &ticket,
                Err(bili_api::Error::Http {
                    op: "pgc_playurl",
                    status: 503,
                }
                .into()),
                None,
            ),
            Commit::Failed
        );
        assert!(full.allows_autoplay());
        assert_eq!(full.playback_mode_unavailable_reason(), None);

        full.fail_load(anyhow::anyhow!("sync load error"));
        assert!(!full.allows_autoplay());
        assert_eq!(
            full.playback_mode_unavailable_reason(),
            Some("当前状态播完暂停")
        );

        let preview_server = playback::tests::LocalMock::new(vec![
            ("/pgc/view/web/season", vec![playback::tests::season_body()]),
            (
                "/pgc/player/web/v2/playurl",
                vec![playback::tests::preview_body(3001)],
            ),
        ]);
        let mut preview = page_tests::pgc(&preview_server, None).session;
        assert!(!preview.allows_autoplay());
        assert_eq!(
            preview.playback_mode_unavailable_reason(),
            Some("试看播完暂停")
        );

        preview.fail_load(anyhow::anyhow!("sync load error"));
        assert!(!preview.allows_autoplay());
        assert_eq!(
            preview.playback_mode_unavailable_reason(),
            Some("当前状态播完暂停")
        );
    }

    #[test]
    fn prepare_pgc_page_checks_up_info_nul_and_sets_dm_rights() {
        use crate::danmaku_send::RightsSource;
        use bili_api::pgc::{PgcId, PgcRef};

        let mut season = playback::tests::season_body();
        season["result"]["up_info"] = serde_json::json!({
            "mid": 88,
            "uname": "番剧官方",
            "avatar": "//i0.hdslb.com/bfs/up.jpg"
        });
        let server = playback::tests::LocalMock::new(vec![
            ("/pgc/view/web/season", vec![season.clone()]),
            (
                "/pgc/player/web/v2/playurl",
                vec![playback::tests::full_body()],
            ),
            (
                "/x/v2/history/shadow",
                vec![serde_json::json!({"code": 0, "data": false})],
            ),
        ]);
        let req = PgcRef {
            id: PgcId::Episode(3001),
            start: None,
        };
        let in_app_logged_in = playback::tests::run(prepare_pgc_page(
            server.logged_in_client(),
            &req,
            Preference::default(),
            true,
            false,
        ))
        .expect("logged-in in-app");
        assert_eq!(in_app_logged_in.dm_rights, RightsSource::Pending);
        let owner = in_app_logged_in.owner.as_ref().expect("owner projected");
        assert_eq!(owner.mid, 88);
        assert_eq!(owner.name, "番剧官方");

        let cli_logged_in = playback::tests::run(prepare_pgc_page(
            server.logged_in_client(),
            &req,
            Preference::default(),
            false,
            false,
        ))
        .expect("logged-in CLI");
        assert_eq!(cli_logged_in.dm_rights, RightsSource::LoggedOut);

        let logged_out = playback::tests::run(prepare_pgc_page(
            server.client(),
            &req,
            Preference::default(),
            true,
            false,
        ))
        .expect("logged-out in-app");
        assert_eq!(logged_out.dm_rights, RightsSource::LoggedOut);

        for field in ["uname", "avatar"] {
            let mut bad = season.clone();
            bad["result"]["up_info"][field] = serde_json::json!("bad\u{0}text");
            let bad_server = playback::tests::LocalMock::new(vec![
                ("/pgc/view/web/season", vec![bad]),
                (
                    "/pgc/player/web/v2/playurl",
                    vec![playback::tests::full_body()],
                ),
            ]);
            let err = match playback::tests::run(prepare_pgc_page(
                bad_server.client(),
                &req,
                Preference::default(),
                true,
                false,
            )) {
                Ok(_) => panic!("expected NUL error for up_info.{field}"),
                Err(e) => e,
            };
            assert!(err.to_string().contains("NUL"), "{err}");
        }
    }
}
