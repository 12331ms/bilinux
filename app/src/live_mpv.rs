//! `bilinux --live-mpv <live-input> -- <mpv args…>` — measurement only.
//!
//! Plays the stream the live page would pick (same credentialed client, same
//! selection, default quality, first CDN candidate) in a stand-alone mpv, so
//! mpv and bilinux can be measured on one stream: `mpv <room url>` goes
//! through yt-dlp without the login and gets a lower quality.
//!
//! The signed stream URL reaches mpv only through its stdin (`--playlist=-`):
//! never argv, the environment, a log or a file. mpv prints the URL itself
//! ("Playing: …", error lines), so its stdout and stderr go to /dev/null.
//! No GTK and no window of our own: the process becomes mpv (same pid).
//! Explicit log files are refused. This is not a sandbox for user-supplied
//! mpv configs/scripts, which can inspect playback properties themselves.

use std::fs::File;
use std::io::{self, PipeReader, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use gtk4::glib;
use player::StreamSource;

use crate::vod::{self, VodRequest};

/// Does not return on success: the process is mpv from then on.
pub fn run(input: String, mpv_args: &[String]) -> Result<glib::ExitCode> {
    let req = VodRequest {
        input,
        qn: None,
        codec: None,
        page: None,
        progress: false,
    };
    // Same path as the CLI live entry (`run_vod`).
    let opened = crate::runtime::handle()
        .block_on(vod::prepare_input(&req, false))
        .context("prepare")?;
    let vod::Opened::Live(session) = opened else {
        bail!("not a live room");
    };
    let Some(source) = session.stream_source() else {
        bail!("room {} is not live", session.room().room_id);
    };
    exec_mpv(&source, mpv_args)
}

/// Replaces the process with mpv; returns only if that failed.
///
/// Everything else we hold (sockets, the runtime's fds) is close-on-exec,
/// and the runtime's threads end with the old process image.
fn exec_mpv(source: &StreamSource, user_args: &[String]) -> Result<glib::ExitCode> {
    let argv = mpv_argv(source, user_args)?;
    let stdin = playlist_pipe(&source.video_url)?;
    // `exec` has already pointed fd 2 at /dev/null when it fails; keep the
    // real stderr (close-on-exec) to report that.
    let mut stderr = File::from(
        io::stderr()
            .as_fd()
            .try_clone_to_owned()
            .context("duplicate stderr")?,
    );
    let err = Command::new("mpv")
        .args(argv)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .exec();
    // An OS error about the program; it cannot carry the URL.
    // Best effort: if the saved stderr is closed, still return failure.
    let _ = writeln!(stderr, "bilinux: cannot exec mpv: {err}");
    Ok(glib::ExitCode::FAILURE)
}

/// mpv arguments: ours, then the user's, in order. The URL is not among
/// them; `--playlist=-` makes mpv read it from stdin.
fn mpv_argv(source: &StreamSource, user_args: &[String]) -> Result<Vec<String>> {
    // Also guard direct callers of exec_mpv, not just the CLI parser.
    validate_user_args(user_args)?;
    if source.audio_url.is_some() || source.start.is_some() {
        bail!("standalone live mpv needs one muxed stream without a start offset");
    }
    let mut argv = vec![
        "--playlist=-".to_owned(),
        format!("--user-agent={}", source.user_agent),
        format!("--referrer={}", source.referrer),
        format!("--force-media-title={}", source.title),
        // Match the embedded player's direct-URL loading behavior.
        "--ytdl=no".to_owned(),
        "--network-timeout=15".to_owned(),
    ];
    if let Some(extra) = source.extra_opts.as_deref().filter(|s| !s.is_empty()) {
        // LiveSession supplies simple key=value pairs, not mpv's quoted
        // option-list syntax. Fail closed if that internal contract changes.
        for option in extra.split(',') {
            let Some((key, value)) = option.split_once('=') else {
                bail!("unsupported live per-file option syntax");
            };
            if key.is_empty()
                || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                || value.is_empty()
                || value.chars().any(char::is_control)
            {
                bail!("unsupported live per-file option syntax");
            }
            if !matches!(key, "demuxer-max-back-bytes" | "keep-open") {
                bail!("unsupported live per-file option key");
            }
            argv.push(format!("--{option}"));
        }
    }
    argv.extend(user_args.iter().cloned());
    Ok(argv)
}

/// A direct leak even with stdout/stderr discarded. Do not echo the argument:
/// an option's value can itself contain sensitive text. Configs and scripts
/// remain user-controlled; this deliberately is not a universal mpv sandbox.
pub(crate) fn validate_user_args(user_args: &[String]) -> Result<()> {
    if user_args.iter().any(|arg| {
        arg.starts_with('-') && arg.trim_start_matches('-').split('=').next() == Some("log-file")
    }) {
        bail!("--live-mpv refuses explicit mpv --log-file (stream URL safety)");
    }
    Ok(())
}

/// A pipe holding `url` as a one-entry playlist, write end closed.
fn playlist_pipe(url: &str) -> Result<PipeReader> {
    let line = playlist_line(url)?;
    let (reader, mut writer) = io::pipe().context("create pipe")?;
    writer.write_all(&line).context("write pipe")?;
    drop(writer);
    Ok(reader)
}

/// `url` + newline. Refuses what would not be exactly one playlist entry,
/// or would not fit into an empty pipe: nobody reads it before `exec`, so a
/// larger write would block forever. Linux's empty pipe capacity is at least
/// PIPE_BUF; the bounded write below fits without a concurrent reader.
/// Errors never quote the URL.
fn playlist_line(url: &str) -> Result<Vec<u8>> {
    if url.is_empty() || url.chars().any(char::is_control) {
        bail!("stream URL is not a single line");
    }
    if url.len() >= libc::PIPE_BUF {
        bail!("stream URL too long for the pipe");
    }
    // The API normalizer parses the URL and requires a nonempty HTTP(S)
    // host. Check the original scheme too so mailto and relative inputs fail.
    if !url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    }) || bili_api::normalize_url(url).is_none()
    {
        bail!("stream URL must use HTTP or HTTPS with a host");
    }
    let mut line = Vec::with_capacity(url.len() + 1);
    line.extend_from_slice(url.as_bytes());
    line.push(b'\n');
    Ok(line)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    const URL: &str = "https://cdn.example.invalid/live/room.flv?expires=1&sign=abc";

    fn source() -> StreamSource {
        StreamSource {
            video_url: URL.to_owned(),
            audio_url: None,
            title: "room title".to_owned(),
            start: None,
            user_agent: "Mozilla/5.0 (X11; Linux x86_64), Test".to_owned(),
            referrer: "https://live.bilibili.com/".to_owned(),
            extra_opts: Some("demuxer-max-back-bytes=0,keep-open=no".to_owned()),
        }
    }

    #[test]
    fn argv_reads_the_playlist_from_stdin_and_never_holds_the_url() {
        let user = ["--no-config".to_owned(), "--fs".to_owned()];
        let argv = mpv_argv(&source(), &user).unwrap();
        assert_eq!(
            argv,
            [
                "--playlist=-",
                "--user-agent=Mozilla/5.0 (X11; Linux x86_64), Test",
                "--referrer=https://live.bilibili.com/",
                "--force-media-title=room title",
                "--ytdl=no",
                "--network-timeout=15",
                "--demuxer-max-back-bytes=0",
                "--keep-open=no",
                "--no-config",
                "--fs",
            ]
        );
        assert!(
            argv.iter()
                .all(|a| !a.contains("cdn.example.invalid") && !a.contains("sign="))
        );
    }

    #[test]
    fn argv_without_user_args_is_only_ours() {
        let mut source = source();
        source.extra_opts = None;
        assert_eq!(mpv_argv(&source, &[]).unwrap().len(), 6);
        source.extra_opts = Some(String::new());
        assert_eq!(mpv_argv(&source, &[]).unwrap().len(), 6);
    }

    #[test]
    fn argv_projects_source_options_not_hardcoded_live_values() {
        let mut source = source();
        source.user_agent = "synthetic UA, with comma".into();
        source.referrer = "https://referer.example.invalid/".into();
        source.title = "title, with commas".into();
        source.extra_opts = Some("demuxer-max-back-bytes=42,keep-open=yes".into());
        let argv = mpv_argv(&source, &["--hwdec=nvdec".into()]).unwrap();
        assert!(argv.contains(&"--user-agent=synthetic UA, with comma".into()));
        assert!(argv.contains(&"--referrer=https://referer.example.invalid/".into()));
        assert!(argv.contains(&"--force-media-title=title, with commas".into()));
        assert!(argv.contains(&"--demuxer-max-back-bytes=42".into()));
        assert!(argv.contains(&"--keep-open=yes".into()));
        assert_eq!(argv.last().unwrap(), "--hwdec=nvdec");
    }

    #[test]
    fn rejects_log_files_without_echoing_values() {
        for args in [
            vec!["--log-file".into(), URL.into()],
            vec![format!("--log-file={URL}")],
            vec![format!("-log-file={URL}")],
        ] {
            let err = mpv_argv(&source(), &args).unwrap_err();
            let diagnostic = format!("{err:#}");
            assert!(diagnostic.contains("--log-file"));
            assert!(!diagnostic.contains(URL) && !diagnostic.contains("sign="));
        }
        // Intentionally no sandbox for scripts or user configuration.
        validate_user_args(&[
            "--script=trusted.lua".into(),
            "--no-config".into(),
            "log-file".into(),
        ])
        .unwrap();
    }

    #[test]
    fn rejects_unsupported_sources_and_option_syntax_safely() {
        let mut source = source();
        source.audio_url = Some(URL.into());
        assert!(!format!("{:#}", mpv_argv(&source, &[]).unwrap_err()).contains(URL));
        source.audio_url = None;
        source.start = Some(1.0);
        assert!(mpv_argv(&source, &[]).is_err());
        source.start = None;
        for extra in ["no-value", "=value", "key=", "key\n=x", "key=x\n"] {
            source.extra_opts = Some(extra.into());
            assert_eq!(
                mpv_argv(&source, &[]).unwrap_err().to_string(),
                "unsupported live per-file option syntax"
            );
        }
    }

    #[test]
    fn internal_options_reject_unlisted_keys_without_echoing_values() {
        for key in ["script", "log-file", "ao-pcm-file", "unknown"] {
            let mut source = source();
            source.extra_opts = Some(format!("{key}={URL}"));
            let err = mpv_argv(&source, &[]).unwrap_err().to_string();
            assert_eq!(err, "unsupported live per-file option key");
            assert!(!err.contains(URL));
        }
    }

    #[test]
    fn playlist_requires_http_or_https_with_a_host() {
        for url in [
            "file:///etc/passwd",
            "edl://fixture",
            "av://fixture",
            "/relative",
            "https:relative",
            "http:/relative",
            "//host.invalid/path",
            "https://",
            "https://?token=fixture",
            "mailto:user@host.invalid",
        ] {
            let error = playlist_line(url).unwrap_err().to_string();
            assert_eq!(error, "stream URL must use HTTP or HTTPS with a host");
            assert!(!error.contains("token="));
        }
        assert!(playlist_line("http://host.invalid/fixture").is_ok());
        assert!(playlist_line("HTTPS://host.invalid/fixture").is_ok());
    }

    fn url_with_len(len: usize) -> String {
        let prefix = "https://host.invalid/";
        format!("{prefix}{}", "x".repeat(len - prefix.len()))
    }

    #[test]
    fn playlist_line_is_the_url_and_a_newline() {
        assert_eq!(playlist_line(URL).unwrap(), format!("{URL}\n").into_bytes());
    }

    #[test]
    fn playlist_line_refuses_more_than_one_entry_without_quoting_it() {
        for bad in [
            "",
            "https://a.invalid/x\nfile:///etc/passwd",
            "a\rb",
            "a\0b",
            "a\tb",
            "a\u{7f}b",
            "a\u{85}b",
        ] {
            let err = playlist_line(bad).unwrap_err().to_string();
            assert_eq!(err, "stream URL is not a single line");
        }
    }

    #[test]
    fn playlist_line_refuses_what_an_empty_pipe_cannot_hold() {
        let fits = url_with_len(libc::PIPE_BUF - 1);
        assert_eq!(playlist_line(&fits).unwrap().len(), libc::PIPE_BUF);
        let long = url_with_len(libc::PIPE_BUF);
        let err = playlist_line(&long).unwrap_err().to_string();
        assert_eq!(err, "stream URL too long for the pipe");
    }

    #[test]
    fn pipe_holds_the_playlist_and_ends() {
        let mut reader = playlist_pipe(URL).unwrap();
        let mut got = String::new();
        // Returns only because the write end is closed.
        reader.read_to_string(&mut got).unwrap();
        assert_eq!(got, format!("{URL}\n"));
    }

    #[test]
    fn largest_playlist_fits_the_pipe_and_reaches_eof() {
        let url = url_with_len(libc::PIPE_BUF - 1);
        let mut reader = playlist_pipe(&url).unwrap();
        let mut got = Vec::new();
        reader.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), libc::PIPE_BUF);
        assert_eq!(got.last(), Some(&b'\n'));
        assert!(playlist_pipe(&url_with_len(libc::PIPE_BUF)).is_err());
    }

    /// Invoked only in an isolated test process: exec changes its stdio and
    /// replaces its image, never the parent test harness.
    #[test]
    #[ignore = "subprocess entry; invoked by exec_and_pipe_flow_is_isolated"]
    fn exec_child() {
        if std::env::var_os("LIVE_MPV_TEST_REPORT").is_none() {
            return;
        }
        match exec_mpv(&source(), &["--no-config".into(), "--fs".into()]) {
            Ok(code) => std::process::exit(i32::from(code.get())),
            Err(e) => {
                eprintln!("bilinux: {e:#}");
                std::process::exit(1);
            }
        }
    }

    /// The fake mpv's last exec keeps the same pid and stdin. Only a pid
    /// (not the synthetic URL) is written to the report file.
    #[test]
    #[ignore = "fake mpv entry; invoked by exec_and_pipe_flow_is_isolated"]
    fn fake_mpv_child() {
        let Some(report) = std::env::var_os("LIVE_MPV_TEST_REPORT") else {
            return;
        };
        let mut got = String::new();
        io::stdin().read_to_string(&mut got).unwrap();
        assert_eq!(got, format!("{URL}\n"));
        // Deliberately try mpv's normal URL output; both streams must be null.
        println!("Playing: {URL}");
        eprintln!("synthetic mpv error: {URL}");
        std::fs::write(report, std::process::id().to_string()).unwrap();
        std::process::exit(37);
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "bilinux-live-mpv-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            // Best effort: cleanup must not mask a subprocess test failure.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exec_and_pipe_flow_is_isolated() {
        let dir = TestDir::new();
        let fake = dir.0.join("mpv");
        // No full URL in this file. Check generated options before execing
        // the fake test entry, which checks pipe contents and EOF in memory.
        std::fs::write(
            &fake,
            r#"#!/bin/sh
for required in --playlist=- --demuxer-max-back-bytes=0 --keep-open=no --no-config --fs; do
  case " $* " in *" $required "*) ;; *) exit 91;; esac
done
for arg do
  case "$arg" in *cdn.example.invalid*|*sign=*) exit 92;; esac
done
exec "$LIVE_MPV_TEST_EXE" --exact live_mpv::tests::fake_mpv_child --ignored --nocapture
"#,
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();

        for succeeds in [true, false] {
            let report = dir.0.join(if succeeds { "pid" } else { "missing-pid" });
            let exe = std::env::current_exe().unwrap();
            let mut child = Command::new(&exe)
                .args([
                    "--exact",
                    "live_mpv::tests::exec_child",
                    "--ignored",
                    "--nocapture",
                ])
                // PATH and all stdio changes are confined to this child.
                .env(
                    "PATH",
                    if succeeds {
                        dir.0.clone()
                    } else {
                        dir.0.join("missing")
                    },
                )
                .env("LIVE_MPV_TEST_EXE", &exe)
                .env("LIVE_MPV_TEST_REPORT", &report)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let pid = child.id();
            let started = Instant::now();
            while child.try_wait().unwrap().is_none() {
                if started.elapsed() > Duration::from_secs(10) {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("exec/pipe subprocess timed out");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let output = child.wait_with_output().unwrap();
            assert_eq!(output.status.code(), Some(if succeeds { 37 } else { 1 }));
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            for text in [&stdout, &stderr] {
                assert!(!text.contains("cdn.example.invalid") && !text.contains("sign="));
            }
            if succeeds {
                assert_eq!(std::fs::read_to_string(report).unwrap(), pid.to_string());
                assert!(stderr.is_empty());
            } else {
                assert!(stderr.contains("bilinux: cannot exec mpv:"));
                assert!(!report.exists());
            }
        }
    }
}
