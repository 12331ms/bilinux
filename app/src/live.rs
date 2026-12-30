//! Live room session: the selected muxed stream, CDN candidate index,
//! reconnect budget, and fetch generations. No GTK; the player page drives
//! it from the main thread (see `live_driver.rs`).

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bili_api::{
    Client, LiveCodec, LiveFormat, LivePlay, LiveRoom, LiveRoomRef, LiveStatus, LiveStream,
};
use player::StreamSource;

const REFERER: &str = "https://live.bilibili.com/";
/// Per-file options for live streams. Live has no seek-back, so no back
/// buffer. `keep-open=no`: the global `keep-open=yes` would hold the last
/// frame at EOF without an `END_FILE` event, and a live EOF means the
/// stream broke and must be reconnected.
const LIVE_OPTS: &str = "demuxer-max-back-bytes=0,keep-open=no";
/// Delays before the n-th stream re-fetch since the last successful start.
const BACKOFF: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
/// URLs carry `stream_ttl=3600`; past this a break re-fetches directly
/// instead of trying the (expired) remaining candidates.
const STREAM_TTL: Duration = Duration::from_secs(3500);
/// A stream that played at least this long before it ended counts as a
/// successful start: the reconnect budget starts over. A stream that loads
/// and ends right away keeps counting, so it cannot reconnect forever.
const STABLE_PLAY: Duration = Duration::from_secs(20);
/// How long playback may wait for the network cache (`paused-for-cache`)
/// before the stream counts as broken. A black-holed connection (Wi-Fi
/// off) never errors: `network-timeout` does not reach the https stream.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Overall bound on one stream re-fetch (`getRoomPlayInfo`), on top of the
/// client's own timeout and GET retries: a keep-alive connection opened
/// before a Wi-Fi drop can hang a request far longer (92 s seen).
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a handed-over stream may take to reach `FileLoaded` before it
/// counts as broken (a new connection can hang just like a stalled one).
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(15);

/// What to do after the current stream ended (EOF, error) or a re-fetch
/// failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRetry {
    /// Load the next CDN candidate now.
    NextUrl,
    /// Re-fetch the stream after `delay`; `attempt` counts from 1 since the
    /// last successful start.
    Refresh { delay: Duration, attempt: u32 },
    /// Budget used up: show the final failure and wait for a manual retry.
    GiveUp,
}

/// Page-visible playback state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveState {
    /// A stream was handed to mpv and has not started yet.
    Loading,
    Playing,
    /// Playing, but mpv waits for the network cache; the stall watchdog
    /// runs (see [`STALL_TIMEOUT`]).
    Buffering,
    /// Re-fetching for a user-selected quality (`qn`).
    Switching(u32),
    /// The stream broke; reconnect attempt `n` of [`max_attempts`] (0 while
    /// trying the remaining CDN candidates, or re-fetching right after the
    /// network came back).
    Reconnecting(u32),
    /// The room is not live (offline or replaying recordings); no retries.
    Offline(LiveStatus),
    /// Reconnect budget used up; only a manual retry (or the network
    /// coming back) restarts.
    Failed,
    /// A retry was due but the system reports no network: no budget is
    /// spent; the network coming back re-fetches with a fresh budget.
    WaitingNetwork,
}

/// Number of re-fetches before [`LiveRetry::GiveUp`].
pub fn max_attempts() -> u32 {
    BACKOFF.len() as u32
}

/// Pure end-of-stream decision. `refreshes` is the number of re-fetches
/// already made since the last successful start.
pub fn end_decision(
    url_idx: usize,
    n_urls: usize,
    refreshes: u32,
    since_fetch: Duration,
) -> LiveRetry {
    if since_fetch < STREAM_TTL && url_idx + 1 < n_urls {
        return LiveRetry::NextUrl;
    }
    refresh_decision(refreshes)
}

fn refresh_decision(refreshes: u32) -> LiveRetry {
    match BACKOFF.get(refreshes as usize) {
        Some(delay) => LiveRetry::Refresh {
            delay: *delay,
            attempt: refreshes + 1,
        },
        None => LiveRetry::GiveUp,
    }
}

/// State after `paused-for-cache` is `stalled` in `state`: playing →
/// buffering (arm the watchdog), buffering → playing (cancel it). `None`:
/// no change (loading, switching, reconnecting, ... own their state).
pub fn stall_transition(state: LiveState, stalled: bool) -> Option<LiveState> {
    match (state, stalled) {
        (LiveState::Playing, true) => Some(LiveState::Buffering),
        (LiveState::Buffering, false) => Some(LiveState::Playing),
        _ => None,
    }
}

/// Apply the cached stall when the current entry becomes ready; ignore
/// replaced entries. A quality request still in flight owns its label
/// (and can keep the old stream).
pub fn file_loaded_transition(
    state: LiveState,
    stalled: bool,
    current: bool,
    switch_inflight: bool,
) -> Option<LiveState> {
    if !current
        || matches!(
            state,
            LiveState::Failed | LiveState::Offline(_) | LiveState::WaitingNetwork
        )
    {
        return None;
    }
    if matches!(state, LiveState::Switching(_)) && switch_inflight {
        return Some(state);
    }
    Some(stall_transition(LiveState::Playing, stalled).unwrap_or(LiveState::Playing))
}

/// What the stall watchdog does when it fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallExpiry {
    /// Still buffering: the stream is broken (same path as a stream end).
    Break,
    /// The user paused meanwhile: do not time out a paused stream; check
    /// again after another [`STALL_TIMEOUT`].
    Rearm,
    /// No longer buffering (should have been cancelled): nothing to do.
    Ignore,
}

pub fn stall_expiry(state: LiveState, user_paused: bool) -> StallExpiry {
    match state {
        LiveState::Buffering if user_paused => StallExpiry::Rearm,
        LiveState::Buffering => StallExpiry::Break,
        _ => StallExpiry::Ignore,
    }
}

/// What a change of network availability does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkAction {
    /// Network gone while reconnecting: stop retrying (no budget spent)
    /// and wait for it.
    Wait,
    /// Network back while waiting, reconnecting or failed: fresh budget,
    /// re-fetch now.
    Refetch,
}

/// Pure decision for a `network-changed` (`available`) in `state`, given
/// the availability seen before (`was_available`).
///
/// Edge-triggered: `network-changed` fires on any route change (DHCP
/// renew, IPv6 RA, VPN), often repeatedly with the same value, so only a
/// real transition acts; otherwise repeated signals would restart the
/// fetch with a fresh budget forever and never reach `Failed`. The one
/// exception is `WaitingNetwork` + available: that state means a retry
/// saw no network, so "available" now is a recovery even if the last
/// signal already said so.
///
/// Losing the network while playing does nothing: the stall watchdog
/// decides. The monitor only sees a default route, so "available" can
/// still be a dead link; the fetch and load timeouts cover that.
pub fn network_change(
    state: LiveState,
    was_available: bool,
    available: bool,
) -> Option<NetworkAction> {
    match (state, was_available, available) {
        (LiveState::WaitingNetwork, _, true) => Some(NetworkAction::Refetch),
        (LiveState::Reconnecting(_), true, false) => Some(NetworkAction::Wait),
        (LiveState::Reconnecting(_) | LiveState::Failed, false, true) => {
            Some(NetworkAction::Refetch)
        }
        _ => None,
    }
}

/// Result of applying a fetched [`LivePlay`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// A newer fetch started meanwhile; this result is dropped.
    Stale,
    /// New stream in place; load [`LiveSession::stream_source`].
    Load,
    /// The room is no longer live.
    Offline(LiveStatus),
}

pub struct LiveSession {
    client: Client,
    room: LiveRoom,
    /// `None` while the room is not live.
    stream: Option<LiveStream>,
    status: LiveStatus,
    url_idx: usize,
    /// User-selected quality; `None` = highest the server gives.
    max_qn: Option<u32>,
    /// Re-fetches since the last stable play (see [`STABLE_PLAY`]).
    refreshes: u32,
    fetched_at: Instant,
    /// When the current entry's `FileLoaded` came; `None` until then.
    loaded_at: Option<Instant>,
    /// `loadfile` id of the stream last handed to mpv.
    current_entry: Option<i64>,
    /// Bumped by every fetch start; results of older fetches are dropped.
    generation: u64,
}

impl LiveSession {
    fn new(client: Client, room: LiveRoom, play: LivePlay) -> Self {
        let (stream, status) = match play {
            LivePlay::Live(s) => (Some(s), LiveStatus::Live),
            LivePlay::NotLive(status) => (None, status),
        };
        Self {
            client,
            room,
            stream,
            status,
            url_idx: 0,
            max_qn: None,
            refreshes: 0,
            fetched_at: Instant::now(),
            loaded_at: None,
            current_entry: None,
            generation: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_offline(client: Client) -> Self {
        let room = LiveRoom {
            room_id: 23929781,
            title: "fixture live".into(),
            cover: String::new(),
            uname: Some("fixture UP".into()),
            uid: 42,
            online: Some(100),
            status: LiveStatus::Offline,
            live_time: None,
        };
        Self::new(client, room, LivePlay::NotLive(LiveStatus::Offline))
    }

    pub fn client(&self) -> Client {
        self.client.clone()
    }

    pub fn room(&self) -> &LiveRoom {
        &self.room
    }

    pub fn max_qn(&self) -> Option<u32> {
        self.max_qn
    }

    /// Served quality, if live.
    pub fn qn(&self) -> Option<u32> {
        self.stream.as_ref().map(|s| s.qn)
    }

    /// Quality menu entries (descending), with web labels.
    pub fn quality_options(&self) -> Vec<(u32, String)> {
        self.stream
            .as_ref()
            .map(|s| {
                s.accept_qn
                    .iter()
                    .map(|q| (*q, quality_label(*q)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// State before anything was loaded: loading if live, else offline.
    pub fn initial_state(&self) -> LiveState {
        match self.stream {
            Some(_) => LiveState::Loading,
            None => LiveState::Offline(self.status),
        }
    }

    /// Status label text for `state`.
    pub fn status_text(&self, state: LiveState) -> String {
        status_text(state, self.stream.as_ref())
    }

    pub fn stream_source(&self) -> Option<StreamSource> {
        let stream = self.stream.as_ref()?;
        let url = stream.urls.get(self.url_idx)?.clone();
        Some(StreamSource {
            video_url: url,
            audio_url: None,
            title: self.room.title.clone(),
            start: None,
            user_agent: bili_api::DESKTOP_USER_AGENT.to_owned(),
            referrer: REFERER.to_owned(),
            extra_opts: Some(LIVE_OPTS.to_owned()),
        })
    }

    pub fn note_load(&mut self, playlist_entry_id: i64) {
        self.current_entry = Some(playlist_entry_id);
        self.loaded_at = None;
    }

    pub fn is_current_entry(&self, playlist_entry_id: i64) -> bool {
        self.current_entry == Some(playlist_entry_id)
    }

    /// Same rule as `VodSession::loaded_is_current`.
    pub fn loaded_is_current(&self, event_entry: Option<i64>) -> bool {
        event_entry.is_some() && self.current_entry == event_entry
    }

    /// The current entry loaded (`FileLoaded`). The budget is only reset
    /// when it ends after playing for [`STABLE_PLAY`] (decided in
    /// [`Self::on_stream_end`]).
    pub fn mark_playing(&mut self, now: Instant) {
        self.loaded_at = Some(now);
    }

    /// The current entry ended (EOF / error). Advances the candidate index
    /// for [`LiveRetry::NextUrl`] and counts a [`LiveRetry::Refresh`].
    pub fn on_stream_end(&mut self, now: Instant) -> LiveRetry {
        if let Some(loaded_at) = self.loaded_at.take()
            && now.saturating_duration_since(loaded_at) >= STABLE_PLAY
        {
            self.refreshes = 0;
        }
        let n_urls = self.stream.as_ref().map_or(0, |s| s.urls.len());
        let since = now.saturating_duration_since(self.fetched_at);
        let retry = end_decision(self.url_idx, n_urls, self.refreshes, since);
        self.count(retry);
        retry
    }

    /// A re-fetch failed (network / API error): next backoff step or give up.
    pub fn on_fetch_failed(&mut self) -> LiveRetry {
        let retry = refresh_decision(self.refreshes);
        self.count(retry);
        retry
    }

    fn count(&mut self, retry: LiveRetry) {
        match retry {
            LiveRetry::NextUrl => self.url_idx += 1,
            LiveRetry::Refresh { attempt, .. } => self.refreshes = attempt,
            LiveRetry::GiveUp => {}
        }
    }

    /// Manual retry after [`LiveState::Failed`] / [`LiveState::Offline`]:
    /// fresh budget. The caller then starts a fetch.
    pub fn reset_retries(&mut self) {
        self.refreshes = 0;
    }

    /// Start a fetch (reconnect, retry, or quality switch). Returns the
    /// generation its result must carry to [`Self::apply`].
    pub fn begin_fetch(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// User picked `qn`: later fetches (including reconnects) ask for it.
    pub fn begin_switch(&mut self, qn: u32) -> u64 {
        self.max_qn = Some(qn);
        self.begin_fetch()
    }

    /// A failed switch kept the old stream: later fetches ask for its
    /// quality cap again.
    pub fn restore_max_qn(&mut self, max_qn: Option<u32>) {
        self.max_qn = max_qn;
    }

    /// Drop the fetch in flight (waiting for the network): its result, if
    /// it still arrives, is stale.
    pub fn cancel_fetch(&mut self) {
        self.generation += 1;
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    /// Apply a fetch result started at `generation`.
    pub fn apply(&mut self, generation: u64, play: LivePlay, now: Instant) -> Applied {
        if !self.is_current(generation) {
            return Applied::Stale;
        }
        match play {
            LivePlay::Live(stream) => {
                self.stream = Some(stream);
                self.status = LiveStatus::Live;
                self.url_idx = 0;
                self.fetched_at = now;
                Applied::Load
            }
            LivePlay::NotLive(status) => {
                self.stream = None;
                self.status = status;
                self.url_idx = 0;
                Applied::Offline(status)
            }
        }
    }
}

/// Fetch room info and, if live, the stream. A room that is not live is a
/// valid result (the page shows it as offline).
pub async fn prepare(client: Client, room: LiveRoomRef) -> Result<LiveSession> {
    let info = client.live_room(&room).await.context("live room")?;
    let play = if info.status == LiveStatus::Live {
        client
            .live_stream(info.room_id, None)
            .await
            .context("live stream")?
    } else {
        LivePlay::NotLive(info.status)
    };
    match &play {
        LivePlay::Live(s) => tracing::info!(
            room_id = info.room_id,
            qn = s.qn,
            accept_qn = ?s.accept_qn,
            protocol = ?s.protocol,
            format = ?s.format,
            codec = ?s.codec,
            candidates = s.urls.len(),
            "live stream selected"
        ),
        LivePlay::NotLive(status) => {
            tracing::info!(room_id = info.room_id, ?status, "live room not live")
        }
    }
    Ok(LiveSession::new(client, info, play))
}

/// Web names of live quality ids (`g_qn_desc`, 2026-10-25).
pub fn quality_label(qn: u32) -> String {
    match qn {
        30000 => "杜比".into(),
        20000 => "4K".into(),
        15000 => "2K".into(),
        10000 => "原画".into(),
        400 => "蓝光".into(),
        250 => "超清".into(),
        150 => "高清".into(),
        80 => "流畅".into(),
        other => format!("qn {other}"),
    }
}

const NETWORK_WAIT_TEXT: &str = "网络已断开，等待恢复";

/// Live page header state. `opened_offline`: the room was not live when
/// the page opened (「未开播」); going offline later reads 「已下播」.
pub fn header_state_text(state: LiveState, opened_offline: bool) -> String {
    match state {
        LiveState::Loading => "加载中".into(),
        LiveState::Playing => "直播中".into(),
        LiveState::Buffering => "缓冲中…".into(),
        LiveState::Switching(qn) => format!("切换到{}…", quality_label(qn)),
        LiveState::Reconnecting(0) => "重连中".into(),
        LiveState::Reconnecting(n) => format!("重连中 {n}/{}", max_attempts()),
        LiveState::Offline(LiveStatus::Round) => "未开播（轮播中）".into(),
        LiveState::Offline(_) if opened_offline => "未开播".into(),
        LiveState::Offline(_) => "已下播".into(),
        LiveState::Failed => "连接失败".into(),
        LiveState::WaitingNetwork => NETWORK_WAIT_TEXT.into(),
    }
}

/// Structured info-line segments for the live info panel: room id, optional
/// concurrent viewers, popularity, cumulative viewers, and live duration (each wraps intact).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveInfoParts {
    pub room_id: String,
    pub popularity: Option<String>,
    pub concurrent: Option<String>,
    pub watched: Option<String>,
    pub elapsed: Option<String>,
}

/// Room panel info segments: room id, popularity, cumulative viewers and live duration (each
/// only when known). `now_unix` is read once per room refresh, so the
/// duration only moves with the 30 s refresh.
pub fn header_info_parts(
    room: &LiveRoom,
    now_unix: i64,
    audience: bili_live::LiveAudience,
) -> LiveInfoParts {
    let room_id = format!("房间号 {}", room.room_id);
    let popularity = room
        .online
        .map(|n| format!("人气 {}", crate::feed_model::format_views(n)));
    let elapsed = (room.status == LiveStatus::Live)
        .then_some(room.live_time.as_deref())
        .flatten()
        .and_then(|t| live_elapsed_minutes(t, now_unix))
        .map(live_elapsed_text);
    LiveInfoParts {
        room_id,
        popularity,
        concurrent: audience.online.map(online_text),
        watched: audience.watched.map(watched_text),
        elapsed,
    }
}

/// Room panel info line: room id, popularity, cumulative viewers and live duration (each
/// only when known). `now_unix` is read once per room refresh, so the
/// duration only moves with the 30 s refresh.
#[cfg_attr(not(test), allow(dead_code))]
pub fn header_info_text(
    room: &LiveRoom,
    now_unix: i64,
    audience: bili_live::LiveAudience,
) -> String {
    let parts = header_info_parts(room, now_unix, audience);
    let mut items = vec![parts.room_id];
    if let Some(concurrent) = parts.concurrent {
        items.push(concurrent);
    }
    if let Some(popularity) = parts.popularity {
        items.push(popularity);
    }
    if let Some(watched) = parts.watched {
        items.push(watched);
    }
    if let Some(elapsed) = parts.elapsed {
        items.push(elapsed);
    }
    items.join(" | ")
}

/// Platform-reported concurrent viewers from ONLINE_RANK_COUNT.online_count.
pub fn online_text(count: u64) -> String {
    format!("{} 人在线", crate::feed_model::format_views(count))
}

/// Cumulative viewers reported by WATCHED_CHANGE, not concurrent online users.
pub fn watched_text(count: u64) -> String {
    format!("累计 {} 人看过", crate::feed_model::format_views(count))
}

/// Whole minutes since `live_time` (`YYYY-MM-DD hh:mm:ss`, UTC+8 as the
/// server sends it). `None` for an unparsable time or one more than a
/// minute in the future; a small clock skew reads as 0.
pub fn live_elapsed_minutes(live_time: &str, now_unix: i64) -> Option<i64> {
    let start = parse_utc8(live_time)?;
    let secs = now_unix - start;
    if secs < -60 {
        return None;
    }
    Some(secs.max(0) / 60)
}

/// 「已开播 X 分钟」, with hours once it reaches an hour.
pub fn live_elapsed_text(minutes: i64) -> String {
    let (h, m) = (minutes / 60, minutes % 60);
    match (h, m) {
        (0, m) => format!("已开播 {m} 分钟"),
        (h, 0) => format!("已开播 {h} 小时"),
        (h, m) => format!("已开播 {h} 小时 {m} 分钟"),
    }
}

/// `YYYY-MM-DD hh:mm:ss` in UTC+8 → Unix seconds.
fn parse_utc8(s: &str) -> Option<i64> {
    let (date, time) = s.trim().split_once(' ')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, mo, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|p| p.parse::<i64>().ok());
    let (h, mi, sec) = (t.next()??, t.next()??, t.next()??);
    // The year bound keeps the day count far from overflow and drops a
    // zero date with a valid month.
    if d.next().is_some()
        || t.next().is_some()
        || !(1970..=9999).contains(&y)
        || !(1..=12).contains(&mo)
        || !(1..=31).contains(&day)
        || !(0..24).contains(&h)
        || !(0..60).contains(&mi)
        || !(0..61).contains(&sec)
    {
        return None;
    }
    let days = days_from_civil(y, mo, day);
    Some(days * 86_400 + h * 3600 + mi * 60 + sec - 8 * 3600)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn stream_line(s: &LiveStream) -> String {
    let format = match s.format {
        LiveFormat::Flv => "FLV",
        LiveFormat::Fmp4 => "fMP4",
    };
    let codec = match s.codec {
        LiveCodec::Avc => "AVC",
        LiveCodec::Hevc => "HEVC",
    };
    format!("{} · {format} · {codec}", quality_label(s.qn))
}

fn status_text(state: LiveState, stream: Option<&LiveStream>) -> String {
    let line = stream.map(stream_line).unwrap_or_else(|| "直播".into());
    match state {
        LiveState::Loading => format!("{line} · 加载中"),
        LiveState::Playing => line,
        LiveState::Buffering => format!("{line} · 缓冲中…"),
        LiveState::Switching(qn) => format!("切换到{}…", quality_label(qn)),
        LiveState::Reconnecting(0) => format!("{line} · 重连中"),
        LiveState::Reconnecting(n) => format!("{line} · 重连中 {n}/{}", max_attempts()),
        LiveState::Offline(LiveStatus::Round) => "未开播（轮播中）".into(),
        LiveState::Offline(_) => "主播已下播".into(),
        LiveState::Failed => "直播连接失败".into(),
        LiveState::WaitingNetwork => NETWORK_WAIT_TEXT.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::{ClientConfig, LiveProtocol};

    fn stream(qn: u32, urls: usize) -> LiveStream {
        LiveStream {
            qn,
            accept_qn: vec![10000, 400, 250],
            protocol: LiveProtocol::HttpStream,
            format: LiveFormat::Flv,
            codec: LiveCodec::Avc,
            urls: (0..urls)
                .map(|i| format!("https://cdn{i}.example.test/x"))
                .collect(),
        }
    }

    fn session(urls: usize) -> LiveSession {
        let room = LiveRoom {
            room_id: 23929781,
            title: "t".into(),
            cover: String::new(),
            uname: None,
            uid: 1,
            online: None,
            status: LiveStatus::Live,
            live_time: None,
        };
        LiveSession::new(
            Client::new(ClientConfig::default()).expect("client"),
            room,
            LivePlay::Live(stream(10000, urls)),
        )
    }

    fn refresh(attempt: u32, secs: u64) -> LiveRetry {
        LiveRetry::Refresh {
            delay: Duration::from_secs(secs),
            attempt,
        }
    }

    #[test]
    fn candidates_first_then_backoff_then_give_up() {
        let mut s = session(2);
        let now = Instant::now();
        assert_eq!(s.on_stream_end(now), LiveRetry::NextUrl);
        assert_eq!(s.url_idx, 1);
        assert_eq!(s.on_stream_end(now), refresh(1, 1));
        assert_eq!(s.on_fetch_failed(), refresh(2, 2));
        assert_eq!(s.on_fetch_failed(), refresh(3, 4));
        assert_eq!(s.on_fetch_failed(), refresh(4, 8));
        assert_eq!(s.on_fetch_failed(), LiveRetry::GiveUp);
        assert_eq!(s.on_stream_end(now), LiveRetry::GiveUp);
    }

    #[test]
    fn refreshed_stream_restarts_candidates() {
        let mut s = session(2);
        let now = Instant::now();
        assert_eq!(s.on_stream_end(now), LiveRetry::NextUrl);
        assert_eq!(s.on_stream_end(now), refresh(1, 1));
        let g = s.begin_fetch();
        assert_eq!(
            s.apply(g, LivePlay::Live(stream(10000, 2)), now),
            Applied::Load
        );
        assert_eq!(s.url_idx, 0);
        // Not started yet: the next refresh keeps counting.
        assert_eq!(s.on_stream_end(now), LiveRetry::NextUrl);
        assert_eq!(s.on_stream_end(now), refresh(2, 2));
    }

    #[test]
    fn stream_ending_right_after_load_keeps_counting() {
        let mut s = session(1);
        let t0 = Instant::now();
        assert_eq!(s.on_stream_end(t0), refresh(1, 1));
        s.note_load(1);
        s.mark_playing(t0);
        // Loaded, then broke after 1 s: not a stable start.
        assert_eq!(s.on_stream_end(t0 + Duration::from_secs(1)), refresh(2, 2));
        s.note_load(2);
        s.mark_playing(t0);
        assert_eq!(
            s.on_stream_end(t0 + STABLE_PLAY - Duration::from_millis(1)),
            refresh(3, 4)
        );
        s.note_load(3);
        s.mark_playing(t0);
        assert_eq!(s.on_stream_end(t0 + Duration::from_secs(2)), refresh(4, 8));
        s.note_load(4);
        s.mark_playing(t0);
        assert_eq!(
            s.on_stream_end(t0 + Duration::from_secs(3)),
            LiveRetry::GiveUp
        );
    }

    #[test]
    fn stream_that_played_long_enough_resets_budget() {
        let mut s = session(1);
        let t0 = Instant::now();
        assert_eq!(s.on_stream_end(t0), refresh(1, 1));
        assert_eq!(s.on_fetch_failed(), refresh(2, 2));
        s.note_load(1);
        s.mark_playing(t0);
        assert_eq!(s.on_stream_end(t0 + STABLE_PLAY), refresh(1, 1));
        // The load time is consumed: a later end of a new entry that never
        // loaded keeps counting.
        s.note_load(2);
        assert_eq!(
            s.on_stream_end(t0 + STABLE_PLAY + Duration::from_secs(60)),
            refresh(2, 2)
        );
    }

    #[test]
    fn expired_urls_refresh_directly() {
        let mut s = session(3);
        let later = s.fetched_at + STREAM_TTL + Duration::from_secs(1);
        assert_eq!(s.on_stream_end(later), refresh(1, 1));
        assert_eq!(s.url_idx, 0);
        assert_eq!(
            end_decision(0, 3, 0, Duration::from_secs(3499)),
            LiveRetry::NextUrl
        );
    }

    #[test]
    fn not_live_after_refresh_is_offline() {
        let mut s = session(1);
        assert_eq!(s.on_stream_end(Instant::now()), refresh(1, 1));
        let g = s.begin_fetch();
        assert_eq!(
            s.apply(g, LivePlay::NotLive(LiveStatus::Offline), Instant::now()),
            Applied::Offline(LiveStatus::Offline)
        );
        assert!(s.stream_source().is_none());
        assert_eq!(s.status, LiveStatus::Offline);
        assert_eq!(s.initial_state(), LiveState::Offline(LiveStatus::Offline));
        assert_eq!(s.status_text(LiveState::Offline(s.status)), "主播已下播");
    }

    #[test]
    fn stale_switch_result_is_dropped() {
        let mut s = session(1);
        let first = s.begin_switch(400);
        let second = s.begin_switch(250);
        assert_eq!(s.max_qn(), Some(250));
        assert!(!s.is_current(first));
        assert_eq!(
            s.apply(first, LivePlay::Live(stream(400, 1)), Instant::now()),
            Applied::Stale
        );
        assert_eq!(s.qn(), Some(10000));
        assert_eq!(
            s.apply(second, LivePlay::Live(stream(250, 1)), Instant::now()),
            Applied::Load
        );
        assert_eq!(s.qn(), Some(250));
        // A reconnect started later supersedes the switch too.
        let switch = s.begin_switch(400);
        let reconnect = s.begin_fetch();
        assert_eq!(
            s.apply(switch, LivePlay::Live(stream(400, 1)), Instant::now()),
            Applied::Stale
        );
        assert!(s.is_current(reconnect));
        s.restore_max_qn(Some(250));
        assert_eq!(s.max_qn(), Some(250));
    }

    #[test]
    fn manual_retry_restores_budget() {
        let mut s = session(1);
        for _ in 0..4 {
            s.on_fetch_failed();
        }
        assert_eq!(s.on_fetch_failed(), LiveRetry::GiveUp);
        s.reset_retries();
        assert_eq!(s.on_fetch_failed(), refresh(1, 1));
    }

    #[test]
    fn stream_source_is_single_muxed_url_with_live_options() {
        let mut s = session(2);
        s.on_stream_end(Instant::now());
        let src = s.stream_source().expect("source");
        assert_eq!(src.video_url, "https://cdn1.example.test/x");
        assert!(src.audio_url.is_none());
        assert!(src.start.is_none());
        assert_eq!(src.referrer, "https://live.bilibili.com/");
        assert_eq!(src.user_agent, bili_api::DESKTOP_USER_AGENT);
        assert_eq!(
            src.extra_opts.as_deref(),
            Some("demuxer-max-back-bytes=0,keep-open=no")
        );
        assert!(!format!("{src:?}").contains("example.test"));
    }

    #[test]
    fn end_file_and_file_loaded_match_the_current_entry() {
        let mut s = session(1);
        assert!(!s.is_current_entry(3));
        assert!(!s.loaded_is_current(None));
        assert!(!s.loaded_is_current(Some(3)));
        s.note_load(3);
        assert!(s.is_current_entry(3));
        assert!(!s.is_current_entry(2));
        assert!(s.loaded_is_current(Some(3)));
        assert!(!s.loaded_is_current(None));
        assert!(!s.loaded_is_current(Some(2)));
        s.note_load(4);
        assert!(!s.loaded_is_current(Some(3)));
        assert!(s.loaded_is_current(Some(4)));
    }

    #[test]
    fn file_loaded_applies_cached_stall_after_loading_or_reconnecting() {
        for state in [
            LiveState::Loading,
            LiveState::Reconnecting(0),
            LiveState::Reconnecting(2),
        ] {
            // CacheStall(true) before FileLoaded cannot buffer yet, but its
            // cached value must arm the watchdog once the entry is ready.
            assert_eq!(stall_transition(state, true), None);
            let ready = file_loaded_transition(state, true, true, false).expect("ready");
            assert_eq!(ready, LiveState::Buffering);
            assert_eq!(stall_expiry(ready, false), StallExpiry::Break);
            assert_eq!(stall_expiry(ready, true), StallExpiry::Rearm);
            // CacheStall(false) after readiness cancels the watchdog.
            let recovered = stall_transition(ready, false).expect("recovered");
            assert_eq!(recovered, LiveState::Playing);
            assert_eq!(stall_expiry(recovered, false), StallExpiry::Ignore);
        }
    }

    #[test]
    fn file_loaded_after_cache_recovery_stays_playing() {
        for state in [LiveState::Loading, LiveState::Reconnecting(1)] {
            // true -> false before readiness: only the latest cache value
            // is applied, so there is no stall watchdog to arm.
            assert_eq!(stall_transition(state, true), None);
            assert_eq!(stall_transition(state, false), None);
            let ready = file_loaded_transition(state, false, true, false).expect("ready");
            assert_eq!(ready, LiveState::Playing);
            assert_eq!(stall_expiry(ready, false), StallExpiry::Ignore);
        }
    }

    #[test]
    fn file_loaded_preserves_inflight_switch_until_new_stream_is_ready() {
        let switching = LiveState::Switching(400);
        for stalled in [true, false] {
            assert_eq!(
                file_loaded_transition(switching, stalled, true, true),
                Some(switching)
            );
            assert_eq!(stall_transition(switching, stalled), None);
        }
        // After the fetch completes, readiness belongs to the new stream.
        assert_eq!(
            file_loaded_transition(switching, true, true, false),
            Some(LiveState::Buffering)
        );
        assert_eq!(
            file_loaded_transition(switching, false, true, false),
            Some(LiveState::Playing)
        );
    }

    #[test]
    fn file_loaded_ignores_stale_entries_with_cached_stall() {
        let mut s = session(1);
        s.note_load(3);
        s.note_load(4);
        for state in [
            LiveState::Loading,
            LiveState::Reconnecting(2),
            LiveState::Switching(400),
        ] {
            for stalled in [true, false] {
                for switch_inflight in [true, false] {
                    assert_eq!(
                        file_loaded_transition(
                            state,
                            stalled,
                            s.loaded_is_current(Some(3)),
                            switch_inflight,
                        ),
                        None
                    );
                }
            }
            assert_eq!(
                file_loaded_transition(state, true, s.loaded_is_current(Some(4)), false),
                Some(LiveState::Buffering)
            );
        }
    }

    #[test]
    fn file_loaded_unknown_unregistered_or_terminal_state_cannot_restore_readiness() {
        let mut s = session(1);
        for entry in [None, Some(4)] {
            assert_eq!(
                file_loaded_transition(LiveState::Loading, true, s.loaded_is_current(entry), false),
                None,
            );
        }
        s.note_load(4);
        for state in [
            LiveState::Failed,
            LiveState::WaitingNetwork,
            LiveState::Offline(LiveStatus::Offline),
            LiveState::Offline(LiveStatus::Round),
        ] {
            for entry in [None, Some(3), Some(4)] {
                for stalled in [false, true] {
                    for inflight in [false, true] {
                        assert_eq!(
                            file_loaded_transition(
                                state,
                                stalled,
                                s.loaded_is_current(entry),
                                inflight,
                            ),
                            None
                        );
                    }
                }
            }
        }
        for state in [
            LiveState::Loading,
            LiveState::Reconnecting(1),
            LiveState::Switching(400),
        ] {
            assert_eq!(
                file_loaded_transition(state, true, s.loaded_is_current(None), false),
                None
            );
            assert_eq!(
                file_loaded_transition(state, false, s.loaded_is_current(Some(4)), false),
                Some(LiveState::Playing)
            );
        }
        assert!(
            s.loaded_at.is_none(),
            "rejected events do not establish a stable-play anchor"
        );
        assert_eq!(s.refreshes, 0);
    }

    #[test]
    fn cache_stall_buffers_only_while_playing() {
        use LiveState::*;
        assert_eq!(stall_transition(Playing, true), Some(Buffering));
        assert_eq!(stall_transition(Buffering, false), Some(Playing));
        assert_eq!(stall_transition(Playing, false), None);
        assert_eq!(stall_transition(Buffering, true), None);
        for other in [
            Loading,
            Switching(400),
            Reconnecting(0),
            Reconnecting(2),
            Offline(LiveStatus::Offline),
            Failed,
            WaitingNetwork,
        ] {
            assert_eq!(stall_transition(other, true), None, "{other:?}");
            assert_eq!(stall_transition(other, false), None, "{other:?}");
        }
    }

    #[test]
    fn stall_timeout_breaks_unless_paused_or_cancelled() {
        assert_eq!(
            stall_expiry(LiveState::Buffering, false),
            StallExpiry::Break
        );
        assert_eq!(stall_expiry(LiveState::Buffering, true), StallExpiry::Rearm);
        assert_eq!(stall_expiry(LiveState::Playing, false), StallExpiry::Ignore);
        assert_eq!(
            stall_expiry(LiveState::Reconnecting(1), false),
            StallExpiry::Ignore
        );
    }

    #[test]
    fn stall_timeout_follows_the_stream_end_path() {
        // The watchdog feeds `on_stream_end`: candidates, then backoff,
        // and a stream that played long enough before stalling starts over.
        let mut s = session(2);
        let t0 = Instant::now();
        s.note_load(1);
        s.mark_playing(t0);
        assert_eq!(s.on_stream_end(t0 + STALL_TIMEOUT), LiveRetry::NextUrl);
        s.note_load(2);
        s.mark_playing(t0);
        assert_eq!(s.on_stream_end(t0 + STALL_TIMEOUT), refresh(1, 1));
        assert_eq!(s.on_fetch_failed(), refresh(2, 2));
        let g = s.begin_fetch();
        s.apply(g, LivePlay::Live(stream(10000, 1)), t0);
        s.note_load(3);
        s.mark_playing(t0);
        // Played 15 s, then stalled for 10 s: 25 s since load, budget resets.
        assert_eq!(
            s.on_stream_end(t0 + Duration::from_secs(15) + STALL_TIMEOUT),
            refresh(1, 1)
        );
    }

    #[test]
    fn network_loss_waits_only_while_reconnecting() {
        use LiveState::*;
        assert_eq!(
            network_change(Reconnecting(0), true, false),
            Some(NetworkAction::Wait)
        );
        assert_eq!(
            network_change(Reconnecting(2), true, false),
            Some(NetworkAction::Wait)
        );
        // Already waiting, or playing (the stall watchdog decides), or
        // nothing to retry: no action.
        for state in [
            WaitingNetwork,
            Loading,
            Playing,
            Buffering,
            Switching(400),
            Failed,
            Offline(LiveStatus::Offline),
        ] {
            assert_eq!(network_change(state, true, false), None, "{state:?}");
        }
    }

    #[test]
    fn network_back_refetches_unless_offline_or_playing() {
        use LiveState::*;
        for state in [WaitingNetwork, Reconnecting(0), Reconnecting(3), Failed] {
            assert_eq!(
                network_change(state, false, true),
                Some(NetworkAction::Refetch),
                "{state:?}"
            );
        }
        for state in [
            Offline(LiveStatus::Offline),
            Offline(LiveStatus::Round),
            Loading,
            Playing,
            Buffering,
            Switching(400),
        ] {
            assert_eq!(network_change(state, false, true), None, "{state:?}");
        }
    }

    #[test]
    fn repeated_network_signals_are_no_ops() {
        use LiveState::*;
        let all = [
            Loading,
            Playing,
            Buffering,
            Switching(400),
            Reconnecting(0),
            Reconnecting(3),
            Offline(LiveStatus::Offline),
            Failed,
        ];
        // true -> true (DHCP renew, IPv6 RA, VPN): must not restart the
        // fetch with a fresh budget, or backoff never reaches Failed.
        for state in all {
            assert_eq!(network_change(state, true, true), None, "{state:?}");
        }
        // false -> false: already handled by the first loss.
        for state in all.into_iter().chain([WaitingNetwork]) {
            assert_eq!(network_change(state, false, false), None, "{state:?}");
        }
        // WaitingNetwork means a retry saw no network: "available" is a
        // recovery even if the previous signal already said so.
        assert_eq!(
            network_change(WaitingNetwork, true, true),
            Some(NetworkAction::Refetch)
        );
    }

    #[test]
    fn network_back_resets_budget_and_drops_old_fetch() {
        // Budget used up (Failed); the refetch on network-up starts over.
        let mut s = session(1);
        for _ in 0..4 {
            s.on_fetch_failed();
        }
        assert_eq!(s.on_fetch_failed(), LiveRetry::GiveUp);
        let old = s.begin_fetch();
        // Waiting drops the fetch in flight.
        s.cancel_fetch();
        assert_eq!(
            s.apply(old, LivePlay::Live(stream(400, 1)), Instant::now()),
            Applied::Stale
        );
        s.reset_retries();
        let g = s.begin_fetch();
        assert!(s.is_current(g));
        assert_eq!(s.on_fetch_failed(), refresh(1, 1));
    }

    #[test]
    fn header_texts() {
        assert_eq!(header_state_text(LiveState::Playing, false), "直播中");
        assert_eq!(header_state_text(LiveState::Buffering, false), "缓冲中…");
        assert_eq!(
            header_state_text(LiveState::Reconnecting(0), false),
            "重连中"
        );
        assert_eq!(
            header_state_text(LiveState::Reconnecting(3), false),
            "重连中 3/4"
        );
        assert_eq!(
            header_state_text(LiveState::Offline(LiveStatus::Offline), true),
            "未开播"
        );
        assert_eq!(
            header_state_text(LiveState::Offline(LiveStatus::Offline), false),
            "已下播"
        );
        assert_eq!(
            header_state_text(LiveState::Offline(LiveStatus::Round), false),
            "未开播（轮播中）"
        );
        assert_eq!(header_state_text(LiveState::Failed, false), "连接失败");
        assert_eq!(
            header_state_text(LiveState::WaitingNetwork, false),
            "网络已断开，等待恢复"
        );
    }

    #[test]
    fn online_count_uses_shared_number_format_and_explicit_units() {
        assert_eq!(online_text(0), "0 人在线");
        assert_eq!(online_text(137), "137 人在线");
        assert_eq!(online_text(9_999), "9999 人在线");
        assert_eq!(online_text(11_072), "1.1万 人在线");
        assert_eq!(online_text(123_456), "12.3万 人在线");
    }

    #[test]
    fn header_info_keeps_three_metrics_independent_and_hides_unknown_fields() {
        let mut room = session(1).room().clone();
        room.online = Some(451_301);
        room.live_time = None;
        let audience = bili_live::LiveAudience {
            online: Some(11_072),
            watched: Some(29_210),
        };
        let before = header_info_parts(&room, 0, audience);
        assert_eq!(before.concurrent.as_deref(), Some("1.1万 人在线"));
        assert_eq!(before.popularity.as_deref(), Some("人气 45.1万"));
        assert_eq!(before.watched.as_deref(), Some("累计 2.9万 人看过"));
        assert_eq!(
            header_info_text(&room, 0, audience),
            "房间号 23929781 | 1.1万 人在线 | 人气 45.1万 | 累计 2.9万 人看过"
        );
        room.online = Some(900_000);
        let after = header_info_parts(&room, 0, audience);
        assert_eq!(after.concurrent, before.concurrent);
        assert_eq!(after.watched, before.watched);
        assert_ne!(after.popularity, before.popularity);
        room.online = None;
        assert_eq!(
            header_info_text(&room, 0, bili_live::LiveAudience::default()),
            "房间号 23929781"
        );
        assert_eq!(
            header_info_text(
                &room,
                0,
                bili_live::LiveAudience {
                    online: Some(0),
                    watched: None
                }
            ),
            "房间号 23929781 | 0 人在线"
        );
        assert_eq!(
            header_info_text(
                &room,
                0,
                bili_live::LiveAudience {
                    online: None,
                    watched: Some(0)
                }
            ),
            "房间号 23929781 | 累计 0 人看过"
        );
    }

    #[test]
    fn watched_count_has_explicit_units() {
        assert_eq!(watched_text(0), "累计 0 人看过");
        assert_eq!(watched_text(42), "累计 42 人看过");
        assert_eq!(watched_text(12_345), "累计 1.2万 人看过");
    }

    #[test]
    fn header_info_line() {
        let mut room = session(1).room().clone();
        room.online = None;
        room.live_time = None;
        assert_eq!(
            header_info_text(&room, 0, bili_live::LiveAudience::default()),
            "房间号 23929781"
        );
        room.online = Some(123_456);
        room.status = LiveStatus::Live;
        // 2026-11-10 17:43:18 UTC+8 = 09:43:18 UTC.
        room.live_time = Some("2026-11-10 17:43:18".into());
        let start = 1_794_303_798;
        assert_eq!(
            header_info_text(
                &room,
                start + 42 * 60 + 59,
                bili_live::LiveAudience {
                    online: Some(137),
                    watched: Some(12_345)
                }
            ),
            "房间号 23929781 | 137 人在线 | 人气 12.3万 | 累计 1.2万 人看过 | 已开播 42 分钟"
        );
        // Not live: no duration even with a stale live_time.
        room.status = LiveStatus::Round;
        assert_eq!(
            header_info_text(&room, start + 600, bili_live::LiveAudience::default()),
            "房间号 23929781 | 人气 12.3万"
        );
    }

    #[test]
    fn live_elapsed_parses_utc8_and_formats() {
        let start = 1_794_303_798;
        assert_eq!(live_elapsed_minutes("2026-11-10 17:43:18", start), Some(0));
        assert_eq!(
            live_elapsed_minutes("2026-11-10 17:43:18", start + 3 * 3600 + 61),
            Some(181)
        );
        // Small skew reads as 0; clearly in the future is unknown.
        assert_eq!(
            live_elapsed_minutes("2026-11-10 17:43:18", start - 30),
            Some(0)
        );
        assert_eq!(
            live_elapsed_minutes("2026-11-10 17:43:18", start - 120),
            None
        );
        for bad in [
            "",
            "0000-00-00 00:00:00",
            "2026-13-01 00:00:00",
            "0000-01-01 00:00:00",
            "999999999999999999-01-01 00:00:00",
            "2026-11-10",
            "x",
        ] {
            assert_eq!(live_elapsed_minutes(bad, start), None, "{bad}");
        }
        // Leap day and the year boundary go through the civil conversion.
        assert_eq!(parse_utc8("2024-02-29 08:00:00"), Some(1_709_164_800));
        assert_eq!(parse_utc8("1970-01-01 08:00:00"), Some(0));
        assert_eq!(live_elapsed_text(0), "已开播 0 分钟");
        assert_eq!(live_elapsed_text(59), "已开播 59 分钟");
        assert_eq!(live_elapsed_text(120), "已开播 2 小时");
        assert_eq!(live_elapsed_text(125), "已开播 2 小时 5 分钟");
    }

    #[test]
    fn quality_labels_and_status_text() {
        let names: Vec<String> = [30000, 20000, 15000, 10000, 400, 250, 150, 80, 7]
            .into_iter()
            .map(quality_label)
            .collect();
        assert_eq!(
            names,
            [
                "杜比", "4K", "2K", "原画", "蓝光", "超清", "高清", "流畅", "qn 7"
            ]
        );
        let s = session(1);
        assert_eq!(s.status_text(LiveState::Playing), "原画 · FLV · AVC");
        assert_eq!(
            s.status_text(LiveState::Buffering),
            "原画 · FLV · AVC · 缓冲中…"
        );
        assert_eq!(
            s.status_text(LiveState::Reconnecting(2)),
            "原画 · FLV · AVC · 重连中 2/4"
        );
        assert_eq!(s.status_text(LiveState::Switching(400)), "切换到蓝光…");
        assert_eq!(
            s.status_text(LiveState::WaitingNetwork),
            "网络已断开，等待恢复"
        );
        assert_eq!(
            s.quality_options(),
            vec![
                (10000, "原画".to_owned()),
                (400, "蓝光".to_owned()),
                (250, "超清".to_owned())
            ]
        );
    }
}
