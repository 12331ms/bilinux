//! Customizable keyboard shortcuts (`shortcuts.json`): normalized chords,
//! collision-free bindings, lenient load / atomic save, and main-thread weak
//! broadcast to live handlers and tooltips.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use gtk4::gdk;
use gtk4::glib::translate::{FromGlib, IntoGlib};
use serde::{Deserialize, Serialize};

const FILE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutCategory {
    Playback,
    Interact,
    WindowTabs,
}

impl ShortcutCategory {
    pub const ALL: [Self; 3] = [Self::Playback, Self::Interact, Self::WindowTabs];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Playback => "播放控制",
            Self::Interact => "视频互动",
            Self::WindowTabs => "窗口与标签",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    // Playback (17)
    PlayPause,
    SeekBackShort,
    SeekForwardShort,
    SeekBackLong,
    SeekForwardLong,
    VolumeUp,
    VolumeDown,
    ToggleMute,
    ToggleDanmaku,
    ToggleFullscreen,
    ToggleWindowFill,
    SpeedDown,
    SpeedUp,
    ToggleSubtitle,
    PrevEpisode,
    NextEpisode,
    FocusDanmakuInput,
    // Interact (3)
    Like,
    Coin,
    Favorite,
    // Window & Tabs (5)
    ToggleTabSidebar,
    CloseTab,
    NextTab,
    PrevTab,
    QuitApp,
}

impl ShortcutAction {
    pub const COUNT: usize = 25;

    pub const ALL: [Self; Self::COUNT] = [
        Self::PlayPause,
        Self::SeekBackShort,
        Self::SeekForwardShort,
        Self::SeekBackLong,
        Self::SeekForwardLong,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::ToggleMute,
        Self::ToggleDanmaku,
        Self::ToggleFullscreen,
        Self::ToggleWindowFill,
        Self::SpeedDown,
        Self::SpeedUp,
        Self::ToggleSubtitle,
        Self::PrevEpisode,
        Self::NextEpisode,
        Self::FocusDanmakuInput,
        Self::Like,
        Self::Coin,
        Self::Favorite,
        Self::ToggleTabSidebar,
        Self::CloseTab,
        Self::NextTab,
        Self::PrevTab,
        Self::QuitApp,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn wire(self) -> &'static str {
        match self {
            Self::PlayPause => "play_pause",
            Self::SeekBackShort => "seek_back_short",
            Self::SeekForwardShort => "seek_forward_short",
            Self::SeekBackLong => "seek_back_long",
            Self::SeekForwardLong => "seek_forward_long",
            Self::VolumeUp => "volume_up",
            Self::VolumeDown => "volume_down",
            Self::ToggleMute => "toggle_mute",
            Self::ToggleDanmaku => "toggle_danmaku",
            Self::ToggleFullscreen => "toggle_fullscreen",
            Self::ToggleWindowFill => "toggle_window_fill",
            Self::SpeedDown => "speed_down",
            Self::SpeedUp => "speed_up",
            Self::ToggleSubtitle => "toggle_subtitle",
            Self::PrevEpisode => "prev_episode",
            Self::NextEpisode => "next_episode",
            Self::FocusDanmakuInput => "focus_danmaku_input",
            Self::Like => "like",
            Self::Coin => "coin",
            Self::Favorite => "favorite",
            Self::ToggleTabSidebar => "toggle_tab_sidebar",
            Self::CloseTab => "close_tab",
            Self::NextTab => "next_tab",
            Self::PrevTab => "prev_tab",
            Self::QuitApp => "quit_app",
        }
    }

    pub const fn category(self) -> ShortcutCategory {
        match self {
            Self::PlayPause
            | Self::SeekBackShort
            | Self::SeekForwardShort
            | Self::SeekBackLong
            | Self::SeekForwardLong
            | Self::VolumeUp
            | Self::VolumeDown
            | Self::ToggleMute
            | Self::ToggleDanmaku
            | Self::ToggleFullscreen
            | Self::ToggleWindowFill
            | Self::SpeedDown
            | Self::SpeedUp
            | Self::ToggleSubtitle
            | Self::PrevEpisode
            | Self::NextEpisode
            | Self::FocusDanmakuInput => ShortcutCategory::Playback,
            Self::Like | Self::Coin | Self::Favorite => ShortcutCategory::Interact,
            Self::ToggleTabSidebar
            | Self::CloseTab
            | Self::NextTab
            | Self::PrevTab
            | Self::QuitApp => ShortcutCategory::WindowTabs,
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::PlayPause => "播放 / 暂停",
            Self::SeekBackShort => "快退 5 秒",
            Self::SeekForwardShort => "快进 5 秒",
            Self::SeekBackLong => "快退 60 秒",
            Self::SeekForwardLong => "快进 60 秒",
            Self::VolumeUp => "音量增大 5%",
            Self::VolumeDown => "音量减小 5%",
            Self::ToggleMute => "静音 / 取消静音",
            Self::ToggleDanmaku => "开关弹幕",
            Self::ToggleFullscreen => "全屏 / 退出全屏",
            Self::ToggleWindowFill => "铺满窗口 / 退出铺满窗口",
            Self::SpeedDown => "降低倍速",
            Self::SpeedUp => "提高倍速",
            Self::ToggleSubtitle => "开关字幕",
            Self::PrevEpisode => "上一集 / 上一 P",
            Self::NextEpisode => "下一集 / 下一 P",
            Self::FocusDanmakuInput => "聚焦弹幕输入框",
            Self::Like => "点赞 / 取消点赞",
            Self::Coin => "投币",
            Self::Favorite => "收藏",
            Self::ToggleTabSidebar => "折叠 / 展开标签栏",
            Self::CloseTab => "关闭当前标签页",
            Self::NextTab => "切换到下一个标签页",
            Self::PrevTab => "切换到上一个标签页",
            Self::QuitApp => "退出应用",
        }
    }

    pub const fn subtitle(self) -> Option<&'static str> {
        match self {
            Self::SeekForwardShort => Some("点播播放中长按可临时倍速，松开恢复"),
            Self::SpeedDown
            | Self::SpeedUp
            | Self::ToggleSubtitle
            | Self::PrevEpisode
            | Self::NextEpisode
            | Self::Like
            | Self::Coin
            | Self::Favorite => Some("仅点播生效"),
            Self::ToggleTabSidebar | Self::CloseTab | Self::NextTab | Self::PrevTab => {
                Some("仅播放窗口生效")
            }
            Self::QuitApp => Some("主窗口与播放窗口均生效"),
            _ => None,
        }
    }

    pub const fn default_chord(self) -> KeyChord {
        match self {
            Self::PlayPause => KeyChord::plain(gdk::Key::space),
            Self::SeekBackShort => KeyChord::plain(gdk::Key::Left),
            Self::SeekForwardShort => KeyChord::plain(gdk::Key::Right),
            Self::SeekBackLong => KeyChord::shift(gdk::Key::Left),
            Self::SeekForwardLong => KeyChord::shift(gdk::Key::Right),
            Self::VolumeUp => KeyChord::plain(gdk::Key::Up),
            Self::VolumeDown => KeyChord::plain(gdk::Key::Down),
            Self::ToggleMute => KeyChord::plain(gdk::Key::m),
            Self::ToggleDanmaku => KeyChord::plain(gdk::Key::d),
            Self::ToggleFullscreen => KeyChord::plain(gdk::Key::f),
            Self::ToggleWindowFill => KeyChord::plain(gdk::Key::t),
            Self::SpeedDown => KeyChord::plain(gdk::Key::bracketleft),
            Self::SpeedUp => KeyChord::plain(gdk::Key::bracketright),
            Self::ToggleSubtitle => KeyChord::plain(gdk::Key::c),
            Self::PrevEpisode => KeyChord::shift(gdk::Key::p),
            Self::NextEpisode => KeyChord::shift(gdk::Key::n),
            Self::FocusDanmakuInput => KeyChord::plain(gdk::Key::Return),
            Self::Like => KeyChord::plain(gdk::Key::q),
            Self::Coin => KeyChord::plain(gdk::Key::w),
            Self::Favorite => KeyChord::plain(gdk::Key::e),
            Self::ToggleTabSidebar => KeyChord::ctrl(gdk::Key::b),
            Self::CloseTab => KeyChord::ctrl(gdk::Key::w),
            Self::NextTab => KeyChord::ctrl(gdk::Key::Tab),
            Self::PrevTab => KeyChord::ctrl_shift(gdk::Key::Tab),
            Self::QuitApp => KeyChord::ctrl(gdk::Key::q),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct ShortcutMods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_: bool,
}

impl ShortcutMods {
    pub const NONE: Self = Self {
        ctrl: false,
        shift: false,
        alt: false,
        super_: false,
    };

    pub const fn is_empty(self) -> bool {
        !self.ctrl && !self.shift && !self.alt && !self.super_
    }

    /// True when a command modifier (`Ctrl` / `Alt` / `Super`) is held.
    /// Plain keys and `Shift`-only keys return `false`.
    pub const fn has_command_mod(self) -> bool {
        self.ctrl || self.alt || self.super_
    }

    /// Extract meaningful shortcut modifiers, ignoring lock masks such as
    /// CapsLock / NumLock. `SUPER_MASK` and `META_MASK` fold into `super_`.
    pub fn from_gdk(mods: gdk::ModifierType) -> Self {
        Self {
            ctrl: mods.contains(gdk::ModifierType::CONTROL_MASK),
            shift: mods.contains(gdk::ModifierType::SHIFT_MASK),
            alt: mods.contains(gdk::ModifierType::ALT_MASK),
            super_: mods.intersects(gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub key: gdk::Key,
    pub mods: ShortcutMods,
}

impl KeyChord {
    const fn plain(key: gdk::Key) -> Self {
        Self {
            key,
            mods: ShortcutMods::NONE,
        }
    }

    const fn shift(key: gdk::Key) -> Self {
        Self {
            key,
            mods: ShortcutMods {
                ctrl: false,
                shift: true,
                alt: false,
                super_: false,
            },
        }
    }

    const fn ctrl(key: gdk::Key) -> Self {
        Self {
            key,
            mods: ShortcutMods {
                ctrl: true,
                shift: false,
                alt: false,
                super_: false,
            },
        }
    }

    const fn ctrl_shift(key: gdk::Key) -> Self {
        Self {
            key,
            mods: ShortcutMods {
                ctrl: true,
                shift: true,
                alt: false,
                super_: false,
            },
        }
    }

    /// Normalize a raw GDK key press into a canonical chord.
    /// Returns `None` for standalone modifier keys and `VoidSymbol`.
    pub fn normalize(key: gdk::Key, mods: gdk::ModifierType) -> Option<Self> {
        if is_modifier_or_void(key) {
            return None;
        }
        let mut smods = ShortcutMods::from_gdk(mods);
        let key = if key == gdk::Key::ISO_Left_Tab {
            smods.shift = true;
            gdk::Key::Tab
        } else {
            normalize_keyval(key)
        };
        Some(Self { key, mods: smods })
    }

    /// True for bare `Escape` or bare `BackSpace` (reserved for fixed navigation).
    pub fn is_reserved_fixed(self) -> bool {
        self.mods.is_empty() && matches!(self.key, gdk::Key::Escape | gdk::Key::BackSpace)
    }

    pub fn to_wire(self) -> String {
        let mut parts = Vec::with_capacity(5);
        if self.mods.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.mods.shift {
            parts.push("Shift".to_owned());
        }
        if self.mods.alt {
            parts.push("Alt".to_owned());
        }
        if self.mods.super_ {
            parts.push("Super".to_owned());
        }
        let key_name = self
            .key
            .name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("0x{:x}", self.key.into_glib()));
        parts.push(key_name);
        parts.join("+")
    }

    pub fn from_wire(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let mut mods = gdk::ModifierType::empty();
        let mut key_part: Option<&str> = None;
        for part in raw.split('+') {
            let token = part.trim();
            if token.is_empty() {
                return None;
            }
            match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods |= gdk::ModifierType::CONTROL_MASK,
                "shift" => mods |= gdk::ModifierType::SHIFT_MASK,
                "alt" => mods |= gdk::ModifierType::ALT_MASK,
                "super" | "meta" => mods |= gdk::ModifierType::SUPER_MASK,
                _ => {
                    if key_part.is_some() {
                        return None;
                    }
                    key_part = Some(token);
                }
            }
        }
        let key_name = key_part?;
        let key = if let Some(hex) = key_name.strip_prefix("0x") {
            let val = u32::from_str_radix(hex, 16).ok()?;
            // SAFETY: GDK keyvals are raw XKB u32 symbols; normalize() rejects VoidSymbol.
            unsafe { gdk::Key::from_glib(val) }
        } else {
            let k = gdk::Key::from_name(key_name)?;
            if k == gdk::Key::VoidSymbol {
                return None;
            }
            k
        };
        Self::normalize(key, mods)
    }

    pub fn display_tokens(self) -> Vec<String> {
        let mut tokens = Vec::with_capacity(5);
        if self.mods.ctrl {
            tokens.push("Ctrl".to_owned());
        }
        if self.mods.shift {
            tokens.push("Shift".to_owned());
        }
        if self.mods.alt {
            tokens.push("Alt".to_owned());
        }
        if self.mods.super_ {
            tokens.push("Super".to_owned());
        }
        tokens.push(key_display_label(self.key));
        tokens
    }

    pub fn display_string(self) -> String {
        self.display_tokens().join("+")
    }
}

fn is_modifier_or_void(key: gdk::Key) -> bool {
    matches!(
        key,
        gdk::Key::VoidSymbol
            | gdk::Key::Shift_L
            | gdk::Key::Shift_R
            | gdk::Key::Control_L
            | gdk::Key::Control_R
            | gdk::Key::Alt_L
            | gdk::Key::Alt_R
            | gdk::Key::Super_L
            | gdk::Key::Super_R
            | gdk::Key::Meta_L
            | gdk::Key::Meta_R
            | gdk::Key::Hyper_L
            | gdk::Key::Hyper_R
            | gdk::Key::Caps_Lock
            | gdk::Key::Shift_Lock
            | gdk::Key::Num_Lock
            | gdk::Key::Scroll_Lock
            | gdk::Key::ISO_Level3_Shift
            | gdk::Key::ISO_Level5_Shift
            | gdk::Key::Mode_switch
    )
}

fn normalize_keyval(key: gdk::Key) -> gdk::Key {
    let aliased = match key {
        gdk::Key::KP_Enter | gdk::Key::ISO_Enter => gdk::Key::Return,
        gdk::Key::KP_Space => gdk::Key::space,
        gdk::Key::KP_Tab => gdk::Key::Tab,
        gdk::Key::KP_Left => gdk::Key::Left,
        gdk::Key::KP_Right => gdk::Key::Right,
        gdk::Key::KP_Up => gdk::Key::Up,
        gdk::Key::KP_Down => gdk::Key::Down,
        gdk::Key::KP_Home => gdk::Key::Home,
        gdk::Key::KP_End => gdk::Key::End,
        gdk::Key::KP_Page_Up => gdk::Key::Page_Up,
        gdk::Key::KP_Page_Down => gdk::Key::Page_Down,
        gdk::Key::KP_Insert => gdk::Key::Insert,
        gdk::Key::KP_Delete => gdk::Key::Delete,
        other => other,
    };
    aliased.to_lower()
}

fn key_display_label(key: gdk::Key) -> String {
    let label = match key {
        gdk::Key::space => "Space",
        gdk::Key::Return => "Enter",
        gdk::Key::Tab => "Tab",
        gdk::Key::Escape => "Esc",
        gdk::Key::BackSpace => "Backspace",
        gdk::Key::Delete => "Delete",
        gdk::Key::Insert => "Insert",
        gdk::Key::Home => "Home",
        gdk::Key::End => "End",
        gdk::Key::Page_Up => "PgUp",
        gdk::Key::Page_Down => "PgDn",
        gdk::Key::Left => "←",
        gdk::Key::Right => "→",
        gdk::Key::Up => "↑",
        gdk::Key::Down => "↓",
        gdk::Key::bracketleft => "[",
        gdk::Key::bracketright => "]",
        gdk::Key::minus => "-",
        gdk::Key::equal => "=",
        gdk::Key::plus => "+",
        gdk::Key::comma => ",",
        gdk::Key::period => ".",
        gdk::Key::slash => "/",
        gdk::Key::backslash => "\\",
        gdk::Key::semicolon => ";",
        gdk::Key::apostrophe => "'",
        gdk::Key::grave => "`",
        gdk::Key::F1 => "F1",
        gdk::Key::F2 => "F2",
        gdk::Key::F3 => "F3",
        gdk::Key::F4 => "F4",
        gdk::Key::F5 => "F5",
        gdk::Key::F6 => "F6",
        gdk::Key::F7 => "F7",
        gdk::Key::F8 => "F8",
        gdk::Key::F9 => "F9",
        gdk::Key::F10 => "F10",
        gdk::Key::F11 => "F11",
        gdk::Key::F12 => "F12",
        _ => {
            if let Some(ch) = key.to_unicode()
                && !ch.is_whitespace()
                && !ch.is_control()
            {
                return if ch.is_ascii_lowercase() {
                    ch.to_ascii_uppercase().to_string()
                } else {
                    ch.to_string()
                };
            }
            return key
                .name()
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("0x{:x}", key.into_glib()));
        }
    };
    label.to_owned()
}

/// Collision-free mapping from every [`ShortcutAction`] to an optional [`KeyChord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutSettings {
    bindings: [Option<KeyChord>; ShortcutAction::COUNT],
}

impl Default for ShortcutSettings {
    fn default() -> Self {
        let mut bindings = [None; ShortcutAction::COUNT];
        for action in ShortcutAction::ALL {
            bindings[action.index()] = Some(action.default_chord());
        }
        Self { bindings }
    }
}

impl ShortcutSettings {
    pub fn binding(&self, action: ShortcutAction) -> Option<KeyChord> {
        self.bindings[action.index()]
    }

    pub fn is_action_default(&self, action: ShortcutAction) -> bool {
        self.binding(action) == Some(action.default_chord())
    }

    pub fn is_default(&self) -> bool {
        ShortcutAction::ALL
            .into_iter()
            .all(|action| self.is_action_default(action))
    }

    #[cfg(test)]
    pub fn customized_count(&self) -> usize {
        ShortcutAction::ALL
            .into_iter()
            .filter(|action| !self.is_action_default(*action))
            .count()
    }

    pub fn conflict_for(&self, action: ShortcutAction, chord: KeyChord) -> Option<ShortcutAction> {
        ShortcutAction::ALL
            .into_iter()
            .find(|&other| other != action && self.binding(other) == Some(chord))
    }

    /// Assign `binding` to `action`, clearing any other action that previously
    /// held the same chord. Returns the cleared action if a conflict occurred.
    pub fn set_binding(
        &mut self,
        action: ShortcutAction,
        binding: Option<KeyChord>,
    ) -> Option<ShortcutAction> {
        let mut cleared = None;
        if let Some(chord) = binding {
            for other in ShortcutAction::ALL {
                if other != action && self.bindings[other.index()] == Some(chord) {
                    self.bindings[other.index()] = None;
                    cleared = Some(other);
                }
            }
        }
        self.bindings[action.index()] = binding;
        cleared
    }

    /// Restore `action` to its default chord, clearing any conflicting action.
    #[cfg(test)]
    pub fn reset_action(&mut self, action: ShortcutAction) -> Option<ShortcutAction> {
        self.set_binding(action, Some(action.default_chord()))
    }

    #[cfg(test)]
    pub fn matches(&self, action: ShortcutAction, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        let Some(bound) = self.binding(action) else {
            return false;
        };
        KeyChord::normalize(key, mods) == Some(bound)
    }

    pub fn match_action(&self, key: gdk::Key, mods: gdk::ModifierType) -> Option<ShortcutAction> {
        let chord = KeyChord::normalize(key, mods)?;
        ShortcutAction::ALL
            .into_iter()
            .find(|&action| self.bindings[action.index()] == Some(chord))
    }

    pub fn match_player_action(
        &self,
        key: gdk::Key,
        mods: gdk::ModifierType,
    ) -> Option<ShortcutAction> {
        let action = self.match_action(key, mods)?;
        matches!(
            action.category(),
            ShortcutCategory::Playback | ShortcutCategory::Interact
        )
        .then_some(action)
    }
}

/// Static read-only reference entry for fixed context shortcuts.
pub struct FixedShortcutRef {
    pub title: &'static str,
    pub subtitle: Option<&'static str>,
    /// Alternative chords; each inner slice lists keycap tokens of one chord.
    pub alternatives: &'static [&'static [&'static str]],
}

pub const FIXED_SHORTCUT_REFS: &[FixedShortcutRef] = &[
    FixedShortcutRef {
        title: "关闭浮层 / 退出全屏或铺满窗口 / 返回",
        subtitle: Some("按优先级依次触发；录键时用于取消"),
        alternatives: &[&["Esc"]],
    },
    FixedShortcutRef {
        title: "返回上一页",
        subtitle: Some("非输入框聚焦时生效"),
        alternatives: &[&["Backspace"]],
    },
    FixedShortcutRef {
        title: "刷新当前页面",
        subtitle: Some("首页、动态、消息、搜索、列表页及直播页"),
        alternatives: &[&["F5"]],
    },
    FixedShortcutRef {
        title: "发送评论",
        subtitle: Some("评论输入框聚焦时（Enter 换行）"),
        alternatives: &[&["Ctrl", "Enter"]],
    },
    FixedShortcutRef {
        title: "私信发送 / 换行",
        subtitle: Some("私信输入框聚焦时"),
        alternatives: &[&["Enter"], &["Shift", "Enter"]],
    },
    FixedShortcutRef {
        title: "复制 / 粘贴",
        subtitle: Some("选中文本或输入框内粘贴图片"),
        alternatives: &[&["Ctrl", "C"], &["Ctrl", "V"]],
    },
    FixedShortcutRef {
        title: "打开卡片右键菜单",
        subtitle: Some("列表或网格焦点项上"),
        alternatives: &[&["Menu"], &["Shift", "F10"]],
    },
    FixedShortcutRef {
        title: "看图：切换上一张 / 下一张",
        subtitle: Some("图片查看器打开时"),
        alternatives: &[&["←"], &["→"]],
    },
    FixedShortcutRef {
        title: "看图：放大 / 缩小 / 重置",
        subtitle: Some("图片查看器打开时"),
        alternatives: &[&["+"], &["-"], &["0"]],
    },
    FixedShortcutRef {
        title: "看图：保存原图",
        subtitle: Some("图片查看器打开时"),
        alternatives: &[&["Ctrl", "S"]],
    },
];

#[derive(Debug, Serialize, Deserialize)]
struct ShortcutFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    bindings: BTreeMap<String, Option<String>>,
}

const fn default_version() -> u32 {
    FILE_VERSION
}

impl ShortcutFile {
    fn from_settings(settings: &ShortcutSettings) -> Self {
        let mut bindings = BTreeMap::new();
        for action in ShortcutAction::ALL {
            if !settings.is_action_default(action) {
                bindings.insert(
                    action.wire().to_owned(),
                    settings.binding(action).map(KeyChord::to_wire),
                );
            }
        }
        Self {
            version: FILE_VERSION,
            bindings,
        }
    }

    fn into_settings(self) -> ShortcutSettings {
        let mut out = [None; ShortcutAction::COUNT];
        let mut explicit = [false; ShortcutAction::COUNT];
        let mut used = HashSet::<KeyChord>::new();

        // Phase 1: parse explicit overrides in canonical action order.
        for action in ShortcutAction::ALL {
            let Some(raw) = self.bindings.get(action.wire()) else {
                continue;
            };
            explicit[action.index()] = true;
            match raw {
                None => {
                    out[action.index()] = None;
                }
                Some(chord_str) => match KeyChord::from_wire(chord_str) {
                    Some(chord) if !chord.is_reserved_fixed() => {
                        if used.insert(chord) {
                            out[action.index()] = Some(chord);
                        } else {
                            tracing::warn!(
                                action = action.wire(),
                                chord = %chord_str,
                                "shortcuts: duplicate binding ignored"
                            );
                            out[action.index()] = None;
                        }
                    }
                    Some(_) => {
                        tracing::warn!(
                            action = action.wire(),
                            chord = %chord_str,
                            "shortcuts: reserved fixed key ignored; keeping default"
                        );
                        explicit[action.index()] = false;
                    }
                    None => {
                        tracing::warn!(
                            action = action.wire(),
                            chord = %chord_str,
                            "shortcuts: invalid key string ignored; keeping default"
                        );
                        explicit[action.index()] = false;
                    }
                },
            }
        }

        // Phase 2: fill unmentioned actions with defaults unless already claimed.
        for action in ShortcutAction::ALL {
            if explicit[action.index()] {
                continue;
            }
            let default = action.default_chord();
            if used.insert(default) {
                out[action.index()] = Some(default);
            } else {
                tracing::warn!(
                    action = action.wire(),
                    default = %default.to_wire(),
                    "shortcuts: default chord claimed by override; leaving unbound"
                );
                out[action.index()] = None;
            }
        }

        ShortcutSettings { bindings: out }
    }
}

pub fn settings_path() -> PathBuf {
    crate::config::config_dir().join("shortcuts.json")
}

pub fn load(path: &Path) -> ShortcutSettings {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<ShortcutFile>(&raw) {
            Ok(file) => file.into_settings(),
            Err(_) => {
                tracing::warn!("shortcuts settings invalid; using defaults");
                ShortcutSettings::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ShortcutSettings::default(),
        Err(_) => {
            tracing::warn!("shortcuts settings unreadable; using defaults");
            ShortcutSettings::default()
        }
    }
}

/// Atomic write matching `appearance::save`: dir `0o700`, temp `create_new`
/// `0o600`, `sync_all`, `rename`.
pub fn save(path: &Path, settings: &ShortcutSettings) -> std::io::Result<()> {
    let body = serde_json::to_vec_pretty(&ShortcutFile::from_settings(settings))
        .map_err(std::io::Error::other)?;
    crate::config::write_atomic_private(path, &body)
}

pub type Listener = Rc<dyn Fn(&ShortcutSettings)>;
type WeakListener = Weak<dyn Fn(&ShortcutSettings)>;

thread_local! {
    static CURRENT: RefCell<Option<ShortcutSettings>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<WeakListener>> = const { RefCell::new(Vec::new()) };
}

fn ensure_loaded() {
    CURRENT.with(|cell| {
        if cell.borrow().is_none() {
            *cell.borrow_mut() = Some(load(&settings_path()));
        }
    });
}

pub fn with<R>(f: impl FnOnce(&ShortcutSettings) -> R) -> R {
    ensure_loaded();
    CURRENT.with(|cell| {
        let borrow = cell.borrow();
        f(borrow.as_ref().expect("shortcuts loaded"))
    })
}

pub fn settings() -> ShortcutSettings {
    with(Clone::clone)
}

fn notify_listeners(next: &ShortcutSettings) {
    // Collect live listeners before invoking: a callback may subscribe or update.
    let live: Vec<Listener> =
        LISTENERS.with(|l| l.borrow().iter().filter_map(Weak::upgrade).collect());
    for listener in live {
        listener(next);
    }
}

/// Update shortcuts in memory, save `shortcuts.json`, then notify live listeners.
pub fn update<R>(f: impl FnOnce(&mut ShortcutSettings) -> R) -> (R, std::io::Result<()>) {
    let old = settings();
    let mut new = old.clone();
    let ret = f(&mut new);
    if new == old {
        return (ret, Ok(()));
    }
    CURRENT.with(|cell| *cell.borrow_mut() = Some(new.clone()));
    let saved = save(&settings_path(), &new);
    if let Err(e) = &saved {
        tracing::warn!(error = %e, "cannot save shortcuts settings");
    }
    notify_listeners(&new);
    (ret, saved)
}

pub fn set_binding(
    action: ShortcutAction,
    binding: Option<KeyChord>,
) -> std::io::Result<Option<ShortcutAction>> {
    let (cleared, saved) = update(|s| s.set_binding(action, binding));
    saved.map(|()| cleared)
}

pub fn reset_all() -> std::io::Result<()> {
    let (_, saved) = update(|s| *s = ShortcutSettings::default());
    saved
}

/// `f(settings)` runs on every change while the caller keeps `f`.
pub fn subscribe(f: &Listener) {
    LISTENERS.with(|l| {
        let mut l = l.borrow_mut();
        l.retain(|w| w.strong_count() > 0);
        l.push(Rc::downgrade(f));
    });
}

/// Format an optional shortcut binding suffix like `（Shift+P）` or empty string.
pub fn format_hint_parens(chord: Option<KeyChord>) -> String {
    match chord {
        Some(chord) => format!("（{}）", chord.display_string()),
        None => String::new(),
    }
}

#[cfg(test)]
pub(crate) fn with_test_settings<R>(test_settings: ShortcutSettings, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<ShortcutSettings>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }
    let prev = CURRENT.with(|cell| cell.borrow_mut().replace(test_settings));
    let _guard = Restore(prev);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_unique_and_display_cleanly() {
        let s = ShortcutSettings::default();
        assert!(s.is_default());
        assert_eq!(s.customized_count(), 0);

        let mut seen = HashSet::new();
        for action in ShortcutAction::ALL {
            let chord = s.binding(action).expect("default chord");
            assert!(!chord.is_reserved_fixed(), "{action:?} uses reserved key");
            assert!(
                seen.insert(chord),
                "duplicate default chord {chord:?} on {action:?}"
            );
            let round = KeyChord::from_wire(&chord.to_wire()).expect("wire roundtrip");
            assert_eq!(round, chord, "{action:?} wire roundtrip");
        }

        let expected = [
            (ShortcutAction::PlayPause, "Space"),
            (ShortcutAction::SeekBackShort, "←"),
            (ShortcutAction::SeekForwardShort, "→"),
            (ShortcutAction::SeekBackLong, "Shift+←"),
            (ShortcutAction::SeekForwardLong, "Shift+→"),
            (ShortcutAction::VolumeUp, "↑"),
            (ShortcutAction::VolumeDown, "↓"),
            (ShortcutAction::ToggleMute, "M"),
            (ShortcutAction::ToggleDanmaku, "D"),
            (ShortcutAction::ToggleFullscreen, "F"),
            (ShortcutAction::ToggleWindowFill, "T"),
            (ShortcutAction::SpeedDown, "["),
            (ShortcutAction::SpeedUp, "]"),
            (ShortcutAction::ToggleSubtitle, "C"),
            (ShortcutAction::PrevEpisode, "Shift+P"),
            (ShortcutAction::NextEpisode, "Shift+N"),
            (ShortcutAction::FocusDanmakuInput, "Enter"),
            (ShortcutAction::Like, "Q"),
            (ShortcutAction::Coin, "W"),
            (ShortcutAction::Favorite, "E"),
            (ShortcutAction::ToggleTabSidebar, "Ctrl+B"),
            (ShortcutAction::CloseTab, "Ctrl+W"),
            (ShortcutAction::NextTab, "Ctrl+Tab"),
            (ShortcutAction::PrevTab, "Ctrl+Shift+Tab"),
            (ShortcutAction::QuitApp, "Ctrl+Q"),
        ];
        for (action, text) in expected {
            assert_eq!(action.default_chord().display_string(), text, "{action:?}");
        }
    }

    #[test]
    fn normalize_handles_iso_left_tab_case_numpad_and_locks() {
        let lock = gdk::ModifierType::LOCK_MASK;
        let ctrl = gdk::ModifierType::CONTROL_MASK;
        let shift = gdk::ModifierType::SHIFT_MASK;

        assert_eq!(KeyChord::normalize(gdk::Key::Shift_L, shift), None);
        assert_eq!(KeyChord::normalize(gdk::Key::Control_R, ctrl), None);
        assert_eq!(
            KeyChord::normalize(gdk::Key::VoidSymbol, gdk::ModifierType::empty()),
            None
        );

        assert_eq!(
            KeyChord::normalize(gdk::Key::ISO_Left_Tab, ctrl),
            Some(ShortcutAction::PrevTab.default_chord())
        );
        assert_eq!(
            KeyChord::normalize(gdk::Key::ISO_Left_Tab, ctrl | shift),
            Some(ShortcutAction::PrevTab.default_chord())
        );
        assert_eq!(
            KeyChord::normalize(gdk::Key::M, lock),
            Some(ShortcutAction::ToggleMute.default_chord())
        );
        assert_eq!(
            KeyChord::normalize(gdk::Key::P, shift | lock),
            Some(ShortcutAction::PrevEpisode.default_chord())
        );
        assert_eq!(
            KeyChord::normalize(gdk::Key::KP_Enter, gdk::ModifierType::empty()),
            Some(ShortcutAction::FocusDanmakuInput.default_chord())
        );
        assert_eq!(
            KeyChord::normalize(gdk::Key::KP_Left, shift),
            Some(ShortcutAction::SeekBackLong.default_chord())
        );

        assert!(
            KeyChord::normalize(gdk::Key::Escape, gdk::ModifierType::empty())
                .unwrap()
                .is_reserved_fixed()
        );
        assert!(
            KeyChord::normalize(gdk::Key::BackSpace, gdk::ModifierType::empty())
                .unwrap()
                .is_reserved_fixed()
        );
        assert!(
            !KeyChord::normalize(gdk::Key::BackSpace, ctrl)
                .unwrap()
                .is_reserved_fixed()
        );
    }

    #[test]
    fn set_binding_clears_conflict_and_counts_customizations() {
        let mut s = ShortcutSettings::default();
        let k = KeyChord::plain(gdk::Key::k);
        assert_eq!(s.set_binding(ShortcutAction::PlayPause, Some(k)), None);
        assert_eq!(s.binding(ShortcutAction::PlayPause), Some(k));
        assert_eq!(s.customized_count(), 1);

        let m = ShortcutAction::ToggleMute.default_chord();
        assert_eq!(
            s.conflict_for(ShortcutAction::PlayPause, m),
            Some(ShortcutAction::ToggleMute)
        );
        assert_eq!(
            s.set_binding(ShortcutAction::PlayPause, Some(m)),
            Some(ShortcutAction::ToggleMute)
        );
        assert_eq!(s.binding(ShortcutAction::PlayPause), Some(m));
        assert_eq!(s.binding(ShortcutAction::ToggleMute), None);
        assert_eq!(s.customized_count(), 2);

        assert_eq!(
            s.reset_action(ShortcutAction::ToggleMute),
            Some(ShortcutAction::PlayPause)
        );
        assert_eq!(s.binding(ShortcutAction::ToggleMute), Some(m));
        assert_eq!(s.binding(ShortcutAction::PlayPause), None);
    }

    #[test]
    fn load_save_roundtrip_and_lenient_recovery() {
        let dir =
            std::env::temp_dir().join(format!("bilinux-shortcuts-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("shortcuts.json");

        assert_eq!(load(&path), ShortcutSettings::default());

        let mut s = ShortcutSettings::default();
        let k = KeyChord::plain(gdk::Key::k);
        s.set_binding(ShortcutAction::PlayPause, Some(k));
        s.set_binding(ShortcutAction::ToggleMute, None);
        save(&path, &s).expect("save");
        let raw = std::fs::read_to_string(&path).expect("read");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("json");
        let map = json["bindings"].as_object().expect("bindings object");
        assert_eq!(map.len(), 2);
        assert_eq!(map["play_pause"], "k");
        assert!(map["toggle_mute"].is_null());
        assert_eq!(load(&path), s);

        // Corrupt JSON -> defaults.
        std::fs::write(&path, "{broken").expect("write");
        assert_eq!(load(&path), ShortcutSettings::default());

        // Override claims another action's default; reserved key & bad key ignored.
        std::fs::write(
            &path,
            r#"{"version":1,"bindings":{"play_pause":"f","like":"t","toggle_mute":"Escape","coin":"not-a-key","unknown":"x"}}"#,
        )
        .expect("write");
        let recovered = load(&path);
        assert_eq!(
            recovered.binding(ShortcutAction::PlayPause),
            Some(KeyChord::plain(gdk::Key::f))
        );
        assert_eq!(recovered.binding(ShortcutAction::ToggleFullscreen), None);
        assert_eq!(recovered.binding(ShortcutAction::ToggleWindowFill), None);
        assert_eq!(
            recovered.match_player_action(gdk::Key::t, gdk::ModifierType::empty()),
            Some(ShortcutAction::Like)
        );
        assert_eq!(
            recovered.binding(ShortcutAction::ToggleMute),
            Some(ShortcutAction::ToggleMute.default_chord())
        );
        assert_eq!(
            recovered.binding(ShortcutAction::Coin),
            Some(ShortcutAction::Coin.default_chord())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
