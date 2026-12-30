//! libmpv wrapper used by the bilinux app: a [`Player`] instance with option /
//! property / command access, and a [`VideoRenderer`] that drives mpv's
//! OpenGL render API. This crate does not depend on GTK.
//!
//! mpv log messages are forwarded to `tracing` (target `mpv`) by a background
//! thread; see the `log` module for details. Whether and how verbosely this
//! happens is decided once in [`Player::new`] from the tracing levels enabled
//! for target `mpv`, so initialize the subscriber before creating a player.

mod dm_compose;
mod dmabuf;
mod egl;
mod error;
mod gl;
mod log;
mod render;
mod render_thread;
mod stream;

use std::ffi::CString;
use std::sync::Arc;

use libmpv2_sys as sys;

// Danmaku compositor for the app's own danmaku subsurface.
pub use dm_compose::{DmCompositor, DmQuad, DmTarget, DmTexture};
pub use error::{Error, MpvCode, Reason, Result};
pub use libmpv2::{GetData, SetData};
pub use render::{GetProcAddress, VideoRenderer};
pub use render_thread::{
    Frame, FrameRelease, FrameSink, RenderThread, RenderThreadOptions, WlDisplay,
};
pub use stream::{EndReason, MediaSegment, MediaSource, PlayerEvent, StreamSource};

/// How [`Player::seek`] interprets its time argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekMode {
    /// Offset from the current playback position.
    Relative,
    /// Position from the start of the file. The caller clamps the target.
    Absolute,
    /// Position from the start of the file, landing on the nearest keyframe
    /// (`absolute+keyframes`). Used for throttled seek-bar dragging.
    AbsoluteKeyframes,
}

/// Text-subtitle (SRT) style, Bilibili-like: white text on a translucent
/// dark box, bottom centre, scaled with the video area (mpv's default
/// `sub-scale-with-window=yes`). CC subtitles are the secondary track, so
/// `secondary-sub-pos=100` moves it from the top to the bottom. Native ASS
/// files (the libass danmaku fallback) keep their own styles
/// (`sub-ass-override=no`). Only drawn while a subtitle track is selected.
pub const SUBTITLE_STYLE: &[(&str, &str)] = &[
    ("sub-border-style", "background-box"),
    ("sub-back-color", "#99000000"),
    ("sub-color", "#FFFFFFFF"),
    ("sub-outline-size", "0"),
    ("sub-shadow-offset", "4"),
    ("sub-font-size", "34"),
    ("sub-margin-y", "28"),
    ("secondary-sub-pos", "100"),
];

/// mpv's text-subtitle sizes (`sub-font-size`, `sub-margin-y`, …) are in
/// pixels of a 720-line window, scaled with the window height.
const SUB_SCALE_HEIGHT: f64 = 720.0;
/// Lines of subtitle text the danmaku band leaves room for.
const SUB_BAND_LINES: f64 = 2.0;
/// libass line height per font-size unit (ascent + descent of common CJK
/// fonts, rounded up).
const SUB_LINE_FACTOR: f64 = 1.25;

fn subtitle_style_value(name: &str) -> f64 {
    SUBTITLE_STYLE
        .iter()
        .find(|(k, _)| *k == name)
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0.0)
}

/// Height of the bottom band [`SUBTITLE_STYLE`] draws a subtitle into, as a
/// fraction of the video height: two lines of `sub-font-size` text plus the
/// box padding (`sub-shadow-offset` above and below) and `sub-margin-y`.
/// The danmaku layout keeps this band clear while a subtitle track is
/// shown. mpv scales all of these with the render target's height, which
/// is the picture area, so the fraction holds at any size.
pub fn subtitle_band_fraction() -> f64 {
    let font = subtitle_style_value("sub-font-size");
    let pad = subtitle_style_value("sub-shadow-offset");
    let margin = subtitle_style_value("sub-margin-y");
    let px = SUB_BAND_LINES * font * SUB_LINE_FACTOR + 2.0 * pad + margin;
    (px / SUB_SCALE_HEIGHT).clamp(0.0, 0.5)
}

/// Default `hwdec` list: tries NVIDIA zero-copy first, then VA-API (switched
/// to `vaapi,nvdec` automatically when the render thread picks a non-CUDA EGL
/// device).
pub const DEFAULT_HWDEC: &str = "nvdec,vaapi";

/// First libmpv client API version that accepts `loadfile`'s `insert-at`
/// argument (mpv 0.38 / client API 2.3).
const MPV_API_LOADFILE_INSERT_AT: u64 = (2 << 16) | 3;

/// Options applied when creating a [`Player`].
#[derive(Debug, Clone)]
pub struct PlayerOptions {
    /// mpv `hwdec` value, e.g. `nvdec,vaapi`, `nvdec`, `vaapi`, `vulkan`, `no`.
    pub hwdec: String,
    /// Additional mpv options as `(name, value)`, applied after the fixed ones
    /// (so they can override them). Values are never logged.
    pub extra: Vec<(String, String)>,
    /// Optional mpv options skipped cleanly when the loaded `libmpv` does not
    /// know the option name (e.g. `load-commands` / `load-positioning` on
    /// Ubuntu 24.04's `libmpv 0.37`). Other errors still fail initialization.
    pub optional_extra: Vec<(String, String)>,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            hwdec: DEFAULT_HWDEC.to_owned(),
            extra: Vec::new(),
            optional_extra: Vec::new(),
        }
    }
}

/// An mpv instance.
///
/// Shared via `Arc` so a [`VideoRenderer`] can keep it alive: the render
/// context must be freed before the mpv handle.
pub struct Player {
    mpv: libmpv2::Mpv,
    created: std::time::Instant,
}

impl Drop for Player {
    /// Runs exactly when the last `Arc<Player>` goes: the mpv handle (and its
    /// threads) is destroyed here, so this log is the direct evidence that a
    /// player was really released, not just dereferenced.
    fn drop(&mut self) {
        tracing::info!(
            lifetime_ms = self.created.elapsed().as_secs_f64() * 1e3,
            "mpv player destroyed"
        );
    }
}

impl Player {
    /// Creates and initializes an mpv instance.
    ///
    /// Fixed options: `vo=libmpv`, `video-sync=audio`, `audio-buffer=0.08`,
    /// `autosync=60`, `keep-open=yes`, `ytdl=no`, `network-timeout=15`, plus
    /// `hwdec` from `opts`, and the text-subtitle style ([`SUBTITLE_STYLE`]).
    /// `audio-buffer=0.08` + `autosync=60` keeps speed transitions (e.g. hold
    /// 3x → 1x) free of both multi-frame jumps and audio-sync freezes while
    /// preserving `video-sync=audio` frame pacing.
    /// `display-resample` and `interpolation` are left off on purpose: they
    /// make mpv present at the display refresh rate. `ytdl=no` stops a failed
    /// CDN URL from being handed to yt-dlp (which would log the signed query).
    pub fn new(opts: &PlayerOptions) -> Result<Arc<Self>> {
        let fixed = [
            ("vo", "libmpv"),
            ("hwdec", opts.hwdec.as_str()),
            ("video-sync", "audio"),
            ("audio-buffer", "0.08"),
            ("autosync", "60"),
            ("keep-open", "yes"),
            ("ytdl", "no"),
            ("network-timeout", "15"),
        ];
        let mut option_error = None;
        // The initializer always returns Ok: libmpv2 6.0 leaks the freshly
        // created mpv handle when the initializer fails (it returns before
        // mpv_initialize / mpv_terminate_destroy). Instead the first option
        // error is recorded, the remaining options are skipped, and the
        // initialized handle is dropped (destroyed) below.
        let init = libmpv2::Mpv::with_initializer(|init| {
            for (name, value) in fixed {
                if let Err(e) = init.set_option(name, value) {
                    option_error = Some(Error::Option {
                        name: name.to_owned(),
                        reason: Reason::from_libmpv(e),
                    });
                    break;
                }
            }
            if option_error.is_none() {
                // `sub-border-style` / `sub-outline-size` (mpv 0.39) and
                // `secondary-sub-pos` (mpv 0.38) are absent on Ubuntu 24.04's
                // libmpv 0.37. Fall back `sub-outline-size` to its old name
                // `sub-border-size` and skip other unknown subtitle options.
                for &(name, value) in SUBTITLE_STYLE {
                    match init.set_option(name, value) {
                        Ok(()) => {}
                        Err(libmpv2::Error::Raw(sys::mpv_error_MPV_ERROR_OPTION_NOT_FOUND)) => {
                            if name == "sub-outline-size" {
                                match init.set_option("sub-border-size", value) {
                                    Ok(()) => {
                                        tracing::debug!(
                                            "libmpv lacks sub-outline-size; applied sub-border-size"
                                        );
                                    }
                                    Err(e) => {
                                        option_error = Some(Error::Option {
                                            name: "sub-border-size".to_owned(),
                                            reason: Reason::from_libmpv(e),
                                        });
                                        break;
                                    }
                                }
                            } else {
                                tracing::debug!(
                                    option = %name,
                                    "skipping unsupported libmpv subtitle option"
                                );
                            }
                        }
                        Err(e) => {
                            option_error = Some(Error::Option {
                                name: name.to_owned(),
                                reason: Reason::from_libmpv(e),
                            });
                            break;
                        }
                    }
                }
            }
            if option_error.is_none() {
                for (name, value) in &opts.extra {
                    if let Err(e) = init.set_option(name, value.as_str()) {
                        option_error = Some(Error::Option {
                            name: name.clone(),
                            reason: Reason::from_libmpv(e),
                        });
                        break;
                    }
                }
            }
            if option_error.is_none() {
                for (name, value) in &opts.optional_extra {
                    match init.set_option(name, value.as_str()) {
                        Ok(()) => {}
                        Err(libmpv2::Error::Raw(sys::mpv_error_MPV_ERROR_OPTION_NOT_FOUND)) => {
                            tracing::debug!(option = %name, "skipping unsupported libmpv option");
                        }
                        Err(e) => {
                            option_error = Some(Error::Option {
                                name: name.clone(),
                                reason: Reason::from_libmpv(e),
                            });
                            break;
                        }
                    }
                }
            }
            Ok(())
        });
        let mpv = match (init, option_error) {
            // Dropping `mpv` (if initialized) destroys the handle.
            (_, Some(err)) => return Err(err),
            (Ok(mpv), None) => mpv,
            (Err(e), None) => return Err(error::from_init(e)),
        };

        // SAFETY: `mpv.ctx` is a valid, initialized handle.
        unsafe { log::spawn_forwarder(mpv.ctx) };

        tracing::debug!(hwdec = %opts.hwdec, "mpv initialized");
        Ok(Arc::new(Self {
            mpv,
            created: std::time::Instant::now(),
        }))
    }

    /// Starts playing `uri` (local path or URL), replacing the current file.
    pub fn load(&self, uri: &str) -> Result<()> {
        self.command("loadfile", &[uri])
    }

    /// Loads a (possibly separate audio+video) stream via EDL.
    ///
    /// Sets `user-agent` and `referrer` as string properties (not
    /// `http-header-fields`, which splits a browser UA on commas). Cookie is
    /// never passed to mpv.
    ///
    /// Returns the `playlist_entry_id` from `loadfile` so the caller can match
    /// the corresponding [`PlayerEvent::FileLoaded`] and [`PlayerEvent::EndFile`].
    pub fn load_stream(&self, s: &StreamSource) -> Result<i64> {
        self.set_str("user-agent", &s.user_agent)?;
        self.set_str("referrer", &s.referrer)?;
        let url = stream::stream_url(s);
        let opts = stream::per_file_options(s);
        self.loadfile_entry_id(&url, &opts)
    }

    /// Loads a complete sequential muxed-media timeline, replacing the file.
    ///
    /// A single segment is loaded directly, with no auxiliary audio. Multiple
    /// segments use one sequential EDL (never parallel `!new_stream` entries).
    /// Duration, global start and string inputs are validated before mutating
    /// mpv. UA/referrer are independent string properties, like [`Self::load_stream`].
    ///
    /// Returns the same `playlist_entry_id` used by [`PlayerEvent::FileLoaded`]
    /// and [`PlayerEvent::EndFile`].
    /// URL/option values are never included in errors. A successful command
    /// still needs [`PlayerEvent::FileLoaded`]; it does not prove a file opened.
    pub fn load_media(&self, s: &MediaSource) -> Result<i64> {
        let (url, opts) = s.prepare()?;
        self.set_str("user-agent", &s.user_agent)?;
        self.set_str("referrer", &s.referrer)?;
        self.loadfile_entry_id(&url, &opts)
    }

    /// Playback events are delivered on the `mpv-events` thread. The callback
    /// must only post work; it must not call mpv.
    /// Each subscription associates loads independently. `FileLoaded` owns its
    /// source entry ID, or `None` when association was lost, even if consumed late.
    pub fn subscribe_events(&self, f: impl Fn(PlayerEvent) + Send + 'static) -> Result<()> {
        // SAFETY: `mpv.ctx` is a valid, initialized handle.
        unsafe { stream::spawn_event_thread(self.mpv.ctx, false, f) }
    }

    /// Like `subscribe_events`, including changes to desktop playback properties.
    pub fn subscribe_playback(&self, f: impl Fn(PlayerEvent) + Send + 'static) -> Result<()> {
        // SAFETY: `mpv.ctx` is a valid, initialized handle.
        unsafe { stream::spawn_event_thread(self.mpv.ctx, true, f) }
    }

    pub(crate) fn set_hwdec(&self, value: &str) -> Result<()> {
        self.set_str("hwdec", value)
    }

    fn set_str(&self, name: &str, value: &str) -> Result<()> {
        self.mpv
            .set_property(name, value)
            .map_err(|e| Error::Property {
                name: name.to_owned(),
                reason: Reason::from_libmpv(e),
            })
    }

    /// Pauses or resumes playback.
    pub fn set_pause(&self, paused: bool) -> Result<()> {
        self.mpv
            .set_property("pause", paused)
            .map_err(|e| Error::Property {
                name: "pause".to_owned(),
                reason: Reason::from_libmpv(e),
            })
    }

    /// Sets mpv `video-aspect-override`, translating `"no"` to `"-1"` on
    /// `libmpv < 0.38` (client API < 2.3) where `"no"` disabled aspect-ratio
    /// handling (`0`) instead of clearing the override.
    pub fn set_video_aspect_override(&self, value: &str) -> Result<()> {
        // SAFETY: pure version query; requires no handle.
        let api_version = unsafe { sys::mpv_client_api_version() };
        self.set_str(
            "video-aspect-override",
            aspect_override_arg(api_version, value),
        )
    }

    /// `seek <secs> relative|absolute|absolute+keyframes`. Absolute targets are
    /// clamped by the caller.
    ///
    /// Flags are mpv defaults: relative seeks land on keyframes, absolute seeks
    /// are exact (`hr-seek=default`), and `AbsoluteKeyframes` forces fast
    /// keyframe landing (`absolute+keyframes`). No `exact` flag is passed.
    pub fn seek(&self, secs: f64, mode: SeekMode) -> Result<()> {
        let flag = match mode {
            SeekMode::Relative => "relative",
            SeekMode::Absolute => "absolute",
            SeekMode::AbsoluteKeyframes => "absolute+keyframes",
        };
        // Display for f64 always uses `.` as the decimal mark (not the locale).
        let target = secs.to_string();
        self.command("seek", &[&target, flag])
    }

    /// Sets mpv `volume` (0–100). The caller clamps the value.
    pub fn set_volume(&self, percent: f64) -> Result<()> {
        self.mpv
            .set_property("volume", percent)
            .map_err(|e| Error::Property {
                name: "volume".to_owned(),
                reason: Reason::from_libmpv(e),
            })
    }

    /// Sets mpv `mute`.
    pub fn set_mute(&self, mute: bool) -> Result<()> {
        self.mpv
            .set_property("mute", mute)
            .map_err(|e| Error::Property {
                name: "mute".to_owned(),
                reason: Reason::from_libmpv(e),
            })
    }

    /// Reads a property, e.g. `get::<String>("hwdec-current")`.
    pub fn get<T: GetData>(&self, prop: &str) -> Result<T> {
        self.mpv.get_property(prop).map_err(|e| Error::Property {
            name: prop.to_owned(),
            reason: Reason::from_libmpv(e),
        })
    }

    /// Writes a property. Values are never included in the error.
    pub fn set<T: SetData>(&self, name: &str, value: T) -> Result<()> {
        self.mpv
            .set_property(name, value)
            .map_err(|e| Error::Property {
                name: name.to_owned(),
                reason: Reason::from_libmpv(e),
            })
    }

    /// Runs an mpv command. Arguments are never included in errors.
    pub fn command(&self, name: &str, args: &[&str]) -> Result<()> {
        self.mpv.command(name, args).map_err(|e| Error::Command {
            name: name.to_owned(),
            reason: Reason::from_libmpv(e),
        })
    }

    fn loadfile_entry_id(&self, url: &str, opts: &str) -> Result<i64> {
        // SAFETY: pure version query; requires no handle.
        let api_version = unsafe { sys::mpv_client_api_version() };
        let args = loadfile_args(api_version, url, opts);
        let mut cstrs = Vec::with_capacity(args.len());
        for s in args {
            cstrs.push(CString::new(s).map_err(|_| Error::Command {
                name: "loadfile".into(),
                reason: Reason::InteriorNul,
            })?);
        }
        let mut ptrs: Vec<_> = cstrs.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let mut result = sys::mpv_node {
            format: sys::mpv_format_MPV_FORMAT_NONE,
            u: sys::mpv_node__bindgen_ty_1 { int64: 0 },
        };
        // SAFETY: `ctx` is a valid handle; `ptrs` is NULL-terminated and the
        // CStrings live for the duration of the call.
        let err =
            unsafe { sys::mpv_command_ret(self.mpv.ctx.as_ptr(), ptrs.as_mut_ptr(), &mut result) };
        if err < 0 {
            return Err(Error::Command {
                name: "loadfile".into(),
                reason: Reason::Mpv(MpvCode(err)),
            });
        }
        let node = stream::NodeGuard(result);
        stream::playlist_entry_id(&node.0).ok_or(Error::Command {
            name: "loadfile".into(),
            reason: Reason::Mpv(MpvCode(sys::mpv_error_MPV_ERROR_GENERIC)),
        })
    }

    pub(crate) fn raw_handle(&self) -> *mut libmpv2_sys::mpv_handle {
        self.mpv.ctx.as_ptr()
    }
}

/// Builds `loadfile` arguments compatible with both `libmpv >= 0.38`
/// (`insert-at` index parameter) and `libmpv 0.37` (4-argument form).
fn loadfile_args<'a>(api_version: u64, url: &'a str, opts: &'a str) -> Vec<&'a str> {
    if api_version >= MPV_API_LOADFILE_INSERT_AT {
        vec!["loadfile", url, "replace", "-1", opts]
    } else {
        vec!["loadfile", url, "replace", opts]
    }
}

/// Translates `video-aspect-override` for `libmpv 0.37` (client API < 2.3),
/// where `"no"` mapped to `0` (disable aspect ratio handling) instead of `-2`
/// (unset / use `--video-aspect-method`), while `"-1"` cleared the override.
fn aspect_override_arg(api_version: u64, value: &str) -> &str {
    if value == "no" && api_version < MPV_API_LOADFILE_INSERT_AT {
        "-1"
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loadfile_args_matches_libmpv_api_version() {
        let old = (2 << 16) | 2;
        assert_eq!(
            loadfile_args(old, "https://example.test/v", "force-media-title=t"),
            vec![
                "loadfile",
                "https://example.test/v",
                "replace",
                "force-media-title=t"
            ]
        );
        assert_eq!(
            loadfile_args(
                MPV_API_LOADFILE_INSERT_AT,
                "https://example.test/v",
                "force-media-title=t"
            ),
            vec![
                "loadfile",
                "https://example.test/v",
                "replace",
                "-1",
                "force-media-title=t"
            ]
        );
    }

    #[test]
    fn optional_extra_ignores_unknown_option_while_extra_rejects_it() {
        let ok = Player::new(&PlayerOptions {
            hwdec: "no".into(),
            extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
            optional_extra: vec![("bilinux-nonexistent-opt".into(), "no".into())],
        });
        assert!(ok.is_ok(), "unknown optional_extra must be ignored");

        let err = Player::new(&PlayerOptions {
            hwdec: "no".into(),
            extra: vec![
                ("vo".into(), "null".into()),
                ("ao".into(), "null".into()),
                ("bilinux-nonexistent-opt".into(), "no".into()),
            ],
            optional_extra: Vec::new(),
        });
        assert!(err.is_err(), "unknown required extra must fail");
    }

    #[test]
    fn subtitle_band_follows_the_style() {
        // 2 × 34 × 1.25 + 2 × 4 + 28 = 121 px of 720.
        let f = subtitle_band_fraction();
        assert!((f - 121.0 / 720.0).abs() < 1e-9, "{f}");
    }

    #[test]
    fn reads_mpv_version() {
        let player = Player::new(&PlayerOptions::default()).expect("create player");
        let version: String = player.get("mpv-version").expect("read mpv-version");
        assert!(
            version.starts_with("mpv "),
            "unexpected version {version:?}"
        );
    }

    #[test]
    fn aspect_override_arg_matches_libmpv_api_version() {
        let old = (2 << 16) | 2;
        assert_eq!(aspect_override_arg(old, "no"), "-1");
        assert_eq!(aspect_override_arg(old, "16:9"), "16:9");
        assert_eq!(aspect_override_arg(old, "4:3"), "4:3");
        let new = (2 << 16) | 3;
        assert_eq!(aspect_override_arg(new, "no"), "no");
        assert_eq!(aspect_override_arg(new, "16:9"), "16:9");
    }

    #[test]
    fn hwdec_option_reads_back() {
        for hwdec in ["nvdec", "vaapi", "no"] {
            let opts = PlayerOptions {
                hwdec: hwdec.to_owned(),
                ..Default::default()
            };
            let player = Player::new(&opts).expect("create player");
            let got: String = player.get("hwdec").expect("read hwdec");
            assert_eq!(got, hwdec);
        }
    }

    #[test]
    fn fixed_options_are_applied() {
        let player = Player::new(&PlayerOptions::default()).expect("create player");
        let vo: String = player.get("vo").expect("read vo");
        assert_eq!(vo, "libmpv");
        let sync: String = player.get("video-sync").expect("read video-sync");
        assert_eq!(sync, "audio");
        let audio_buf: f64 = player.get("audio-buffer").expect("read audio-buffer");
        assert!((audio_buf - 0.08).abs() < 1e-6);
        let autosync: i64 = player.get("autosync").expect("read autosync");
        assert_eq!(autosync, 60);
        let keep_open: String = player.get("keep-open").expect("read keep-open");
        assert_eq!(keep_open, "yes");
        let ytdl: String = player.get("ytdl").expect("read ytdl");
        assert_eq!(ytdl, "no");
        let timeout: i64 = player.get("network-timeout").expect("read network-timeout");
        assert_eq!(timeout, 15);
        let font_size: f64 = player.get("sub-font-size").expect("read sub-font-size");
        assert_eq!(font_size, 34.0);
        let margin_y: i64 = player.get("sub-margin-y").expect("read sub-margin-y");
        assert_eq!(margin_y, 28);
        let shadow_offset: f64 = player
            .get("sub-shadow-offset")
            .expect("read sub-shadow-offset");
        assert_eq!(shadow_offset, 4.0);
        let outline: f64 = match player.get::<f64>("sub-outline-size") {
            Ok(v) => v,
            Err(Error::Property {
                reason: Reason::Mpv(MpvCode(code)),
                ..
            }) if code == sys::mpv_error_MPV_ERROR_PROPERTY_NOT_FOUND => player
                .get("sub-border-size")
                .expect("read fallback sub-border-size"),
            Err(e) => panic!("unexpected error reading sub-outline-size: {e}"),
        };
        assert_eq!(outline, 0.0);
        match player.get::<String>("sub-border-style") {
            Ok(border) => assert_eq!(border, "background-box"),
            Err(Error::Property {
                reason: Reason::Mpv(MpvCode(code)),
                ..
            }) if code == sys::mpv_error_MPV_ERROR_PROPERTY_NOT_FOUND => {}
            Err(e) => panic!("unexpected error reading sub-border-style: {e}"),
        }
        match player.get::<f64>("secondary-sub-pos") {
            Ok(pos) => assert_eq!(pos, 100.0),
            Err(Error::Property {
                reason: Reason::Mpv(MpvCode(code)),
                ..
            }) if code == sys::mpv_error_MPV_ERROR_PROPERTY_NOT_FOUND => {}
            Err(e) => panic!("unexpected error reading secondary-sub-pos: {e}"),
        }
    }

    #[test]
    fn load_stream_reports_end_file_on_unreachable_url() {
        use std::sync::mpsc;
        use std::time::Duration;
        let player = Player::new(&PlayerOptions {
            hwdec: "no".into(),
            extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
            ..Default::default()
        })
        .expect("create player");
        let (tx, rx) = mpsc::channel();
        player
            .subscribe_events(move |ev| {
                // The receiver stays alive until the assertion below.
                let _ = tx.send(ev);
            })
            .expect("subscribe");
        let id = player
            .load_stream(&StreamSource {
                video_url: "/no-such-bilinux-test-file.mkv".into(),
                audio_url: None,
                title: "t".into(),
                start: None,
                user_agent: "bilinux-test".into(),
                referrer: "https://www.bilibili.com/".into(),
                extra_opts: None,
            })
            .expect("load_stream");
        let ev = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("expected an end-file event");
        match ev {
            PlayerEvent::EndFile {
                reason: EndReason::Error | EndReason::Other,
                playlist_entry_id,
            } => assert_eq!(playlist_entry_id, id),
            other => panic!("unexpected event {other:?}"),
        }
    }

    /// Run local audio-only checks in a bounded worker, including Player drop:
    /// a leaked weak event client must fail instead of hanging the test suite.
    fn native_pcm_check(check: impl FnOnce(Arc<Player>, StreamSource) + Send + 'static) {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };
        use std::time::Duration;
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let (done, finished) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let path = std::env::temp_dir().join(format!(
                "bilinux-p7-player-{}-{serial}.wav",
                std::process::id()
            ));
            // One second of silent, 8 kHz mono s16 PCM; no video/GPU/network.
            let mut bytes = Vec::new();
            bytes.extend(b"RIFF");
            bytes.extend(16036u32.to_le_bytes());
            bytes.extend(b"WAVEfmt ");
            bytes.extend(16u32.to_le_bytes());
            bytes.extend(1u16.to_le_bytes());
            bytes.extend(1u16.to_le_bytes());
            bytes.extend(8000u32.to_le_bytes());
            bytes.extend(16000u32.to_le_bytes());
            bytes.extend(2u16.to_le_bytes());
            bytes.extend(16u16.to_le_bytes());
            bytes.extend(b"data");
            bytes.extend(16000u32.to_le_bytes());
            bytes.resize(16044, 0);
            std::fs::write(&path, bytes).expect("local PCM");
            let source = StreamSource {
                video_url: path.to_str().expect("local path").into(),
                audio_url: None,
                title: "local PCM identity".into(),
                start: None,
                user_agent: "fixture".into(),
                referrer: String::new(),
                extra_opts: None,
            };
            let player = Player::new(&PlayerOptions {
                hwdec: "no".into(),
                extra: vec![
                    ("vo".into(), "null".into()),
                    ("ao".into(), "null".into()),
                    ("config".into(), "no".into()),
                    ("load-scripts".into(), "no".into()),
                    ("video".into(), "no".into()),
                    ("audio-display".into(), "no".into()),
                    ("pause".into(), "yes".into()),
                ],
                ..Default::default()
            })
            .expect("local headless player");
            check(player, source);
            std::fs::remove_file(path).expect("remove PCM");
            done.send(()).expect("bounded check receiver");
        });
        finished
            .recv_timeout(Duration::from_secs(15))
            .expect("native lifecycle and shutdown bounded");
        worker.join().expect("native PCM check");
    }

    fn native_loaded(
        rx: &std::sync::mpsc::Receiver<PlayerEvent>,
        expected: i64,
        stopped: Option<i64>,
    ) -> PlayerEvent {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_stop = false;
        loop {
            match rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("native loaded event")
            {
                ev @ PlayerEvent::FileLoaded { playlist_entry_id } => {
                    assert_eq!(
                        playlist_entry_id,
                        Some(expected),
                        "normal native owner is known"
                    );
                    assert_eq!(
                        saw_stop,
                        stopped.is_some(),
                        "replacement END precedes new load"
                    );
                    return ev;
                }
                PlayerEvent::EndFile {
                    reason,
                    playlist_entry_id,
                } => {
                    assert_eq!(reason, EndReason::Stop);
                    assert_eq!(Some(playlist_entry_id), stopped);
                    saw_stop = true;
                }
                _ => {}
            }
        }
    }

    #[test]
    fn native_pcm_loaded_ids_are_owned_match_load_returns_and_reach_each_weak_client() {
        native_pcm_check(|player, source| {
            let (a_tx, a_rx) = std::sync::mpsc::channel();
            let (b_tx, b_rx) = std::sync::mpsc::channel();
            player
                .subscribe_events(move |ev| {
                    // The receiver stays alive through both native loads.
                    let _ = a_tx.send(ev);
                })
                .expect("first weak client");
            player
                .subscribe_events(move |ev| {
                    // The receiver stays alive through both native loads.
                    let _ = b_tx.send(ev);
                })
                .expect("second weak client");
            let first = player.load_stream(&source).expect("first command");
            let old = native_loaded(&a_rx, first, None);
            assert_eq!(native_loaded(&b_rx, first, None), old);
            let second = player.load_stream(&source).expect("replacement command");
            assert_ne!(first, second);
            let new = native_loaded(&a_rx, second, Some(first));
            assert_eq!(native_loaded(&b_rx, second, Some(first)), new);
            assert_eq!(
                old,
                PlayerEvent::FileLoaded {
                    playlist_entry_id: Some(first)
                }
            );
            assert_ne!(
                old, new,
                "delayed application value cannot become the newer entry"
            );
            assert!(player.get::<bool>("pause").expect("pause preserved"));
            player.command("stop", &[]).expect("stop");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                if let PlayerEvent::EndFile {
                    reason,
                    playlist_entry_id,
                } = a_rx
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    .expect("current native stop")
                {
                    assert_eq!((reason, playlist_entry_id), (EndReason::Stop, second));
                    break;
                }
            }
            drop(player);
        });
    }

    #[test]
    fn native_pcm_callback_panics_do_not_break_association_or_weak_shutdown_cleanup() {
        native_pcm_check(|player, source| {
            struct Released(std::sync::mpsc::Sender<()>);
            impl Drop for Released {
                fn drop(&mut self) {
                    // The receiver lives until shutdown; best effort if the test failed.
                    let _ = self.0.send(());
                }
            }
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let released = Released(release_tx);
            let (tx, rx) = std::sync::mpsc::channel();
            player
                .subscribe_events(move |ev| {
                    // Capture the Drop guard itself, not just its sender.
                    let _keep_alive = &released;
                    // The receiver remains until both loads have been delivered.
                    let _ = tx.send(ev);
                    if matches!(ev, PlayerEvent::FileLoaded { .. }) {
                        panic!("intentional untrusted event callback panic");
                    }
                })
                .expect("panic-isolated weak subscription");
            let first = player.load_stream(&source).expect("first command");
            native_loaded(&rx, first, None);
            let second = player.load_stream(&source).expect("second command");
            native_loaded(&rx, second, Some(first));
            drop(player);
            release_rx
                .recv_timeout(std::time::Duration::from_secs(3))
                .expect("event callback released on weak shutdown");
        });
    }

    #[test]
    fn load_media_reports_one_entry_error_for_direct_or_sequential_missing_files() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        for count in [1, 3] {
            let player = Player::new(&PlayerOptions {
                hwdec: "no".into(),
                extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
                ..Default::default()
            })
            .expect("create player");
            let (tx, rx) = mpsc::channel();
            player
                .subscribe_events(move |ev| {
                    // The receiver remains alive until the assertions below.
                    let _ = tx.send(ev);
                })
                .expect("subscribe");
            let s = MediaSource {
                segments: (0..count)
                    .map(|i| {
                        MediaSegment::new(format!("/no-such-bilinux-media-test-{i}.mp4"), 1.0)
                            .expect("valid segment input")
                    })
                    .collect(),
                title: "test,media".into(),
                start: Some(0.5),
                user_agent: "bilinux-test,ua".into(),
                referrer: "https://referrer.invalid/".into(),
                extra_opts: None,
            };
            let id = player.load_media(&s).expect("load command accepted");
            assert_eq!(
                player.get::<i64>("playlist-count").expect("playlist count"),
                1
            );
            assert_eq!(
                player.get::<String>("user-agent").expect("user-agent"),
                s.user_agent
            );
            assert_eq!(
                player.get::<String>("referrer").expect("referrer"),
                s.referrer
            );
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("expected end-file error")
                {
                    PlayerEvent::EndFile {
                        reason,
                        playlist_entry_id,
                    } => {
                        assert_eq!(reason, EndReason::Error);
                        assert_eq!(playlist_entry_id, id);
                        break;
                    }
                    PlayerEvent::FileLoaded { .. } => {
                        panic!("missing media must not appear loaded")
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn invalid_media_does_not_mutate_headers_or_issue_loadfile() {
        let player = Player::new(&PlayerOptions {
            hwdec: "no".into(),
            extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
            ..Default::default()
        })
        .expect("create player");
        player.set("user-agent", "original,ua").expect("set UA");
        player
            .set("referrer", "https://original.invalid/")
            .expect("set referrer");
        let mut s = MediaSource {
            segments: vec![
                MediaSegment::new("/no-such-bilinux-media-test.mp4", 2.5).expect("valid segment"),
            ],
            title: "t".into(),
            start: Some(2.5),
            user_agent: "replacement,ua".into(),
            referrer: "https://replacement.invalid/".into(),
            extra_opts: None,
        };
        for case in ["start", "title", "referrer", "empty"] {
            match case {
                "start" => {}
                "title" => {
                    s.start = Some(0.0);
                    s.title = "bad\0title".into();
                }
                "referrer" => {
                    s.title = "t".into();
                    s.referrer = "https://replacement.invalid/\0private".into();
                }
                "empty" => {
                    s.referrer = "https://replacement.invalid/".into();
                    s.segments.clear();
                }
                _ => unreachable!(),
            }
            assert!(matches!(
                player.load_media(&s),
                Err(Error::MediaInput { .. })
            ));
            assert_eq!(
                player.get::<String>("user-agent").expect("UA unchanged"),
                "original,ua",
                "{case}"
            );
            assert_eq!(
                player
                    .get::<String>("referrer")
                    .expect("referrer unchanged"),
                "https://original.invalid/",
                "{case}"
            );
            assert_eq!(
                player.get::<i64>("playlist-count").expect("no loadfile"),
                0,
                "{case}"
            );
        }
    }

    #[test]
    fn bad_option_names_the_option() {
        let opts = PlayerOptions {
            extra: vec![("no-such-option".to_owned(), "1".to_owned())],
            ..Default::default()
        };
        match Player::new(&opts) {
            Err(Error::Option { name, .. }) => assert_eq!(name, "no-such-option"),
            Err(other) => panic!("unexpected error {other}"),
            Ok(_) => panic!("unknown option was accepted"),
        }
    }

    #[test]
    fn bad_property_names_the_property() {
        let player = Player::new(&PlayerOptions::default()).expect("create player");
        let err = player
            .get::<String>("no-such-property")
            .expect_err("must fail");
        assert!(err.to_string().contains("no-such-property"), "{err}");
    }

    #[test]
    fn native_pcm_seek_absolute_keyframes_moves_time_pos() {
        native_pcm_check(|player, source| {
            let (tx, rx) = std::sync::mpsc::channel();
            player
                .subscribe_events(move |ev| {
                    let _ = tx.send(ev);
                })
                .expect("subscribe");
            let id = player.load_stream(&source).expect("load");
            native_loaded(&rx, id, None);

            player
                .seek(0.6, SeekMode::AbsoluteKeyframes)
                .expect("seek absolute+keyframes");
            let pos = wait_time_pos(&player, std::time::Duration::from_secs(3), |p| {
                (0.3..=0.95).contains(&p)
            });
            assert!(
                (0.3..=0.95).contains(&pos),
                "absolute+keyframes seek landed at {pos}"
            );

            player
                .seek(0.0, SeekMode::Absolute)
                .expect("seek absolute back to 0");
            let back = wait_time_pos(&player, std::time::Duration::from_secs(3), |p| {
                (0.0..=0.15).contains(&p)
            });
            assert!((0.0..=0.15).contains(&back), "absolute seek back to {back}");
            drop(player);
        });
    }

    #[test]
    fn player_seek_moves_time_pos() {
        use std::path::Path;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let Some(sample) = std::env::var_os("BILINUX_SAMPLE") else {
            eprintln!("skip: BILINUX_SAMPLE is unset");
            return;
        };
        if !Path::new(&sample).is_file() {
            eprintln!("skip: BILINUX_SAMPLE file is missing");
            return;
        }

        let player = Player::new(&PlayerOptions {
            hwdec: "no".into(),
            extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
            ..Default::default()
        })
        .expect("create player");
        player.set_pause(true).expect("pause before load");

        let (tx, rx) = mpsc::channel();
        player
            .subscribe_events(move |ev| {
                // The receiver stays alive until FileLoaded is observed below.
                let _ = tx.send(ev);
            })
            .expect("subscribe");

        let uri = sample.to_string_lossy();
        player.load(&uri).expect("load sample");

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(PlayerEvent::FileLoaded {
                    playlist_entry_id: Some(_),
                }) => break,
                Ok(_) => {}
                Err(e) => panic!("waiting for FileLoaded: {e}"),
            }
        }

        player
            .seek(30.0, SeekMode::Absolute)
            .expect("seek absolute");
        let pos = wait_time_pos(&player, Duration::from_secs(5), |p| {
            (29.0..=31.0).contains(&p)
        });
        assert!((29.0..=31.0).contains(&pos), "absolute seek time-pos {pos}");

        player
            .seek(-5.0, SeekMode::Relative)
            .expect("seek relative");
        let after = wait_time_pos(&player, Duration::from_secs(5), |p| {
            (3.0..=7.0).contains(&(pos - p))
        });
        let delta = pos - after;
        assert!(
            (3.0..=7.0).contains(&delta),
            "relative seek moved {delta}s (from {pos} to {after})"
        );
    }

    fn wait_time_pos(
        player: &Player,
        timeout: std::time::Duration,
        ok: impl Fn(f64) -> bool,
    ) -> f64 {
        let deadline = std::time::Instant::now() + timeout;
        let mut last = f64::NAN;
        while std::time::Instant::now() < deadline {
            if let Ok(pos) = player.get::<f64>("time-pos") {
                last = pos;
                if ok(pos) {
                    return pos;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        last
    }

    /// With a subscriber enabled the log thread is spawned; dropping the
    /// player must still terminate (the weak log client gets SHUTDOWN).
    #[test]
    fn drop_with_log_forwarding_terminates() {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_test_writer()
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let player = Player::new(&PlayerOptions::default()).expect("create player");
            let _: String = player.get("mpv-version").expect("read mpv-version");
            drop(player);
        });
    }
}
