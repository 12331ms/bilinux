//! Domain event handed from the websocket worker to consumers.

use std::time::Instant;

/// Where a danmaku is drawn. Unknown server modes are dropped during
/// projection and never reach consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DanmakuMode {
    /// Right-to-left scrolling (server modes 1–3).
    Scroll,
    /// Pinned to the top (server mode 5).
    Top,
    /// Pinned to the bottom (server mode 4).
    Bottom,
}

impl DanmakuMode {
    pub(crate) fn from_code(code: u64) -> Option<Self> {
        match code {
            1..=3 => Some(Self::Scroll),
            4 => Some(Self::Bottom),
            5 => Some(Self::Top),
            _ => None,
        }
    }
}

/// The server command an event was projected from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LiveCommand {
    /// `DANMU_MSG` and its `DANMU_MSG:…` suffixed variants.
    DanmuMsg,
}

/// Who sent a live danmaku (`info[2][0]` uid, `info[2][1]` name).
///
/// When the viewer is not logged in the server masks `uname` (e.g. `张*`);
/// consumers display it verbatim and never try to unmask it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSender {
    pub uid: u64,
    /// Non-empty; may be masked by the server.
    pub uname: String,
}

/// One emote carried by a live `DANMU_MSG` (inline `extra.emots` or big
/// room/universal sticker `info[0][13]`).
///
/// `Debug` omits `text`, `url`, and `anim_url` so user content and remote URLs
/// never reach logs.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveEmote {
    /// Trigger text (e.g. `"[doge]"` or `"[room_hi]"`).
    pub text: String,
    /// Static/fallback HTTPS image URL (never empty, no NUL).
    pub url: String,
    /// Optional animated HTTPS URL (`.webp` / `.gif` or flagged dynamic).
    pub anim_url: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_dynamic: bool,
    /// Whether the server allows displaying this emote in the video overlay.
    pub in_player_area: bool,
}

impl std::fmt::Debug for LiveEmote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveEmote")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("is_dynamic", &self.is_dynamic)
            .field("in_player_area", &self.in_player_area)
            .field("has_anim", &self.anim_url.is_some())
            .finish_non_exhaustive()
    }
}

/// Emotes attached to a live `DANMU_MSG`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LiveDanmakuEmotes {
    #[default]
    None,
    /// Inline small emotes from `info[0][15].extra.emots`.
    Inline(Vec<LiveEmote>),
    /// Standalone big/room sticker (`dm_type == 1` / `info[0][13]`).
    Big(LiveEmote),
}

/// One live danmaku, already validated; consumers never see raw JSON.
///
/// # Time semantics
///
/// `received` and `sent_unix_ms` are **facts about delivery**, not a clock
/// for drawing:
///
/// - `received` is when the worker read the websocket frame carrying this
///   danmaku (monotonic, the same instant for every danmaku in one frame).
/// - `sent_unix_ms` is the server's send time (`info[0][4]`, UNIX ms) when
///   present. Use it only for ordering and latency diagnostics; it is wall
///   clock time from another machine.
///
/// A consumer must first convert `received` into a time on the **video
/// clock**, using the same extrapolated mpv playback anchor that drives the
/// danmaku layer (`frame-pacing.md` rule 2), and then lay out and position
/// the danmaku from that video time. Never advance a danmaku's position from
/// `received`, `sent_unix_ms`, `Instant::now()` or any other wall clock on its
/// own: when the video stalls or buffers, danmaku must stall with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDanmakuEvent {
    pub text: String,
    pub mode: DanmakuMode,
    /// Server font size (25 is the normal size).
    pub font_size: u32,
    /// `0xRRGGBB`.
    pub color: u32,
    /// Server send time, UNIX milliseconds. See "Time semantics".
    pub sent_unix_ms: Option<i64>,
    /// Local monotonic receive time of the carrying frame. See "Time
    /// semantics".
    pub received: Instant,
    pub source: LiveCommand,
    /// Sender, when `info[2]` carries a numeric uid and a non-empty name.
    /// A missing or mistyped sender never drops the danmaku.
    pub sender: Option<LiveSender>,
    /// Inline or standalone big emotes carried by this message.
    pub emotes: LiveDanmakuEmotes,
}

/// Default capacity of the Super Chat queue. SC traffic is tiny compared to
/// danmaku; a separate queue keeps a danmaku flood from pushing SCs out.
pub const SC_CAPACITY: usize = 64;

/// One Super Chat from `SUPER_CHAT_MESSAGE` / `SUPER_CHAT_MESSAGE_JPN`.
///
/// `Debug` only prints `id`, `price` and `end_time`: the message, user name,
/// uid and avatar URL never reach logs.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveSuperChat {
    pub id: u64,
    pub uid: u64,
    /// `user_info.uname`; may be empty.
    pub uname: String,
    /// `user_info.face` avatar URL; may be empty.
    pub face: String,
    /// Yuan.
    pub price: u32,
    /// Non-empty.
    pub message: String,
    /// UNIX seconds.
    pub start_time: i64,
    /// UNIX seconds; the SC is shown until then.
    pub end_time: i64,
}

impl std::fmt::Debug for LiveSuperChat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSuperChat")
            .field("id", &self.id)
            .field("price", &self.price)
            .field("end_time", &self.end_time)
            .finish_non_exhaustive()
    }
}

/// Super Chat changes, in arrival order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveScEvent {
    /// A new SC. `SUPER_CHAT_MESSAGE` and `_JPN` may both carry the same
    /// `id`; consumers dedupe by `id`.
    Add(LiveSuperChat),
    /// `SUPER_CHAT_MESSAGE_DELETE`: SC ids withdrawn by the streamer or
    /// moderation. Never empty.
    Delete(Vec<u64>),
}
