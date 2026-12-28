//! Live danmaku feed: arrival time → video time, drop rules, synthetic ids
//! and the bounded windows handed to the danmaku layer.
//!
//! Pure logic: no GTK, no tokio, no mpv. The caller supplies a clock
//! snapshot ([`ClockNow`]) and the layer clock's `pos_at`, so tests drive it
//! with fake clocks.
//!
//! Time rule (`live-danmaku-events.md`, `frame-pacing.md` rule 2): an
//! event's `received` instant is mapped onto the `glib::monotonic_time()`
//! base through one `(Instant, µs)` pair taken at the same moment. Accepted
//! events receive a small lead (`LIVE_LEAD_US`, clamped to at least
//! `LIVE_MIN_LEAD_US` ahead of `now.us`) before mapping onto the video clock
//! with `pos_at`, so comments enter the renderer's lookahead window and slide
//! in smoothly from the right edge. Only that video time is used for layout
//! and position; `sent_unix_ms` is never read.
//!
//! Drop rule (PRD L2a): events whose unshifted arrival precedes the last time
//! the clock started running (paused, stalled, or a new file without its first
//! frame) are dropped, even if they are only drained after the clock resumed.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use bili_live::{DanmakuMode, LiveCommand, LiveDanmakuEmotes, LiveDanmakuEvent, LiveSender};
use danmaku::{
    Danmaku, DanmakuEmote, DanmakuRich, DanmakuSegment, Kind, Layouter, Placed, TextMeasure,
};

/// Comments waiting for a layout job; beyond this the oldest are dropped.
pub const PENDING_CAP: usize = 512;
/// Extra time a comment stays in the windows after it left the screen.
pub const EXPIRY_SLACK_MS: u32 = 1000;
/// Standard lead time (µs) added to a live comment's arrival timestamp so it
/// lands inside the renderer's lookahead window (pre-rasterized before live)
/// and enters smoothly from the right edge.
pub const LIVE_LEAD_US: i64 = 250_000;
/// Minimum lead time (µs) ahead of `now.us` when draining a delayed arrival,
/// keeping late events inside the lookahead window instead of spawning mid-screen.
pub const LIVE_MIN_LEAD_US: i64 = 150_000;

const _: () = assert!(LIVE_MIN_LEAD_US > 0 && LIVE_LEAD_US > LIVE_MIN_LEAD_US);

/// One instant expressed in both monotonic time bases, read back to back.
#[derive(Debug, Clone, Copy)]
pub struct ClockNow {
    pub inst: Instant,
    /// `glib::monotonic_time()` µs (the danmaku clock's time base).
    pub us: i64,
}

/// Counters for diagnostics (never the danmaku text).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeedCounts {
    pub received: u64,
    /// Arrived while the video clock was not running.
    pub dropped_stopped: u64,
    /// Dropped because [`PENDING_CAP`] was exceeded.
    pub pending_dropped: u64,
    pub placed: u64,
    /// Laid out but got no lane (or empty text).
    pub lane_full: u64,
}

#[derive(Debug)]
pub struct LiveFeed {
    /// Next synthetic id; never reset so bitmap / SDF cache keys never repeat.
    next_id: u64,
    /// Arrivals before this µs are dropped; `i64::MAX` while the clock stops.
    accept_from_us: i64,
    /// Last assigned video time, keeps `time_ms` non-decreasing.
    last_time_ms: u32,
    pending: VecDeque<Danmaku>,
    /// Laid-out input kept for a relayout after a settings change.
    raw: VecDeque<Danmaku>,
    window: VecDeque<Placed>,
    counts: FeedCounts,
    /// The logged-in viewer's uid; their echoed comments are `own`.
    own_uid: Option<u64>,
}

impl Default for LiveFeed {
    fn default() -> Self {
        Self::new(None)
    }
}

/// A live comment is the viewer's own: a logged-in uid equal to the
/// sender's (never when logged out or the sender is unknown).
pub fn is_own(own_uid: Option<u64>, sender: Option<&LiveSender>) -> bool {
    own_uid.is_some_and(|uid| uid != 0 && sender.is_some_and(|s| s.uid == uid))
}

/// Map a live comment's emotes for the video overlay.
///
/// Returns `None` when the event is a standalone big emote with
/// `in_player_area == false` (it stays in the right-hand chat list only).
/// Otherwise returns `(rich, prefetch_urls)`.
pub fn to_danmaku_rich(
    text: &str,
    emotes: &LiveDanmakuEmotes,
) -> Option<(Option<Arc<DanmakuRich>>, Vec<String>)> {
    match emotes {
        LiveDanmakuEmotes::None => Some((None, Vec::new())),
        LiveDanmakuEmotes::Big(em) => {
            if !em.in_player_area {
                return None;
            }
            let url = em.url.clone();
            let rich = DanmakuRich::Big {
                emote: DanmakuEmote {
                    url: url.clone(),
                    width: em.width,
                    height: em.height,
                },
                fallback: text.to_owned(),
            };
            Some((Some(Arc::new(rich)), vec![url]))
        }
        LiveDanmakuEmotes::Inline(list) => {
            let mut sorted: Vec<_> = list
                .iter()
                .filter(|e| e.in_player_area && !e.text.is_empty() && !e.url.is_empty())
                .collect();
            if sorted.is_empty() {
                return Some((None, Vec::new()));
            }
            sorted.sort_by_key(|e| std::cmp::Reverse(e.text.len()));
            let mut segs = Vec::new();
            let mut urls = Vec::new();
            let mut plain_start = 0usize;
            let mut pos = 0usize;
            let mut matched = false;
            while pos < text.len() {
                if let Some(em) = sorted.iter().find(|e| text[pos..].starts_with(&e.text)) {
                    if pos > plain_start {
                        segs.push(DanmakuSegment::Text(text[plain_start..pos].to_owned()));
                    }
                    if !urls.contains(&em.url) {
                        urls.push(em.url.clone());
                    }
                    segs.push(DanmakuSegment::Emote {
                        text: em.text.clone(),
                        emote: DanmakuEmote {
                            url: em.url.clone(),
                            width: em.width,
                            height: em.height,
                        },
                    });
                    pos += em.text.len();
                    plain_start = pos;
                    matched = true;
                } else if let Some(ch) = text[pos..].chars().next() {
                    pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            if !matched {
                return Some((None, Vec::new()));
            }
            if plain_start < text.len() {
                segs.push(DanmakuSegment::Text(text[plain_start..].to_owned()));
            }
            Some((Some(Arc::new(DanmakuRich::Inline(segs))), urls))
        }
    }
}

impl LiveFeed {
    /// `own_uid`: the logged-in viewer's uid (`None` when logged out).
    pub fn new(own_uid: Option<u64>) -> Self {
        Self {
            own_uid,
            next_id: 1,
            accept_from_us: i64::MAX,
            last_time_ms: 0,
            pending: VecDeque::new(),
            raw: VecDeque::new(),
            window: VecDeque::new(),
            counts: FeedCounts::default(),
        }
    }

    pub fn counts(&self) -> FeedCounts {
        self.counts
    }

    /// Tracks whether the video clock is running. Only a stopped → running
    /// edge moves the accept point, so repeated `true` calls are harmless.
    pub fn set_running(&mut self, running: bool, now_us: i64) {
        if !running {
            self.accept_from_us = i64::MAX;
        } else if self.accept_from_us == i64::MAX {
            self.accept_from_us = now_us;
        }
    }

    /// Danmaku turned back on: accept only arrivals from `now_us` (or from
    /// the clock's next start), even if the clock kept running while off.
    pub fn restart_accept(&mut self, running: bool, now_us: i64) {
        self.accept_from_us = i64::MAX;
        self.set_running(running, now_us);
    }

    /// Converts `events` (drained, arrival order) into pending comments and
    /// returns deduplicated emote URLs to prefetch for the video overlay.
    pub fn ingest(
        &mut self,
        events: &mut Vec<LiveDanmakuEvent>,
        now: ClockNow,
        pos_at: impl Fn(i64) -> f64,
    ) -> Vec<String> {
        let min_target_us = now.us.saturating_add(LIVE_MIN_LEAD_US);
        let mut prefetch_urls = Vec::new();
        for ev in events.drain(..) {
            self.counts.received += 1;
            let age_us = now.inst.saturating_duration_since(ev.received).as_micros();
            let raw_t_us = now
                .us
                .saturating_sub(i64::try_from(age_us).unwrap_or(i64::MAX));
            if raw_t_us < self.accept_from_us {
                self.counts.dropped_stopped += 1;
                continue;
            }
            let Some((rich, urls)) = to_danmaku_rich(&ev.text, &ev.emotes) else {
                // Big emote flagged `in_player_area = false`: chat list only.
                continue;
            };
            for url in urls {
                if !prefetch_urls.contains(&url) {
                    prefetch_urls.push(url);
                }
            }
            let target_us = raw_t_us.saturating_add(LIVE_LEAD_US).max(min_target_us);
            let ms = (pos_at(target_us) * 1000.0)
                .round()
                .clamp(0.0, f64::from(u32::MAX)) as u32;
            let time_ms = ms.max(self.last_time_ms);
            self.last_time_ms = time_ms;
            let id = self.next_id;
            self.next_id += 1;
            let own = is_own(self.own_uid, ev.sender.as_ref());
            if self.pending.len() >= PENDING_CAP {
                self.pending.pop_front();
                self.counts.pending_dropped += 1;
            }
            self.pending.push_back(Danmaku {
                id,
                time_ms,
                kind: match ev.mode {
                    DanmakuMode::Scroll => Kind::Scroll,
                    DanmakuMode::Top => Kind::Top,
                    DanmakuMode::Bottom => Kind::Bottom,
                },
                color: ev.color,
                size: ev.font_size.min(255) as u8,
                text: ev.text,
                weight: 0,
                mid_hash: String::new(),
                own,
                rich,
            });
        }
        prefetch_urls
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Hands every pending comment to a layout job.
    pub fn take_pending(&mut self) -> Vec<Danmaku> {
        self.pending.drain(..).collect()
    }

    /// Takes a finished layout job: `raw` is its input, `placed` its output.
    /// Then trims both windows at video position `now_pos_ms`; `max_dur_ms`
    /// is the longest on-screen duration of the current layout config.
    pub fn accept_placed(
        &mut self,
        raw: Vec<Danmaku>,
        placed: Vec<Placed>,
        now_pos_ms: u32,
        max_dur_ms: u32,
    ) {
        self.counts.placed += placed.len() as u64;
        self.counts.lane_full += raw.len().saturating_sub(placed.len()) as u64;
        self.raw.extend(raw);
        self.window.extend(placed);
        self.trim(now_pos_ms, max_dur_ms);
    }

    /// Replaces the window with a relayout of [`Self::raw_items`].
    pub fn replace_window(&mut self, placed: Vec<Placed>, now_pos_ms: u32, max_dur_ms: u32) {
        self.window = placed.into();
        self.trim(now_pos_ms, max_dur_ms);
    }

    /// Drops comments that left the screen more than [`EXPIRY_SLACK_MS`] ago.
    pub fn trim(&mut self, now_pos_ms: u32, max_dur_ms: u32) {
        let gone = |start: u32, dur: u32| {
            start.saturating_add(dur).saturating_add(EXPIRY_SLACK_MS) < now_pos_ms
        };
        // Start times are sorted; a longer earlier comment may outlive a later
        // one, so stop at the first one still alive rather than filtering.
        while self
            .window
            .front()
            .is_some_and(|p| gone(p.time_ms, p.duration_ms))
        {
            self.window.pop_front();
        }
        while self
            .raw
            .front()
            .is_some_and(|d| gone(d.time_ms, max_dur_ms))
        {
            self.raw.pop_front();
        }
    }

    /// The current window for the renderer, sorted by `time_ms`.
    pub fn window_items(&self) -> Arc<[Placed]> {
        debug_assert!(
            self.window
                .iter()
                .zip(self.window.iter().skip(1))
                .all(|(a, b)| a.time_ms <= b.time_ms),
            "live window not sorted by time_ms"
        );
        self.window.iter().cloned().collect()
    }

    pub fn window_len(&self) -> usize {
        self.window.len()
    }

    pub fn raw_len(&self) -> usize {
        self.raw.len()
    }

    /// Input for a relayout after a settings change.
    pub fn raw_items(&self) -> Vec<Danmaku> {
        self.raw.iter().cloned().collect()
    }

    /// New file: forget every comment and stop accepting until the clock
    /// runs again. Ids keep counting.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.raw.clear();
        self.window.clear();
        self.last_time_ms = 0;
        self.accept_from_us = i64::MAX;
    }
}

/// `BILINUX_LIVE_DM_FLOOD` upper bound, events per second.
pub const FLOOD_MAX_RATE: u32 = 20_000;
/// Flood producer ticks per second (one `push_batch` each).
pub const FLOOD_TICKS_PER_SEC: u32 = 10;

/// Parses `BILINUX_LIVE_DM_FLOOD`: a rate in `1..=FLOOD_MAX_RATE`.
pub fn parse_flood_rate(value: &str) -> Option<u32> {
    value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|r| (1..=FLOOD_MAX_RATE).contains(r))
}

/// Events in flood tick `tick` (from 0). Spreads the remainder of
/// `rate / FLOOD_TICKS_PER_SEC` so every second carries exactly `rate`.
pub fn flood_count(rate: u32, tick: u64) -> usize {
    let per = u64::from(FLOOD_TICKS_PER_SEC);
    let rate = u64::from(rate);
    let n = rate * (tick % per + 1) / per - rate * (tick % per) / per;
    n as usize
}

/// Mostly white, as in real rooms.
const FLOOD_COLORS: [u32; 6] = [0xffffff, 0xffffff, 0xffffff, 0xfe0302, 0x00cd00, 0xffd302];

/// `n` synthetic events numbered from `first_seq`: fixed ASCII text of
/// varying length, about 80% scrolling, the rest top / bottom, from 100
/// fixed ASCII senders.
pub fn flood_batch(first_seq: u64, n: usize, received: Instant) -> Vec<LiveDanmakuEvent> {
    (first_seq..first_seq + n as u64)
        .map(|seq| LiveDanmakuEvent {
            text: format!("flood {seq:06}{}", " ab".repeat((seq % 9) as usize)),
            mode: match seq % 10 {
                8 => DanmakuMode::Top,
                9 => DanmakuMode::Bottom,
                _ => DanmakuMode::Scroll,
            },
            font_size: 25,
            color: FLOOD_COLORS[(seq % FLOOD_COLORS.len() as u64) as usize],
            sent_unix_ms: None,
            received,
            source: LiveCommand::DanmuMsg,
            sender: Some(LiveSender {
                uid: seq % 100 + 1,
                uname: format!("flood{:02}", seq % 100),
            }),
            emotes: LiveDanmakuEmotes::None,
        })
        .collect()
}

/// Places `items` (non-decreasing `time_ms`) on `layouter`'s lanes.
pub fn layout_batch(
    layouter: &mut Layouter,
    items: &[Danmaku],
    measure: &dyn TextMeasure,
) -> Vec<Placed> {
    items
        .iter()
        .filter_map(|d| layouter.place(d, measure))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use danmaku::LayoutConfig;

    use super::*;

    fn ev(received: Instant, mode: DanmakuMode, font_size: u32, color: u32) -> LiveDanmakuEvent {
        LiveDanmakuEvent {
            text: "test".into(),
            mode,
            font_size,
            color,
            sent_unix_ms: None,
            received,
            source: LiveCommand::DanmuMsg,
            sender: None,
            emotes: LiveDanmakuEmotes::None,
        }
    }

    fn scroll(received: Instant) -> LiveDanmakuEvent {
        ev(received, DanmakuMode::Scroll, 25, 0xffffff)
    }

    /// Video position 100 s at µs 10_000_000, advancing at rate 1.
    fn linear(t_us: i64) -> f64 {
        100.0 + (t_us - 10_000_000) as f64 / 1e6
    }

    fn running_feed() -> LiveFeed {
        let mut f = LiveFeed::new(None);
        f.set_running(true, 0);
        f
    }

    #[test]
    fn arrival_maps_onto_the_video_clock_with_lead_and_spacing() {
        let base = Instant::now();
        // 100 ms batch drained at now.us = 10_000_000 (video pos = 100_000 ms).
        let now = ClockNow {
            inst: base + Duration::from_millis(100),
            us: 10_000_000,
        };
        let mut f = running_feed();
        let mut evs = vec![
            ev(base, DanmakuMode::Scroll, 25, 0xffffff),
            ev(
                base + Duration::from_millis(40),
                DanmakuMode::Top,
                25,
                0xffffff,
            ),
            ev(
                base + Duration::from_millis(100),
                DanmakuMode::Bottom,
                25,
                0xffffff,
            ),
        ];
        f.ingest(&mut evs, now, linear);
        let times: Vec<u32> = f.take_pending().iter().map(|d| d.time_ms).collect();
        // Relative 40 ms / 60 ms spacing is preserved, 150..=250 ms ahead of now.
        assert_eq!(times, [100_150, 100_190, 100_250]);
    }

    #[test]
    fn late_arrival_clamps_to_min_lead() {
        let base = Instant::now();
        let now = ClockNow {
            inst: base + Duration::from_millis(500),
            us: 10_000_000,
        };
        let mut f = running_feed();
        // Ages 500 ms and 200 ms both exceed LIVE_LEAD_US - LIVE_MIN_LEAD_US (100 ms),
        // so both clamp to now.us + LIVE_MIN_LEAD_US = 10_150_000 (100_150 ms).
        f.ingest(
            &mut vec![scroll(base), scroll(base + Duration::from_millis(300))],
            now,
            linear,
        );
        let times: Vec<u32> = f.take_pending().iter().map(|d| d.time_ms).collect();
        assert_eq!(times, [100_150, 100_150]);
    }

    #[test]
    fn drop_check_uses_unshifted_arrival_time() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let mut f = LiveFeed::new(None);
        f.set_running(true, 1_000_000);
        let now = ClockNow {
            inst: at(1050),
            us: 1_050_000,
        };
        // raw_t_us = 900_000 < accept_from_us (1_000_000), even though
        // raw_t_us + LIVE_LEAD_US (1_150_000) >= accept_from_us: must drop.
        // raw_t_us = 1_000_000 == accept_from_us: accepted with lead.
        f.ingest(&mut vec![scroll(at(900)), scroll(at(1000))], now, linear);
        assert_eq!(f.counts().dropped_stopped, 1);
        let got = f.take_pending();
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].time_ms,
            (linear(1_000_000 + LIVE_LEAD_US) * 1000.0).round() as u32
        );
    }

    #[test]
    fn lead_scales_with_playback_rate() {
        let base = Instant::now();
        let now = ClockNow {
            inst: base + Duration::from_millis(200),
            us: 10_000_000,
        };
        let at_rate = |rate: f64| move |t_us: i64| 100.0 + (t_us - 10_000_000) as f64 / 1e6 * rate;

        // 1.5x: aged event -> +150 ms * 1.5 = +225 ms; fresh event -> +250 ms * 1.5 = +375 ms.
        let mut f = running_feed();
        f.ingest(
            &mut vec![scroll(base), scroll(base + Duration::from_millis(200))],
            now,
            at_rate(1.5),
        );
        let times: Vec<u32> = f.take_pending().iter().map(|d| d.time_ms).collect();
        assert_eq!(times, [100_225, 100_375]);

        // 0.5x: aged event -> +150 ms * 0.5 = +75 ms; fresh event -> +250 ms * 0.5 = +125 ms.
        let mut f = running_feed();
        f.ingest(
            &mut vec![scroll(base), scroll(base + Duration::from_millis(200))],
            now,
            at_rate(0.5),
        );
        let times: Vec<u32> = f.take_pending().iter().map(|d| d.time_ms).collect();
        assert_eq!(times, [100_075, 100_125]);
    }

    #[test]
    fn arrivals_while_stopped_are_dropped() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let mut f = LiveFeed::new(None);
        // Never started.
        f.ingest(
            &mut vec![scroll(at(0))],
            ClockNow {
                inst: at(10),
                us: 10_000,
            },
            linear,
        );
        assert_eq!(f.pending_len(), 0);
        assert_eq!(f.counts().dropped_stopped, 1);

        // Starts at µs 1_000_000 (= at(1000)); drained at at(1500).
        f.set_running(true, 1_000_000);
        f.set_running(true, 1_400_000); // not an edge: accept point stays
        let now = ClockNow {
            inst: at(1500),
            us: 1_500_000,
        };
        f.ingest(&mut vec![scroll(at(900)), scroll(at(1100))], now, linear);
        assert_eq!(f.counts().dropped_stopped, 2);
        assert_eq!(f.pending_len(), 1);

        // Stopped again: even a fresh arrival is dropped.
        f.set_running(false, 1_600_000);
        let now = ClockNow {
            inst: at(1700),
            us: 1_700_000,
        };
        f.ingest(&mut vec![scroll(at(1700))], now, linear);
        assert_eq!(f.counts().dropped_stopped, 3);
        assert_eq!(f.counts().received, 4);
    }

    #[test]
    fn restart_accept_moves_the_accept_point_to_now() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        // Clock ran from µs 0 the whole time; danmaku came back on at 2 s.
        let mut f = running_feed();
        f.restart_accept(true, 2_000_000);
        let now = ClockNow {
            inst: at(2500),
            us: 2_500_000,
        };
        f.ingest(&mut vec![scroll(at(1900)), scroll(at(2100))], now, linear);
        assert_eq!(f.counts().dropped_stopped, 1);
        assert_eq!(f.pending_len(), 1);

        // Back on while paused: accepts from the clock's next start.
        f.restart_accept(false, 3_000_000);
        f.ingest(&mut vec![scroll(at(3100))], now, linear);
        assert_eq!(f.counts().dropped_stopped, 2);
    }

    #[test]
    fn time_never_goes_backwards() {
        let base = Instant::now();
        let mut f = running_feed();
        let now = ClockNow {
            inst: base + Duration::from_millis(100),
            us: 10_000_000,
        };
        // Later arrivals map to earlier positions (clock re-anchored back);
        // timestamps stay strictly increasing in target_us (10_150_000..=10_250_000).
        let backwards = |t_us: i64| 50.0 - (t_us - (10_000_000 + LIVE_MIN_LEAD_US)) as f64 / 1e6;
        let mut evs: Vec<_> = [0, 30, 60, 100]
            .into_iter()
            .map(|ms| scroll(base + Duration::from_millis(ms)))
            .collect();
        f.ingest(&mut evs, now, backwards);
        let times: Vec<u32> = f.take_pending().iter().map(|d| d.time_ms).collect();
        assert_eq!(times, [50_000, 50_000, 50_000, 50_000]);
        // Negative positions clamp to 0 after a reset.
        f.reset();
        f.set_running(true, 0);
        f.ingest(&mut vec![scroll(base)], now, |_| -3.0);
        assert_eq!(f.take_pending()[0].time_ms, 0);
    }

    #[test]
    fn ids_are_unique_across_resets() {
        let base = Instant::now();
        let now = ClockNow {
            inst: base,
            us: 10_000_000,
        };
        let mut f = running_feed();
        f.ingest(&mut vec![scroll(base), scroll(base)], now, linear);
        let mut ids: Vec<u64> = f.take_pending().iter().map(|d| d.id).collect();
        f.reset();
        f.set_running(true, 0);
        f.ingest(&mut vec![scroll(base), scroll(base)], now, linear);
        ids.extend(f.take_pending().iter().map(|d| d.id));
        assert_eq!(ids, [1, 2, 3, 4]);
    }

    #[test]
    fn mode_size_and_color_are_mapped() {
        let base = Instant::now();
        let now = ClockNow {
            inst: base,
            us: 10_000_000,
        };
        let mut f = running_feed();
        let mut evs = vec![
            ev(base, DanmakuMode::Scroll, 25, 0x123456),
            ev(base, DanmakuMode::Top, 18, 0xff0000),
            ev(base, DanmakuMode::Bottom, 1000, 0x00ff00),
        ];
        f.ingest(&mut evs, now, linear);
        assert!(evs.is_empty());
        let got: Vec<(Kind, u8, u32)> = f
            .take_pending()
            .iter()
            .map(|d| (d.kind, d.size, d.color))
            .collect();
        assert_eq!(
            got,
            [
                (Kind::Scroll, 25, 0x123456),
                (Kind::Top, 18, 0xff0000),
                (Kind::Bottom, 255, 0x00ff00)
            ]
        );
    }

    #[test]
    fn pending_is_capped_dropping_oldest() {
        let base = Instant::now();
        let now = ClockNow {
            inst: base,
            us: 10_000_000,
        };
        let mut f = running_feed();
        let mut evs: Vec<_> = (0..PENDING_CAP + 10).map(|_| scroll(base)).collect();
        f.ingest(&mut evs, now, linear);
        assert_eq!(f.pending_len(), PENDING_CAP);
        assert_eq!(f.counts().pending_dropped, 10);
        let got = f.take_pending();
        assert_eq!(got[0].id, 11);
        assert_eq!(got.last().unwrap().id, (PENDING_CAP + 10) as u64);
    }

    fn placed(id: u64, time_ms: u32, duration_ms: u32) -> Placed {
        Placed {
            id,
            time_ms,
            kind: Kind::Scroll,
            color: 0xffffff,
            fs: 36.0,
            text: "test".into(),
            y: 0.0,
            width: 100.0,
            duration_ms,
            own: false,
            rich: None,
        }
    }

    fn raw(id: u64, time_ms: u32) -> Danmaku {
        Danmaku {
            id,
            time_ms,
            kind: Kind::Scroll,
            color: 0xffffff,
            size: 25,
            text: "test".into(),
            weight: 0,
            mid_hash: String::new(),
            own: false,
            rich: None,
        }
    }

    #[test]
    fn expired_comments_are_trimmed() {
        let mut f = LiveFeed::new(None);
        let r = vec![raw(1, 0), raw(2, 3000), raw(3, 9000)];
        let p = vec![placed(1, 0, 6000), placed(3, 9000, 6000)];
        f.accept_placed(r, p, 7000, 6000);
        assert_eq!((f.window_len(), f.raw_len()), (2, 3));
        assert_eq!(f.counts().placed, 2);
        assert_eq!(f.counts().lane_full, 1);
        // 0 + 6000 + 1000 < 7001: id 1 goes from both.
        f.trim(7001, 6000);
        assert_eq!(
            f.window_items().iter().map(|p| p.id).collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(
            f.raw_items().iter().map(|d| d.id).collect::<Vec<_>>(),
            [2, 3]
        );
        // A relayout result is trimmed the same way.
        f.replace_window(
            vec![placed(2, 3000, 4000), placed(3, 9000, 6000)],
            8001,
            6000,
        );
        assert_eq!(
            f.window_items().iter().map(|p| p.id).collect::<Vec<_>>(),
            [3]
        );
        f.trim(u32::MAX, u32::MAX);
        assert_eq!(f.raw_len(), 2, "saturating end never expires");
        f.reset();
        assert_eq!((f.window_len(), f.raw_len(), f.pending_len()), (0, 0, 0));
    }

    struct FixedWidth;
    impl TextMeasure for FixedWidth {
        fn width(&self, text: &str, size_px: f64, _bold: bool) -> f64 {
            text.chars().count() as f64 * size_px
        }
    }

    #[test]
    fn flood_stays_bounded() {
        const RATE: u64 = 5000;
        const BATCH_MS: u64 = 100;
        // Ten times the longest lifetime: well past the point where the
        // window reaches its steady size.
        const SECONDS: u64 = 60;
        let cfg = LayoutConfig {
            play_h: 240.0,
            ..LayoutConfig::default()
        };
        let max_dur = cfg.scroll_ms.max(cfg.fixed_ms);
        let mut layouter = Layouter::new(cfg);
        let per_batch = (RATE * BATCH_MS / 1000) as usize;
        let lead_ms = (LIVE_LEAD_US / 1000) as u64;
        let window_bound =
            (RATE * (u64::from(max_dur + EXPIRY_SLACK_MS) + lead_ms) / 1000) as usize + per_batch;

        let base = Instant::now();
        let mut f = running_feed();
        let mut evs = Vec::with_capacity(per_batch);
        let modes = [DanmakuMode::Scroll, DanmakuMode::Top, DanmakuMode::Bottom];
        for b in 1..=SECONDS * 1000 / BATCH_MS {
            let now_ms = b * BATCH_MS;
            let now = ClockNow {
                inst: base + Duration::from_millis(now_ms),
                us: (now_ms * 1000) as i64,
            };
            for i in 0..per_batch {
                let at = now_ms - BATCH_MS + (i as u64 * BATCH_MS) / per_batch as u64;
                evs.push(ev(
                    base + Duration::from_millis(at),
                    modes[i % 3],
                    25,
                    0xffffff,
                ));
            }
            // Video clock = arrival clock (µs → s).
            f.ingest(&mut evs, now, |t_us| t_us as f64 / 1e6);
            assert!(f.pending_len() <= PENDING_CAP);
            let batch = f.take_pending();
            let out = layout_batch(&mut layouter, &batch, &FixedWidth);
            f.accept_placed(batch, out, now_ms as u32, max_dur);
            assert!(f.window_len() <= window_bound, "window {}", f.window_len());
            assert!(f.raw_len() <= window_bound, "raw {}", f.raw_len());
        }
        let c = f.counts();
        assert_eq!(c.received, RATE * SECONDS);
        assert_eq!(
            c.placed + c.lane_full + c.pending_dropped + c.dropped_stopped,
            c.received
        );
        assert!(c.placed > 0 && c.lane_full > 0);
    }

    #[test]
    fn flood_rate_parses_positive_bounded_integers() {
        assert_eq!(parse_flood_rate("2000"), Some(2000));
        assert_eq!(parse_flood_rate(" 1 "), Some(1));
        assert_eq!(parse_flood_rate("20000"), Some(FLOOD_MAX_RATE));
        for bad in ["", "0", "-5", "20001", "1.5", "fast", "99999999999"] {
            assert_eq!(parse_flood_rate(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn flood_count_sums_to_the_rate_every_second() {
        for rate in [1, 5, 10, 15, 999, 2000, FLOOD_MAX_RATE] {
            for second in 0..3u64 {
                let ticks = u64::from(FLOOD_TICKS_PER_SEC);
                let sum: usize = (second * ticks..(second + 1) * ticks)
                    .map(|t| flood_count(rate, t))
                    .sum();
                assert_eq!(sum, rate as usize, "rate {rate} second {second}");
            }
        }
        // Spread evenly: no tick differs from rate / 10 by more than one.
        for t in 0..10 {
            assert!((1..=2).contains(&flood_count(15, t)));
        }
    }

    #[test]
    fn flood_batch_is_fixed_ascii_mostly_scrolling() {
        let at = Instant::now();
        let batch = flood_batch(100, 1000, at);
        assert_eq!(batch.len(), 1000);
        assert_eq!(batch[0].text, "flood 000100 ab");
        assert!(batch.iter().all(|e| e.text.is_ascii()
            && e.text.starts_with("flood ")
            && e.received == at
            && e.sent_unix_ms.is_none()
            && e.font_size == 25
            && e.source == LiveCommand::DanmuMsg));
        let lens: std::collections::HashSet<_> = batch.iter().map(|e| e.text.len()).collect();
        assert!(lens.len() > 5, "text lengths vary");
        let scroll = batch
            .iter()
            .filter(|e| e.mode == DanmakuMode::Scroll)
            .count();
        let top = batch.iter().filter(|e| e.mode == DanmakuMode::Top).count();
        assert_eq!((scroll, top, 1000 - scroll - top), (800, 100, 100));
        assert!(batch.iter().any(|e| e.color != 0xffffff));
        assert!(flood_batch(0, 0, at).is_empty());
    }

    fn sender(uid: u64) -> LiveSender {
        LiveSender {
            uid,
            uname: "u".into(),
        }
    }

    #[test]
    fn live_own_needs_a_login_and_the_same_uid() {
        assert!(is_own(Some(2222), Some(&sender(2222))));
        assert!(!is_own(Some(2222), Some(&sender(2223))));
        assert!(!is_own(Some(2222), None));
        assert!(!is_own(None, Some(&sender(2222))));
        assert!(!is_own(None, None));
        assert!(!is_own(Some(0), Some(&sender(0))), "uid 0 is anonymous");
    }

    #[test]
    fn live_ingest_marks_the_viewers_echo_own() {
        let base = Instant::now();
        let now = ClockNow {
            inst: base,
            us: 10_000_000,
        };
        let mut f = LiveFeed::new(Some(2222));
        f.set_running(true, 0);
        let with = |uid| LiveDanmakuEvent {
            sender: Some(sender(uid)),
            ..scroll(base)
        };
        f.ingest(&mut vec![with(2222), with(7), scroll(base)], now, linear);
        let own: Vec<bool> = f.take_pending().iter().map(|d| d.own).collect();
        assert_eq!(own, [true, false, false]);
        f.reset();
        f.set_running(true, 0);
        f.ingest(&mut vec![with(2222)], now, linear);
        assert!(f.take_pending()[0].own, "reset keeps the viewer");
    }

    #[test]
    fn live_feed_filters_non_overlay_big_emotes_and_collects_prefetch_urls() {
        let base = Instant::now();
        let now = ClockNow {
            inst: base,
            us: 10_000_000,
        };
        let mut f = running_feed();
        let mk = |text: &str, url: &str, in_area: bool| bili_live::LiveEmote {
            text: text.into(),
            url: url.into(),
            anim_url: None,
            width: Some(162),
            height: Some(162),
            is_dynamic: false,
            in_player_area: in_area,
        };
        let mut ev_hidden_big = scroll(base);
        ev_hidden_big.text = "[chat_only]".into();
        ev_hidden_big.emotes =
            LiveDanmakuEmotes::Big(mk("[chat_only]", "https://i0.hdslb.com/hidden.png", false));

        let mut ev_shown_big = scroll(base);
        ev_shown_big.text = "[ok_big]".into();
        ev_shown_big.emotes =
            LiveDanmakuEmotes::Big(mk("[ok_big]", "https://i0.hdslb.com/big.png", true));

        let mut ev_inline = scroll(base);
        ev_inline.text = "hi[e1]".into();
        ev_inline.emotes =
            LiveDanmakuEmotes::Inline(vec![mk("[e1]", "https://i0.hdslb.com/e1.png", true)]);

        let urls = f.ingest(
            &mut vec![ev_hidden_big, ev_shown_big, ev_inline],
            now,
            linear,
        );
        assert_eq!(
            urls,
            vec![
                "https://i0.hdslb.com/big.png",
                "https://i0.hdslb.com/e1.png"
            ]
        );
        let pending = f.take_pending();
        assert_eq!(pending.len(), 2, "hidden big emote filtered from video");
        assert!(matches!(
            pending[0].rich.as_deref(),
            Some(DanmakuRich::Big { .. })
        ));
        assert!(matches!(
            pending[1].rich.as_deref(),
            Some(DanmakuRich::Inline(_))
        ));
    }
}
