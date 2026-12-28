//! Persistent danmaku appearance, fps-cap and render-mode settings. No GTK
//! widgets.

use std::path::{Path, PathBuf};

use danmaku::{BlockTypes, BorderStyle, LayoutConfig};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Border {
    #[default]
    Outline,
    Heavy,
    Shadow,
}

impl From<Border> for BorderStyle {
    fn from(border: Border) -> Self {
        match border {
            Border::Outline => BorderStyle::Outline,
            Border::Heavy => BorderStyle::Heavy,
            Border::Shadow => BorderStyle::Shadow,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    Quarter,
    Half,
    ThreeQuarters,
    #[default]
    Full,
}

impl Area {
    pub fn fraction(self) -> f64 {
        match self {
            Area::Quarter => 0.25,
            Area::Half => 0.5,
            Area::ThreeQuarters => 0.75,
            Area::Full => 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FpsCap {
    #[default]
    Display,
    #[serde(rename = "hz144")]
    Hz144,
    #[serde(rename = "hz120")]
    Hz120,
    #[serde(rename = "hz60")]
    Hz60,
    Off,
}

/// Which danmaku path a page asks for when it is built (not switched while
/// playing). `BILINUX_DM_RENDER` and `--video-path offload|glarea` win over
/// it; see `crate::danmaku_layer::resolve`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    /// Danmaku subsurface when available, else the GTK layer.
    #[default]
    Auto,
    /// No own video subsurface; the GTK layer draws danmaku.
    Compat,
    /// libass draws into the video buffer.
    Ass,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DanmakuSettings {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_opacity_pct")]
    pub opacity_pct: u32,
    #[serde(default = "default_font_scale_pct")]
    pub font_scale_pct: u32,
    #[serde(default = "default_scroll_ms")]
    pub scroll_ms: u32,
    #[serde(default)]
    pub border: Border,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub area: Area,
    #[serde(default = "default_cover_letterbox")]
    pub cover_letterbox: bool,
    #[serde(default)]
    pub fps_cap: FpsCap,
    #[serde(default)]
    pub render: RenderMode,
    /// Type switches of the block page; `true` hides that type.
    #[serde(default)]
    pub block_scroll: bool,
    #[serde(default)]
    pub block_top: bool,
    #[serde(default)]
    pub block_bottom: bool,
    /// Hides every comment whose colour is not white.
    #[serde(default)]
    pub block_color: bool,
    /// Hides comments with `weight` below this, 0..=[`BLOCK_LEVEL_MAX`]
    /// (0 = off).
    #[serde(default)]
    pub block_level: u32,
}

/// Top of the block-level slider.
pub const BLOCK_LEVEL_MAX: u32 = 10;

const fn default_version() -> u32 {
    1
}
const fn default_enabled() -> bool {
    true
}
const fn default_opacity_pct() -> u32 {
    75
}
const fn default_font_scale_pct() -> u32 {
    100
}
const fn default_scroll_ms() -> u32 {
    6000
}
const fn default_cover_letterbox() -> bool {
    true
}

impl Default for DanmakuSettings {
    fn default() -> Self {
        Self {
            version: default_version(),
            enabled: default_enabled(),
            opacity_pct: default_opacity_pct(),
            font_scale_pct: default_font_scale_pct(),
            scroll_ms: default_scroll_ms(),
            border: Border::Outline,
            bold: false,
            area: Area::Full,
            cover_letterbox: default_cover_letterbox(),
            fps_cap: FpsCap::Display,
            render: RenderMode::Auto,
            block_scroll: false,
            block_top: false,
            block_bottom: false,
            block_color: false,
            block_level: 0,
        }
    }
}

impl DanmakuSettings {
    pub fn clamp(self) -> Self {
        Self {
            version: self.version.max(1),
            enabled: self.enabled,
            opacity_pct: align(self.opacity_pct, 10, 100, 5),
            font_scale_pct: align(self.font_scale_pct, 40, 160, 10),
            scroll_ms: align(self.scroll_ms, 3_000, 12_000, 500),
            border: self.border,
            bold: self.bold,
            area: self.area,
            cover_letterbox: self.cover_letterbox,
            fps_cap: self.fps_cap,
            render: self.render,
            block_scroll: self.block_scroll,
            block_top: self.block_top,
            block_bottom: self.block_bottom,
            block_color: self.block_color,
            block_level: self.block_level.min(BLOCK_LEVEL_MAX),
        }
    }

    /// Type switches and level for [`danmaku::CompiledFilter`].
    pub fn block_types(&self) -> BlockTypes {
        BlockTypes {
            scroll: self.block_scroll,
            top: self.block_top,
            bottom: self.block_bottom,
            color: self.block_color,
        }
    }

    pub fn layout_config(&self) -> LayoutConfig {
        LayoutConfig {
            base_fs: 36.0 * f64::from(self.font_scale_pct) / 100.0,
            opacity: f64::from(self.opacity_pct) / 100.0,
            scroll_ms: self.scroll_ms,
            display_area: self.area.fraction(),
            bold: self.bold,
            border: self.border.into(),
            ..LayoutConfig::default()
        }
    }

    pub fn fps_cap(&self) -> FpsCap {
        self.fps_cap
    }
}

pub fn settings_path() -> PathBuf {
    crate::config::config_dir().join("danmaku.json")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSource {
    File,
    Default,
}

pub struct LoadedSettings {
    pub settings: DanmakuSettings,
    pub source: SettingsSource,
}

pub fn load(path: &Path) -> DanmakuSettings {
    load_report(path).settings
}

pub fn load_report(path: &Path) -> LoadedSettings {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<DanmakuSettings>(&raw) {
            Ok(settings) => LoadedSettings {
                settings: settings.clamp(),
                source: SettingsSource::File,
            },
            Err(_) => {
                tracing::warn!("danmaku settings invalid; using defaults");
                LoadedSettings {
                    settings: DanmakuSettings::default(),
                    source: SettingsSource::Default,
                }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => LoadedSettings {
            settings: DanmakuSettings::default(),
            source: SettingsSource::Default,
        },
        Err(_) => {
            tracing::warn!("danmaku settings unreadable; using defaults");
            LoadedSettings {
                settings: DanmakuSettings::default(),
                source: SettingsSource::Default,
            }
        }
    }
}

pub fn save(path: &Path, settings: &DanmakuSettings) -> std::io::Result<()> {
    let body = serde_json::to_vec(settings).map_err(std::io::Error::other)?;
    crate::config::write_atomic_private(path, &body)
}

fn align(value: u32, min: u32, max: u32, step: u32) -> u32 {
    let value = value.clamp(min, max);
    if step == 0 {
        return value;
    }
    let n = (value - min + step / 2) / step;
    min.saturating_add(n.saturating_mul(step)).clamp(min, max)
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
            std::env::temp_dir().join(format!("bilinux-dmset-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("danmaku.json");
        (dir, path)
    }

    #[test]
    fn settings_default() {
        let s = DanmakuSettings::default();
        assert_eq!(s.version, 1);
        assert!(s.enabled);
        assert_eq!(s.opacity_pct, 75);
        assert_eq!(s.font_scale_pct, 100);
        assert_eq!(s.scroll_ms, 6000);
        assert_eq!(s.border, Border::Outline);
        assert!(!s.bold);
        assert_eq!(s.area, Area::Full);
        assert!(s.cover_letterbox);
        assert_eq!(s.fps_cap(), FpsCap::Display);
        assert_eq!(s.layout_config(), LayoutConfig::default());
    }

    #[test]
    fn settings_missing_field() {
        let s: DanmakuSettings = serde_json::from_str(r#"{"opacity_pct":60}"#).unwrap();
        let s = s.clamp();
        assert_eq!(s.opacity_pct, 60);
        assert_eq!(s.version, 1);
        assert!(s.enabled);
        assert_eq!(s.font_scale_pct, 100);
        assert_eq!(s.scroll_ms, 6000);
        assert_eq!(s.border, Border::Outline);
        assert!(!s.bold);
        assert_eq!(s.area, Area::Full);
        assert!(s.cover_letterbox);
        assert_eq!(s.fps_cap, FpsCap::Display);
        assert_eq!(s.render, RenderMode::Auto);
    }

    #[test]
    fn render_mode_round_trips() {
        for (mode, raw) in [
            (RenderMode::Auto, "auto"),
            (RenderMode::Compat, "compat"),
            (RenderMode::Ass, "ass"),
        ] {
            let s = DanmakuSettings {
                render: mode,
                ..DanmakuSettings::default()
            };
            let json = serde_json::to_string(&s).unwrap();
            assert!(json.contains(&format!("\"render\":\"{raw}\"")), "{json}");
            let back: DanmakuSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(back.clamp().render, mode);
        }
    }

    #[test]
    fn cover_letterbox_round_trips_and_survives_clamp() {
        for cover_letterbox in [false, true] {
            let s = DanmakuSettings {
                cover_letterbox,
                ..DanmakuSettings::default()
            };
            let json = serde_json::to_string(&s).unwrap();
            let back: DanmakuSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(back.clamp(), s);
            assert_eq!(s.layout_config(), LayoutConfig::default());
        }
    }

    #[test]
    fn legacy_json_without_cover_letterbox_defaults_to_enabled() {
        let mut legacy = serde_json::to_value(DanmakuSettings::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("cover_letterbox");
        legacy["opacity_pct"] = serde_json::json!(60);
        let s: DanmakuSettings = serde_json::from_value(legacy).unwrap();
        assert!(s.cover_letterbox);
        assert_eq!(s.clamp().opacity_pct, 60);
    }

    #[test]
    fn old_file_without_render_loads_as_auto() {
        let (dir, path) = tmp_json();
        std::fs::write(
            &path,
            r#"{"version":1,"enabled":true,"opacity_pct":60,"font_scale_pct":100,"scroll_ms":6000,"border":"outline","bold":false,"area":"full","fps_cap":"hz60"}"#,
        )
        .unwrap();
        let loaded = load_report(&path);
        assert_eq!(loaded.source, SettingsSource::File);
        assert_eq!(loaded.settings.render, RenderMode::Auto);
        assert_eq!(loaded.settings.opacity_pct, 60);
        assert_eq!(loaded.settings.fps_cap, FpsCap::Hz60);
        assert_eq!(loaded.settings.block_types(), BlockTypes::default());
        assert_eq!(loaded.settings.block_level, 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn block_fields_round_trip_and_clamp() {
        let s = DanmakuSettings {
            block_top: true,
            block_color: true,
            block_level: 99,
            ..DanmakuSettings::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        let back: DanmakuSettings = serde_json::from_str(&json).unwrap();
        let back = back.clamp();
        assert_eq!(
            back.block_types(),
            BlockTypes {
                top: true,
                color: true,
                ..BlockTypes::default()
            }
        );
        assert_eq!(back.block_level, BLOCK_LEVEL_MAX);
        let s = DanmakuSettings {
            block_level: 4,
            ..DanmakuSettings::default()
        };
        assert_eq!(s.clamp().block_level, 4);
    }

    #[test]
    fn settings_unknown_field() {
        let s: DanmakuSettings =
            serde_json::from_str(r#"{"opacity_pct":80,"not_a_setting":true}"#).unwrap();
        let s = s.clamp();
        assert_eq!(s.opacity_pct, 80);
        assert_eq!(s.font_scale_pct, 100);
        assert_eq!(s.fps_cap, FpsCap::Display);
    }

    #[test]
    fn settings_corrupt() {
        let (dir, path) = tmp_json();
        std::fs::write(&path, "{ not json").unwrap();
        let s = load(&path);
        assert_eq!(s, DanmakuSettings::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_clamp() {
        let s = DanmakuSettings {
            opacity_pct: 7,
            font_scale_pct: 999,
            scroll_ms: 2500,
            ..DanmakuSettings::default()
        }
        .clamp();
        assert_eq!(s.opacity_pct, 10);
        assert_eq!(s.font_scale_pct, 160);
        assert_eq!(s.scroll_ms, 3000);

        let s = DanmakuSettings {
            opacity_pct: 77,
            font_scale_pct: 45,
            scroll_ms: 6700,
            ..DanmakuSettings::default()
        }
        .clamp();
        assert_eq!(s.opacity_pct, 75);
        assert_eq!(s.font_scale_pct, 50);
        assert_eq!(s.scroll_ms, 6500);
    }

    #[test]
    fn settings_no_credential() {
        let json = serde_json::to_string(&DanmakuSettings::default()).unwrap();
        for needle in [
            "sessdata",
            "SESSDATA",
            "bili_jct",
            "refresh_token",
            "DedeUserID",
            "dedeuserid",
            "bili_ticket",
        ] {
            assert!(
                !json.contains(needle),
                "serialized settings must not contain {needle}: {json}"
            );
        }
    }

    #[test]
    fn save_is_atomic_and_mode_600() {
        let (dir, _path) = tmp_json();
        let nested = dir.join("cfg").join("danmaku.json");
        save(&nested, &DanmakuSettings::default()).unwrap();
        let meta = std::fs::metadata(&nested).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let dir_meta = std::fs::metadata(nested.parent().unwrap()).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        let body = std::fs::read_to_string(&nested).unwrap();
        assert!(body.contains("\"opacity_pct\":75"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
