//! `bilinux --vod-selftest <BV>` — headless VOD checks. Prints no URLs.

use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bili_api::Codec;
use gtk4::glib;
use player::{EndReason, Player, PlayerEvent, PlayerOptions};

use crate::vod::{self, VodRequest};

pub fn run(
    input: String,
    qn: Option<u32>,
    codec: Option<Codec>,
    page: Option<u32>,
) -> Result<glib::ExitCode> {
    let req = VodRequest {
        input,
        qn,
        codec,
        page,
        progress: false,
    };
    let prepared = crate::runtime::handle()
        .block_on(vod::prepare(&req, false))
        .context("prepare vod")?;

    println!("vod parse ok");
    println!("vod view ok pages={}", prepared.pages);
    let qns = prepared
        .qns
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let codecs = prepared
        .codecs
        .iter()
        .flatten()
        .map(|c| match c {
            Codec::Av1 => "av1",
            Codec::Hevc => "hevc",
            Codec::Avc => "avc",
        })
        .collect::<Vec<_>>()
        .join(",");
    println!("vod playurl ok qns={qns} codecs={codecs}");
    let src = prepared
        .session
        .stream_source()
        .context("no stream after select")?;
    let codec = match prepared.session.codec().context("archive codec")? {
        Codec::Av1 => "av1",
        Codec::Hevc => "hevc",
        Codec::Avc => "avc",
    };
    println!(
        "vod select ok qn={} codec={codec} fps={}",
        prepared.session.qn().context("archive qn")?,
        prepared.session.fps_label()
    );

    let player = Player::new(&PlayerOptions {
        hwdec: "nvdec-copy".into(),
        extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
        ..Default::default()
    })
    .context("create headless player")?;

    let (tx, rx) = mpsc::channel();
    player
        .subscribe_events(move |ev| {
            // The receiver is dropped when the selftest finishes.
            let _ = tx.send(ev);
        })
        .context("subscribe")?;
    let entry = player.load_stream(&src).context("load_stream")?;

    match wait_loaded(&rx, entry, Duration::from_secs(30)) {
        Ok(true) => {}
        Ok(false) => {
            println!("vod play fail file did not load");
            println!("RESULT vod-selftest FAIL");
            return Ok(glib::ExitCode::from(1));
        }
        Err(e) => {
            println!("vod play fail {e}");
            println!("RESULT vod-selftest FAIL");
            return Ok(glib::ExitCode::from(1));
        }
    }
    // `estimated-frame-number` is the only frame counter that moves under
    // `vo=null` (drop counts stay 0; `frames` is the --frames option).
    let frames_before: i64 = player.get("estimated-frame-number").unwrap_or(0);
    std::thread::sleep(Duration::from_secs(5));
    let hwdec: String = player
        .get("hwdec-current")
        .unwrap_or_else(|_| "unknown".into());
    let frames_after: i64 = player.get("estimated-frame-number").unwrap_or(0);
    let frames = frames_after.saturating_sub(frames_before);
    if hwdec.is_empty() || hwdec == "no" {
        println!("vod play fail hwdec={hwdec}");
        println!("RESULT vod-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }
    println!("vod play ok hwdec={hwdec} frames={frames}");
    println!("RESULT vod-selftest PASS");
    Ok(glib::ExitCode::from(0))
}

fn wait_loaded(
    rx: &mpsc::Receiver<PlayerEvent>,
    expected_entry: i64,
    timeout: Duration,
) -> Result<bool> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            bail!("timed out waiting for FileLoaded");
        }
        match rx.recv_timeout(left) {
            Ok(PlayerEvent::FileLoaded {
                playlist_entry_id: Some(id),
            }) if id == expected_entry => return Ok(true),
            Ok(PlayerEvent::EndFile {
                reason: EndReason::Error | EndReason::Other,
                playlist_entry_id,
            }) if playlist_entry_id == expected_entry => return Ok(false),
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => bail!("timed out waiting for FileLoaded"),
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("event channel closed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiter_accepts_only_expected_loaded_id_and_ignores_old_failure() {
        let (tx, rx) = mpsc::channel();
        for event in [
            PlayerEvent::FileLoaded {
                playlist_entry_id: Some(1),
            },
            PlayerEvent::FileLoaded {
                playlist_entry_id: None,
            },
            PlayerEvent::EndFile {
                reason: EndReason::Error,
                playlist_entry_id: 1,
            },
            PlayerEvent::FileLoaded {
                playlist_entry_id: Some(2),
            },
        ] {
            tx.send(event).expect("queued event");
        }
        assert!(wait_loaded(&rx, 2, Duration::from_millis(50)).expect("current loaded"));
        assert!(
            rx.try_recv().is_err(),
            "old Loaded must not finish the wait early"
        );
    }

    #[test]
    fn waiter_current_failure_and_unknown_only_timeout_never_pass() {
        let (tx, rx) = mpsc::channel();
        tx.send(PlayerEvent::EndFile {
            reason: EndReason::Error,
            playlist_entry_id: 2,
        })
        .expect("current failure");
        assert!(!wait_loaded(&rx, 2, Duration::from_millis(50)).expect("current failure"));
        tx.send(PlayerEvent::FileLoaded {
            playlist_entry_id: None,
        })
        .expect("unknown");
        tx.send(PlayerEvent::FileLoaded {
            playlist_entry_id: Some(1),
        })
        .expect("old");
        assert!(wait_loaded(&rx, 2, Duration::from_millis(10)).is_err());
    }
}
