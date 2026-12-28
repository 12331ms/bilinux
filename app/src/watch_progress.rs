//! Watch-progress heartbeats for in-app VOD playback: a pure state machine
//! fed once a second by the player page's existing `last_pos` timer, the
//! send helper, and the bounded wait for the last report before exit.
//!
//! Timing follows the web player: start, every 15 s of actual playback,
//! pause, resume, end (`played_time = -1`), and a final beat with the
//! current second when the page is left. Failures are only logged.

use std::sync::Mutex;
use std::time::Duration;

use bili_api::{Client, Heartbeat, HeartbeatTarget, PlayType};
use tokio::task::JoinHandle;

use crate::vod::{PreparedVod, ResumeNote, ResumeTarget};

/// Seconds of actual playback between periodic beats.
pub const BEAT_EVERY: u32 = 15;

/// One timer tick's view of playback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// `time-pos` in seconds.
    pub pos: f64,
    /// mpv `pause`.
    pub paused: bool,
    /// Waiting on the network cache (`paused-for-cache`).
    pub stalled: bool,
    /// mpv `eof-reached` (`keep-open` holds the last frame and pauses).
    pub eof: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Loaded but not yet played.
    Idle,
    Playing,
    Paused,
    /// The end beat (`-1`) was sent; playing again restarts.
    Ended,
}

/// Playable range for reporting watch-progress endings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaybackExtent {
    Full,
    Preview { max_pos_s: Option<f64> },
}

/// Heartbeat state for one playable entry.
#[derive(Debug)]
pub struct Reporter {
    target: HeartbeatTarget,
    extent: PlaybackExtent,
    start_ts: i64,
    state: State,
    /// The current file reached `FileLoaded`; samples before that may
    /// still read the previous file.
    loaded: bool,
    real_played: u64,
    realtime: u64,
    since_beat: u32,
}

impl Reporter {
    pub fn new(aid: u64, bvid: String, cid: u64, start_ts: i64) -> Self {
        Self::with_target(
            HeartbeatTarget::Archive { aid, bvid, cid },
            PlaybackExtent::Full,
            start_ts,
        )
    }

    pub fn with_target(target: HeartbeatTarget, extent: PlaybackExtent, start_ts: i64) -> Self {
        Self {
            target,
            extent,
            start_ts,
            state: State::Idle,
            loaded: false,
            real_played: 0,
            realtime: 0,
            since_beat: 0,
        }
    }

    /// Update the playable extent when a same-identity quality/refresh
    /// changes `Full <-> Preview`.
    pub fn set_extent(&mut self, extent: PlaybackExtent) {
        self.extent = extent;
    }

    #[cfg(test)]
    pub(crate) fn extent(&self) -> PlaybackExtent {
        self.extent
    }

    #[cfg(test)]
    pub(crate) fn target(&self) -> &HeartbeatTarget {
        &self.target
    }

    /// A reporter for `prepared` when it reports (`PreparedVod::report`).
    pub fn for_prepared(prepared: &PreparedVod) -> Option<Self> {
        if !prepared.report {
            return None;
        }
        match &prepared.content {
            crate::vod::VodContent::Archive(info) => Some(Self::new(
                info.aid,
                info.bvid.clone(),
                prepared.session.cid(),
                unix_now(),
            )),
            crate::vod::VodContent::Pgc { .. } => {
                let target = prepared
                    .session
                    .pgc_target()
                    .and_then(HeartbeatTarget::from_pgc)?;
                let extent = prepared.session.playback_extent()?;
                Some(Self::with_target(target, extent, unix_now()))
            }
        }
    }

    /// The current file's `FileLoaded` was handled; sampling starts.
    pub fn mark_loaded(&mut self) {
        self.loaded = true;
    }

    /// Feed one 1 Hz sample; returns the beat to send, if any.
    pub fn sample(&mut self, s: Sample) -> Option<Heartbeat> {
        if !self.loaded {
            return None;
        }
        if self.state != State::Idle {
            self.realtime += 1;
        }
        match self.state {
            State::Idle => {
                if s.paused || s.eof {
                    return None;
                }
                self.state = State::Playing;
                self.since_beat = 0;
                Some(self.beat(PlayType::Start, s.pos))
            }
            State::Playing => {
                if s.eof {
                    return Some(self.end(s.pos));
                }
                if s.paused {
                    self.state = State::Paused;
                    return Some(self.beat(PlayType::Pause, s.pos));
                }
                if s.stalled {
                    return None;
                }
                self.real_played += 1;
                self.since_beat += 1;
                if self.since_beat >= BEAT_EVERY {
                    self.since_beat = 0;
                    return Some(self.beat(PlayType::Playing, s.pos));
                }
                None
            }
            State::Paused => {
                if s.eof {
                    return Some(self.end(s.pos));
                }
                if s.paused {
                    return None;
                }
                self.state = State::Playing;
                self.since_beat = 0;
                Some(self.beat(PlayType::Resume, s.pos))
            }
            State::Ended => {
                if s.eof || s.paused {
                    return None;
                }
                // Seeked back and playing again: a new start.
                self.state = State::Playing;
                self.since_beat = 0;
                Some(self.beat(PlayType::Start, s.pos))
            }
        }
    }

    /// mpv reported `eof-reached` for the current file: for `Full`, the
    /// end beat (`played_time = -1`); for `Preview`, the current clamped
    /// seconds (`pos`), never `-1`. Once per end: nothing when already
    /// ended or before the file loaded. Playing again afterwards restarts
    /// as in [`sample`].
    ///
    /// [`sample`]: Self::sample
    pub fn on_eof(&mut self, pos: f64) -> Option<Heartbeat> {
        if !self.loaded || self.state == State::Ended {
            return None;
        }
        Some(self.end(pos))
    }

    /// Leaving the page or the part: the last beat with the current second,
    /// unless the end was already reported or playback never started.
    pub fn finish(&mut self, pos: f64) -> Option<Heartbeat> {
        match self.state {
            State::Idle | State::Ended => None,
            State::Playing | State::Paused => {
                self.state = State::Ended;
                Some(self.beat(PlayType::End, pos))
            }
        }
    }

    fn end(&mut self, pos: f64) -> Heartbeat {
        self.state = State::Ended;
        match self.extent {
            PlaybackExtent::Full => {
                let mut beat = self.beat(PlayType::End, 0.0);
                beat.played_time = -1;
                beat
            }
            PlaybackExtent::Preview { .. } => self.beat(PlayType::End, pos),
        }
    }

    fn beat(&self, play_type: PlayType, pos: f64) -> Heartbeat {
        let played_time = if pos.is_finite() && pos > 0.0 {
            let clamped = match self.extent {
                PlaybackExtent::Preview {
                    max_pos_s: Some(max),
                } if max.is_finite() && max >= 0.0 => pos.min(max),
                _ => pos,
            };
            clamped as i64
        } else {
            0
        };
        Heartbeat {
            target: self.target.clone(),
            played_time,
            real_played_time: self.real_played,
            realtime: self.realtime,
            start_ts: self.start_ts,
            play_type,
        }
    }
}

/// Toast text for a resumed open: 「从 mm:ss 继续」, 「从 P3 mm:ss 继续」
/// for a multi-part archive, or 「从 第1话 标题 mm:ss 继续」 for PGC;
/// `h:mm:ss` from one hour. 「继续看 P3」 / 「继续看 第1话 标题」 when
/// the last-watched part/episode opened from its start (no position).
pub fn resume_label(note: &ResumeNote) -> String {
    let Some(pos) = note.pos else {
        return match &note.target {
            ResumeTarget::ArchivePart(page) => format!("继续看 P{page}"),
            ResumeTarget::PgcEpisode(title) => format!("继续看 {title}"),
            // Not produced (a part switch always has a target).
            ResumeTarget::None => "继续看上次的分 P".to_owned(),
        };
    };
    let secs = if pos.is_finite() && pos > 0.0 {
        pos as u64
    } else {
        0
    };
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let time = if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    };
    match &note.target {
        ResumeTarget::ArchivePart(page) => format!("从 P{page} {time} 继续"),
        ResumeTarget::PgcEpisode(title) => format!("从 {title} {time} 继续"),
        ResumeTarget::None => format!("从 {time} 继续"),
    }
}

/// Final beats still in flight (see [`drain_pending`]).
static PENDING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Sends `beat` on the tokio runtime; the outcome is only logged at debug.
/// `last` registers it for [`drain_pending`] (the beat sent when leaving).
pub fn send(client: Client, beat: Heartbeat, last: bool) {
    let handle = crate::runtime::spawn(async move {
        let play_type = beat.play_type.code();
        match client.heartbeat(&beat).await {
            Ok(()) => {}
            Err(e) => tracing::debug!(error = %e, play_type, "heartbeat failed"),
        }
    });
    if last {
        let mut pending = PENDING.lock().unwrap_or_else(|p| p.into_inner());
        pending.retain(|h| !h.is_finished());
        pending.push(handle);
    }
}

/// Waits up to `timeout` for the final beats still in flight. Call only
/// outside GTK callbacks (after the main loop has returned): it blocks.
pub fn drain_pending(timeout: Duration) {
    let handles: Vec<_> = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|p| p.into_inner()));
    let handles: Vec<_> = handles.into_iter().filter(|h| !h.is_finished()).collect();
    if handles.is_empty() {
        return;
    }
    let n = handles.len();
    let done = crate::runtime::handle().block_on(async move {
        tokio::time::timeout(timeout, async move {
            for h in handles {
                // A cancelled or panicked send is just not reported.
                let _ = h.await;
            }
        })
        .await
        .is_ok()
    });
    tracing::debug!(n, done, "waited for the last heartbeats");
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reporter() -> Reporter {
        let mut r = Reporter::new(1000, "BV1test".into(), 3003, 1_700_000_000);
        r.mark_loaded();
        r
    }

    fn play(pos: f64) -> Sample {
        Sample {
            pos,
            paused: false,
            stalled: false,
            eof: false,
        }
    }

    fn paused(pos: f64) -> Sample {
        Sample {
            paused: true,
            ..play(pos)
        }
    }

    fn kind(b: &Option<Heartbeat>) -> Option<PlayType> {
        b.as_ref().map(|b| b.play_type)
    }

    #[test]
    fn nothing_before_the_file_loads() {
        let mut r = Reporter::new(1000, "BV1test".into(), 3003, 0);
        assert_eq!(r.sample(play(80.0)), None);
        assert_eq!(r.finish(80.0), None);
        r.mark_loaded();
        assert_eq!(kind(&r.sample(play(1.0))), Some(PlayType::Start));
    }

    #[test]
    fn start_then_every_fifteen_played_seconds() {
        let mut r = reporter();
        assert_eq!(r.sample(paused(0.0)), None, "paused at load: no start");
        let start = r.sample(play(30.4)).expect("start");
        assert_eq!(start.play_type, PlayType::Start);
        assert_eq!(start.played_time, 30);
        assert_eq!(
            start.target,
            HeartbeatTarget::Archive {
                aid: 1000,
                bvid: "BV1test".into(),
                cid: 3003,
            }
        );
        for i in 1..BEAT_EVERY {
            assert_eq!(r.sample(play(30.0 + f64::from(i))), None, "tick {i}");
        }
        let beat = r.sample(play(45.0)).expect("periodic");
        assert_eq!(beat.play_type, PlayType::Playing);
        assert_eq!(beat.played_time, 45);
        assert_eq!(beat.real_played_time, 15);
        assert_eq!(beat.start_ts, 1_700_000_000);
    }

    #[test]
    fn pause_and_resume() {
        let mut r = reporter();
        r.sample(play(10.0));
        assert_eq!(kind(&r.sample(paused(11.0))), Some(PlayType::Pause));
        // Paused ticks do not count towards the next beat.
        for _ in 0..30 {
            assert_eq!(r.sample(paused(11.0)), None);
        }
        assert_eq!(kind(&r.sample(play(11.0))), Some(PlayType::Resume));
        for _ in 1..BEAT_EVERY {
            assert_eq!(r.sample(play(12.0)), None);
        }
        let beat = r.sample(play(26.0)).expect("periodic after resume");
        assert_eq!(beat.play_type, PlayType::Playing);
        assert_eq!(beat.real_played_time, 15);
        assert!(beat.realtime > beat.real_played_time);
    }

    #[test]
    fn cache_stall_is_not_counted() {
        let mut r = reporter();
        r.sample(play(0.0));
        let stalled = Sample {
            stalled: true,
            ..play(5.0)
        };
        for _ in 0..40 {
            assert_eq!(r.sample(stalled), None);
        }
        for _ in 1..BEAT_EVERY {
            assert_eq!(r.sample(play(6.0)), None);
        }
        let beat = r.sample(play(20.0)).expect("periodic");
        assert_eq!(beat.real_played_time, 15);
    }

    #[test]
    fn eof_reports_minus_one_once() {
        let mut r = reporter();
        r.sample(play(100.0));
        let eof = Sample {
            eof: true,
            paused: true,
            ..play(120.0)
        };
        let end = r.sample(eof).expect("end");
        assert_eq!(end.play_type, PlayType::End);
        assert_eq!(end.played_time, -1);
        assert_eq!(r.sample(eof), None);
        // Seeking back while still paused does not restart yet.
        assert_eq!(r.sample(paused(50.0)), None);
        assert_eq!(r.finish(50.0), None, "end already sent");
    }

    #[test]
    fn eof_while_paused_still_ends() {
        let mut r = reporter();
        r.sample(play(100.0));
        r.sample(paused(118.0));
        let end = r.sample(Sample {
            eof: true,
            paused: true,
            ..play(120.0)
        });
        assert_eq!(end.map(|b| b.played_time), Some(-1));
    }

    #[test]
    fn replay_after_eof_starts_again() {
        let mut r = reporter();
        r.sample(play(100.0));
        r.sample(Sample {
            eof: true,
            ..play(120.0)
        });
        let again = r.sample(play(10.0)).expect("restart");
        assert_eq!(again.play_type, PlayType::Start);
        assert_eq!(again.played_time, 10);
        let last = r.finish(42.7).expect("leave");
        assert_eq!((last.play_type, last.played_time), (PlayType::End, 42));
    }

    #[test]
    fn finish_sends_current_second_once() {
        let mut r = reporter();
        assert_eq!(r.finish(0.0), None, "never started");
        r.sample(play(60.0));
        let last = r.finish(61.9).expect("leave");
        assert_eq!((last.play_type, last.played_time), (PlayType::End, 61));
        assert_eq!(r.finish(62.0), None);
        let mut r = reporter();
        r.sample(play(60.0));
        r.sample(paused(61.0));
        assert_eq!(r.finish(61.0).map(|b| b.play_type), Some(PlayType::End));
    }

    #[test]
    fn eof_event_ends_once_and_replay_restarts() {
        let mut r = Reporter::new(1000, "BV1test".into(), 3003, 0);
        assert_eq!(r.on_eof(120.0), None, "not loaded");
        r.mark_loaded();
        r.sample(play(100.0));
        let end = r.on_eof(120.0).expect("end");
        assert_eq!((end.play_type, end.played_time), (PlayType::End, -1));
        assert_eq!(r.on_eof(120.0), None, "already ended");
        // The sampler still sees eof afterwards: no second end.
        assert_eq!(
            r.sample(Sample {
                eof: true,
                paused: true,
                ..play(120.0)
            }),
            None
        );
        // Loop: seek 0 and play again, before or after a sample.
        assert_eq!(kind(&r.sample(play(0.5))), Some(PlayType::Start));
        let again = r.on_eof(120.0).expect("second end");
        assert_eq!(again.played_time, -1);
        assert_eq!(r.finish(0.0), None, "end already sent");
    }

    #[test]
    fn eof_event_before_first_sample_still_ends() {
        // A loop faster than the sampler: loaded, never sampled, at the end.
        let mut r = reporter();
        assert_eq!(r.on_eof(10.0).map(|b| b.played_time), Some(-1));
        assert_eq!(kind(&r.sample(play(0.2))), Some(PlayType::Start));
    }

    #[test]
    fn pgc_reporter_supports_preview_extent_never_minus_one_and_sync() {
        let target = HeartbeatTarget::Pgc {
            aid: 4002,
            bvid: Some("BV1xx411c7mD".into()),
            cid: 5002,
            season_id: 1000,
            ep_id: 3002,
            season_type: 1,
        };
        let mut r = Reporter::with_target(
            target.clone(),
            PlaybackExtent::Preview {
                max_pos_s: Some(180.137),
            },
            1_700_000_000,
        );
        // Never reports before FileLoaded.
        assert_eq!(r.sample(play(10.0)), None);
        assert_eq!(r.on_eof(180.0), None);
        assert_eq!(r.finish(10.0), None);

        r.mark_loaded();
        let start = r.sample(play(83.2)).expect("start");
        assert_eq!(start.target, target);
        assert_eq!(start.play_type, PlayType::Start);
        assert_eq!(start.played_time, 83);
        for _ in 1..BEAT_EVERY {
            assert_eq!(r.sample(play(90.0)), None);
        }
        let periodic = r.sample(play(98.9)).expect("periodic");
        assert_eq!(periodic.play_type, PlayType::Playing);
        assert_eq!(periodic.played_time, 98);
        assert_eq!(kind(&r.sample(paused(99.0))), Some(PlayType::Pause));
        assert_eq!(kind(&r.sample(play(99.5))), Some(PlayType::Resume));

        // Preview EOF via on_eof clamps to preview max and NEVER sends -1.
        let preview_end = r.on_eof(240.0).expect("preview eof");
        assert_eq!(preview_end.play_type, PlayType::End);
        assert_eq!(preview_end.played_time, 180);
        assert_ne!(preview_end.played_time, -1);
        assert_eq!(r.on_eof(180.0), None);

        // Preview EOF via sample(eof=true) with NaN / 0 -> 0, NEVER -1.
        assert_eq!(kind(&r.sample(play(1.0))), Some(PlayType::Start));
        let sample_end = r
            .sample(Sample {
                eof: true,
                paused: true,
                ..play(f64::NAN)
            })
            .expect("sample preview eof");
        assert_eq!(sample_end.play_type, PlayType::End);
        assert_eq!(sample_end.played_time, 0);

        // Switching extent Preview -> Full restores -1 EOF semantics; Full -> Preview clamps.
        r.set_extent(PlaybackExtent::Full);
        assert_eq!(kind(&r.sample(play(5.0))), Some(PlayType::Start));
        assert_eq!(r.on_eof(120.0).map(|b| b.played_time), Some(-1));

        r.set_extent(PlaybackExtent::Preview {
            max_pos_s: Some(90.0),
        });
        assert_eq!(kind(&r.sample(play(10.0))), Some(PlayType::Start));
        let leave = r.finish(120.0).expect("finish");
        assert_eq!((leave.play_type, leave.played_time), (PlayType::End, 90));
    }

    #[test]
    fn resume_label_formats() {
        let note = |target, pos| ResumeNote {
            target,
            pos: Some(pos),
        };
        assert_eq!(
            resume_label(&note(ResumeTarget::None, 65.9)),
            "从 01:05 继续"
        );
        assert_eq!(
            resume_label(&note(ResumeTarget::ArchivePart(3), 600.0)),
            "从 P3 10:00 继续"
        );
        assert_eq!(
            resume_label(&note(ResumeTarget::PgcEpisode("1 测试第一集".into()), 83.0)),
            "从 1 测试第一集 01:23 继续"
        );
        assert_eq!(
            resume_label(&note(ResumeTarget::PgcEpisode("2".into()), 3725.0)),
            "从 2 1:02:05 继续"
        );
        assert_eq!(
            resume_label(&note(ResumeTarget::None, f64::NAN)),
            "从 00:00 继续"
        );
        // The last-watched part/episode opened from its start.
        let part = ResumeNote {
            target: ResumeTarget::ArchivePart(4),
            pos: None,
        };
        assert_eq!(resume_label(&part), "继续看 P4");
        let ep = ResumeNote {
            target: ResumeTarget::PgcEpisode("2 测试第二集".into()),
            pos: None,
        };
        assert_eq!(resume_label(&ep), "继续看 2 测试第二集");
    }
}
