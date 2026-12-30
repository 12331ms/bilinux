//! Detail-page playback settings (`playback.json`): what happens when a VOD
//! reaches its end (next part / season episode / first related video, stop
//! on the last frame, or loop), the playback speed, the default quality
//! and codec of in-app opens, and the remembered CC / AI subtitle choice.
//! One process-wide value shared by the settings page and the control-bar
//! menus; main thread only. The end decision itself
//! is the pure [`next_target`] ([`next_in_queue`] while a 「播放全部」
//! queue plays).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use bili_api::pgc::{Access, PgcEpisode, PgcId, PgcRef, PgcSeason};
use bili_api::{Codec, DEFAULT_CODECS, Preference, VideoInfo};
use serde::{Deserialize, Serialize};

use crate::panels::PlayTarget;
use crate::play_queue::PlayQueue;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackMode {
    /// Next part → next season episode → first related video.
    #[default]
    AutoNext,
    /// Hold the last frame (`keep-open`).
    PauseAtEnd,
    /// Replay the current part from 0.
    LoopOne,
    /// Parts then season episodes as one list; the end wraps to the first.
    LoopList,
}

impl PlaybackMode {
    /// Display order (settings combo row, control-bar menu).
    pub const ALL: [Self; 4] = [
        Self::AutoNext,
        Self::PauseAtEnd,
        Self::LoopOne,
        Self::LoopList,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::AutoNext => "自动连播",
            Self::PauseAtEnd => "播完暂停",
            Self::LoopOne => "单集循环",
            Self::LoopList => "列表循环",
        }
    }

    /// Position in [`Self::ALL`].
    pub fn index(self) -> u32 {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0) as u32
    }

    pub fn from_index(index: u32) -> Self {
        Self::ALL.get(index as usize).copied().unwrap_or_default()
    }

    /// Whether an end in this mode may switch to another video.
    pub fn switches(self) -> bool {
        matches!(self, Self::AutoNext | Self::LoopList)
    }
}

/// Playback speed: one of [`Speed::VALUES`] (index kept, value in the file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Speed(usize);

impl Default for Speed {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl Speed {
    /// Steps of the menu, the settings row and `[` / `]`.
    pub const VALUES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
    const LABELS: [&'static str; 6] = ["0.5×", "0.75×", "1.0×", "1.25×", "1.5×", "2.0×"];
    pub const NORMAL: Self = Self(2);

    pub fn value(self) -> f64 {
        Self::VALUES[self.0]
    }

    /// 「1.5×」 (「1.0×」 too; the control-bar button shows 「倍速」 then).
    pub fn label(self) -> &'static str {
        Self::LABELS[self.0]
    }

    pub fn is_normal(self) -> bool {
        self == Self::NORMAL
    }

    /// Position in [`Self::VALUES`].
    pub fn index(self) -> u32 {
        self.0 as u32
    }

    pub fn from_index(index: u32) -> Self {
        let i = index as usize;
        if i < Self::VALUES.len() {
            Self(i)
        } else {
            Self::NORMAL
        }
    }

    /// `None` unless `v` is one of the steps.
    pub fn from_value(v: f64) -> Option<Self> {
        Self::VALUES
            .iter()
            .position(|s| (s - v).abs() < 1e-6)
            .map(Self)
    }

    /// One step up (`up`) or down; stays at either end.
    pub fn step(self, up: bool) -> Self {
        if up {
            Self((self.0 + 1).min(Self::VALUES.len() - 1))
        } else {
            Self(self.0.saturating_sub(1))
        }
    }
}

/// Temporary rate while holding the short forward-seek shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HoldSpeed {
    Off,
    X1_5,
    X2_0,
    X2_5,
    #[default]
    X3_0,
    X4_0,
}

impl HoldSpeed {
    pub const ALL: [Self; 6] = [
        Self::Off,
        Self::X1_5,
        Self::X2_0,
        Self::X2_5,
        Self::X3_0,
        Self::X4_0,
    ];

    pub fn index(self) -> u32 {
        self as u32
    }

    pub fn from_index(index: u32) -> Self {
        Self::ALL.get(index as usize).copied().unwrap_or_default()
    }

    pub fn rate(self) -> Option<f64> {
        match self {
            Self::Off => None,
            Self::X1_5 => Some(1.5),
            Self::X2_0 => Some(2.0),
            Self::X2_5 => Some(2.5),
            Self::X3_0 => Some(3.0),
            Self::X4_0 => Some(4.0),
        }
    }

    pub fn label(self) -> String {
        match self.rate() {
            None => "关闭".into(),
            Some(rate) => format!("{rate:.1}×"),
        }
    }

    fn from_file(value: &serde_json::Value) -> Option<Self> {
        if value.is_null() {
            return Some(Self::Off);
        }
        let rate = value.as_f64()?;
        Self::ALL.into_iter().find(|s| s.rate() == Some(rate))
    }
}

/// Default VOD quality: the highest available, or the highest available
/// at or below a qn of [`QualityPref::QNS`]. No HDR / Dolby Vision / 8K.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QualityPref {
    #[default]
    Highest,
    AtMost(u32),
}

impl QualityPref {
    /// Allowed caps, highest first (4K … 360P; 720P60 because the control
    /// bar can pick it).
    pub const QNS: [u32; 8] = [120, 116, 112, 80, 74, 64, 32, 16];

    /// `Preference.max_qn`.
    pub fn max_qn(self) -> Option<u32> {
        match self {
            Self::Highest => None,
            Self::AtMost(qn) => Some(qn),
        }
    }

    /// From a qn the user picked in the control bar: 127 and up (the
    /// highest non-HDR step) is the same as 「最高可用」; anything else
    /// becomes the closest allowed cap not above it.
    pub fn from_picked(qn: u32) -> Self {
        if qn >= 127 {
            return Self::Highest;
        }
        let cap = Self::QNS
            .iter()
            .copied()
            .find(|q| *q <= qn)
            .unwrap_or(Self::QNS[Self::QNS.len() - 1]);
        Self::AtMost(cap)
    }

    fn from_file(v: &serde_json::Value) -> Option<Self> {
        if v.is_null() {
            return Some(Self::Highest);
        }
        let qn = u32::try_from(v.as_u64()?).ok()?;
        Self::QNS.contains(&qn).then_some(Self::AtMost(qn))
    }

    /// Settings combo row position: 0 = highest, then [`Self::QNS`].
    pub fn index(self) -> u32 {
        match self {
            Self::Highest => 0,
            Self::AtMost(qn) => Self::QNS
                .iter()
                .position(|q| *q == qn)
                .map_or(0, |i| i as u32 + 1),
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index.checked_sub(1) {
            Some(i) => Self::QNS
                .get(i as usize)
                .map_or(Self::Highest, |qn| Self::AtMost(*qn)),
            None => Self::Highest,
        }
    }

    /// Settings combo row titles, in [`Self::index`] order.
    pub fn titles() -> Vec<String> {
        std::iter::once("最高可用".to_owned())
            .chain(Self::QNS.iter().map(|qn| crate::vod::qn_name(*qn)))
            .collect()
    }
}

/// Preferred video codec; the others follow in [`DEFAULT_CODECS`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecPref {
    /// [`DEFAULT_CODECS`] (HEVC → AVC → AV1).
    #[default]
    Auto,
    Hevc,
    Avc,
    Av1,
}

impl CodecPref {
    /// Display order (settings combo row).
    pub const ALL: [Self; 4] = [Self::Auto, Self::Hevc, Self::Avc, Self::Av1];

    pub fn title(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Hevc => "HEVC",
            Self::Avc => "AVC",
            Self::Av1 => "AV1",
        }
    }

    pub fn codec(self) -> Option<Codec> {
        match self {
            Self::Auto => None,
            Self::Hevc => Some(Codec::Hevc),
            Self::Avc => Some(Codec::Avc),
            Self::Av1 => Some(Codec::Av1),
        }
    }

    /// The chosen codec first, then the rest of [`DEFAULT_CODECS`].
    pub fn order(self) -> Vec<Codec> {
        let mut codecs = DEFAULT_CODECS.to_vec();
        if let Some(first) = self.codec() {
            codecs.retain(|c| *c != first);
            codecs.insert(0, first);
        }
        codecs
    }

    pub fn index(self) -> u32 {
        Self::ALL.iter().position(|c| *c == self).unwrap_or(0) as u32
    }

    pub fn from_index(index: u32) -> Self {
        Self::ALL.get(index as usize).copied().unwrap_or_default()
    }
}

/// The remembered subtitle choice: off, or a language plus manual / AI
/// (matched by `subtitles::pick`, spec `ui/subtitles.md`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SubtitlePref {
    #[default]
    Off,
    /// `lan` is the code last picked (`zh-CN`, `ai-zh`) or, from the
    /// settings page, a bare language (`zh`); an exact code match wins,
    /// otherwise the language (`bili_api::lang_key`) decides.
    Lang { lan: String, ai: bool },
}

impl SubtitlePref {
    /// Languages always offered on the settings page, in order.
    pub const LANGUAGES: [(&'static str, &'static str); 3] =
        [("zh", "中文"), ("en", "英语"), ("ja", "日语")];

    /// `(language, ai)`; `None` when off.
    pub fn key(&self) -> Option<(String, bool)> {
        match self {
            Self::Off => None,
            Self::Lang { lan, ai } => Some((bili_api::lang_key(lan).0, *ai)),
        }
    }

    /// `null` = off; `{"lan": "...", "ai": bool}` with a short code of
    /// ASCII letters, digits, `-` / `_`. Anything else is invalid.
    fn from_file(v: &serde_json::Value) -> Option<Self> {
        if v.is_null() {
            return Some(Self::Off);
        }
        let lan = v.get("lan")?.as_str()?.trim();
        let ai = v.get("ai")?.as_bool()?;
        let valid = !lan.is_empty()
            && lan.len() <= 32
            && lan
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && !bili_api::lang_key(lan).0.is_empty();
        valid.then(|| Self::Lang {
            lan: lan.to_owned(),
            ai,
        })
    }

    fn to_file(&self) -> serde_json::Value {
        match self {
            Self::Off => serde_json::Value::Null,
            Self::Lang { lan, ai } => serde_json::json!({"lan": lan, "ai": ai}),
        }
    }
}

/// Video display aspect / scaling mode. Persisted as the default for new
/// in-app opens in `playback.json`; temporary switches in the player OSD do
/// not overwrite it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoAspectMode {
    #[default]
    Auto,
    #[serde(rename = "16:9")]
    Ratio16x9,
    #[serde(rename = "4:3")]
    Ratio4x3,
    FillCrop,
    Stretch,
}

impl VideoAspectMode {
    /// Fixed display order (settings combo row and OSD subpage).
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Ratio16x9,
        Self::Ratio4x3,
        Self::FillCrop,
        Self::Stretch,
    ];

    /// Full Chinese label (settings combo row and OSD subpage rows).
    pub fn title(self) -> &'static str {
        match self {
            Self::Auto => "自动（原比例）",
            Self::Ratio16x9 => "16:9",
            Self::Ratio4x3 => "4:3",
            Self::FillCrop => "铺满（裁切）",
            Self::Stretch => "拉伸填满",
        }
    }

    /// Concise value shown on the OSD 「更多」 main list row.
    pub fn short_title(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Ratio16x9 => "16:9",
            Self::Ratio4x3 => "4:3",
            Self::FillCrop => "铺满",
            Self::Stretch => "拉伸",
        }
    }

    /// Position in [`Self::ALL`].
    pub fn index(self) -> u32 {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0) as u32
    }

    pub fn from_index(index: u32) -> Self {
        Self::ALL.get(index as usize).copied().unwrap_or_default()
    }
}

/// Everything in `playback.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackSettings {
    pub mode: PlaybackMode,
    pub speed: Speed,
    pub hold_speed: HoldSpeed,
    pub quality: QualityPref,
    pub codec: CodecPref,
    pub subtitle: SubtitlePref,
    pub aspect: VideoAspectMode,
    pub detail_default_fit: bool,
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            mode: PlaybackMode::default(),
            speed: Speed::default(),
            hold_speed: HoldSpeed::default(),
            quality: QualityPref::default(),
            codec: CodecPref::default(),
            subtitle: SubtitlePref::default(),
            aspect: VideoAspectMode::default(),
            detail_default_fit: true,
        }
    }
}

impl PlaybackSettings {
    /// Stream preference for an in-app open.
    pub fn preference(&self) -> Preference {
        Preference {
            max_qn: self.quality.max_qn(),
            codecs: self.codec.order(),
        }
    }

    /// Field by field: an invalid field falls back to its default alone.
    fn from_json(v: &serde_json::Value) -> Self {
        let field = |name: &str| v.get(name);
        let mut out = Self::default();
        if let Some(mode) = field("mode") {
            match serde_json::from_value(mode.clone()) {
                Ok(mode) => out.mode = mode,
                Err(_) => tracing::warn!("playback mode invalid; using the default"),
            }
        }
        if let Some(speed) = field("speed") {
            match speed.as_f64().and_then(Speed::from_value) {
                Some(speed) => out.speed = speed,
                None => tracing::warn!("playback speed invalid; using the default"),
            }
        }
        if let Some(value) = field("hold_speed") {
            match HoldSpeed::from_file(value) {
                Some(speed) => out.hold_speed = speed,
                None => tracing::warn!("hold speed invalid; using the default"),
            }
        }
        if let Some(quality) = field("quality") {
            match QualityPref::from_file(quality) {
                Some(quality) => out.quality = quality,
                None => tracing::warn!("default quality invalid; using the default"),
            }
        }
        if let Some(codec) = field("codec") {
            match serde_json::from_value(codec.clone()) {
                Ok(codec) => out.codec = codec,
                Err(_) => tracing::warn!("codec preference invalid; using the default"),
            }
        }
        if let Some(subtitle) = field("subtitle") {
            match SubtitlePref::from_file(subtitle) {
                Some(subtitle) => out.subtitle = subtitle,
                None => tracing::warn!("subtitle choice invalid; subtitles off"),
            }
        }
        if let Some(aspect) = field("aspect") {
            match serde_json::from_value(aspect.clone()) {
                Ok(aspect) => out.aspect = aspect,
                Err(_) => tracing::warn!("video aspect mode invalid; using the default"),
            }
        }
        if let Some(detail_default_fit) = field("detail_default_fit") {
            match detail_default_fit.as_bool() {
                Some(fit) => out.detail_default_fit = fit,
                None => tracing::warn!("detail default fit invalid; using the default"),
            }
        }
        out
    }
}

#[derive(Serialize)]
struct PlaybackFile {
    mode: PlaybackMode,
    speed: f64,
    hold_speed: Option<f64>,
    quality: Option<u32>,
    codec: CodecPref,
    subtitle: serde_json::Value,
    aspect: VideoAspectMode,
    detail_default_fit: bool,
}

pub fn settings_path() -> PathBuf {
    crate::config::config_dir().join("playback.json")
}

/// Missing, unreadable or non-JSON file → defaults; a bad field → that
/// field's default. A bad file is not rewritten here.
pub fn load(path: &Path) -> PlaybackSettings {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(v) if v.is_object() => PlaybackSettings::from_json(&v),
            _ => {
                tracing::warn!("playback settings invalid; using defaults");
                PlaybackSettings::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => PlaybackSettings::default(),
        Err(_) => {
            tracing::warn!("playback settings unreadable; using defaults");
            PlaybackSettings::default()
        }
    }
}

/// Atomic write via [`crate::config::write_atomic_private`].
pub fn save(path: &Path, settings: &PlaybackSettings) -> std::io::Result<()> {
    let file = PlaybackFile {
        mode: settings.mode,
        speed: settings.speed.value(),
        hold_speed: settings.hold_speed.rate(),
        quality: settings.quality.max_qn(),
        codec: settings.codec,
        subtitle: settings.subtitle.to_file(),
        aspect: settings.aspect,
        detail_default_fit: settings.detail_default_fit,
    };
    let body = serde_json::to_vec(&file).map_err(std::io::Error::other)?;
    crate::config::write_atomic_private(path, &body)
}

/// Told the new settings after every change; compares the fields it cares
/// about itself.
pub type Listener = Rc<dyn Fn(&PlaybackSettings)>;
type Listeners = RefCell<Vec<Weak<dyn Fn(&PlaybackSettings)>>>;

thread_local! {
    /// Loaded from `playback.json` on first use.
    static CURRENT: RefCell<Option<PlaybackSettings>> = const { RefCell::new(None) };
    static LISTENERS: Listeners = const { RefCell::new(Vec::new()) };
}

/// The current settings (main thread).
pub fn settings() -> PlaybackSettings {
    CURRENT.with(|c| {
        c.borrow_mut()
            .get_or_insert_with(|| load(&settings_path()))
            .clone()
    })
}

/// Changes the settings: saves `playback.json` (whole file) first, then
/// tells every listener. The change applies even when saving fails (the
/// error is returned for the caller to report). No change → nothing.
pub fn update(f: impl FnOnce(&mut PlaybackSettings)) -> std::io::Result<()> {
    let old = settings();
    let mut new = old.clone();
    f(&mut new);
    if new == old {
        return Ok(());
    }
    CURRENT.with(|c| *c.borrow_mut() = Some(new.clone()));
    let saved = save(&settings_path(), &new);
    if let Err(e) = &saved {
        tracing::warn!(error = %e, "cannot save playback settings");
    }
    tracing::debug!(settings = ?new, "playback settings changed");
    // Collected first: a listener may subscribe or call `update` again.
    let live: Vec<Listener> =
        LISTENERS.with(|l| l.borrow().iter().filter_map(Weak::upgrade).collect());
    for f in live {
        f(&new);
    }
    saved
}

/// The current mode (main thread).
pub fn get() -> PlaybackMode {
    settings().mode
}

/// Sets the mode (see [`update`]).
pub fn set(mode: PlaybackMode) -> std::io::Result<()> {
    update(|s| s.mode = mode)
}

/// `f(settings)` runs on every change while the caller keeps `f`.
pub fn subscribe(f: &Listener) {
    LISTENERS.with(|l| {
        let mut l = l.borrow_mut();
        l.retain(|w| w.strong_count() > 0);
        l.push(Rc::downgrade(f));
    });
}

/// What to do when the current part reaches its end.
#[derive(Debug, Clone, PartialEq)]
pub enum EndAction {
    /// Stay on the last frame.
    Nothing,
    /// Replay the current part from 0 (seek, not mpv `loop-file`).
    Restart,
    /// Switch after the countdown; `title` goes into 「即将播放：…」.
    Switch { target: PlayTarget, title: String },
    /// Fetch the related list and switch to its first entry.
    Related,
    /// Play-queue step to item `index` after the countdown. `target` is
    /// that item's archive (`Video`, no cid), or `Cid(first part)` when
    /// the item is the archive already playing.
    QueueNext {
        index: usize,
        target: PlayTarget,
        title: String,
    },
    /// Play-queue step to item `index`, which is exactly the part playing
    /// now: replay it from 0 and move the queue position there.
    QueueRestart { index: usize },
}

/// Decides the end-of-file action for `current_cid` of `info` in `mode`.
/// Order: next part of this archive → next season episode (across
/// sections) → related (`AutoNext`) or the list's first item (`LoopList`).
pub fn next_target(mode: PlaybackMode, info: &VideoInfo, current_cid: u64) -> EndAction {
    match mode {
        PlaybackMode::PauseAtEnd => return EndAction::Nothing,
        PlaybackMode::LoopOne => return EndAction::Restart,
        PlaybackMode::AutoNext | PlaybackMode::LoopList => {}
    }
    let part = info.pages.iter().position(|p| p.cid == current_cid);
    if let Some(i) = part
        && let Some(next) = info.pages.get(i + 1)
    {
        return EndAction::Switch {
            target: PlayTarget::Cid(next.cid),
            title: part_title(next),
        };
    }
    let episodes: Vec<&bili_api::SeasonEpisode> = info
        .season
        .iter()
        .flat_map(|s| s.sections.iter())
        .flat_map(|s| s.episodes.iter())
        .collect();
    let here = episodes.iter().position(|ep| ep.bvid == info.bvid);
    if let Some(j) = here
        && let Some(next) = episodes.get(j + 1)
    {
        return EndAction::Switch {
            target: episode_target(info, next),
            title: next.title.clone(),
        };
    }
    if mode == PlaybackMode::AutoNext {
        return EndAction::Related;
    }
    // LoopList: back to the first item of the list.
    let (target, title) = match (here, episodes.first()) {
        (Some(_), Some(first)) if first.bvid != info.bvid => {
            (episode_target(info, first), first.title.clone())
        }
        _ => match info.pages.first() {
            Some(first) => (PlayTarget::Cid(first.cid), part_title(first)),
            None => return EndAction::Restart,
        },
    };
    if target == PlayTarget::Cid(current_cid) {
        return EndAction::Restart;
    }
    EndAction::Switch { target, title }
}

/// [`next_target`] for a page playing a 「播放全部」 queue. Order: next
/// part of this archive → queue item `pos + 1`; after the queue's last
/// item `AutoNext` goes to related (which leaves the queue) and
/// `LoopList` wraps to item 0. Season episodes are not followed: a queued
/// archive plays as one video. `PauseAtEnd` / `LoopOne` act as without a
/// queue. The archive playing is always item `pos` (opening anything
/// else leaves the queue, see `play_queue::after_switch`).
pub fn next_in_queue(
    mode: PlaybackMode,
    info: &VideoInfo,
    current_cid: u64,
    queue: &PlayQueue,
) -> EndAction {
    match mode {
        PlaybackMode::PauseAtEnd => return EndAction::Nothing,
        PlaybackMode::LoopOne => return EndAction::Restart,
        PlaybackMode::AutoNext | PlaybackMode::LoopList => {}
    }
    let part = info.pages.iter().position(|p| p.cid == current_cid);
    if let Some(i) = part
        && let Some(next) = info.pages.get(i + 1)
    {
        return EndAction::Switch {
            target: PlayTarget::Cid(next.cid),
            title: part_title(next),
        };
    }
    let mut index = queue.pos + 1;
    if index >= queue.items.len() {
        if mode == PlaybackMode::AutoNext {
            return EndAction::Related;
        }
        index = 0;
    }
    let item = &queue.items[index];
    if item.bvid != info.bvid {
        return EndAction::QueueNext {
            index,
            target: PlayTarget::Video {
                bvid: item.bvid.clone(),
                cid: None,
            },
            title: item.title.clone(),
        };
    }
    // The next item is the archive playing now (a one-item queue under
    // `LoopList`): start it over from its first part.
    match info.pages.first() {
        Some(first) if first.cid != current_cid => EndAction::QueueNext {
            index,
            target: PlayTarget::Cid(first.cid),
            title: part_title(first),
        },
        _ => EndAction::QueueRestart { index },
    }
}

fn part_title(page: &bili_api::VideoPage) -> String {
    if page.part.is_empty() {
        format!("P{}", page.page)
    } else {
        format!("P{} {}", page.page, page.part)
    }
}

fn episode_target(info: &VideoInfo, ep: &bili_api::SeasonEpisode) -> PlayTarget {
    if ep.bvid == info.bvid {
        PlayTarget::Cid(ep.cid)
    } else {
        PlayTarget::Video {
            bvid: ep.bvid.clone(),
            cid: Some(ep.cid),
        }
    }
}

/// Decides the end-of-file action for `current_ep_id` of PGC `season` in
/// `mode` under `access`. Only `Access::Full` permits switching or looping,
/// and `AutoNext` / `LoopList` stay strictly within the current episode's own
/// group (main episodes or a single additional section), skipping unplayable
/// directory entries.
pub fn next_pgc_target(
    mode: PlaybackMode,
    season: &PgcSeason,
    current_ep_id: u64,
    access: Access,
) -> EndAction {
    if access != Access::Full || season.season_id == 0 {
        return EndAction::Nothing;
    }
    let Some((group, pos)) = find_pgc_group(season, current_ep_id) else {
        return EndAction::Nothing;
    };
    if !group[pos].is_playable() {
        return EndAction::Nothing;
    }
    match mode {
        PlaybackMode::PauseAtEnd => EndAction::Nothing,
        PlaybackMode::LoopOne => EndAction::Restart,
        PlaybackMode::AutoNext | PlaybackMode::LoopList => {
            if let Some(next) = group[pos + 1..].iter().find(|ep| ep.is_playable()) {
                return EndAction::Switch {
                    target: pgc_episode_target(season.season_id, next.ep_id),
                    title: crate::vod::episode_title(next),
                };
            }
            if mode == PlaybackMode::AutoNext {
                return EndAction::Related;
            }
            let Some(first) = group.iter().find(|ep| ep.is_playable()) else {
                return EndAction::Nothing;
            };
            if first.ep_id == current_ep_id {
                EndAction::Restart
            } else {
                EndAction::Switch {
                    target: pgc_episode_target(season.season_id, first.ep_id),
                    title: crate::vod::episode_title(first),
                }
            }
        }
    }
}

fn find_pgc_group(season: &PgcSeason, current_ep_id: u64) -> Option<(&[PgcEpisode], usize)> {
    if let Some(pos) = season
        .episodes
        .iter()
        .position(|ep| ep.ep_id == current_ep_id)
    {
        return Some((&season.episodes, pos));
    }
    for section in &season.sections {
        if let Some(pos) = section
            .episodes
            .iter()
            .position(|ep| ep.ep_id == current_ep_id)
        {
            return Some((&section.episodes, pos));
        }
    }
    None
}

/// Manual previous / next step resolved by the pure navigation helpers.
#[derive(Debug, Clone, PartialEq)]
pub enum EpisodeStep {
    Switch {
        target: PlayTarget,
        title: String,
        queue_index: Option<usize>,
    },
    Related,
}

/// Available previous / next targets for the OSD transport buttons and
/// `Shift+P` / `Shift+N`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EpisodeNav {
    pub prev: Option<EpisodeStep>,
    pub next: Option<EpisodeStep>,
}

/// Manual previous / next navigation for an archive without a play queue.
/// Order: previous/next part → previous/next season episode (across
/// sections) → `None` (prev) / `Related` (next).
pub fn archive_nav(info: &VideoInfo, current_cid: u64) -> EpisodeNav {
    let part = info.pages.iter().position(|p| p.cid == current_cid);
    let episodes: Vec<&bili_api::SeasonEpisode> = info
        .season
        .iter()
        .flat_map(|s| s.sections.iter())
        .flat_map(|s| s.episodes.iter())
        .collect();
    let here = episodes.iter().position(|ep| ep.bvid == info.bvid);

    let prev = if let Some(i) = part.filter(|&i| i > 0) {
        let p = &info.pages[i - 1];
        Some(EpisodeStep::Switch {
            target: PlayTarget::Cid(p.cid),
            title: part_title(p),
            queue_index: None,
        })
    } else if let Some(j) = here.filter(|&j| j > 0) {
        let ep = episodes[j - 1];
        Some(EpisodeStep::Switch {
            target: episode_target(info, ep),
            title: ep.title.clone(),
            queue_index: None,
        })
    } else {
        None
    };

    let next = if let Some(i) = part
        && let Some(p) = info.pages.get(i + 1)
    {
        Some(EpisodeStep::Switch {
            target: PlayTarget::Cid(p.cid),
            title: part_title(p),
            queue_index: None,
        })
    } else if let Some(j) = here
        && let Some(ep) = episodes.get(j + 1)
    {
        Some(EpisodeStep::Switch {
            target: episode_target(info, ep),
            title: ep.title.clone(),
            queue_index: None,
        })
    } else {
        Some(EpisodeStep::Related)
    };

    EpisodeNav { prev, next }
}

/// Manual previous / next navigation while a 「播放全部」 queue is active.
/// Order: previous/next part → queue item `pos ± 1` → `None` (prev) /
/// `Related` (next).
pub fn queue_nav(info: &VideoInfo, current_cid: u64, queue: &PlayQueue) -> EpisodeNav {
    let part = info.pages.iter().position(|p| p.cid == current_cid);

    let prev = if let Some(i) = part.filter(|&i| i > 0) {
        let p = &info.pages[i - 1];
        Some(EpisodeStep::Switch {
            target: PlayTarget::Cid(p.cid),
            title: part_title(p),
            queue_index: None,
        })
    } else if let Some(idx) = queue.pos.checked_sub(1)
        && let Some(item) = queue.items.get(idx)
    {
        Some(EpisodeStep::Switch {
            target: PlayTarget::Video {
                bvid: item.bvid.clone(),
                cid: None,
            },
            title: item.title.clone(),
            queue_index: Some(idx),
        })
    } else {
        None
    };

    let next = if let Some(i) = part
        && let Some(p) = info.pages.get(i + 1)
    {
        Some(EpisodeStep::Switch {
            target: PlayTarget::Cid(p.cid),
            title: part_title(p),
            queue_index: None,
        })
    } else {
        let idx = queue.pos.saturating_add(1);
        if let Some(item) = queue.items.get(idx) {
            Some(EpisodeStep::Switch {
                target: PlayTarget::Video {
                    bvid: item.bvid.clone(),
                    cid: None,
                },
                title: item.title.clone(),
                queue_index: Some(idx),
            })
        } else {
            Some(EpisodeStep::Related)
        }
    };

    EpisodeNav { prev, next }
}

/// Manual previous / next navigation for a PGC episode within its own group
/// (main episodes or one section), skipping unplayable entries. At the end of
/// the group, `next` falls through to `Related` only under `Access::Full`.
pub fn pgc_nav(season: &PgcSeason, current_ep_id: u64, access: Option<Access>) -> EpisodeNav {
    if season.season_id == 0 {
        return EpisodeNav::default();
    }
    let Some((group, pos)) = find_pgc_group(season, current_ep_id) else {
        return EpisodeNav::default();
    };
    let prev = group[..pos]
        .iter()
        .rev()
        .find(|ep| ep.is_playable())
        .map(|ep| EpisodeStep::Switch {
            target: pgc_episode_target(season.season_id, ep.ep_id),
            title: crate::vod::episode_title(ep),
            queue_index: None,
        });
    let next = group[pos + 1..]
        .iter()
        .find(|ep| ep.is_playable())
        .map(|ep| EpisodeStep::Switch {
            target: pgc_episode_target(season.season_id, ep.ep_id),
            title: crate::vod::episode_title(ep),
            queue_index: None,
        })
        .or_else(|| (access == Some(Access::Full)).then_some(EpisodeStep::Related));
    EpisodeNav { prev, next }
}

fn pgc_episode_target(season_id: u64, ep_id: u64) -> PlayTarget {
    PlayTarget::Pgc {
        season_id: Some(season_id),
        intent: PgcRef {
            id: PgcId::Episode(ep_id),
            start: None,
        },
    }
}

/// Holds the end handling while the seek bar is dragged: an `eof-reached`
/// mid-drag must not restart or start a countdown (the next drag seek
/// would pull the position back). The release runs it once if the file is
/// still at its end (the caller checks), unless the release just flushed a
/// final seek away from the end.
#[derive(Debug, Default)]
pub struct EofGate {
    dragging: bool,
    held: bool,
}

impl EofGate {
    /// Whether the seek bar is currently being dragged.
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// `eof-reached` changed: `true` = forward to the end handling now.
    /// The end while dragging is held; leaving the end is always forwarded
    /// (it only cancels) and drops a held end.
    pub fn on_eof(&mut self, on: bool) -> bool {
        if !on {
            self.held = false;
            return true;
        }
        if self.dragging {
            self.held = true;
            return false;
        }
        true
    }

    /// Seek-bar drag state: `true` on release when an end was held.
    pub fn set_dragging(&mut self, dragging: bool) -> bool {
        if dragging {
            self.dragging = true;
            false
        } else {
            self.release(false)
        }
    }

    /// Ends a drag. When `drop_held` is `true` (release just flushed a final
    /// seek away from the end, so mpv's `eof-reached` may still read `true`
    /// until that seek completes), any held end is discarded instead of
    /// running. Returns `true` when a held end should run now.
    pub fn release(&mut self, drop_held: bool) -> bool {
        self.dragging = false;
        let held = std::mem::take(&mut self.held);
        !drop_held && held
    }

    /// A new file (`restream`): a held end belonged to the old one.
    pub fn reset(&mut self) {
        self.held = false;
    }
}

/// How an in-page VOD switch was initiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchOrigin {
    /// Triggered by the end-of-file autoplay countdown.
    Autoplay,
    /// Triggered manually by the user (part, season, related, link, or queue).
    Manual {
        /// Whether the previous VOD had reached EOF (`keep-open` paused mpv).
        was_at_eof: bool,
        /// Whether the user had explicitly paused (`Controls::is_paused`).
        user_paused: bool,
    },
}

/// What pause action to apply right after `restream` loads the new stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SwitchDecision {
    /// Leave mpv's current pause property untouched (mid-video manual switch).
    #[default]
    Keep,
    /// Unpause the newly loaded stream (`keep-open` residue or user resumed).
    Resume,
    /// Force the newly loaded stream to stay paused (user paused in flight).
    Pause,
}

/// Pure state machine tracking the post-`restream` resume/pause intent for an
/// in-flight VOD switch, respecting any user pause toggle while the prepare
/// request is pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SwitchResume {
    active: bool,
    decision: SwitchDecision,
}

impl SwitchResume {
    /// Starts tracking a new in-flight switch.
    pub fn begin(&mut self, origin: SwitchOrigin) {
        self.active = true;
        self.decision = match origin {
            SwitchOrigin::Autoplay => SwitchDecision::Resume,
            SwitchOrigin::Manual {
                was_at_eof: true,
                user_paused: false,
            } => SwitchDecision::Resume,
            SwitchOrigin::Manual {
                was_at_eof: true,
                user_paused: true,
            } => SwitchDecision::Pause,
            SwitchOrigin::Manual {
                was_at_eof: false, ..
            } => SwitchDecision::Keep,
        };
    }

    /// Records a user pause toggle while a switch may be in flight.
    pub fn on_user_pause(&mut self, paused: bool) {
        if !self.active {
            return;
        }
        self.decision = if paused {
            SwitchDecision::Pause
        } else {
            SwitchDecision::Resume
        };
    }

    /// Consumes the decision once the matching switch finishes preparing.
    pub fn take(&mut self) -> SwitchDecision {
        if !self.active {
            return SwitchDecision::Keep;
        }
        self.active = false;
        std::mem::replace(&mut self.decision, SwitchDecision::Keep)
    }

    /// Discards any in-flight intent (teardown, replaced switch, or error).
    pub fn clear(&mut self) {
        self.active = false;
        self.decision = SwitchDecision::Keep;
    }
}

/// Pure near-EOF cache-stall watchdog and late real-EOF deduplicator.
///
/// Reuses the existing 1 Hz VOD sampling tick (no extra timer): if playback
/// stays stuck in `paused-for-cache=true` within [`Self::NEAR_EOF_WINDOW_S`]
/// of the end with no position advance for [`Self::STALL_TICKS_THRESHOLD`]
/// consecutive ticks and mpv never fires `eof-reached`, synthesizes one EOF
/// transition and suppresses any subsequent late real `EofReached(true)`.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct NearEofStallGuard {
    stalled_ticks: u32,
    last_stalled_pos: Option<f64>,
    synthetic_fired: bool,
}

impl NearEofStallGuard {
    pub const NEAR_EOF_WINDOW_S: f64 = 3.0;
    pub const STALL_TICKS_THRESHOLD: u32 = 5;
    pub const POS_EPSILON_S: f64 = 0.05;

    /// Feeds one 1 Hz sample. Returns `true` at most once per tail stall when
    /// the caller should close out playback via the VOD EOF path.
    pub fn sample(
        &mut self,
        pos: f64,
        duration: f64,
        stalled: bool,
        eof: bool,
        paused: bool,
        dragging: bool,
    ) -> bool {
        if self.synthetic_fired
            || !stalled
            || eof
            || paused
            || dragging
            || !duration.is_finite()
            || duration <= 0.0
            || !pos.is_finite()
            || pos <= duration * 0.5
            || (duration - pos) > Self::NEAR_EOF_WINDOW_S
        {
            self.stalled_ticks = 0;
            self.last_stalled_pos = None;
            return false;
        }
        match self.last_stalled_pos {
            Some(prev) if (pos - prev).abs() > Self::POS_EPSILON_S => {
                self.stalled_ticks = 1;
                self.last_stalled_pos = Some(pos);
            }
            Some(_) => {
                self.stalled_ticks = self.stalled_ticks.saturating_add(1);
            }
            None => {
                self.stalled_ticks = 1;
                self.last_stalled_pos = Some(pos);
            }
        }
        if self.stalled_ticks >= Self::STALL_TICKS_THRESHOLD {
            self.synthetic_fired = true;
            self.stalled_ticks = 0;
            self.last_stalled_pos = None;
            true
        } else {
            false
        }
    }

    /// Handles a real `PlayerEvent::EofReached(on)`. Returns `false` when a
    /// late `true` is deduplicated after a synthetic EOF already fired.
    pub fn on_real_eof(&mut self, on: bool) -> bool {
        self.stalled_ticks = 0;
        self.last_stalled_pos = None;
        if !on {
            self.synthetic_fired = false;
            return true;
        }
        !self.synthetic_fired
    }

    /// `CacheStall(false)` or `PlaybackRestart`: clears stall accumulation
    /// without clearing synthetic-EOF dedup if it already fired.
    pub fn on_cache_recovered(&mut self) {
        self.stalled_ticks = 0;
        self.last_stalled_pos = None;
    }

    /// `Seeking`: user or loop moved away from the stalled tail. Returns
    /// `true` if a synthetic EOF had fired (so the caller can emit a matching
    /// `on_eof(false)` to cancel any pending autoplay countdown even when
    /// mpv's real `eof-reached` stayed `false`).
    pub fn on_seek(&mut self) -> bool {
        let was_synthetic = self.synthetic_fired;
        self.reset();
        was_synthetic
    }

    /// New file (`restream`), `load_vod_stream`, or failed load.
    pub fn reset(&mut self) {
        self.stalled_ticks = 0;
        self.last_stalled_pos = None;
        self.synthetic_fired = false;
    }
}

#[cfg(test)]
mod tests {
    use bili_api::{Season, SeasonEpisode, SeasonSection, VideoPage, VideoStat};

    use super::*;

    #[test]
    fn eof_gate_forwards_when_not_dragging() {
        let mut g = EofGate::default();
        assert!(g.on_eof(true));
        assert!(g.on_eof(false));
        assert!(!g.set_dragging(true));
        assert!(!g.set_dragging(false));
    }

    #[test]
    fn eof_gate_holds_end_until_release() {
        let mut g = EofGate::default();
        assert!(!g.set_dragging(true));
        assert!(!g.on_eof(true));
        assert!(g.set_dragging(false));
        // Once only.
        assert!(!g.set_dragging(true));
        assert!(!g.set_dragging(false));
    }

    #[test]
    fn eof_gate_drag_away_drops_held_end() {
        let mut g = EofGate::default();
        g.set_dragging(true);
        assert!(!g.on_eof(true));
        assert!(g.on_eof(false));
        assert!(!g.set_dragging(false));
    }

    #[test]
    fn eof_gate_reset_drops_held_end() {
        let mut g = EofGate::default();
        assert!(!g.is_dragging());
        g.set_dragging(true);
        assert!(g.is_dragging());
        g.on_eof(true);
        g.reset();
        assert!(!g.set_dragging(false));
        assert!(!g.is_dragging());
    }

    #[test]
    fn eof_gate_release_drop_held_discards_stale_end() {
        let mut g = EofGate::default();
        assert!(!g.set_dragging(true));
        assert!(g.is_dragging());
        assert!(!g.on_eof(true));
        // Released after flushing a seek away from EOF: held end is discarded.
        assert!(!g.release(true));
        assert!(!g.is_dragging());
        // Subsequent release without a held end stays false.
        assert!(!g.release(false));

        // Released without seeked_away: held end runs once.
        assert!(!g.set_dragging(true));
        assert!(!g.on_eof(true));
        assert!(g.release(false));
        assert!(!g.is_dragging());
        assert!(!g.release(false));
    }

    #[test]
    fn switch_resume_covers_autoplay_manual_eof_and_inflight_pause_toggles() {
        let mut r = SwitchResume::default();
        // Inactive ignores user pause toggles and defaults to Keep.
        r.on_user_pause(true);
        r.on_user_pause(false);
        assert_eq!(r.take(), SwitchDecision::Keep);

        // Autoplay resumes by default.
        r.begin(SwitchOrigin::Autoplay);
        assert_eq!(r.take(), SwitchDecision::Resume);
        assert_eq!(r.take(), SwitchDecision::Keep, "take consumes once");

        // Autoplay + user pauses in flight -> stays paused.
        r.begin(SwitchOrigin::Autoplay);
        r.on_user_pause(true);
        assert_eq!(r.take(), SwitchDecision::Pause);

        // Autoplay + user pauses then resumes in flight -> resumes.
        r.begin(SwitchOrigin::Autoplay);
        r.on_user_pause(true);
        r.on_user_pause(false);
        assert_eq!(r.take(), SwitchDecision::Resume);

        // Manual switch after natural EOF -> auto-resumes.
        r.begin(SwitchOrigin::Manual {
            was_at_eof: true,
            user_paused: false,
        });
        assert_eq!(r.take(), SwitchDecision::Resume);

        // Manual switch after natural EOF + user pauses in flight -> pauses.
        r.begin(SwitchOrigin::Manual {
            was_at_eof: true,
            user_paused: false,
        });
        r.on_user_pause(true);
        assert_eq!(r.take(), SwitchDecision::Pause);

        // Manual switch after user explicitly paused at EOF -> stays paused.
        r.begin(SwitchOrigin::Manual {
            was_at_eof: true,
            user_paused: true,
        });
        assert_eq!(r.take(), SwitchDecision::Pause);
        // Unless user resumes in flight.
        r.begin(SwitchOrigin::Manual {
            was_at_eof: true,
            user_paused: true,
        });
        r.on_user_pause(false);
        assert_eq!(r.take(), SwitchDecision::Resume);

        // Mid-video manual switch keeps mpv's existing pause state.
        r.begin(SwitchOrigin::Manual {
            was_at_eof: false,
            user_paused: true,
        });
        assert_eq!(r.take(), SwitchDecision::Keep);
        r.begin(SwitchOrigin::Manual {
            was_at_eof: false,
            user_paused: false,
        });
        r.on_user_pause(true);
        assert_eq!(r.take(), SwitchDecision::Pause);

        // Clear / overwrite resets previous in-flight state.
        r.begin(SwitchOrigin::Autoplay);
        r.clear();
        r.on_user_pause(true);
        assert_eq!(r.take(), SwitchDecision::Keep);
    }

    #[test]
    fn near_eof_stall_guard_triggers_once_dedups_real_eof_and_resets_cleanly() {
        let mut g = NearEofStallGuard::default();

        // Mid-video stall never triggers.
        for _ in 0..10 {
            assert!(!g.sample(50.0, 100.0, true, false, false, false));
        }
        // Short clip before halfway (pos <= duration * 0.5) never triggers even inside 3 s window.
        for _ in 0..10 {
            assert!(!g.sample(1.0, 2.0, true, false, false, false));
        }
        // Paused, dragging, already EOF, not stalled, or invalid duration/pos never trigger.
        for (pos, dur, stalled, eof, paused, dragging) in [
            (98.5, 100.0, false, false, false, false),
            (98.5, 100.0, true, true, false, false),
            (98.5, 100.0, true, false, true, false),
            (98.5, 100.0, true, false, false, true),
            (98.5, 0.0, true, false, false, false),
            (98.5, f64::NAN, true, false, false, false),
            (f64::NAN, 100.0, true, false, false, false),
        ] {
            for _ in 0..6 {
                assert!(!g.sample(pos, dur, stalled, eof, paused, dragging));
            }
        }

        // Advancing position resets the stall counter.
        assert!(!g.sample(97.5, 100.0, true, false, false, false));
        assert!(!g.sample(97.5, 100.0, true, false, false, false));
        assert!(!g.sample(97.5, 100.0, true, false, false, false));
        assert!(!g.sample(97.5, 100.0, true, false, false, false));
        assert!(!g.sample(98.0, 100.0, true, false, false, false)); // advanced > 0.05 -> tick 1
        assert!(!g.sample(98.02, 100.0, true, false, false, false)); // within epsilon -> tick 2
        g.on_cache_recovered();
        assert!(!g.sample(98.0, 100.0, true, false, false, false)); // reset -> tick 1

        // 5 consecutive stagnant ticks within 3.0s of end trigger once.
        g.reset();
        for tick in 1..NearEofStallGuard::STALL_TICKS_THRESHOLD {
            assert!(
                !g.sample(98.0, 100.0, true, false, false, false),
                "tick {tick}"
            );
        }
        assert!(g.sample(98.0, 100.0, true, false, false, false));
        // Further stalled ticks do not re-fire.
        assert!(!g.sample(98.0, 100.0, true, false, false, false));
        // Late real EofReached(true) is deduplicated.
        assert!(!g.on_real_eof(true));
        // Cache recovery alone does not drop synthetic dedup.
        g.on_cache_recovered();
        assert!(!g.on_real_eof(true));
        // Leaving EOF (or seeking / reset) clears dedup so a future EOF fires normally.
        assert!(g.on_real_eof(false));
        assert!(g.on_real_eof(true));

        // Seeking also clears synthetic dedup and reports whether synthetic EOF was active.
        g.reset();
        assert!(!g.on_seek());
        for _ in 1..NearEofStallGuard::STALL_TICKS_THRESHOLD {
            assert!(!g.sample(99.0, 100.0, true, false, false, false));
        }
        assert!(g.sample(99.0, 100.0, true, false, false, false));
        assert!(!g.on_real_eof(true));
        assert!(g.on_seek());
        assert!(!g.on_seek());
        assert!(g.on_real_eof(true));
    }

    fn page(n: u32, cid: u64) -> VideoPage {
        VideoPage {
            page: n,
            cid,
            part: format!("part{n}"),
            duration: 100,
            width: 1920,
            height: 1080,
        }
    }

    fn ep(bvid: &str, cid: u64) -> SeasonEpisode {
        SeasonEpisode {
            bvid: bvid.into(),
            aid: 0,
            cid,
            title: format!("ep {bvid}"),
            duration: 100,
        }
    }

    fn info(
        bvid: &str,
        pages: Vec<VideoPage>,
        season: Option<Vec<Vec<SeasonEpisode>>>,
    ) -> VideoInfo {
        VideoInfo {
            bvid: bvid.into(),
            aid: 1,
            title: "t".into(),
            pic: String::new(),
            owner_name: String::new(),
            owner_mid: 0,
            owner_face: String::new(),
            pages,
            desc: String::new(),
            pubdate: 0,
            stat: VideoStat::default(),
            season: season.map(|sections| Season {
                id: 0,
                title: "s".into(),
                mid: 0,
                sections: sections
                    .into_iter()
                    .enumerate()
                    .map(|(i, episodes)| SeasonSection {
                        id: i as i64,
                        title: format!("sec{i}"),
                        episodes,
                    })
                    .collect(),
            }),
            copyright: 1,
            no_reprint: false,
            argue_msg: String::new(),
        }
    }

    fn switch(target: PlayTarget, title: &str) -> EndAction {
        EndAction::Switch {
            target,
            title: title.into(),
        }
    }

    fn video(bvid: &str, cid: u64) -> PlayTarget {
        PlayTarget::Video {
            bvid: bvid.into(),
            cid: Some(cid),
        }
    }

    #[test]
    fn multi_part_middle_goes_to_next_part() {
        let i = info("BVa", vec![page(1, 11), page(2, 12), page(3, 13)], None);
        for mode in [PlaybackMode::AutoNext, PlaybackMode::LoopList] {
            assert_eq!(
                next_target(mode, &i, 11),
                switch(PlayTarget::Cid(12), "P2 part2")
            );
        }
        let mut untitled = i.clone();
        untitled.pages[2].part.clear();
        assert_eq!(
            next_target(PlaybackMode::AutoNext, &untitled, 12),
            switch(PlayTarget::Cid(13), "P3")
        );
    }

    #[test]
    fn multi_part_last_goes_to_related_or_wraps() {
        let i = info("BVa", vec![page(1, 11), page(2, 12)], None);
        assert_eq!(
            next_target(PlaybackMode::AutoNext, &i, 12),
            EndAction::Related
        );
        assert_eq!(
            next_target(PlaybackMode::LoopList, &i, 12),
            switch(PlayTarget::Cid(11), "P1 part1")
        );
    }

    #[test]
    fn season_crosses_sections() {
        let season = vec![vec![ep("BVa", 11), ep("BVb", 21)], vec![ep("BVc", 31)]];
        let i = info("BVb", vec![page(1, 21)], Some(season));
        assert_eq!(
            next_target(PlaybackMode::AutoNext, &i, 21),
            switch(video("BVc", 31), "ep BVc")
        );
    }

    #[test]
    fn season_episode_with_parts_finishes_its_parts_first() {
        let season = vec![vec![ep("BVa", 11), ep("BVb", 21)]];
        let i = info("BVa", vec![page(1, 11), page(2, 12)], Some(season));
        assert_eq!(
            next_target(PlaybackMode::AutoNext, &i, 11),
            switch(PlayTarget::Cid(12), "P2 part2")
        );
        assert_eq!(
            next_target(PlaybackMode::AutoNext, &i, 12),
            switch(video("BVb", 21), "ep BVb")
        );
    }

    #[test]
    fn season_last_episode() {
        let season = vec![vec![ep("BVa", 11)], vec![ep("BVb", 21)]];
        let i = info("BVb", vec![page(1, 21)], Some(season));
        assert_eq!(
            next_target(PlaybackMode::AutoNext, &i, 21),
            EndAction::Related
        );
        assert_eq!(
            next_target(PlaybackMode::LoopList, &i, 21),
            switch(video("BVa", 11), "ep BVa")
        );
    }

    #[test]
    fn loop_list_wraps_to_first_episode_of_this_archive() {
        // The first episode is this archive (several parts): back to its P1.
        let season = vec![vec![ep("BVa", 11)]];
        let i = info("BVa", vec![page(1, 11), page(2, 12)], Some(season));
        assert_eq!(
            next_target(PlaybackMode::LoopList, &i, 12),
            switch(PlayTarget::Cid(11), "P1 part1")
        );
    }

    #[test]
    fn single_part_outside_a_season() {
        let i = info("BVa", vec![page(1, 11)], None);
        assert_eq!(
            next_target(PlaybackMode::AutoNext, &i, 11),
            EndAction::Related
        );
        assert_eq!(
            next_target(PlaybackMode::LoopList, &i, 11),
            EndAction::Restart
        );
        // Only item of a one-episode season: also a restart.
        let one = info("BVa", vec![page(1, 11)], Some(vec![vec![ep("BVa", 11)]]));
        assert_eq!(
            next_target(PlaybackMode::LoopList, &one, 11),
            EndAction::Restart
        );
        // Archive missing from its season data: as if no season.
        let stray = info("BVz", vec![page(1, 91)], Some(vec![vec![ep("BVa", 11)]]));
        assert_eq!(
            next_target(PlaybackMode::AutoNext, &stray, 91),
            EndAction::Related
        );
        assert_eq!(
            next_target(PlaybackMode::LoopList, &stray, 91),
            EndAction::Restart
        );
    }

    #[test]
    fn loop_one_and_pause_ignore_the_list() {
        let i = info("BVa", vec![page(1, 11), page(2, 12)], None);
        assert_eq!(
            next_target(PlaybackMode::LoopOne, &i, 11),
            EndAction::Restart
        );
        assert_eq!(
            next_target(PlaybackMode::PauseAtEnd, &i, 11),
            EndAction::Nothing
        );
    }

    fn queue(bvids: &[&str], pos: usize) -> PlayQueue {
        let items = bvids
            .iter()
            .map(|b| crate::play_queue::QueueItem {
                bvid: (*b).into(),
                title: format!("q {b}"),
                duration: 100,
            })
            .collect();
        let mut q = PlayQueue::new("稍后再看", items).expect("non-empty");
        q.pos = pos;
        q
    }

    fn queue_next(index: usize, target: PlayTarget, title: &str) -> EndAction {
        EndAction::QueueNext {
            index,
            target,
            title: title.into(),
        }
    }

    fn archive(bvid: &str) -> PlayTarget {
        PlayTarget::Video {
            bvid: bvid.into(),
            cid: None,
        }
    }

    #[test]
    fn queue_middle_item_goes_to_the_next_item() {
        let q = queue(&["BVa", "BVb", "BVc"], 1);
        // Season data is ignored: the queue decides.
        let season = vec![vec![ep("BVb", 21), ep("BVz", 91)]];
        let i = info("BVb", vec![page(1, 21)], Some(season));
        for mode in [PlaybackMode::AutoNext, PlaybackMode::LoopList] {
            assert_eq!(
                next_in_queue(mode, &i, 21, &q),
                queue_next(2, archive("BVc"), "q BVc")
            );
        }
        assert_eq!(
            next_in_queue(PlaybackMode::PauseAtEnd, &i, 21, &q),
            EndAction::Nothing
        );
        assert_eq!(
            next_in_queue(PlaybackMode::LoopOne, &i, 21, &q),
            EndAction::Restart
        );
    }

    #[test]
    fn queue_last_item_goes_related_or_wraps() {
        let q = queue(&["BVa", "BVb", "BVc"], 2);
        let i = info("BVc", vec![page(1, 31)], None);
        assert_eq!(
            next_in_queue(PlaybackMode::AutoNext, &i, 31, &q),
            EndAction::Related,
            "related after the queue (and the queue is left)"
        );
        assert_eq!(
            next_in_queue(PlaybackMode::LoopList, &i, 31, &q),
            queue_next(0, archive("BVa"), "q BVa")
        );
        assert_eq!(
            next_in_queue(PlaybackMode::PauseAtEnd, &i, 31, &q),
            EndAction::Nothing
        );
        assert_eq!(
            next_in_queue(PlaybackMode::LoopOne, &i, 31, &q),
            EndAction::Restart
        );
    }

    #[test]
    fn queue_multi_part_finishes_its_parts_first() {
        let q = queue(&["BVa", "BVb"], 0);
        let i = info("BVa", vec![page(1, 11), page(2, 12)], None);
        for mode in [PlaybackMode::AutoNext, PlaybackMode::LoopList] {
            assert_eq!(
                next_in_queue(mode, &i, 11, &q),
                switch(PlayTarget::Cid(12), "P2 part2")
            );
            assert_eq!(
                next_in_queue(mode, &i, 12, &q),
                queue_next(1, archive("BVb"), "q BVb")
            );
        }
        assert_eq!(
            next_in_queue(PlaybackMode::PauseAtEnd, &i, 11, &q),
            EndAction::Nothing
        );
        assert_eq!(
            next_in_queue(PlaybackMode::LoopOne, &i, 11, &q),
            EndAction::Restart
        );
        // Last queue item with parts: related only after its last part.
        let last = queue(&["BVz", "BVa"], 1);
        assert_eq!(
            next_in_queue(PlaybackMode::AutoNext, &i, 11, &last),
            switch(PlayTarget::Cid(12), "P2 part2")
        );
        assert_eq!(
            next_in_queue(PlaybackMode::AutoNext, &i, 12, &last),
            EndAction::Related
        );
    }

    #[test]
    fn single_item_queue() {
        let q = queue(&["BVa"], 0);
        let one = info("BVa", vec![page(1, 11)], None);
        assert_eq!(
            next_in_queue(PlaybackMode::AutoNext, &one, 11, &q),
            EndAction::Related
        );
        assert_eq!(
            next_in_queue(PlaybackMode::LoopList, &one, 11, &q),
            EndAction::QueueRestart { index: 0 }
        );
        assert_eq!(
            next_in_queue(PlaybackMode::PauseAtEnd, &one, 11, &q),
            EndAction::Nothing
        );
        assert_eq!(
            next_in_queue(PlaybackMode::LoopOne, &one, 11, &q),
            EndAction::Restart
        );
        // Several parts: LoopList goes back to its P1.
        let parts = info("BVa", vec![page(1, 11), page(2, 12)], None);
        assert_eq!(
            next_in_queue(PlaybackMode::LoopList, &parts, 12, &q),
            queue_next(0, PlayTarget::Cid(11), "P1 part1")
        );
        assert_eq!(
            next_in_queue(PlaybackMode::AutoNext, &parts, 12, &q),
            EndAction::Related
        );
    }

    fn temp_path(tag: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("bilinux-playback-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("playback.json");
        (dir, path)
    }

    #[test]
    fn mode_index_round_trip_and_file() {
        for mode in PlaybackMode::ALL {
            assert_eq!(PlaybackMode::from_index(mode.index()), mode);
        }
        assert_eq!(PlaybackMode::from_index(99), PlaybackMode::AutoNext);
        let (dir, path) = temp_path("mode");
        assert_eq!(load(&path), PlaybackSettings::default(), "missing file");
        let settings = PlaybackSettings {
            mode: PlaybackMode::LoopList,
            ..Default::default()
        };
        save(&path, &settings).expect("save");
        assert_eq!(load(&path), settings);
        std::fs::write(&path, "{not json").expect("write");
        assert_eq!(load(&path), PlaybackSettings::default(), "bad file");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "{not json",
            "bad file is not rewritten"
        );
        std::fs::write(&path, "[1, 2]").expect("write");
        assert_eq!(load(&path), PlaybackSettings::default(), "not an object");
        std::fs::write(&path, r#"{"mode":"nope"}"#).expect("write");
        assert_eq!(load(&path).mode, PlaybackMode::AutoNext, "unknown mode");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hold_speed_round_trip_and_field_fallback() {
        let (dir, path) = temp_path("hold");
        for (speed, rate) in HoldSpeed::ALL.into_iter().zip([
            None,
            Some(1.5),
            Some(2.0),
            Some(2.5),
            Some(3.0),
            Some(4.0),
        ]) {
            assert_eq!(HoldSpeed::from_index(speed.index()), speed);
            let settings = PlaybackSettings {
                hold_speed: speed,
                ..Default::default()
            };
            save(&path, &settings).unwrap();
            let raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(raw.get("hold_speed"), Some(&serde_json::json!(rate)));
            assert_eq!(load(&path), settings);
        }
        for raw in [
            r#"{"speed":1.5}"#,
            r#"{"speed":1.5,"hold_speed":0}"#,
            r#"{"speed":1.5,"hold_speed":3.1}"#,
            r#"{"speed":1.5,"hold_speed":"2"}"#,
            r#"{"speed":1.5,"hold_speed":false}"#,
        ] {
            std::fs::write(&path, raw).unwrap();
            let loaded = load(&path);
            assert_eq!(loaded.hold_speed, HoldSpeed::X3_0);
            assert_eq!(loaded.speed.value(), 1.5);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_file_round_trip() {
        let (dir, path) = temp_path("round");
        let settings = PlaybackSettings {
            mode: PlaybackMode::LoopOne,
            speed: Speed::from_value(1.5).expect("1.5"),
            hold_speed: HoldSpeed::X2_5,
            quality: QualityPref::AtMost(64),
            codec: CodecPref::Avc,
            subtitle: SubtitlePref::Lang {
                lan: "ai-zh".into(),
                ai: true,
            },
            aspect: VideoAspectMode::Ratio4x3,
            detail_default_fit: false,
        };
        save(&path, &settings).expect("save");
        assert_eq!(load(&path), settings);
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(
            raw,
            serde_json::json!({
                "mode": "loop_one",
                "speed": 1.5,
                "hold_speed": 2.5,
                "quality": 64,
                "codec": "avc",
                "subtitle": {"lan": "ai-zh", "ai": true},
                "aspect": "4:3",
                "detail_default_fit": false
            })
        );
        // Highest is stored as null and defaults keep detail_default_fit = true.
        let defaults = PlaybackSettings::default();
        assert_eq!(defaults.aspect, VideoAspectMode::Auto);
        assert!(defaults.detail_default_fit);
        save(&path, &defaults).expect("save");
        assert_eq!(load(&path), defaults);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_file_with_only_mode_reads_defaults_for_the_rest() {
        let (dir, path) = temp_path("old");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(&path, r#"{"mode":"loop_one"}"#).expect("write");
        let loaded = load(&path);
        assert_eq!(
            loaded,
            PlaybackSettings {
                mode: PlaybackMode::LoopOne,
                ..Default::default()
            }
        );
        assert_eq!(loaded.aspect, VideoAspectMode::Auto);
        assert!(loaded.detail_default_fit);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            r#"{"mode":"loop_one"}"#,
            "reading does not rewrite"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_invalid_field_resets_only_that_field() {
        let (dir, path) = temp_path("field");
        std::fs::create_dir_all(&dir).expect("dir");
        let cases = [
            (
                r#"{"mode":"loop_list","speed":3.7,"quality":64,"codec":"av1"}"#,
                PlaybackSettings {
                    mode: PlaybackMode::LoopList,
                    speed: Speed::NORMAL,
                    hold_speed: HoldSpeed::X3_0,
                    quality: QualityPref::AtMost(64),
                    codec: CodecPref::Av1,
                    subtitle: SubtitlePref::Off,
                    aspect: VideoAspectMode::Auto,
                    detail_default_fit: true,
                },
            ),
            (
                r#"{"mode":"loop_list","speed":0.75,"quality":999,"codec":"av1"}"#,
                PlaybackSettings {
                    mode: PlaybackMode::LoopList,
                    speed: Speed::from_value(0.75).expect("0.75"),
                    hold_speed: HoldSpeed::X3_0,
                    quality: QualityPref::Highest,
                    codec: CodecPref::Av1,
                    subtitle: SubtitlePref::Off,
                    aspect: VideoAspectMode::Auto,
                    detail_default_fit: true,
                },
            ),
            (
                r#"{"mode":"loop_list","speed":2.0,"quality":"x","codec":"vp9"}"#,
                PlaybackSettings {
                    mode: PlaybackMode::LoopList,
                    speed: Speed::from_value(2.0).expect("2.0"),
                    hold_speed: HoldSpeed::X3_0,
                    quality: QualityPref::Highest,
                    codec: CodecPref::Auto,
                    subtitle: SubtitlePref::Off,
                    aspect: VideoAspectMode::Auto,
                    detail_default_fit: true,
                },
            ),
            (
                r#"{"mode":7,"speed":"1.5","quality":null,"codec":"hevc"}"#,
                PlaybackSettings {
                    mode: PlaybackMode::AutoNext,
                    speed: Speed::NORMAL,
                    hold_speed: HoldSpeed::X3_0,
                    quality: QualityPref::Highest,
                    codec: CodecPref::Hevc,
                    subtitle: SubtitlePref::Off,
                    aspect: VideoAspectMode::Auto,
                    detail_default_fit: true,
                },
            ),
            (
                r#"{"mode":"loop_one","aspect":"21:9","detail_default_fit":false}"#,
                PlaybackSettings {
                    mode: PlaybackMode::LoopOne,
                    aspect: VideoAspectMode::Auto,
                    detail_default_fit: false,
                    ..Default::default()
                },
            ),
            (
                r#"{"mode":"loop_one","aspect":"fill_crop","detail_default_fit":"no"}"#,
                PlaybackSettings {
                    mode: PlaybackMode::LoopOne,
                    aspect: VideoAspectMode::FillCrop,
                    detail_default_fit: true,
                    ..Default::default()
                },
            ),
        ];
        for (raw, want) in cases {
            std::fs::write(&path, raw).expect("write");
            assert_eq!(load(&path), want, "{raw}");
            assert_eq!(std::fs::read_to_string(&path).expect("read"), raw);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn video_aspect_mode_round_trip_and_serde_names() {
        let (dir, path) = temp_path("aspect");
        let expected = [
            (VideoAspectMode::Auto, "auto", "自动（原比例）", "自动"),
            (VideoAspectMode::Ratio16x9, "16:9", "16:9", "16:9"),
            (VideoAspectMode::Ratio4x3, "4:3", "4:3", "4:3"),
            (
                VideoAspectMode::FillCrop,
                "fill_crop",
                "铺满（裁切）",
                "铺满",
            ),
            (VideoAspectMode::Stretch, "stretch", "拉伸填满", "拉伸"),
        ];
        assert_eq!(VideoAspectMode::ALL.len(), expected.len());
        for (idx, (mode, wire, title, short)) in expected.into_iter().enumerate() {
            assert_eq!(VideoAspectMode::ALL[idx], mode);
            assert_eq!(mode.index(), idx as u32);
            assert_eq!(VideoAspectMode::from_index(idx as u32), mode);
            assert_eq!(mode.title(), title);
            assert_eq!(mode.short_title(), short);
            assert_eq!(serde_json::to_value(mode).expect("json"), wire);
            let settings = PlaybackSettings {
                aspect: mode,
                ..Default::default()
            };
            save(&path, &settings).expect("save");
            assert_eq!(load(&path).aspect, mode);
        }
        assert_eq!(VideoAspectMode::from_index(99), VideoAspectMode::Auto);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subtitle_field_reads_alone_and_bad_values_are_off() {
        let (dir, path) = temp_path("subtitle");
        std::fs::create_dir_all(&dir).expect("dir");
        let zh = SubtitlePref::Lang {
            lan: "zh-CN".into(),
            ai: false,
        };
        for (raw, want) in [
            (r#"{"mode":"loop_one"}"#, SubtitlePref::Off),
            (r#"{"subtitle":null}"#, SubtitlePref::Off),
            (r#"{"subtitle":{"lan":"zh-CN","ai":false}}"#, zh.clone()),
            (r#"{"subtitle":{"lan":"zh-CN"}}"#, SubtitlePref::Off),
            (r#"{"subtitle":{"lan":"","ai":true}}"#, SubtitlePref::Off),
            (r#"{"subtitle":{"lan":"a b","ai":true}}"#, SubtitlePref::Off),
            (r#"{"subtitle":"zh"}"#, SubtitlePref::Off),
            (r#"{"subtitle":{"lan":"ai-","ai":true}}"#, SubtitlePref::Off),
        ] {
            std::fs::write(&path, raw).expect("write");
            assert_eq!(load(&path).subtitle, want, "{raw}");
            assert_eq!(std::fs::read_to_string(&path).expect("read"), raw);
        }
        // A bad subtitle does not reset the other fields.
        std::fs::write(&path, r#"{"mode":"loop_one","subtitle":5}"#).expect("write");
        assert_eq!(load(&path).mode, PlaybackMode::LoopOne);
        assert_eq!(zh.key(), Some(("zh".into(), false)));
        assert_eq!(SubtitlePref::Off.key(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn speed_steps_stop_at_both_ends() {
        let mut s = Speed::NORMAL;
        assert_eq!(s.value(), 1.0);
        assert!(s.is_normal());
        assert_eq!(s.label(), "1.0×");
        let mut up = Vec::new();
        for _ in 0..5 {
            s = s.step(true);
            up.push(s.value());
        }
        assert_eq!(up, [1.25, 1.5, 2.0, 2.0, 2.0]);
        assert_eq!(s.label(), "2.0×");
        for _ in 0..8 {
            s = s.step(false);
        }
        assert_eq!(s.value(), 0.5);
        assert_eq!(s.label(), "0.5×");
        assert_eq!(s.step(false), s);
        for (i, v) in Speed::VALUES.iter().enumerate() {
            let speed = Speed::from_value(*v).expect("step");
            assert_eq!(speed.index(), i as u32);
            assert_eq!(Speed::from_index(i as u32), speed);
        }
        assert_eq!(Speed::from_value(1.1), None);
        assert_eq!(Speed::from_index(99), Speed::NORMAL);
    }

    #[test]
    fn quality_pref_from_picked_and_index() {
        assert_eq!(QualityPref::from_picked(127), QualityPref::Highest);
        assert_eq!(QualityPref::from_picked(200), QualityPref::Highest);
        assert_eq!(QualityPref::from_picked(74), QualityPref::AtMost(74));
        assert_eq!(QualityPref::from_picked(80), QualityPref::AtMost(80));
        // HDR / DV (not in the menu) cap at 4K; odd values go down.
        assert_eq!(QualityPref::from_picked(126), QualityPref::AtMost(120));
        assert_eq!(QualityPref::from_picked(100), QualityPref::AtMost(80));
        assert_eq!(QualityPref::from_picked(6), QualityPref::AtMost(16));
        assert_eq!(QualityPref::Highest.max_qn(), None);
        assert_eq!(QualityPref::AtMost(64).max_qn(), Some(64));
        let titles = QualityPref::titles();
        assert_eq!(titles.len(), QualityPref::QNS.len() + 1);
        assert_eq!(titles[0], "最高可用");
        for i in 0..titles.len() as u32 {
            assert_eq!(QualityPref::from_index(i).index(), i);
        }
        assert_eq!(QualityPref::from_index(99), QualityPref::Highest);
    }

    #[test]
    fn codec_pref_orders_the_choice_first() {
        assert_eq!(CodecPref::Auto.order(), DEFAULT_CODECS.to_vec());
        assert_eq!(
            CodecPref::Avc.order(),
            vec![Codec::Avc, Codec::Hevc, Codec::Av1]
        );
        assert_eq!(
            CodecPref::Av1.order(),
            vec![Codec::Av1, Codec::Hevc, Codec::Avc]
        );
        assert_eq!(
            CodecPref::Hevc.order(),
            vec![Codec::Hevc, Codec::Avc, Codec::Av1]
        );
        for c in CodecPref::ALL {
            assert_eq!(CodecPref::from_index(c.index()), c);
        }
        let pref = PlaybackSettings {
            quality: QualityPref::AtMost(64),
            codec: CodecPref::Avc,
            ..Default::default()
        }
        .preference();
        assert_eq!(pref.max_qn, Some(64));
        assert_eq!(pref.codecs[0], Codec::Avc);
    }

    fn decode_pgc_season(body: serde_json::Value) -> PgcSeason {
        let server =
            crate::vod::playback::tests::LocalMock::new(vec![("/pgc/view/web/season", vec![body])]);
        crate::vod::playback::tests::run(server.client().pgc_season(PgcId::Season(1000)))
            .expect("decode PGC season fixture")
    }

    fn pgc_switch(season_id: u64, ep_id: u64, title: &str) -> EndAction {
        EndAction::Switch {
            target: PlayTarget::Pgc {
                season_id: Some(season_id),
                intent: PgcRef {
                    id: PgcId::Episode(ep_id),
                    start: None,
                },
            },
            title: title.into(),
        }
    }

    #[test]
    fn pgc_non_full_access_unknown_and_unplayable_always_hold_end() {
        use bili_api::pgc::{UnknownAccess, UnsupportedMedia};

        let season = decode_pgc_season(crate::vod::playback::tests::season_body());
        for access in [
            Access::Preview,
            Access::Unknown(UnknownAccess::PreviewFlag),
            Access::Unsupported(UnsupportedMedia::Drm),
        ] {
            for ep_id in [3001, 3002, 3003, 3011, 3012, 9999] {
                for mode in PlaybackMode::ALL {
                    assert_eq!(
                        next_pgc_target(mode, &season, ep_id, access),
                        EndAction::Nothing,
                        "access={access:?} ep={ep_id} mode={mode:?}"
                    );
                }
            }
        }
        // Full access still holds on unknown episode, unplayable episode, or season_id == 0.
        for ep_id in [3003, 9999] {
            for mode in PlaybackMode::ALL {
                assert_eq!(
                    next_pgc_target(mode, &season, ep_id, Access::Full),
                    EndAction::Nothing
                );
            }
        }
        let mut zero_season = season.clone();
        zero_season.season_id = 0;
        for mode in PlaybackMode::ALL {
            assert_eq!(
                next_pgc_target(mode, &zero_season, 3001, Access::Full),
                EndAction::Nothing
            );
        }
    }

    #[test]
    fn pgc_full_main_group_skips_unplayable_and_never_crosses_into_sections() {
        let mut body = crate::vod::playback::tests::season_body();
        body["result"]["episodes"] = serde_json::json!([
            { "id": 3000, "title": "0", "long_title": "预告占位" },
            { "id": 3001, "ep_id": 3001, "aid": 4001, "bvid": "BV1GJ411x7h7", "cid": 5001, "title": "1", "long_title": "测试第一集", "duration": 1441000, "status": 2 },
            { "id": 3003, "title": "2", "long_title": "中间缺媒体" },
            { "id": 3002, "aid": 4002, "bvid": "BV1xx411c7mD", "cid": 5002, "title": "3", "long_title": "测试第三集", "duration": 1452000, "status": 13 },
            { "id": 3004, "title": "4", "long_title": "末尾缺媒体" }
        ]);
        let season = decode_pgc_season(body);

        // PauseAtEnd and LoopOne ignore list position.
        assert_eq!(
            next_pgc_target(PlaybackMode::PauseAtEnd, &season, 3001, Access::Full),
            EndAction::Nothing
        );
        assert_eq!(
            next_pgc_target(PlaybackMode::LoopOne, &season, 3001, Access::Full),
            EndAction::Restart
        );

        // Middle playable skips unplayable 3003 to 3002.
        for mode in [PlaybackMode::AutoNext, PlaybackMode::LoopList] {
            assert_eq!(
                next_pgc_target(mode, &season, 3001, Access::Full),
                pgc_switch(1000, 3002, "3 测试第三集")
            );
        }

        // Last playable (followed only by unplayable 3004) treats main group as ended:
        // AutoNext -> Related (never jumps into section[0] 3011);
        // LoopList -> wraps to first playable (3001, skipping leading unplayable 3000).
        assert_eq!(
            next_pgc_target(PlaybackMode::AutoNext, &season, 3002, Access::Full),
            EndAction::Related
        );
        assert_eq!(
            next_pgc_target(PlaybackMode::LoopList, &season, 3002, Access::Full),
            pgc_switch(1000, 3001, "1 测试第一集")
        );
    }

    #[test]
    fn pgc_full_sections_stay_isolated_and_single_playable_wraps_to_restart() {
        let mut body = crate::vod::playback::tests::season_body();
        body["result"]["section"] = serde_json::json!([
            {
                "id": 6001,
                "title": "PV&其他",
                "episodes": [
                    { "id": 3010, "title": "缺媒体PV" },
                    { "id": 3011, "aid": 4011, "cid": 5011, "title": "PV1", "duration": 120000 },
                    { "id": 3012, "title": "占位PV" },
                    { "id": 3013, "aid": 4013, "cid": 5013, "title": "PV2", "duration": 90000 }
                ]
            },
            {
                "id": 6002,
                "title": "OP&ED",
                "episodes": [
                    { "ep_id": 3020, "title": "缺媒体OP" },
                    { "ep_id": 3021, "aid": 4021, "cid": 5021, "title": "OP1", "duration": 90000 },
                    { "ep_id": 3022, "title": "缺媒体ED" }
                ]
            }
        ]);
        let season = decode_pgc_season(body);

        // Within section 0: 3011 skips 3012 -> 3013.
        assert_eq!(
            next_pgc_target(PlaybackMode::AutoNext, &season, 3011, Access::Full),
            pgc_switch(1000, 3013, "PV2")
        );
        // End of section 0: never crosses into section 1 (3021) or main episodes (3001).
        assert_eq!(
            next_pgc_target(PlaybackMode::AutoNext, &season, 3013, Access::Full),
            EndAction::Related
        );
        assert_eq!(
            next_pgc_target(PlaybackMode::LoopList, &season, 3013, Access::Full),
            pgc_switch(1000, 3011, "PV1")
        );

        // Section 1 has only one playable episode (3021) surrounded by unplayable placeholders.
        assert_eq!(
            next_pgc_target(PlaybackMode::AutoNext, &season, 3021, Access::Full),
            EndAction::Related
        );
        assert_eq!(
            next_pgc_target(PlaybackMode::LoopList, &season, 3021, Access::Full),
            EndAction::Restart
        );
        assert_eq!(
            next_pgc_target(PlaybackMode::LoopOne, &season, 3021, Access::Full),
            EndAction::Restart
        );
        assert_eq!(
            next_pgc_target(PlaybackMode::PauseAtEnd, &season, 3021, Access::Full),
            EndAction::Nothing
        );

        // Single-episode main group under LoopList -> Restart.
        let mut single_main = crate::vod::playback::tests::season_body();
        single_main["result"]["episodes"] = serde_json::json!([
            { "id": 3001, "ep_id": 3001, "aid": 4001, "bvid": "BV1GJ411x7h7", "cid": 5001, "title": "1", "long_title": "单集", "duration": 1441000, "status": 2 }
        ]);
        let single_season = decode_pgc_season(single_main);
        assert_eq!(
            next_pgc_target(PlaybackMode::LoopList, &single_season, 3001, Access::Full),
            EndAction::Restart
        );
    }

    #[test]
    fn episode_nav_covers_single_part_multipart_season_queue_and_pgc() {
        // Single-part archive without season.
        let one = info("BV1one", vec![page(1, 11)], None);
        assert_eq!(
            archive_nav(&one, 11),
            EpisodeNav {
                prev: None,
                next: Some(EpisodeStep::Related),
            }
        );

        // Multi-part archive with season across two sections.
        let season = Some(vec![
            vec![ep("BV1a", 100)],
            vec![ep("BV1b", 101), ep("BV1c", 102)],
        ]);
        let mut p1 = page(1, 21);
        p1.part = "上".into();
        let mut p2 = page(2, 22);
        p2.part = "下".into();
        let s = info("BV1b", vec![p1, p2], season.clone());
        assert_eq!(
            archive_nav(&s, 21),
            EpisodeNav {
                prev: Some(EpisodeStep::Switch {
                    target: PlayTarget::Video {
                        bvid: "BV1a".into(),
                        cid: Some(100),
                    },
                    title: "ep BV1a".into(),
                    queue_index: None,
                }),
                next: Some(EpisodeStep::Switch {
                    target: PlayTarget::Cid(22),
                    title: "P2 下".into(),
                    queue_index: None,
                }),
            }
        );
        assert_eq!(
            archive_nav(&s, 22),
            EpisodeNav {
                prev: Some(EpisodeStep::Switch {
                    target: PlayTarget::Cid(21),
                    title: "P1 上".into(),
                    queue_index: None,
                }),
                next: Some(EpisodeStep::Switch {
                    target: PlayTarget::Video {
                        bvid: "BV1c".into(),
                        cid: Some(102),
                    },
                    title: "ep BV1c".into(),
                    queue_index: None,
                }),
            }
        );
        let tail = info("BV1c", vec![page(1, 31)], season.clone());
        assert_eq!(archive_nav(&tail, 31).next, Some(EpisodeStep::Related));
        let head = info("BV1a", vec![page(1, 11)], season);
        assert_eq!(head_prev(&head, 11), None);

        // Queue: parts win inside archive, queue steps across archives, ends with Related.
        let q_first = queue(&["BV1a", "BV1b", "BV1c"], 0);
        let q_mid = queue(&["BV1a", "BV1b", "BV1c"], 1);
        let q_last = queue(&["BV1a", "BV1b", "BV1c"], 2);
        assert_eq!(
            queue_nav(&head, 11, &q_first),
            EpisodeNav {
                prev: None,
                next: Some(EpisodeStep::Switch {
                    target: PlayTarget::Video {
                        bvid: "BV1b".into(),
                        cid: None,
                    },
                    title: "q BV1b".into(),
                    queue_index: Some(1),
                }),
            }
        );
        assert_eq!(
            queue_nav(&s, 21, &q_mid),
            EpisodeNav {
                prev: Some(EpisodeStep::Switch {
                    target: PlayTarget::Video {
                        bvid: "BV1a".into(),
                        cid: None,
                    },
                    title: "q BV1a".into(),
                    queue_index: Some(0),
                }),
                next: Some(EpisodeStep::Switch {
                    target: PlayTarget::Cid(22),
                    title: "P2 下".into(),
                    queue_index: None,
                }),
            }
        );
        assert_eq!(
            queue_nav(&s, 22, &q_mid).next,
            Some(EpisodeStep::Switch {
                target: PlayTarget::Video {
                    bvid: "BV1c".into(),
                    cid: None,
                },
                title: "q BV1c".into(),
                queue_index: Some(2),
            })
        );
        assert_eq!(
            queue_nav(&tail, 31, &q_last).next,
            Some(EpisodeStep::Related)
        );

        // PGC: skips unplayable entries within its own group; Related only on Full.
        let mut body = crate::vod::playback::tests::season_body();
        body["result"]["episodes"] = serde_json::json!([
            { "ep_id": 3000, "title": "不可播前" },
            { "ep_id": 3001, "aid": 4001, "cid": 5001, "title": "1", "long_title": "第1集", "duration": 100000 },
            { "ep_id": 3002, "title": "不可播中" },
            { "ep_id": 3003, "aid": 4003, "cid": 5003, "title": "2", "long_title": "第2集", "duration": 100000 }
        ]);
        let season = decode_pgc_season(body);
        assert_eq!(pgc_nav(&season, 3001, Some(Access::Full)).prev, None);
        assert_eq!(
            pgc_nav(&season, 3001, Some(Access::Full)).next,
            Some(EpisodeStep::Switch {
                target: pgc_episode_target(1000, 3003),
                title: "2 第2集".into(),
                queue_index: None,
            })
        );
        assert_eq!(
            pgc_nav(&season, 3003, Some(Access::Full)).prev,
            Some(EpisodeStep::Switch {
                target: pgc_episode_target(1000, 3001),
                title: "1 第1集".into(),
                queue_index: None,
            })
        );
        assert_eq!(
            pgc_nav(&season, 3003, Some(Access::Full)).next,
            Some(EpisodeStep::Related)
        );
        assert_eq!(pgc_nav(&season, 3003, Some(Access::Preview)).next, None);
        assert_eq!(pgc_nav(&season, 3003, None).next, None);
        assert_eq!(
            pgc_nav(&season, 9999, Some(Access::Full)),
            EpisodeNav::default()
        );
    }

    fn head_prev(info: &VideoInfo, cid: u64) -> Option<EpisodeStep> {
        archive_nav(info, cid).prev
    }
}
