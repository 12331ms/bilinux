//! Persistent ordinary-UI appearance (`appearance.json`): color scheme, interface
//! style, palette mode and feed-card stats. No GTK widgets; `theme::apply_appearance`
//! turns style / palette into CSS providers, `theme::apply_color_scheme` drives
//! `adw::StyleManager`, and the thread-local [`AppearanceState`] GObject broadcasts
//! card-stat changes to live cards.
//! Contracts: `docs/ui/palette-mode.md`.
//!
//! Each field is read leniently: a missing, mistyped or unknown value falls
//! back to that field's default without discarding the rest of the file, so
//! later fields (card stats) can be added with a serde default and no version
//! bump.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use gtk4::glib;
use gtk4::glib::subclass::prelude::*;
use gtk4::prelude::*;
use serde::{Deserialize, Deserializer, Serialize};

/// Which widget styling bilinux uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiStyle {
    /// libadwaita widgets as shipped (the widget-style layer restates
    /// whatever the user gtk.css changed).
    #[default]
    Bilinux,
    /// The user gtk.css as-is, like every other GTK4 application.
    System,
}

/// Where colors come from under [`UiStyle::Bilinux`]. Kept but ignored under
/// [`UiStyle::System`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaletteMode {
    /// The design-draft palette (dark and light variants).
    #[default]
    Design,
    /// Accent and surface colors from the user gtk.css.
    System,
}

/// Application light / dark preference mapped to `adw::ColorScheme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    /// Follow the desktop preference (`adw::ColorScheme::Default`).
    #[default]
    System,
    /// Force light appearance (`adw::ColorScheme::ForceLight`).
    Light,
    /// Force dark appearance (`adw::ColorScheme::ForceDark`).
    Dark,
}

impl UiStyle {
    fn from_wire(raw: &str) -> Option<Self> {
        match raw {
            "bilinux" => Some(Self::Bilinux),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

impl PaletteMode {
    fn from_wire(raw: &str) -> Option<Self> {
        match raw {
            "design" => Some(Self::Design),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

impl ColorScheme {
    #[cfg(test)]
    fn wire(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// One optional item on the feed-card stats row. Only fields every list
/// endpoint can carry; cards skip items the bound entry lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CardStat {
    View,
    Danmaku,
    Like,
    Pubdate,
}

impl CardStat {
    /// Every item, in the settings page's default listing order.
    pub const ALL: [CardStat; 4] = [Self::View, Self::Danmaku, Self::Like, Self::Pubdate];

    pub fn wire(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Danmaku => "danmaku",
            Self::Like => "like",
            Self::Pubdate => "pubdate",
        }
    }

    pub fn from_wire(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.wire() == raw)
    }

    /// Settings-page title.
    pub fn title(self) -> &'static str {
        match self {
            Self::View => "播放量",
            Self::Danmaku => "弹幕数",
            Self::Like => "点赞数",
            Self::Pubdate => "发布时间",
        }
    }
}

pub fn default_card_stats() -> Vec<CardStat> {
    vec![CardStat::View, CardStat::Danmaku]
}

/// Keep the first occurrence of each item, preserving order.
pub fn dedup_card_stats<I: IntoIterator<Item = CardStat>>(stats: I) -> Vec<CardStat> {
    let mut out = Vec::new();
    for stat in stats {
        if !out.contains(&stat) {
            out.push(stat);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppearanceSettings {
    #[serde(default = "default_version", deserialize_with = "lenient_version")]
    pub version: u32,
    #[serde(default, deserialize_with = "lenient_style")]
    pub style: UiStyle,
    #[serde(default, deserialize_with = "lenient_palette")]
    pub palette: PaletteMode,
    #[serde(default, deserialize_with = "lenient_color_scheme")]
    pub color_scheme: ColorScheme,
    /// Feed-card stats row, in display order. Empty hides the row.
    #[serde(
        default = "default_card_stats",
        deserialize_with = "lenient_card_stats"
    )]
    pub card_stats: Vec<CardStat>,
    /// Rail "动态" item shows the unread dynamics count.
    #[serde(default = "default_true", deserialize_with = "lenient_bool_on")]
    pub dyn_rail_badge: bool,
    /// The dynamics destination checks for and announces new dynamics.
    #[serde(default = "default_true", deserialize_with = "lenient_bool_on")]
    pub dyn_page_hint: bool,
    /// The dynamics destination shows the left "直播中" followed-UP sidebar.
    #[serde(default = "default_true", deserialize_with = "lenient_bool_on")]
    pub dyn_live_sidebar: bool,
    /// Rail "消息" item shows the unread message count.
    #[serde(default = "default_true", deserialize_with = "lenient_bool_on")]
    pub msg_rail_badge: bool,
    /// Send desktop notifications for newly arrived messages.
    #[serde(default = "default_true", deserialize_with = "lenient_bool_on")]
    pub msg_desktop_notify: bool,
    /// Standalone player window vertical tab bar collapsed to the 80 px strip.
    #[serde(default, deserialize_with = "lenient_bool_off")]
    pub player_tabs_collapsed: bool,
    #[serde(
        default = "default_tabs_width",
        deserialize_with = "lenient_tabs_width"
    )]
    pub player_tabs_width: i32,
    /// Auto-focus the search entry when navigating to or re-selecting Search.
    #[serde(default = "default_true", deserialize_with = "lenient_bool_on")]
    pub search_auto_focus: bool,
    /// View mode for favourite-folder contents (`grid` or `list`).
    #[serde(default, deserialize_with = "lenient_fav_view_mode")]
    pub fav_view_mode: FavViewMode,
    /// Show experimental features (such as the layout editor) in Settings.
    #[serde(default, deserialize_with = "lenient_bool_off")]
    pub experimental_features: bool,
}

/// Layout mode for favourite-folder contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FavViewMode {
    #[default]
    Grid,
    List,
}

impl FavViewMode {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::List => "list",
        }
    }

    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw {
            "grid" => Some(Self::Grid),
            "list" => Some(Self::List),
            _ => None,
        }
    }
}

fn lenient_fav_view_mode<'de, D: Deserializer<'de>>(d: D) -> Result<FavViewMode, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(match value.as_str().and_then(FavViewMode::from_wire) {
        Some(mode) => mode,
        None => {
            tracing::warn!("appearance: unknown fav_view_mode value; using default");
            FavViewMode::default()
        }
    })
}

pub const DEFAULT_EXPANDED_WIDTH: i32 = 272;
pub const MIN_TABS_WIDTH: i32 = 200;
pub const MAX_TABS_WIDTH: i32 = 420;

const fn default_tabs_width() -> i32 {
    DEFAULT_EXPANDED_WIDTH
}

fn lenient_tabs_width<'de, D: Deserializer<'de>>(d: D) -> Result<i32, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_i64().map_or(DEFAULT_EXPANDED_WIDTH, |w| {
        w.clamp(i64::from(MIN_TABS_WIDTH), i64::from(MAX_TABS_WIDTH)) as i32
    }))
}

const fn default_true() -> bool {
    true
}

/// A bool; anything else (missing handled by `default_true`) is `true`.
fn lenient_bool_on<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_bool().unwrap_or_else(|| {
        tracing::warn!("appearance: non-bool alert switch; using default");
        true
    }))
}

/// A bool; anything else (missing handled by `#[serde(default)]`) is `false`.
fn lenient_bool_off<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_bool().unwrap_or_else(|| {
        tracing::warn!("appearance: non-bool switch; using default");
        false
    }))
}

const fn default_version() -> u32 {
    1
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            version: default_version(),
            style: UiStyle::default(),
            palette: PaletteMode::default(),
            color_scheme: ColorScheme::default(),
            card_stats: default_card_stats(),
            dyn_rail_badge: true,
            dyn_page_hint: true,
            dyn_live_sidebar: true,
            msg_rail_badge: true,
            msg_desktop_notify: true,
            player_tabs_collapsed: false,
            player_tabs_width: DEFAULT_EXPANDED_WIDTH,
            search_auto_focus: true,
            fav_view_mode: FavViewMode::default(),
            experimental_features: false,
        }
    }
}

fn lenient_version<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v >= 1)
        .unwrap_or_else(default_version))
}

fn lenient_style<'de, D: Deserializer<'de>>(d: D) -> Result<UiStyle, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(match value.as_str().and_then(UiStyle::from_wire) {
        Some(style) => style,
        None => {
            tracing::warn!("appearance: unknown style value; using default");
            UiStyle::default()
        }
    })
}

fn lenient_palette<'de, D: Deserializer<'de>>(d: D) -> Result<PaletteMode, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(match value.as_str().and_then(PaletteMode::from_wire) {
        Some(palette) => palette,
        None => {
            tracing::warn!("appearance: unknown palette value; using default");
            PaletteMode::default()
        }
    })
}

fn lenient_color_scheme<'de, D: Deserializer<'de>>(d: D) -> Result<ColorScheme, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(match value.as_str().and_then(ColorScheme::from_wire) {
        Some(scheme) => scheme,
        None => {
            tracing::warn!("appearance: unknown color_scheme value; using default");
            ColorScheme::default()
        }
    })
}

/// An array keeps its known names in order (duplicates and unknown names
/// dropped; empty is valid). Anything else falls back to the default.
fn lenient_card_stats<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<CardStat>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    let Some(items) = value.as_array() else {
        tracing::warn!("appearance: card_stats is not a list; using default");
        return Ok(default_card_stats());
    };
    let known = items
        .iter()
        .filter_map(|v| v.as_str().and_then(CardStat::from_wire));
    let stats = dedup_card_stats(known);
    if stats.len() != items.len() {
        tracing::warn!("appearance: dropped unknown or duplicate card_stats entries");
    }
    Ok(stats)
}

pub fn settings_path() -> PathBuf {
    crate::config::config_dir().join("appearance.json")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSource {
    File,
    Default,
}

pub struct LoadedSettings {
    pub settings: AppearanceSettings,
    pub source: SettingsSource,
}

pub fn load(path: &Path) -> AppearanceSettings {
    load_report(path).settings
}

pub fn load_report(path: &Path) -> LoadedSettings {
    let defaults = || LoadedSettings {
        settings: AppearanceSettings::default(),
        source: SettingsSource::Default,
    };
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<AppearanceSettings>(&raw) {
            Ok(settings) => LoadedSettings {
                settings,
                source: SettingsSource::File,
            },
            Err(_) => {
                tracing::warn!("appearance settings invalid; using defaults");
                defaults()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => defaults(),
        Err(_) => {
            tracing::warn!("appearance settings unreadable; using defaults");
            defaults()
        }
    }
}

/// Atomic write via [`crate::config::write_atomic_private`].
pub fn save(path: &Path, settings: &AppearanceSettings) -> std::io::Result<()> {
    let body = serde_json::to_vec(settings).map_err(std::io::Error::other)?;
    crate::config::write_atomic_private(path, &body)
}

/// Settings-page listing: enabled items in display order, then the
/// disabled ones in [`CardStat::ALL`] order.
pub fn card_stat_rows(enabled: &[CardStat]) -> Vec<(CardStat, bool)> {
    let mut rows: Vec<(CardStat, bool)> = enabled.iter().map(|&s| (s, true)).collect();
    rows.extend(
        CardStat::ALL
            .into_iter()
            .filter(|s| !enabled.contains(s))
            .map(|s| (s, false)),
    );
    rows
}

/// Turn `stat` on (appended after the enabled items) or off.
pub fn toggle_card_stat(enabled: &[CardStat], stat: CardStat, on: bool) -> Vec<CardStat> {
    let mut next: Vec<CardStat> = enabled.iter().copied().filter(|&s| s != stat).collect();
    if on {
        next.push(stat);
    }
    next
}

/// Move an enabled `stat` one place earlier (`up`) or later; no-op at the
/// ends or when `stat` is disabled.
pub fn move_card_stat(enabled: &[CardStat], stat: CardStat, up: bool) -> Vec<CardStat> {
    let mut next = enabled.to_vec();
    if let Some(i) = next.iter().position(|&s| s == stat) {
        let j = if up { i.checked_sub(1) } else { Some(i + 1) };
        if let Some(j) = j.filter(|&j| j < next.len()) {
            next.swap(i, j);
        }
    }
    next
}

/// Read-modify-write of only `card_stats`: other fields in the file survive.
pub fn save_card_stats(path: &Path, stats: &[CardStat]) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.card_stats = dedup_card_stats(stats.iter().copied());
    save(path, &settings)
}

/// Read-modify-write of only `dyn_rail_badge`.
pub fn save_dyn_rail_badge(path: &Path, on: bool) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.dyn_rail_badge = on;
    save(path, &settings)
}

/// Read-modify-write of only `dyn_page_hint`.
pub fn save_dyn_page_hint(path: &Path, on: bool) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.dyn_page_hint = on;
    save(path, &settings)
}

/// Read-modify-write of only `dyn_live_sidebar`.
pub fn save_dyn_live_sidebar(path: &Path, on: bool) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.dyn_live_sidebar = on;
    save(path, &settings)
}

/// Read-modify-write of only `msg_rail_badge`.
pub fn save_msg_rail_badge(path: &Path, on: bool) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.msg_rail_badge = on;
    save(path, &settings)
}

/// Read-modify-write of only `msg_desktop_notify`.
pub fn save_msg_desktop_notify(path: &Path, on: bool) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.msg_desktop_notify = on;
    save(path, &settings)
}

/// Read-modify-write of only `player_tabs_collapsed`.
pub fn save_player_tabs_collapsed(path: &Path, collapsed: bool) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.player_tabs_collapsed = collapsed;
    save(path, &settings)
}

pub fn save_player_tabs_width(path: &Path, width: i32) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.player_tabs_width = width.clamp(MIN_TABS_WIDTH, MAX_TABS_WIDTH);
    save(path, &settings)
}

/// Read-modify-write of only `search_auto_focus`.
pub fn save_search_auto_focus(path: &Path, on: bool) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.search_auto_focus = on;
    save(path, &settings)
}

/// Read-modify-write of only `fav_view_mode`.
pub fn save_fav_view_mode(path: &Path, mode: FavViewMode) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.fav_view_mode = mode;
    save(path, &settings)
}

/// Read-modify-write of only `experimental_features`.
pub fn save_experimental_features(path: &Path, on: bool) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.experimental_features = on;
    save(path, &settings)
}

/// Read-modify-write of only `color_scheme`.
pub fn save_color_scheme(path: &Path, scheme: ColorScheme) -> std::io::Result<()> {
    let mut settings = load(path);
    settings.color_scheme = scheme;
    save(path, &settings)
}

mod state {
    use std::cell::{Cell, RefCell};
    use std::sync::OnceLock;

    use gtk4::glib;
    use gtk4::glib::subclass::prelude::*;
    use gtk4::prelude::*;

    use super::{CardStat, FavViewMode};

    #[derive(Default)]
    pub struct AppearanceState {
        pub(super) card_stats: RefCell<Vec<CardStat>>,
        pub(super) dyn_rail_badge: Cell<bool>,
        pub(super) dyn_page_hint: Cell<bool>,
        pub(super) dyn_live_sidebar: Cell<bool>,
        pub(super) msg_rail_badge: Cell<bool>,
        pub(super) msg_desktop_notify: Cell<bool>,
        pub(super) search_auto_focus: Cell<bool>,
        pub(super) fav_view_mode: Cell<FavViewMode>,
        pub(super) experimental_features: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AppearanceState {
        const NAME: &'static str = "BilinuxAppearanceState";
        type Type = super::AppearanceState;
    }

    impl ObjectImpl for AppearanceState {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| {
                vec![
                    // Wire names in display order; read-only, written via
                    // `AppearanceState::set_card_stats`.
                    glib::ParamSpecBoxed::builder::<Vec<String>>("card-stats")
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("dyn-rail-badge")
                        .default_value(true)
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("dyn-page-hint")
                        .default_value(true)
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("dyn-live-sidebar")
                        .default_value(true)
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("msg-rail-badge")
                        .default_value(true)
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("msg-desktop-notify")
                        .default_value(true)
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("search-auto-focus")
                        .default_value(true)
                        .read_only()
                        .build(),
                    glib::ParamSpecString::builder("fav-view-mode")
                        .default_value(Some("grid"))
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("experimental-features")
                        .default_value(false)
                        .read_only()
                        .build(),
                ]
            })
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "card-stats" => self
                    .card_stats
                    .borrow()
                    .iter()
                    .map(|s| s.wire().to_owned())
                    .collect::<Vec<String>>()
                    .to_value(),
                "dyn-rail-badge" => self.dyn_rail_badge.get().to_value(),
                "dyn-page-hint" => self.dyn_page_hint.get().to_value(),
                "dyn-live-sidebar" => self.dyn_live_sidebar.get().to_value(),
                "msg-rail-badge" => self.msg_rail_badge.get().to_value(),
                "msg-desktop-notify" => self.msg_desktop_notify.get().to_value(),
                "search-auto-focus" => self.search_auto_focus.get().to_value(),
                "fav-view-mode" => self.fav_view_mode.get().wire().to_value(),
                "experimental-features" => self.experimental_features.get().to_value(),
                other => unreachable!("unknown property {other}"),
            }
        }
    }
}

glib::wrapper! {
    /// Main-thread broadcast of live appearance values. Settings writes,
    /// cards weak-subscribe to `notify::card-stats`.
    pub struct AppearanceState(ObjectSubclass<state::AppearanceState>);
}

thread_local! {
    static STATE: RefCell<Option<AppearanceState>> = const { RefCell::new(None) };
}

impl AppearanceState {
    /// The main-thread instance, seeded from `appearance.json` on first use.
    pub fn get() -> Self {
        STATE.with(|cell| {
            if let Some(state) = cell.borrow().as_ref() {
                return state.clone();
            }
            let state: Self = glib::Object::new();
            let settings = load(&settings_path());
            *state.imp().card_stats.borrow_mut() = settings.card_stats;
            state.imp().dyn_rail_badge.set(settings.dyn_rail_badge);
            state.imp().dyn_page_hint.set(settings.dyn_page_hint);
            state.imp().dyn_live_sidebar.set(settings.dyn_live_sidebar);
            state.imp().msg_rail_badge.set(settings.msg_rail_badge);
            state
                .imp()
                .msg_desktop_notify
                .set(settings.msg_desktop_notify);
            state
                .imp()
                .search_auto_focus
                .set(settings.search_auto_focus);
            state.imp().fav_view_mode.set(settings.fav_view_mode);
            state
                .imp()
                .experimental_features
                .set(settings.experimental_features);
            *cell.borrow_mut() = Some(state.clone());
            state
        })
    }

    pub fn card_stats(&self) -> Vec<CardStat> {
        self.imp().card_stats.borrow().clone()
    }

    /// Store and notify `card-stats` once; an unchanged list does nothing.
    pub fn set_card_stats(&self, stats: &[CardStat]) {
        let next = dedup_card_stats(stats.iter().copied());
        {
            let mut cur = self.imp().card_stats.borrow_mut();
            if *cur == next {
                return;
            }
            *cur = next;
        }
        self.notify("card-stats");
    }

    pub fn dyn_rail_badge(&self) -> bool {
        self.imp().dyn_rail_badge.get()
    }

    pub fn dyn_page_hint(&self) -> bool {
        self.imp().dyn_page_hint.get()
    }

    pub fn dyn_live_sidebar(&self) -> bool {
        self.imp().dyn_live_sidebar.get()
    }

    pub fn msg_rail_badge(&self) -> bool {
        self.imp().msg_rail_badge.get()
    }

    pub fn msg_desktop_notify(&self) -> bool {
        self.imp().msg_desktop_notify.get()
    }

    pub fn search_auto_focus(&self) -> bool {
        self.imp().search_auto_focus.get()
    }

    /// Store and notify `search-auto-focus`; an unchanged value does nothing.
    pub fn set_search_auto_focus(&self, on: bool) {
        if self.imp().search_auto_focus.replace(on) != on {
            self.notify("search-auto-focus");
        }
    }

    pub fn fav_view_mode(&self) -> FavViewMode {
        self.imp().fav_view_mode.get()
    }

    pub fn experimental_features(&self) -> bool {
        self.imp().experimental_features.get()
    }

    /// Store and notify `experimental-features`; an unchanged value does nothing.
    pub fn set_experimental_features(&self, on: bool) {
        if self.imp().experimental_features.replace(on) != on {
            self.notify("experimental-features");
        }
    }

    /// Store and notify `fav-view-mode`; an unchanged value does nothing.
    pub fn set_fav_view_mode(&self, mode: FavViewMode) {
        if self.imp().fav_view_mode.replace(mode) != mode {
            self.notify("fav-view-mode");
        }
    }

    /// Call `f` with the new `fav-view-mode` on each change while `owner`
    /// is alive (weak reference).
    pub fn connect_fav_view_mode_while<W, F>(&self, owner: &W, f: F) -> glib::SignalHandlerId
    where
        W: IsA<glib::Object>,
        F: Fn(&W, FavViewMode) + 'static,
    {
        let weak = owner.downgrade();
        self.connect_notify_local(Some("fav-view-mode"), move |state, _| {
            if let Some(owner) = weak.upgrade() {
                f(&owner, state.fav_view_mode());
            }
        })
    }

    /// Store and notify `msg-rail-badge`; an unchanged value does nothing.
    pub fn set_msg_rail_badge(&self, on: bool) {
        if self.imp().msg_rail_badge.replace(on) != on {
            self.notify("msg-rail-badge");
        }
    }

    /// Call `f` with the new `msg-rail-badge` on each change while `owner`
    /// is alive (weak reference).
    pub fn connect_msg_rail_badge_while<W, F>(&self, owner: &W, f: F) -> glib::SignalHandlerId
    where
        W: IsA<glib::Object>,
        F: Fn(&W, bool) + 'static,
    {
        let weak = owner.downgrade();
        self.connect_notify_local(Some("msg-rail-badge"), move |state, _| {
            if let Some(owner) = weak.upgrade() {
                f(&owner, state.msg_rail_badge());
            }
        })
    }

    /// Store and notify `msg-desktop-notify`; an unchanged value does nothing.
    pub fn set_msg_desktop_notify(&self, on: bool) {
        if self.imp().msg_desktop_notify.replace(on) != on {
            self.notify("msg-desktop-notify");
        }
    }

    /// Call `f` with the new `msg-desktop-notify` on each change while `owner`
    /// is alive (weak reference).
    pub fn connect_msg_desktop_notify_while<W, F>(&self, owner: &W, f: F) -> glib::SignalHandlerId
    where
        W: IsA<glib::Object>,
        F: Fn(&W, bool) + 'static,
    {
        let weak = owner.downgrade();
        self.connect_notify_local(Some("msg-desktop-notify"), move |state, _| {
            if let Some(owner) = weak.upgrade() {
                f(&owner, state.msg_desktop_notify());
            }
        })
    }

    /// Store and notify `dyn-rail-badge`; an unchanged value does nothing.
    pub fn set_dyn_rail_badge(&self, on: bool) {
        if self.imp().dyn_rail_badge.replace(on) != on {
            self.notify("dyn-rail-badge");
        }
    }

    /// Store and notify `dyn-page-hint`; an unchanged value does nothing.
    pub fn set_dyn_page_hint(&self, on: bool) {
        if self.imp().dyn_page_hint.replace(on) != on {
            self.notify("dyn-page-hint");
        }
    }

    /// Store and notify `dyn-live-sidebar`; an unchanged value does nothing.
    pub fn set_dyn_live_sidebar(&self, on: bool) {
        if self.imp().dyn_live_sidebar.replace(on) != on {
            self.notify("dyn-live-sidebar");
        }
    }

    /// Call `f` with the new `dyn-rail-badge` on each change while `owner`
    /// is alive (weak reference).
    pub fn connect_dyn_rail_badge_while<W, F>(&self, owner: &W, f: F) -> glib::SignalHandlerId
    where
        W: IsA<glib::Object>,
        F: Fn(&W, bool) + 'static,
    {
        let weak = owner.downgrade();
        self.connect_notify_local(Some("dyn-rail-badge"), move |state, _| {
            if let Some(owner) = weak.upgrade() {
                f(&owner, state.dyn_rail_badge());
            }
        })
    }

    /// Call `f` with the new `dyn-page-hint` on each change while `owner`
    /// is alive (weak reference).
    pub fn connect_dyn_page_hint_while<W, F>(&self, owner: &W, f: F) -> glib::SignalHandlerId
    where
        W: IsA<glib::Object>,
        F: Fn(&W, bool) + 'static,
    {
        let weak = owner.downgrade();
        self.connect_notify_local(Some("dyn-page-hint"), move |state, _| {
            if let Some(owner) = weak.upgrade() {
                f(&owner, state.dyn_page_hint());
            }
        })
    }

    /// Call `f` with the new `dyn-live-sidebar` on each change while `owner`
    /// is alive (weak reference).
    pub fn connect_dyn_live_sidebar_while<W, F>(&self, owner: &W, f: F) -> glib::SignalHandlerId
    where
        W: IsA<glib::Object>,
        F: Fn(&W, bool) + 'static,
    {
        let weak = owner.downgrade();
        self.connect_notify_local(Some("dyn-live-sidebar"), move |state, _| {
            if let Some(owner) = weak.upgrade() {
                f(&owner, state.dyn_live_sidebar());
            }
        })
    }

    /// Call `f` on each change while `owner` is alive. The handler holds
    /// only a weak reference to `owner`.
    pub fn connect_card_stats_while<W, F>(&self, owner: &W, f: F) -> glib::SignalHandlerId
    where
        W: IsA<glib::Object>,
        F: Fn(&W, &[CardStat]) + 'static,
    {
        let weak = owner.downgrade();
        self.connect_notify_local(Some("card-stats"), move |state, _| {
            if let Some(owner) = weak.upgrade() {
                f(&owner, &state.card_stats());
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_json() -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("bilinux-appear-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("appearance.json");
        (dir, path)
    }

    fn parse(raw: &str) -> AppearanceSettings {
        serde_json::from_str(raw).expect("lenient parse")
    }

    #[test]
    fn defaults_are_bilinux_design() {
        let s = AppearanceSettings::default();
        assert_eq!(s.version, 1);
        assert_eq!(s.style, UiStyle::Bilinux);
        assert_eq!(s.palette, PaletteMode::Design);
        assert_eq!(s.color_scheme, ColorScheme::System);
    }

    #[test]
    fn color_scheme_defaults_lenient_and_saves_only_its_field() {
        assert_eq!(parse("{}").color_scheme, ColorScheme::System);
        for scheme in [ColorScheme::System, ColorScheme::Light, ColorScheme::Dark] {
            assert_eq!(ColorScheme::from_wire(scheme.wire()), Some(scheme));
            assert_eq!(
                serde_json::to_string(&scheme).unwrap(),
                format!("\"{}\"", scheme.wire())
            );
            let s = parse(&format!(r#"{{"color_scheme":"{}"}}"#, scheme.wire()));
            assert_eq!(s.color_scheme, scheme);
        }
        assert_eq!(ColorScheme::from_wire("auto"), None);

        for raw in [
            r#"{"style":"system","palette":"system","color_scheme":"auto"}"#,
            r#"{"style":"system","palette":"system","color_scheme":42}"#,
            r#"{"style":"system","palette":"system","color_scheme":null}"#,
            r#"{"style":"system","palette":"system","color_scheme":true}"#,
        ] {
            let s = parse(raw);
            assert_eq!(s.color_scheme, ColorScheme::System, "{raw}");
            assert_eq!(s.style, UiStyle::System, "{raw}");
            assert_eq!(s.palette, PaletteMode::System, "{raw}");
        }

        let (dir, path) = tmp_json();
        let initial = AppearanceSettings {
            style: UiStyle::System,
            palette: PaletteMode::System,
            card_stats: vec![CardStat::Like, CardStat::Pubdate],
            ..AppearanceSettings::default()
        };
        save(&path, &initial).unwrap();
        for scheme in [ColorScheme::Light, ColorScheme::Dark, ColorScheme::System] {
            save_color_scheme(&path, scheme).unwrap();
            let loaded = load(&path);
            assert_eq!(loaded.color_scheme, scheme);
            assert_eq!(loaded.style, UiStyle::System);
            assert_eq!(loaded.palette, PaletteMode::System);
            assert_eq!(loaded.card_stats, [CardStat::Like, CardStat::Pubdate]);
        }
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains(r#""color_scheme":"system""#), "{body}");
        assert!(body.contains(r#""version":1"#), "{body}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_file_uses_defaults() {
        let (dir, path) = tmp_json();
        let loaded = load_report(&path);
        assert_eq!(loaded.source, SettingsSource::Default);
        assert_eq!(loaded.settings, AppearanceSettings::default());
        assert!(!path.exists(), "loading must not create the file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_file_uses_defaults() {
        let (dir, path) = tmp_json();
        std::fs::write(&path, "{ not json").unwrap();
        let loaded = load_report(&path);
        assert_eq!(loaded.source, SettingsSource::Default);
        assert_eq!(loaded.settings, AppearanceSettings::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unknown_values_fall_back_per_field() {
        let s = parse(r#"{"version":1,"style":"gnome","palette":"system"}"#);
        assert_eq!(s.style, UiStyle::Bilinux);
        assert_eq!(s.palette, PaletteMode::System);

        let s = parse(r#"{"style":"system","palette":42}"#);
        assert_eq!(s.style, UiStyle::System);
        assert_eq!(s.palette, PaletteMode::Design);

        let s = parse(r#"{"version":"x","style":null}"#);
        assert_eq!(s, AppearanceSettings::default());
    }

    #[test]
    fn missing_and_extra_fields_are_tolerated() {
        assert_eq!(parse("{}"), AppearanceSettings::default());
        // A later field (e.g. card_stats) in a newer file must not break this one.
        let s = parse(r#"{"version":1,"palette":"system","card_stats":["view"]}"#);
        assert_eq!(s.style, UiStyle::Bilinux);
        assert_eq!(s.palette, PaletteMode::System);
    }

    #[test]
    fn round_trips_every_combination() {
        let (dir, path) = tmp_json();
        for style in [UiStyle::Bilinux, UiStyle::System] {
            for palette in [PaletteMode::Design, PaletteMode::System] {
                let s = AppearanceSettings {
                    style,
                    palette,
                    ..AppearanceSettings::default()
                };
                save(&path, &s).unwrap();
                let loaded = load_report(&path);
                assert_eq!(loaded.source, SettingsSource::File);
                assert_eq!(loaded.settings, s);
            }
        }
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains(r#""style":"system""#), "{body}");
        assert!(body.contains(r#""palette":"system""#), "{body}");
        assert!(body.contains(r#""version":1"#), "{body}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn card_stats_default_and_lenient() {
        assert_eq!(
            AppearanceSettings::default().card_stats,
            default_card_stats()
        );
        assert_eq!(parse("{}").card_stats, [CardStat::View, CardStat::Danmaku]);
        let s = parse(r#"{"card_stats":["pubdate","like","pubdate","coin",3,"view"]}"#);
        assert_eq!(
            s.card_stats,
            [CardStat::Pubdate, CardStat::Like, CardStat::View],
            "ordered, deduped, unknown dropped"
        );
        assert!(parse(r#"{"card_stats":[]}"#).card_stats.is_empty());
        let s = parse(r#"{"style":"system","card_stats":"view"}"#);
        assert_eq!(s.card_stats, default_card_stats());
        assert_eq!(
            s.style,
            UiStyle::System,
            "a bad card_stats keeps other fields"
        );
        assert_eq!(
            parse(r#"{"card_stats":null}"#).card_stats,
            default_card_stats()
        );
    }

    #[test]
    fn card_stats_round_trip_and_keep_other_fields() {
        let (dir, path) = tmp_json();
        let s = AppearanceSettings {
            style: UiStyle::System,
            palette: PaletteMode::System,
            ..AppearanceSettings::default()
        };
        save(&path, &s).unwrap();
        save_card_stats(&path, &[CardStat::Like, CardStat::Pubdate, CardStat::Like]).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.card_stats, [CardStat::Like, CardStat::Pubdate]);
        assert_eq!(loaded.style, UiStyle::System);
        assert_eq!(loaded.palette, PaletteMode::System);
        save_card_stats(&path, &[]).unwrap();
        assert!(load(&path).card_stats.is_empty(), "empty list persists");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains(r#""card_stats":[]"#), "{body}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn card_stat_wire_names() {
        for stat in CardStat::ALL {
            assert_eq!(CardStat::from_wire(stat.wire()), Some(stat));
            assert_eq!(
                serde_json::to_string(&stat).unwrap(),
                format!("\"{}\"", stat.wire())
            );
        }
        assert_eq!(CardStat::from_wire("coin"), None);
    }

    #[test]
    fn card_stat_editing() {
        use CardStat::*;
        assert_eq!(
            card_stat_rows(&[Pubdate, View]),
            [
                (Pubdate, true),
                (View, true),
                (Danmaku, false),
                (Like, false)
            ]
        );
        assert_eq!(card_stat_rows(&[]).iter().filter(|r| r.1).count(), 0);
        assert_eq!(toggle_card_stat(&[View], Like, true), [View, Like]);
        assert_eq!(toggle_card_stat(&[View, Like], Like, true), [View, Like]);
        assert_eq!(toggle_card_stat(&[View, Like], View, false), [Like]);
        assert_eq!(
            move_card_stat(&[View, Like, Pubdate], Pubdate, true),
            [View, Pubdate, Like]
        );
        assert_eq!(move_card_stat(&[View, Like], View, true), [View, Like]);
        assert_eq!(move_card_stat(&[View, Like], Like, false), [View, Like]);
        assert_eq!(move_card_stat(&[View, Like], View, false), [Like, View]);
        assert_eq!(
            move_card_stat(&[View], Danmaku, true),
            [View],
            "disabled stays put"
        );
    }

    #[test]
    fn state_notifies_once_per_change() {
        let state: AppearanceState = glib::Object::new();
        let hits = std::rc::Rc::new(std::cell::Cell::new(0));
        let owner: AppearanceState = glib::Object::new();
        {
            let hits = std::rc::Rc::clone(&hits);
            state.connect_card_stats_while(&owner, move |_, stats| {
                assert!(!stats.is_empty());
                hits.set(hits.get() + 1);
            });
        }
        state.set_card_stats(&[CardStat::Like]);
        state.set_card_stats(&[CardStat::Like]);
        assert_eq!(hits.get(), 1, "unchanged list does not notify");
        let names: Vec<String> = state.property("card-stats");
        assert_eq!(names, ["like"]);
        drop(owner);
        state.set_card_stats(&[CardStat::View]);
        assert_eq!(hits.get(), 1, "dead owner is not called");
    }

    #[test]
    fn dyn_alert_switches_default_on_and_lenient() {
        let s = parse("{}");
        assert!(s.dyn_rail_badge && s.dyn_page_hint);
        let s = parse(r#"{"dyn_rail_badge":false,"dyn_page_hint":"no"}"#);
        assert!(!s.dyn_rail_badge);
        assert!(s.dyn_page_hint, "non-bool falls back to on");
        let s = parse(r#"{"dyn_rail_badge":null,"dyn_page_hint":0,"card_stats":["like"]}"#);
        assert!(s.dyn_rail_badge && s.dyn_page_hint);
        assert_eq!(s.card_stats, [CardStat::Like], "other fields kept");
    }

    #[test]
    fn dyn_alert_switches_save_only_their_field() {
        let (dir, path) = tmp_json();
        save_card_stats(&path, &[CardStat::Pubdate]).unwrap();
        save_dyn_rail_badge(&path, false).unwrap();
        save_dyn_page_hint(&path, false).unwrap();
        let loaded = load(&path);
        assert!(!loaded.dyn_rail_badge && !loaded.dyn_page_hint);
        assert_eq!(loaded.card_stats, [CardStat::Pubdate], "card_stats kept");
        save_dyn_rail_badge(&path, true).unwrap();
        let loaded = load(&path);
        assert!(loaded.dyn_rail_badge && !loaded.dyn_page_hint);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dyn_alert_state_notifies_once_per_change() {
        let state: AppearanceState = glib::Object::new();
        let owner: AppearanceState = glib::Object::new();
        let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
        {
            let seen = std::rc::Rc::clone(&seen);
            state.connect_dyn_page_hint_while(&owner, move |_, on| seen.borrow_mut().push(on));
        }
        // Defaults to on like the file.
        state.imp().dyn_page_hint.set(true);
        state.set_dyn_page_hint(true);
        state.set_dyn_page_hint(false);
        state.set_dyn_page_hint(false);
        state.set_dyn_rail_badge(false);
        assert_eq!(*seen.borrow(), [false]);
        assert!(!state.property::<bool>("dyn-page-hint"));
    }

    #[test]
    fn dyn_live_sidebar_defaults_on_and_saves_only_its_field() {
        assert!(AppearanceSettings::default().dyn_live_sidebar);
        assert!(parse("{}").dyn_live_sidebar);
        assert!(parse(r#"{"dyn_live_sidebar":"no"}"#).dyn_live_sidebar);
        assert!(parse(r#"{"dyn_live_sidebar":null}"#).dyn_live_sidebar);
        assert!(parse(r#"{"dyn_live_sidebar":0}"#).dyn_live_sidebar);
        let s = parse(r#"{"dyn_live_sidebar":false,"card_stats":["like"]}"#);
        assert!(!s.dyn_live_sidebar);
        assert_eq!(s.card_stats, [CardStat::Like], "other fields kept");

        let (dir, path) = tmp_json();
        save_card_stats(&path, &[CardStat::Pubdate]).unwrap();
        save_dyn_page_hint(&path, false).unwrap();
        save_dyn_live_sidebar(&path, false).unwrap();
        let loaded = load(&path);
        assert!(!loaded.dyn_live_sidebar);
        assert!(!loaded.dyn_page_hint, "other dyn switch kept");
        assert!(loaded.dyn_rail_badge, "untouched switch kept");
        assert_eq!(loaded.card_stats, [CardStat::Pubdate], "card_stats kept");
        save_dyn_live_sidebar(&path, true).unwrap();
        let loaded = load(&path);
        assert!(loaded.dyn_live_sidebar && !loaded.dyn_page_hint);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dyn_live_sidebar_state_notifies_once_per_change_and_stops_when_owner_drops() {
        let state: AppearanceState = glib::Object::new();
        let owner: AppearanceState = glib::Object::new();
        let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
        {
            let seen = std::rc::Rc::clone(&seen);
            state.connect_dyn_live_sidebar_while(&owner, move |_, on| seen.borrow_mut().push(on));
        }
        state.imp().dyn_live_sidebar.set(true);
        state.set_dyn_live_sidebar(true);
        state.set_dyn_live_sidebar(false);
        state.set_dyn_live_sidebar(false);
        state.set_dyn_page_hint(false);
        assert_eq!(*seen.borrow(), [false]);
        assert!(!state.property::<bool>("dyn-live-sidebar"));
        drop(owner);
        state.set_dyn_live_sidebar(true);
        assert_eq!(*seen.borrow(), [false], "dead owner is not called");
        assert!(state.dyn_live_sidebar());
    }

    #[test]
    fn msg_badge_switch_defaults_on_and_saves_only_its_field() {
        assert!(parse("{}").msg_rail_badge);
        assert!(parse(r#"{"msg_rail_badge":"x"}"#).msg_rail_badge);
        assert!(!parse(r#"{"msg_rail_badge":false}"#).msg_rail_badge);
        let (dir, path) = tmp_json();
        save_dyn_rail_badge(&path, false).unwrap();
        save_msg_rail_badge(&path, false).unwrap();
        let loaded = load(&path);
        assert!(!loaded.msg_rail_badge && !loaded.dyn_rail_badge);
        assert!(loaded.dyn_page_hint, "other switch kept");
        save_msg_rail_badge(&path, true).unwrap();
        let loaded = load(&path);
        assert!(loaded.msg_rail_badge && !loaded.dyn_rail_badge);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn msg_badge_state_notifies_once_per_change() {
        let state: AppearanceState = glib::Object::new();
        let owner: AppearanceState = glib::Object::new();
        let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
        {
            let seen = std::rc::Rc::clone(&seen);
            state.connect_msg_rail_badge_while(&owner, move |_, on| seen.borrow_mut().push(on));
        }
        state.imp().msg_rail_badge.set(true);
        state.set_msg_rail_badge(true);
        state.set_msg_rail_badge(false);
        state.set_msg_rail_badge(false);
        state.set_dyn_rail_badge(false);
        assert_eq!(*seen.borrow(), [false]);
        assert!(!state.property::<bool>("msg-rail-badge"));
    }

    #[test]
    fn msg_desktop_notify_switch_defaults_on_and_saves_only_its_field() {
        assert!(AppearanceSettings::default().msg_desktop_notify);
        assert!(parse("{}").msg_desktop_notify);
        assert!(parse(r#"{"msg_desktop_notify":"x"}"#).msg_desktop_notify);
        assert!(!parse(r#"{"msg_desktop_notify":false}"#).msg_desktop_notify);
        let (dir, path) = tmp_json();
        save_msg_rail_badge(&path, false).unwrap();
        save_msg_desktop_notify(&path, false).unwrap();
        let loaded = load(&path);
        assert!(!loaded.msg_desktop_notify && !loaded.msg_rail_badge);
        assert!(loaded.dyn_page_hint, "other switch kept");
        save_msg_desktop_notify(&path, true).unwrap();
        let loaded = load(&path);
        assert!(loaded.msg_desktop_notify && !loaded.msg_rail_badge);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn msg_desktop_notify_state_notifies_once_per_change() {
        let state: AppearanceState = glib::Object::new();
        let owner: AppearanceState = glib::Object::new();
        let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
        {
            let seen = std::rc::Rc::clone(&seen);
            state.connect_msg_desktop_notify_while(&owner, move |_, on| seen.borrow_mut().push(on));
        }
        state.imp().msg_desktop_notify.set(true);
        state.set_msg_desktop_notify(true);
        state.set_msg_desktop_notify(false);
        state.set_msg_desktop_notify(false);
        state.set_msg_rail_badge(false);
        assert_eq!(*seen.borrow(), [false]);
        assert!(!state.property::<bool>("msg-desktop-notify"));
        state.set_msg_desktop_notify(true);
        drop(owner);
        state.set_msg_desktop_notify(false);
        assert_eq!(*seen.borrow(), [false, true]);
    }

    #[test]
    fn save_is_atomic_and_mode_600() {
        let (dir, _path) = tmp_json();
        let nested = dir.join("cfg").join("appearance.json");
        save(&nested, &AppearanceSettings::default()).unwrap();
        let meta = std::fs::metadata(&nested).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let dir_meta = std::fs::metadata(nested.parent().unwrap()).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        assert!(!nested.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn player_tabs_width_is_bounded_and_independent_of_collapse() {
        for (raw, width) in [
            ("{}", 272),
            (r#"{"player_tabs_width":null}"#, 272),
            (r#"{"player_tabs_width":"bad"}"#, 272),
            (r#"{"player_tabs_width":-5}"#, 200),
            (r#"{"player_tabs_width":600}"#, 420),
        ] {
            assert_eq!(parse(raw).player_tabs_width, width);
        }
        let (dir, path) = tmp_json();
        assert_eq!(load(&path).player_tabs_width, 272);
        std::fs::write(&path, "{").unwrap();
        save_player_tabs_width(&path, 500).unwrap();
        assert_eq!(load(&path).player_tabs_width, 420);
        save_player_tabs_width(&path, 332).unwrap();
        save_player_tabs_collapsed(&path, true).unwrap();
        assert_eq!(load(&path).player_tabs_width, 332);
        save_player_tabs_width(&path, 0).unwrap();
        assert!(load(&path).player_tabs_collapsed);
        assert_eq!(load(&path).player_tabs_width, 200);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn player_tabs_collapsed_defaults_off_and_saves_only_its_field() {
        assert!(!AppearanceSettings::default().player_tabs_collapsed);
        assert!(!parse("{}").player_tabs_collapsed);
        assert!(!parse(r#"{"player_tabs_collapsed":"yes"}"#).player_tabs_collapsed);
        assert!(!parse(r#"{"player_tabs_collapsed":null}"#).player_tabs_collapsed);
        assert!(!parse(r#"{"player_tabs_collapsed":1}"#).player_tabs_collapsed);
        assert!(parse(r#"{"player_tabs_collapsed":true}"#).player_tabs_collapsed);
        let (dir, path) = tmp_json();
        save_card_stats(&path, &[CardStat::Like]).unwrap();
        save_player_tabs_collapsed(&path, true).unwrap();
        let loaded = load(&path);
        assert!(loaded.player_tabs_collapsed);
        assert_eq!(loaded.card_stats, [CardStat::Like], "other fields kept");
        save_player_tabs_collapsed(&path, false).unwrap();
        let loaded = load(&path);
        assert!(!loaded.player_tabs_collapsed);
        assert_eq!(loaded.card_stats, [CardStat::Like]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn search_auto_focus_and_fav_view_mode_defaults_lenient_and_save() {
        assert!(AppearanceSettings::default().search_auto_focus);
        assert_eq!(
            AppearanceSettings::default().fav_view_mode,
            FavViewMode::Grid
        );
        let s = parse("{}");
        assert!(s.search_auto_focus);
        assert_eq!(s.fav_view_mode, FavViewMode::Grid);

        let s = parse(r#"{"search_auto_focus":"no","fav_view_mode":"mosaic"}"#);
        assert!(s.search_auto_focus);
        assert_eq!(s.fav_view_mode, FavViewMode::Grid);

        let s = parse(r#"{"search_auto_focus":false,"fav_view_mode":"list"}"#);
        assert!(!s.search_auto_focus);
        assert_eq!(s.fav_view_mode, FavViewMode::List);

        let (dir, path) = tmp_json();
        save_card_stats(&path, &[CardStat::Like]).unwrap();
        save_search_auto_focus(&path, false).unwrap();
        save_fav_view_mode(&path, FavViewMode::List).unwrap();
        let loaded = load(&path);
        assert!(!loaded.search_auto_focus);
        assert_eq!(loaded.fav_view_mode, FavViewMode::List);
        assert_eq!(loaded.card_stats, [CardStat::Like], "other fields kept");

        save_search_auto_focus(&path, true).unwrap();
        save_fav_view_mode(&path, FavViewMode::Grid).unwrap();
        let loaded = load(&path);
        assert!(loaded.search_auto_focus);
        assert_eq!(loaded.fav_view_mode, FavViewMode::Grid);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn search_auto_focus_and_fav_view_mode_state_notify_once() {
        let state: AppearanceState = glib::Object::new();
        let owner: AppearanceState = glib::Object::new();
        let seen_mode = std::rc::Rc::new(RefCell::new(Vec::new()));
        {
            let seen_mode = std::rc::Rc::clone(&seen_mode);
            state.connect_fav_view_mode_while(&owner, move |_, mode| {
                seen_mode.borrow_mut().push(mode);
            });
        }
        state.imp().search_auto_focus.set(true);
        state.set_search_auto_focus(false);
        state.set_search_auto_focus(false);
        assert!(!state.property::<bool>("search-auto-focus"));

        state.set_fav_view_mode(FavViewMode::Grid);
        state.set_fav_view_mode(FavViewMode::List);
        state.set_fav_view_mode(FavViewMode::List);
        assert_eq!(*seen_mode.borrow(), [FavViewMode::List]);
        assert_eq!(state.property::<String>("fav-view-mode"), "list");
        drop(owner);
        state.set_fav_view_mode(FavViewMode::Grid);
        assert_eq!(*seen_mode.borrow(), [FavViewMode::List]);
    }

    #[test]
    fn experimental_features_defaults_off_and_saves_only_its_field() {
        assert!(!AppearanceSettings::default().experimental_features);
        assert!(!parse("{}").experimental_features);
        assert!(!parse(r#"{"experimental_features":"yes"}"#).experimental_features);
        assert!(!parse(r#"{"experimental_features":null}"#).experimental_features);
        assert!(!parse(r#"{"experimental_features":1}"#).experimental_features);
        assert!(parse(r#"{"experimental_features":true}"#).experimental_features);
        let (dir, path) = tmp_json();
        save_card_stats(&path, &[CardStat::Like]).unwrap();
        save_experimental_features(&path, true).unwrap();
        let loaded = load(&path);
        assert!(loaded.experimental_features);
        assert_eq!(loaded.card_stats, [CardStat::Like], "other fields kept");
        save_experimental_features(&path, false).unwrap();
        let loaded = load(&path);
        assert!(!loaded.experimental_features);
        assert_eq!(loaded.card_stats, [CardStat::Like]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn experimental_features_state_notifies_once() {
        let state: AppearanceState = glib::Object::new();
        let owner: AppearanceState = glib::Object::new();
        let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
        {
            let seen = std::rc::Rc::clone(&seen);
            state.connect_notify_local(Some("experimental-features"), move |s, _| {
                seen.borrow_mut().push(s.experimental_features());
            });
        }
        state.set_experimental_features(false);
        state.set_experimental_features(true);
        state.set_experimental_features(true);
        state.set_experimental_features(false);
        assert_eq!(*seen.borrow(), [true, false]);
        assert!(!state.property::<bool>("experimental-features"));
        drop(owner);
    }

    #[test]
    fn settings_no_credential() {
        let json = serde_json::to_string(&AppearanceSettings::default()).unwrap();
        for needle in [
            "SESSDATA",
            "sessdata",
            "bili_jct",
            "refresh_token",
            "DedeUserID",
        ] {
            assert!(!json.contains(needle), "{needle}: {json}");
        }
    }
}
