//! `--leak-selftest <BV>`: push and pop the player page repeatedly under the
//! real app window, then report thread / fd / RSS counts and thread names, so
//! player release leaks are measurable without a screen (Xvfb + x11).
//!
//! The driver never synthesizes input: it calls the same `push_player`
//! (detail page) / `nav.pop()` paths the UI uses, waits for real playback, and samples
//! `/proc/self` after every exit. PASS requires every mpv context and render
//! thread to be gone (thread names) and per-iteration growth to stay within
//! the acceptance bounds.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::{gio, glib, prelude::*};
use libadwaita as adw;

use crate::app_window::AppWindow;
use crate::runtime;
use crate::vod::{self, VodRequest};
use bili_api::Codec;

/// How long the video plays before going back.
const PLAY_FOR: Duration = Duration::from_secs(3);
/// Wait for `time-pos` to advance (network, demux, first frames).
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// Wait after the page is gone: the deferred `Arc<Player>` drop runs on the
/// blocking pool, and RSS needs a moment to settle.
const SETTLE: Duration = Duration::from_secs(4);
/// Driver tick.
const TICK: Duration = Duration::from_millis(200);
/// Tolerance for threads / fds returning to the baseline (PRD A1: ±2).
const COUNT_TOLERANCE: usize = 2;
/// Net RSS growth budget per enter/exit, in kB (PRD A1: < 5 MB).
const RSS_BUDGET_PER_ITER_KB: u64 = 5120;

enum Phase {
    /// Preparing the VOD session (async); the future pushes the page.
    Preparing,
    /// Page pushed, waiting for playback to start.
    Starting,
    /// Playing; go back when PLAY_FOR elapsed.
    Playing,
    /// Popped; waiting for the `popped`-triggered release.
    Popping,
    /// Released; waiting for the deferred player drop to finish.
    Settling,
}

struct Driver {
    req: VodRequest,
    iters: u32,
    shell: Rc<AppWindow>,
    phase: Phase,
    iter: u32,
    since: Instant,
    /// Sampled when the first video actually plays; the comparison base.
    base: Option<Metrics>,
}

impl Driver {
    fn tick(driver: &Rc<RefCell<Self>>) {
        // Bind the phase decision first: `borrow_mut` below must not be held
        // across the actions (they borrow too, e.g. player_time_pos).
        let action = {
            let d = driver.borrow();
            match d.phase {
                Phase::Preparing => None, // driven by the prepare future
                Phase::Starting => {
                    let playing = d.shell.player_time_pos().is_some_and(|p| p > 0.3);
                    if playing {
                        Some(Action::Started)
                    } else if d.since.elapsed() > START_TIMEOUT {
                        Some(Action::Fail("playback did not start in time"))
                    } else {
                        None
                    }
                }
                Phase::Playing => (d.since.elapsed() >= PLAY_FOR).then_some(Action::Back),
                Phase::Popping => {
                    let released = !d.shell.player_pushed();
                    if released {
                        Some(Action::Released)
                    } else if d.since.elapsed() > START_TIMEOUT {
                        Some(Action::Fail("player page did not release in time"))
                    } else {
                        None
                    }
                }
                Phase::Settling => (d.since.elapsed() >= SETTLE).then_some(Action::Settled),
            }
        };
        let Some(action) = action else {
            return;
        };
        let mut d = driver.borrow_mut();
        match action {
            Action::Started => {
                if d.base.is_none() {
                    d.base = Some(read_metrics());
                }
                println!("leak iter={} playing {}", d.iter, read_metrics());
                d.phase = Phase::Playing;
                d.since = Instant::now();
            }
            Action::Back => {
                println!("leak iter={} back", d.iter);
                d.shell.navigate_back();
                d.phase = Phase::Popping;
                d.since = Instant::now();
            }
            Action::Released => {
                d.phase = Phase::Settling;
                d.since = Instant::now();
            }
            Action::Settled => {
                let m = read_metrics();
                println!("leak iter={} released {}", d.iter, m);
                d.iter += 1;
                if d.iter >= d.iters {
                    drop(d);
                    finish(driver);
                    return;
                }
                drop(d);
                enter(driver);
            }
            Action::Fail(msg) => {
                println!("leak iter={} FAIL: {msg}", d.iter);
                drop(d);
                print_summary();
                std::process::exit(1);
            }
        }
    }
}

/// Starts the prepare → push sequence for the current iteration.
fn enter(driver: &Rc<RefCell<Driver>>) {
    {
        let mut d = driver.borrow_mut();
        d.phase = Phase::Preparing;
        d.since = Instant::now();
    }
    let req = {
        let d = driver.borrow();
        d.req.clone()
    };
    let this = Rc::clone(driver);
    glib::spawn_future_local(async move {
        let prepared = runtime::spawn(async move { vod::prepare(&req, true).await }).await;
        let mut d = this.borrow_mut();
        match prepared {
            Ok(Ok(p)) => {
                if let Err(e) = d.shell.push_player(p) {
                    println!("leak iter={} FAIL: push: {e:#}", d.iter);
                    drop(d);
                    print_summary();
                    std::process::exit(1);
                }
                println!("leak iter={} pushed", d.iter);
                d.phase = Phase::Starting;
                d.since = Instant::now();
            }
            Ok(Err(e)) => {
                println!("leak iter={} FAIL: prepare: {e:#}", d.iter);
                drop(d);
                print_summary();
                std::process::exit(1);
            }
            Err(e) => {
                println!("leak iter={} FAIL: prepare join: {e:#}", d.iter);
                drop(d);
                print_summary();
                std::process::exit(1);
            }
        }
    });
}

enum Action {
    Started,
    Back,
    Released,
    Settled,
    Fail(&'static str),
}

#[derive(Clone, Copy)]
struct Metrics {
    threads: usize,
    fds: usize,
    rss_kb: u64,
}

impl std::fmt::Display for Metrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "threads={} fds={} rss_kb={}",
            self.threads, self.fds, self.rss_kb
        )
    }
}

fn read_metrics() -> Metrics {
    // Return free arena pages to the OS first: glibc keeps freed chunks in
    // per-thread arenas, and the churn of per-iteration mpv threads ratchets
    // VmRSS without any live reference (verified: with MALLOC_ARENA_MAX=2 the
    // plain numbers converge; the PRD budget is about held memory, not
    // allocator behavior).
    #[cfg(target_env = "gnu")]
    // SAFETY: malloc_trim takes no pointers and is available on glibc.
    unsafe {
        libc::malloc_trim(0)
    };
    let count = |dir: &str| {
        std::fs::read_dir(dir)
            .map(|d| d.flatten().count())
            .unwrap_or(0)
    };
    let rss_kb = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse().ok()))
        })
        .unwrap_or(0);
    Metrics {
        threads: count("/proc/self/task"),
        fds: count("/proc/self/fd"),
        rss_kb,
    }
}

/// Thread names (`/proc/self/task/*/comm`), sorted.
fn thread_comms() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/proc/self/task")
        .map(|dir| {
            dir.flatten()
                .filter_map(|e| {
                    std::fs::read_to_string(e.path().join("comm"))
                        .ok()
                        .map(|s| s.trim().to_owned())
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// fd targets (`/proc/self/fd/*` readlink), grouped and counted, sorted by
/// count descending; opaque ids (eventfds, memfds, …) are bucketed by their
/// `anon_inode:` / `memfd:` / numeric prefix so repeats are visible.
fn fd_targets() -> Vec<(String, usize)> {
    let mut counts = std::collections::BTreeMap::new();
    if let Ok(dir) = std::fs::read_dir("/proc/self/fd") {
        for e in dir.flatten() {
            let target = std::fs::read_link(e.path())
                .map(|p| {
                    let s = p.to_string_lossy().into_owned();
                    // Collapse ids inside brackets and after ':' for anon
                    // objects; keep paths (files, sockets, dri) intact.
                    match s.split_once(':') {
                        Some(("anon_inode", _)) => "anon_inode".to_owned(),
                        Some(("memfd", _)) => "memfd".to_owned(),
                        _ => s,
                    }
                })
                .unwrap_or_else(|_| "?".to_owned());
            *counts.entry(target).or_insert(0) += 1;
        }
    }
    let mut v: Vec<_> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v
}

fn count_named(comms: &[String], name: &str) -> usize {
    comms.iter().filter(|c| c.as_str() == name).count()
}

/// mpv's own core threads (named `core`, `lua`, …) plus our forwarder and
/// event threads; all of them must be gone once the player is released.
fn count_mpv_threads(comms: &[String]) -> usize {
    comms
        .iter()
        .filter(|c| c.contains("mpv") || c.as_str() == "core" || c.as_str() == "lua")
        .count()
}

fn finish(driver: &Rc<RefCell<Driver>>) {
    let (iters, base) = {
        let d = driver.borrow();
        (d.iter, d.base)
    };
    let m = read_metrics();
    let comms = thread_comms();
    let render = count_named(&comms, "player-render");
    let mpv = count_mpv_threads(&comms);
    println!(
        "leak summary iters={} {} render_threads={} mpv_threads={}",
        iters, m, render, mpv
    );
    println!("leak threads [{}]", comms.join(", "));
    println!(
        "leak fds [{}]",
        fd_targets()
            .iter()
            .map(|(t, n)| format!("{n} {t}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let ok = match base {
        Some(base) => {
            let rss_ok =
                m.rss_kb.saturating_sub(base.rss_kb) < RSS_BUDGET_PER_ITER_KB * iters as u64;
            let counts_ok =
                m.threads <= base.threads + COUNT_TOLERANCE && m.fds <= base.fds + COUNT_TOLERANCE;
            println!(
                "leak base {base} -> end {m} (budget: threads/fds +{COUNT_TOLERANCE}, rss +{} kB)",
                RSS_BUDGET_PER_ITER_KB * iters as u64
            );
            render == 0 && mpv == 0 && rss_ok && counts_ok
        }
        None => false,
    };
    println!("RESULT leak-selftest {}", if ok { "PASS" } else { "FAIL" });
    std::process::exit(if ok { 0 } else { 1 });
}

/// Used on failure exits where the driver is not reachable anymore.
fn print_summary() {
    let comms = thread_comms();
    println!(
        "leak threads [{}] render_threads={} mpv_threads={}",
        comms.join(", "),
        count_named(&comms, "player-render"),
        count_mpv_threads(&comms),
    );
}

/// Runs the leak selftest; exits the process with 0 (clean) or 1 (leak).
pub fn run(input: &str, qn: Option<u32>, codec: Option<Codec>, page: Option<u32>, iters: u32) -> ! {
    if !crate::vod::is_bilibili_input(input) {
        eprintln!("leak-selftest: not a Bilibili BV number or video URL: {input}");
        std::process::exit(2);
    }
    let req = VodRequest {
        input: input.to_owned(),
        qn,
        codec,
        page,
        progress: false,
    };
    let qr_ttl = crate::qr_ttl_from_env();
    let app = adw::Application::builder()
        .application_id(crate::APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    {
        let req = req.clone();
        app.connect_activate(move |app| {
            // Same defaults as a plain `bilinux` launch.
            let Some(shell) =
                AppWindow::present(app, qr_ttl, "nvdec".to_owned(), crate::VideoPath::Surface)
            else {
                println!("leak FAIL: cannot present app window");
                std::process::exit(2);
            };
            let d = Rc::new(RefCell::new(Driver {
                req: req.clone(),
                iters,
                shell,
                phase: Phase::Preparing,
                iter: 0,
                since: Instant::now(),
                base: None,
            }));
            enter(&d);
            glib::timeout_add_local(TICK, move || {
                Driver::tick(&d);
                glib::ControlFlow::Continue
            });
        });
    }
    // The driver exits the process from the main loop; nothing else closes
    // the window (no window manager under Xvfb).
    let _ = app.run_with_args(&["bilinux"]);
    println!("leak FAIL: main loop exited before the driver finished");
    print_summary();
    std::process::exit(1);
}
