//! bilinux binary entry point.
//!
//! Usage:
//! - `bilinux` — home window (feed grid; QR login via the header)
//! - `bilinux --version` — print the version and exit (no GTK / mpv init)
//! - `bilinux --api-selftest [--force-cookie-refresh]` — headless API checks
//! - `bilinux --vod-selftest <BV>` — headless VOD checks
//! - `bilinux [--hwdec <v>] [--video-path surface|offload|glarea] [--loop] [--qn n] [--codec av1|hevc|avc] [--page n] [--dm-file <json>] <file-or-url-or-BV>`
//! - `bilinux [--hwdec <v>] [--video-path …] <live.bilibili.com/ROOM | live:ROOM>` — live room
//! - `bilinux --dm-selftest <BV>` — headless danmaku fetch + `sub-add`
//! - `bilinux --sub-selftest [--page n] <BV>` — headless subtitle list, body
//!   and secondary-track checks on the stored session (`BILINUX_SUB_SHOT=1`
//!   also writes a screenshot)
//! - `bilinux --leak-selftest [--iters n] <BV>` — headless player release checks
//! - `bilinux --live-mpv <live room> -- <mpv args…>` — measurement only: mpv on
//!   the stream the live page would play
//!
//! Only initialization lives here: argument parsing, tracing, and either the
//! home shell window, a selftest, or the mpv playback window.

mod app_coordinator;
mod app_icon;
mod app_window;
mod appearance;
mod article_interact;
mod article_render;
mod chapters_menu;
mod config;
mod confirm_dialog;
mod controls;
mod cover_cache;
mod danmaku_block_page;
mod danmaku_clock;
mod danmaku_feed;
mod danmaku_filter;
mod danmaku_layer;
mod danmaku_menu;
mod danmaku_panel;
mod danmaku_send;
mod danmaku_settings;
mod dm_emote_bank;
mod dm_selftest;
mod dyn_alert;
mod dyn_interact;
mod fav_dialogs;
mod feed_dislike;
mod feed_model;
mod follow_button;
mod follow_dialogs;
mod gif_decode;
mod guest_mode;
mod icons;
mod interact;
mod interact_dialogs;
mod layout_build;
#[allow(dead_code)] // editor still consumes unused layout APIs
mod layout_config;
mod layout_fit;
mod leak_selftest;
mod link_open;
mod live;
mod live_danmaku;
mod live_driver;
mod live_mpv;
mod live_sc;
mod masonry;
mod mpris;
mod msg_alert;
mod msg_model;
mod next_frame;
mod open_timing;
mod osd;
mod osd_more;
mod pages;
mod panels;
mod pgc_follow;
mod play_queue;
mod playback_mode;
mod player_tabs;
mod player_window;
mod presentation;
mod quality_menu;
mod reply_actions;
mod reply_model;
mod rich_text;
mod runtime;
mod search_history;
mod seek_chapters;
mod seek_heatmap;
mod seek_preview;
mod selftest;
mod share_link;
mod shortcuts;
mod stats;
mod sub_selftest;
mod subscribe_button;
mod subtitles;
mod tab_open;
mod theme;
mod toasts;
mod update_check;
mod video_layout;
mod vod;
mod vod_selftest;
mod volume_menu;
mod watch_later;
mod watch_progress;
mod whisper_model;
mod widgets;
mod window;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use gtk4::{gio, glib, prelude::*};
use libadwaita as adw;
use player::{Player, PlayerOptions};

use bili_api::{Codec, ParsedInput};

use crate::stats::Stats;
use crate::vod::VodRequest;
use crate::window::VodBind;

const APP_ID: &str = "io.github._12331ms.Bilinux";
const USAGE: &str = "\
usage: bilinux
       bilinux -h | --help
       bilinux --version
       bilinux --api-selftest [--force-cookie-refresh]
       bilinux --vod-selftest [--qn n] [--codec av1|hevc|avc] [--page n] <BV-or-url>
       bilinux --dm-selftest [--qn n] [--codec av1|hevc|avc] [--page n] <BV-or-url>
       bilinux --sub-selftest [--page n] <BV-or-url>
       bilinux --leak-selftest [--iters n] [--qn n] [--codec av1|hevc|avc] [--page n] <BV-or-url>
       bilinux [--hwdec <nvdec,vaapi|nvdec|vaapi|vulkan|auto|no>] [--video-path <surface|offload|glarea>] [--loop] [--qn n] [--codec av1|hevc|avc] [--page n] [--dm-file <json>] <file-or-url-or-BV>
       bilinux [--hwdec <nvdec,vaapi|nvdec|vaapi|vulkan|auto|no>] [--video-path <surface|offload|glarea>] <https://live.bilibili.com/ROOM | live:ROOM>
       bilinux --live-mpv <https://live.bilibili.com/ROOM | live:ROOM> -- [mpv args…]

--dm-file reads dm_fixture.py JSON (time_ms/kind/color/size/text) and runs the
same layout+ASS path as VOD danmaku. For local files (M3 A3); not a product flag.
--live-mpv replaces the process with mpv (from PATH) playing the stream the live
page would select; mpv's stdout and stderr are discarded. For measurements.
It accepts no other bilinux flags (including --qn/--codec/--page/--loop/
--hwdec/--video-path); put mpv options after --. Explicit --log-file is rejected.
User mpv configs/scripts are trusted, not sandboxed; use --no-config for a baseline.";

/// How video reaches the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPath {
    /// Default: path 2's render thread, frames attached to the view's own
    /// Wayland subsurface (danmaku to a second one) while no GTK content
    /// covers the video, GtkGraphicsOffload otherwise
    /// (`crate::presentation`). Falls back to `Offload` when the
    /// compositor lacks what it needs.
    Surface,
    /// Path 2: own render thread → dmabuf → GtkGraphicsOffload.
    Offload,
    /// Path 1: mpv renders into a GtkGLArea on the main thread (kept for A/B).
    GlArea,
}

impl std::str::FromStr for VideoPath {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "surface" => Ok(Self::Surface),
            "offload" => Ok(Self::Offload),
            "glarea" => Ok(Self::GlArea),
            other => bail!("unknown --video-path {other:?} (surface|offload|glarea)"),
        }
    }
}

/// Command line arguments.
#[derive(Debug, Clone)]
pub struct Args {
    pub hwdec: String,
    pub video_path: VideoPath,
    pub looping: bool,
    pub uri: Option<String>,
    pub dm_file: Option<PathBuf>,
}

enum Command {
    Help,
    Version,
    Selftest {
        force_cookie_refresh: bool,
    },
    VodSelftest {
        input: String,
        qn: Option<u32>,
        codec: Option<Codec>,
        page: Option<u32>,
    },
    DmSelftest {
        input: String,
        qn: Option<u32>,
        codec: Option<Codec>,
        page: Option<u32>,
    },
    SubSelftest {
        input: String,
        page: Option<u32>,
    },
    LeakSelftest {
        input: String,
        qn: Option<u32>,
        codec: Option<Codec>,
        page: Option<u32>,
        iters: u32,
    },
    /// `hwdec` / `video_path` apply to player pages pushed from the shell.
    Home {
        hwdec: String,
        video_path: VideoPath,
    },
    Play(Args),
    /// BV / video URL, or a short link (which may lead to a live room).
    Vod {
        args: Args,
        req: VodRequest,
    },
    /// `live.bilibili.com/<room>` or `live:<room>`.
    Live {
        args: Args,
        input: String,
    },
    /// Stand-alone mpv on the stream `Live` would play (measurement only).
    LiveMpv {
        input: String,
        mpv_args: Vec<String>,
    },
}

fn parse_command() -> Result<Command> {
    parse_command_from(std::env::args().skip(1))
}

/// An iterator entry keeps parser tests independent of process-wide argv.
fn parse_command_from(args: impl IntoIterator<Item = String>) -> Result<Command> {
    let args: Vec<_> = args.into_iter().collect();
    if args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "--live-mpv")
    {
        return parse_live_mpv_command(args);
    }
    let mut hwdec = player::DEFAULT_HWDEC.to_owned();
    let mut video_path = VideoPath::Surface;
    let mut looping = false;
    let mut uri = None;
    let mut api_selftest = false;
    let mut vod_selftest = false;
    let mut dm_selftest = false;
    let mut leak_selftest = false;
    let mut sub_selftest = false;
    let mut force_cookie_refresh = false;
    let mut dm_file = None;
    let mut qn = None;
    let mut codec = None;
    let mut page = None;
    let mut iters = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--api-selftest" => api_selftest = true,
            "--vod-selftest" => vod_selftest = true,
            "--dm-selftest" => dm_selftest = true,
            "--leak-selftest" => leak_selftest = true,
            "--sub-selftest" => sub_selftest = true,
            "--force-cookie-refresh" => force_cookie_refresh = true,
            "--iters" => {
                iters = Some(
                    it.next()
                        .context("--iters needs a value")?
                        .parse()
                        .context("--iters")?,
                );
            }
            s if s.starts_with("--iters=") => {
                iters = Some(s["--iters=".len()..].parse().context("--iters=")?);
            }
            "--hwdec" => hwdec = it.next().context("--hwdec needs a value")?,
            s if s.starts_with("--hwdec=") => hwdec = s["--hwdec=".len()..].to_owned(),
            "--video-path" => {
                video_path = it.next().context("--video-path needs a value")?.parse()?;
            }
            s if s.starts_with("--video-path=") => {
                video_path = s["--video-path=".len()..].parse()?;
            }
            "--qn" => {
                qn = Some(
                    it.next()
                        .context("--qn needs a value")?
                        .parse()
                        .context("--qn")?,
                );
            }
            s if s.starts_with("--qn=") => {
                qn = Some(s["--qn=".len()..].parse().context("--qn")?);
            }
            "--codec" => {
                codec = Some(vod::codec_from_flag(
                    &it.next().context("--codec needs a value")?,
                )?);
            }
            s if s.starts_with("--codec=") => {
                codec = Some(vod::codec_from_flag(&s["--codec=".len()..])?);
            }
            "--page" => {
                page = Some(
                    it.next()
                        .context("--page needs a value")?
                        .parse()
                        .context("--page")?,
                );
            }
            s if s.starts_with("--page=") => {
                page = Some(s["--page=".len()..].parse().context("--page")?);
            }
            "--dm-file" => {
                dm_file = Some(PathBuf::from(it.next().context("--dm-file needs a path")?));
            }
            s if s.starts_with("--dm-file=") => {
                dm_file = Some(PathBuf::from(&s["--dm-file=".len()..]));
            }
            "--loop" => looping = true,
            "--version" => return Ok(Command::Version),
            "-h" | "--help" => return Ok(Command::Help),
            s if s.starts_with('-') && s != "-" => bail!("unknown option {s}\n{USAGE}"),
            _ if uri.is_some() => bail!("more than one <file-or-url>\n{USAGE}"),
            _ => uri = Some(arg),
        }
    }
    if force_cookie_refresh && !api_selftest {
        bail!("--force-cookie-refresh requires --api-selftest");
    }
    if [
        api_selftest,
        vod_selftest,
        dm_selftest,
        leak_selftest,
        sub_selftest,
    ]
    .into_iter()
    .filter(|f| *f)
    .count()
        > 1
    {
        bail!(
            "--api-selftest, --vod-selftest, --dm-selftest, --leak-selftest and --sub-selftest are mutually exclusive"
        );
    }
    if iters.is_some() && !leak_selftest {
        bail!("--iters requires --leak-selftest");
    }
    if dm_file.is_some()
        && (api_selftest || vod_selftest || dm_selftest || leak_selftest || sub_selftest)
    {
        bail!("--dm-file cannot be used with selftests");
    }
    if api_selftest {
        if uri.is_some() {
            bail!("--api-selftest does not take a file");
        }
        return Ok(Command::Selftest {
            force_cookie_refresh,
        });
    }
    if vod_selftest {
        let Some(input) = uri else {
            bail!("--vod-selftest needs a BV number or URL");
        };
        return Ok(Command::VodSelftest {
            input,
            qn,
            codec,
            page,
        });
    }
    if dm_selftest {
        let Some(input) = uri else {
            bail!("--dm-selftest needs a BV number or URL");
        };
        return Ok(Command::DmSelftest {
            input,
            qn,
            codec,
            page,
        });
    }
    if sub_selftest {
        let Some(input) = uri else {
            bail!("--sub-selftest needs a BV number or URL");
        };
        return Ok(Command::SubSelftest { input, page });
    }
    if leak_selftest {
        let Some(input) = uri else {
            bail!("--leak-selftest needs a BV number or URL");
        };
        return Ok(Command::LeakSelftest {
            input,
            qn,
            codec,
            page,
            iters: iters.unwrap_or(3),
        });
    }
    if hwdec.is_empty() {
        bail!("--hwdec must not be empty");
    }
    match uri {
        Some(uri) if matches!(bili_api::parse_input(&uri), Some(ParsedInput::Live(_))) => {
            if dm_file.is_some() {
                bail!("--dm-file cannot be used with a live room");
            }
            Ok(Command::Live {
                args: Args {
                    hwdec,
                    video_path,
                    looping: false,
                    uri: None,
                    dm_file: None,
                },
                input: uri,
            })
        }
        Some(uri) if vod::is_bilibili_input(&uri) => Ok(Command::Vod {
            args: Args {
                hwdec,
                video_path,
                looping,
                uri: None,
                dm_file,
            },
            req: VodRequest {
                input: uri,
                qn,
                codec,
                page,
                progress: false,
            },
        }),
        Some(uri) => Ok(Command::Play(Args {
            hwdec,
            video_path,
            looping,
            uri: Some(uri),
            dm_file,
        })),
        None if dm_file.is_some() => bail!("--dm-file needs a <file>\n{USAGE}"),
        None => Ok(Command::Home { hwdec, video_path }),
    }
}

/// Keep the measurement helper separate: no bilinux-only setting may be
/// silently ignored, including one supplied before `--live-mpv`.
fn parse_live_mpv_command(args: Vec<String>) -> Result<Command> {
    let mut input = None;
    let mut seen_flag = false;
    let mut mpv_args = Vec::new();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--live-mpv" if !seen_flag => seen_flag = true,
            "--" => {
                mpv_args.extend(it);
                break;
            }
            "-h" | "--help" => bail!("{USAGE}"),
            s if s.starts_with('-') => bail!(
                "--live-mpv cannot be combined with other bilinux flags; put mpv options after --"
            ),
            _ if input.is_some() => bail!("--live-mpv needs exactly one live room"),
            _ => input = Some(arg),
        }
    }
    let input = input
        .filter(|s| matches!(bili_api::parse_input(s), Some(ParsedInput::Live(_))))
        .context("--live-mpv needs a live room (live:ROOM or live.bilibili.com/ROOM)")?;
    // Reject the direct log-file leak before client/keyring initialization.
    live_mpv::validate_user_args(&mpv_args)?;
    Ok(Command::LiveMpv { input, mpv_args })
}

fn qr_ttl_from_env() -> Duration {
    std::env::var("BILINUX_QR_TTL")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(180))
}

/// mpv options the app adds on top of the fixed ones in `player`.
///
/// libmpv already defaults to `config=no`, `osc=no` and no input bindings.
/// On top of that the embedded player turns off everything that has no use
/// without mpv's own UI: user scripts (`--no-config` keeps them out of the
/// baseline too), the built-in Lua helpers (console, stats overlay, select,
/// commands, positioning, auto-profiles: one Lua state + thread each, all
/// idle) and the ytdl hook (streams come from bili-api as direct URLs). None
/// of these touch the per-frame path, so they only lower startup and memory
/// cost; baseline `mpv --no-config` loads them (plus the OSC) and is
/// therefore, if anything, slightly more expensive.
pub(crate) fn mpv_extra_options(args: &Args) -> Vec<(String, String)> {
    let mut extra: Vec<(String, String)> = [
        ("ytdl", "no"),
        ("load-scripts", "no"),
        ("sub-ass-override", "no"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    if args.looping {
        extra.push(("loop-file".to_owned(), "inf".to_owned()));
    }
    extra
}

/// Optional mpv options supported on newer libmpv versions (skipped cleanly
/// on Ubuntu 24.04's libmpv 0.37 when unknown).
pub(crate) fn mpv_optional_extra_options() -> Vec<(String, String)> {
    [
        ("load-stats-overlay", "no"),
        ("load-console", "no"),
        ("load-select", "no"),
        ("load-commands", "no"),
        ("load-positioning", "no"),
        ("load-auto-profiles", "no"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

/// Dependency targets whose debug/trace output can carry credentials. Capped
/// at `info` whatever `BILINUX_LOG` says: `cookie_store` logs every non-Secure
/// `Set-Cookie` with its value at debug (`bili_jct`, `DedeUserID__ckMd5`,
/// `buvid3`), and reqwest/hyper are bridged in through `tracing-log`.
/// `tungstenite` traces every frame with its payload (the live danmaku auth
/// packet carries the token) and logs the websocket URL at debug.
const CAPPED_TARGETS: &[&str] = &[
    "cookie_store",
    "reqwest",
    "hyper",
    "hyper_util",
    "h2",
    "tungstenite",
    "tokio_tungstenite",
];

fn init_tracing() {
    init_tracing_with("info");
}

/// `default_level` applies when `BILINUX_LOG` is unset or invalid.
fn init_tracing_with(default_level: &str) {
    let mut filter = tracing_subscriber::EnvFilter::try_from_env("BILINUX_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_level));
    for target in CAPPED_TARGETS {
        match format!("{target}=info").parse() {
            Ok(d) => filter = filter.add_directive(d),
            // Static, well-formed directive strings: parsing cannot fail.
            Err(_) => unreachable!("invalid static directive for {target}"),
        }
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(filter)
        .init();
}

fn run() -> Result<glib::ExitCode> {
    match parse_command()? {
        Command::Help => {
            println!("{USAGE}");
            Ok(glib::ExitCode::SUCCESS)
        }
        // Before any GTK / mpv / tracing init (used by headless package checks).
        Command::Version => {
            println!("bilinux {}", env!("CARGO_PKG_VERSION"));
            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Selftest {
            force_cookie_refresh,
        } => {
            init_tracing();
            crate::runtime::handle().block_on(selftest::run(force_cookie_refresh))
        }
        Command::Home { hwdec, video_path } => run_home(hwdec, video_path),
        Command::Play(args) => run_play(args),
        Command::Vod { args, req } => run_vod(args, req),
        Command::Live { args, input } => run_vod(
            args,
            VodRequest {
                input,
                qn: None,
                codec: None,
                page: None,
                progress: false,
            },
        ),
        Command::LiveMpv { input, mpv_args } => {
            // Quiet unless asked: a measurement script owns the terminal.
            init_tracing_with("warn");
            live_mpv::run(input, &mpv_args)
        }
        Command::VodSelftest {
            input,
            qn,
            codec,
            page,
        } => {
            init_tracing();
            vod_selftest::run(input, qn, codec, page)
        }
        Command::DmSelftest {
            input,
            qn,
            codec,
            page,
        } => {
            init_tracing();
            dm_selftest::run(input, qn, codec, page)
        }
        Command::SubSelftest { input, page } => {
            init_tracing();
            sub_selftest::run(input, page)
        }
        Command::LeakSelftest {
            input,
            qn,
            codec,
            page,
            iters,
        } => {
            init_tracing();
            leak_selftest::run(&input, qn, codec, page, iters)
        }
    }
}

/// Shell window: home feed with account, browsing pages, and a process-wide
/// coordinator that opens playback in an independent `PlayerWindow`.
///
/// Each window anchors its own controller lifetime to its top-level
/// `adw::ApplicationWindow::destroy` signal, so closing the main window drops
/// it immediately while a live playback window keeps running.
fn run_home(hwdec: String, video_path: VideoPath) -> Result<glib::ExitCode> {
    init_tracing();
    let qr_ttl = qr_ttl_from_env();
    // Own the application bus name so desktop notification actions reach
    // the running Home session, even when only its player remains open.
    let app = adw::Application::builder().application_id(APP_ID).build();
    let coordinator =
        std::cell::RefCell::new(std::rc::Weak::<app_coordinator::AppCoordinator>::new());
    app.connect_activate(move |app| {
        if let Some(existing) = coordinator.borrow().upgrade() {
            existing.focus_main_window();
            return;
        }
        gtk4::Window::set_default_icon_name(APP_ID);
        if let Some(main) = app_window::AppWindow::present(app, qr_ttl, hwdec.clone(), video_path) {
            coordinator.replace(main.coordinator());
        }
    });
    let code = app.run_with_args(&["bilinux"]);
    drop(app);
    // All windows are gone; let the last watch-progress beat (sent when the
    // player page was torn down) finish, but never hold the exit for long.
    watch_progress::drain_pending(std::time::Duration::from_secs(1));
    subtitles::drain_pending(std::time::Duration::from_millis(500));
    Ok(code)
}

/// CLI video or live room: resolve (short links may lead to either), then
/// open the matching window.
fn run_vod(args: Args, req: VodRequest) -> Result<glib::ExitCode> {
    init_tracing();
    let opened = runtime::handle()
        .block_on(vod::prepare_input(&req, args.dm_file.is_none()))
        .context("prepare")?;
    let prepared = match opened {
        vod::Opened::Vod(prepared) => *prepared,
        vod::Opened::Article(_) => bail!("articles open in the app window, not the player"),
        vod::Opened::Live(session) => {
            if args.dm_file.is_some() {
                bail!("--dm-file cannot be used with a live room");
            }
            // `loop-file=inf` would replay a broken live entry instead of
            // ending it, so reconnect never runs (see `Command::Live`).
            return live_window(
                Args {
                    looping: false,
                    ..args
                },
                *session,
            );
        }
    };
    let args = vod_window_args(args, prepared.content.is_pgc());
    let track = mpris::Track::vod(&prepared);
    let bind = VodBind {
        quality_line: prepared.quality_line,
        session: std::rc::Rc::new(std::cell::RefCell::new(prepared.session)),
        dm_first: prepared.dm_first,
        reporter: None,
    };
    play_window(args, Some((bind, track)))
}

/// P6 PGC always holds EOF, including an explicit CLI --loop request.
fn vod_window_args(args: Args, pgc: bool) -> Args {
    Args {
        looping: args.looping && !pgc,
        ..args
    }
}

fn run_play(args: Args) -> Result<glib::ExitCode> {
    // Before Player::new: it decides on mpv log forwarding from the
    // subscriber's enabled levels.
    init_tracing();
    play_window(args, None)
}

/// Establishes the process locale once while single-threaded at startup,
/// preventing GTK from resetting `LC_NUMERIC` away from `"C"` (libmpv refuses
/// to initialize under a non-C `LC_NUMERIC`).
fn init_process_locale() {
    gtk4::disable_setlocale();
    // SAFETY: called at the very start of `main()` before spawning any threads
    // or initializing GTK/Tokio; string literals are static and NUL-terminated.
    unsafe {
        libc::setlocale(libc::LC_ALL, c"".as_ptr());
        let loc = libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
        if loc.is_null() {
            eprintln!("bilinux: warning: cannot set LC_NUMERIC=C for libmpv");
        }
    }
}

/// Test-only helper for unit tests that create a `Player` without running
/// `main()` (production sets locale once in [`init_process_locale`]).
#[cfg(test)]
pub(crate) fn pin_c_numeric_locale() {
    // SAFETY: test helper; `c"C"` is static and NUL-terminated.
    let loc = unsafe { libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr()) };
    if loc.is_null() {
        tracing::warn!("cannot set LC_NUMERIC=C for libmpv");
    }
}

fn new_player(args: &Args) -> Result<Arc<Player>> {
    Player::new(&PlayerOptions {
        hwdec: args.hwdec.clone(),
        extra: mpv_extra_options(args),
        optional_extra: mpv_optional_extra_options(),
    })
    .context("create mpv player")
}

fn play_window(args: Args, vod: Option<(VodBind, mpris::Track)>) -> Result<glib::ExitCode> {
    let player = new_player(&args)?;
    tracing::info!(
        hwdec = %args.hwdec,
        video_path = ?args.video_path,
        looping = args.looping,
        "starting"
    );

    let stats = Arc::new(Stats::from_env());

    let app = adw::Application::builder()
        .application_id(APP_ID)
        // One process per invocation: measurements must never be handed over
        // to an already running instance.
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    {
        let player = Arc::clone(&player);
        let vod = std::cell::RefCell::new(vod);
        app.connect_activate(move |app| {
            let vod = vod.borrow_mut().take();
            gtk4::Window::set_default_icon_name(APP_ID);
            theme::apply_saved_appearance();
            // Before any page: widgets styled by the tokens sheet must never
            // depend on some other widget having loaded it first.
            icons::install();
            theme::install();
            let win = window::build(app, &player, &args, &stats, vod, true);
            win.present();
        });
    }
    // Our own arguments are parsed above; GApplication must not see them.
    let code = app.run_with_args(&["bilinux"]);
    // The window is gone (its widgets stopped the render thread, which
    // freed mpv's render context). Release the activate closure's reference,
    // then destroy the mpv instance last.
    drop(app);
    let started = std::time::Instant::now();
    let refs = Arc::strong_count(&player);
    drop(player);
    tracing::debug!(
        remaining_refs = refs - 1,
        ms = started.elapsed().as_secs_f64() * 1e3,
        "mpv player released"
    );
    subtitles::drain_pending(std::time::Duration::from_millis(500));
    Ok(code)
}

/// Like [`play_window`], with the live page as content.
fn live_window(args: Args, session: live::LiveSession) -> Result<glib::ExitCode> {
    let player = new_player(&args)?;
    tracing::info!(
        hwdec = %args.hwdec,
        video_path = ?args.video_path,
        room_id = session.room().room_id,
        "starting live"
    );
    let stats = Arc::new(Stats::from_env());
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    {
        let player = Arc::clone(&player);
        let session = std::cell::RefCell::new(Some(session));
        app.connect_activate(move |app| {
            let Some(session) = session.borrow_mut().take() else {
                return;
            };
            gtk4::Window::set_default_icon_name(APP_ID);
            theme::apply_saved_appearance();
            // Before any page: widgets styled by the tokens sheet must never
            // depend on some other widget having loaded it first.
            icons::install();
            theme::install();
            let win = window::build_live(app, &player, &args, &stats, session, true);
            win.present();
            match win.renderer() {
                Some(renderer) => {
                    tracing::info!(gsk_renderer = renderer.type_().name(), "live GSK renderer")
                }
                None => tracing::warn!("live GSK renderer unavailable after present"),
            }
        });
    }
    let code = app.run_with_args(&["bilinux"]);
    // Same order as `play_window`: window gone, then the closure's
    // reference, then the mpv instance last.
    drop(app);
    let started = std::time::Instant::now();
    let refs = Arc::strong_count(&player);
    drop(player);
    tracing::debug!(
        remaining_refs = refs - 1,
        ms = started.elapsed().as_secs_f64() * 1e3,
        "mpv player released"
    );
    Ok(code)
}

fn main() -> ExitCode {
    init_process_locale();
    match run() {
        Ok(code) => ExitCode::from(code.get()),
        Err(e) => {
            eprintln!("bilinux: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command> {
        parse_command_from(args.iter().map(|s| (*s).to_owned()))
    }

    fn error(args: &[&str]) -> String {
        match parse(args) {
            Err(e) => format!("{e:#}"),
            Ok(_) => panic!("expected CLI rejection"),
        }
    }

    #[test]
    fn live_mpv_accepts_live_inputs_and_preserves_mpv_args_after_separator() {
        for room in ["live:23929781", "https://live.bilibili.com/23929781"] {
            let Command::LiveMpv { input, mpv_args } = parse(&[
                "--live-mpv",
                room,
                "--",
                "--hwdec=nvdec",
                "--fs",
                "--",
                "a value with spaces",
                "--live-mpv",
                "--video-path=offload",
            ])
            .unwrap() else {
                panic!("expected LiveMpv");
            };
            assert_eq!(input, room);
            assert_eq!(
                mpv_args,
                [
                    "--hwdec=nvdec",
                    "--fs",
                    "--",
                    "a value with spaces",
                    "--live-mpv",
                    "--video-path=offload",
                ]
            );
            assert!(
                matches!(parse(&["--live-mpv", room]).unwrap(), Command::LiveMpv { mpv_args, .. } if mpv_args.is_empty())
            );
        }
    }

    #[test]
    fn live_mpv_rejects_missing_invalid_and_multiple_inputs_safely() {
        for args in [
            vec!["--live-mpv"],
            vec!["--live-mpv", "--", "live:23929781"],
            vec!["--live-mpv", "23929781"],
            vec!["--live-mpv", "live:0"],
            vec!["--live-mpv", "BV1GJ411x7h7"],
            vec!["--live-mpv", "https://cdn.example.invalid/x?sign=synthetic"],
            vec!["--live-mpv", "live:23929781", "live:1"],
        ] {
            let err = error(&args);
            assert!(err.contains("--live-mpv"));
            assert!(!err.contains("cdn.example.invalid") && !err.contains("sign="));
        }
    }

    #[test]
    fn live_mpv_rejects_bilinux_flags_in_either_order() {
        for option in [
            vec!["--api-selftest"],
            vec!["--vod-selftest"],
            vec!["--dm-selftest"],
            vec!["--leak-selftest"],
            vec!["--force-cookie-refresh"],
            vec!["--iters", "2"],
            vec!["--iters=2"],
            vec!["--dm-file", "fake.json"],
            vec!["--dm-file=fake.json"],
            vec!["--qn", "10000"],
            vec!["--qn=10000"],
            vec!["--codec", "avc"],
            vec!["--codec=avc"],
            vec!["--page", "2"],
            vec!["--page=2"],
            vec!["--loop"],
            vec!["--hwdec", "nvdec"],
            vec!["--hwdec=nvdec"],
            vec!["--video-path", "surface"],
            vec!["--video-path=surface"],
            vec!["--version"],
            vec!["--live-mpv"],
        ] {
            for before in [true, false] {
                let mut args = vec!["--live-mpv", "live:23929781"];
                if before {
                    args.splice(0..0, option.iter().copied());
                } else {
                    args.extend(option.iter().copied());
                }
                assert!(error(&args).contains("cannot be combined"));
            }
        }
    }

    #[test]
    fn live_mpv_rejects_explicit_log_file_before_preparing() {
        for option in [
            "--log-file",
            "--log-file=/tmp/fake.log",
            "-log-file=fake.log",
        ] {
            assert!(error(&["--live-mpv", "live:23929781", "--", option]).contains("--log-file"));
        }
    }

    #[test]
    fn pgc_cli_routes_into_vod_and_holds_eof_without_changing_ordinary_flags() {
        for input in [
            "ss1000",
            "ep3001",
            "https://www.bilibili.com/bangumi/play/ep3001?t=0",
        ] {
            let Command::Vod { args, req } =
                parse(&["--loop", "--qn", "32", input]).expect("PGC route")
            else {
                panic!("PGC must not be a local file")
            };
            assert_eq!(req.input, input);
            assert_eq!(req.qn, Some(32));
            assert!(!req.progress);
            assert!(!vod_window_args(args.clone(), true).looping);
            assert!(vod_window_args(args, false).looping);
        }
    }

    #[test]
    fn normal_cli_routes_and_settings_are_preserved() {
        assert!(
            matches!(parse(&[]).unwrap(), Command::Home { hwdec, video_path: VideoPath::Surface } if hwdec == player::DEFAULT_HWDEC)
        );
        assert!(matches!(parse(&["--help"]).unwrap(), Command::Help));
        assert!(matches!(parse(&["-h"]).unwrap(), Command::Help));
        assert!(matches!(parse(&["--version"]).unwrap(), Command::Version));
        assert!(matches!(
            parse(&["--api-selftest", "--force-cookie-refresh"]).unwrap(),
            Command::Selftest {
                force_cookie_refresh: true
            }
        ));
        let Command::Play(args) = parse(&[
            "--hwdec",
            "no",
            "--video-path=offload",
            "--loop",
            "--dm-file=fake.json",
            "fake.mp4",
        ])
        .unwrap() else {
            panic!("expected Play");
        };
        assert_eq!(args.hwdec, "no");
        assert_eq!(args.video_path, VideoPath::Offload);
        assert!(args.looping);
        assert_eq!(args.dm_file, Some(PathBuf::from("fake.json")));
        assert_eq!(args.uri.as_deref(), Some("fake.mp4"));
        for input in [
            "BV1GJ411x7h7",
            "https://www.bilibili.com/video/BV1GJ411x7h7",
            "https://b23.tv/fake",
        ] {
            assert!(
                matches!(parse(&["--qn=80", "--codec=hevc", "--page=2", input]).unwrap(), Command::Vod { args, req } if args.uri.is_none() && req.qn == Some(80) && req.codec == Some(Codec::Hevc) && req.page == Some(2))
            );
        }
        assert!(
            matches!(parse(&["live:23929781"]).unwrap(), Command::Live { args, input } if args.uri.is_none() && input == "live:23929781")
        );
        assert!(matches!(parse(&["23929781"]).unwrap(), Command::Play(_)));
        assert!(error(&["--", "--live-mpv"]).contains("unknown option --"));
        assert!(error(&["--api-selftest", "--vod-selftest"]).contains("mutually exclusive"));
    }
}
