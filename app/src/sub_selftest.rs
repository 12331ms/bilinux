//! `bilinux --sub-selftest <BV>` — headless subtitle checks with the stored
//! session: player/v2's track list per part (twice, for consistency), one
//! body against the part's duration, then mpv `sub-add` + `secondary-sid`
//! next to a primary ASS track, and re-adding after a same-cid reload.
//! Prints languages, counts and times only: never a URL.

use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bili_api::{Resolved, SubtitleTrack};
use gtk4::glib;
use player::{EndReason, Player, PlayerEvent, PlayerOptions};

use crate::subtitles;
use crate::vod::{self, VodRequest};

pub fn run(input: String, page: Option<u32>) -> Result<glib::ExitCode> {
    // A screenshot of the paused frame with both subtitle tracks drawn.
    let shot = std::env::var_os("BILINUX_SUB_SHOT").is_some();
    let rt = crate::runtime::handle();
    let client = rt.block_on(vod::standalone_client())?;
    println!("sub logged_in={}", client.has_cookie("bili_jct"));
    let Resolved::Video(video_ref) = rt.block_on(client.resolve(&input)).context("resolve")? else {
        bail!("not a video");
    };
    let info = rt.block_on(client.view(&video_ref.id)).context("view")?;
    let mut first: Option<(u32, u64, u32, SubtitleTrack)> = None;
    for p in info.pages.iter().take(3) {
        let a = rt
            .block_on(client.player_info(info.aid, p.cid))
            .context("player_info")?;
        let b = rt
            .block_on(client.player_info(info.aid, p.cid))
            .context("player_info again")?;
        let lans = |v: &[SubtitleTrack]| {
            v.iter()
                .map(|t| format!("{}{}", t.lan, if t.ai { "(ai)" } else { "" }))
                .collect::<Vec<_>>()
                .join(",")
        };
        println!(
            "sub page={} cid={} duration={} tracks={} lans=[{}] same_on_repeat={}",
            p.page,
            p.cid,
            p.duration,
            a.subtitles.len(),
            lans(&a.subtitles),
            lans(&a.subtitles) == lans(&b.subtitles)
        );
        for t in &a.subtitles {
            println!("sub   lan={} ai={} doc={}", t.lan, t.ai, t.lan_doc);
        }
        if first.is_none()
            && let Some(t) = a.subtitles.first()
        {
            first = Some((p.page, p.cid, p.duration, t.clone()));
        }
    }
    let Some((page_no, cid, duration, track)) = first else {
        println!("RESULT sub-selftest NO-TRACKS");
        return Ok(glib::ExitCode::from(2));
    };
    let lines = rt
        .block_on(client.subtitle_body(&track))
        .context("subtitle_body")?;
    let last_to = lines.iter().map(|l| l.to).fold(0.0, f64::max);
    println!(
        "sub body page={page_no} lan={} lines={} first_from={:.2} last_to={last_to:.2} duration={duration} fits={}",
        track.lan,
        lines.len(),
        lines.first().map_or(0.0, |l| l.from),
        last_to <= f64::from(duration) + 5.0
    );
    let srt = bili_api::to_srt(&lines);
    let srt_path = subtitles::srt_path(cid, &track.lan);
    subtitles::write_srt(&srt_path, &srt).context("write srt")?;
    // A stand-in for the libass danmaku track on the primary `sid`.
    let ass_path = srt_path.with_extension("ass");
    subtitles::write_srt(&ass_path, DANMAKU_ASS).context("write ass")?;
    let result = mpv_checks(
        &input,
        page.or(Some(page_no)),
        &srt_path,
        &ass_path,
        lines.first().map_or(10.0, |l| l.from + 0.3),
        shot,
    );
    let _ = std::fs::remove_file(&srt_path);
    let _ = std::fs::remove_file(&ass_path);
    match result {
        Ok(()) => {
            println!("RESULT sub-selftest PASS");
            Ok(glib::ExitCode::from(0))
        }
        Err(e) => {
            println!("sub fail {e:#}");
            println!("RESULT sub-selftest FAIL");
            Ok(glib::ExitCode::from(1))
        }
    }
}

const DANMAKU_ASS: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n\n\
[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,sans-serif,64,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,7,0,0,0,1\n\n\
[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:00.00,9:00:00.00,Default,,0,0,0,,{\\pos(40,40)}DANMAKU ASS TRACK\n";

fn mpv_checks(
    input: &str,
    page: Option<u32>,
    srt: &std::path::Path,
    ass: &std::path::Path,
    seek_to: f64,
    shot: bool,
) -> Result<()> {
    let req = VodRequest {
        input: input.to_owned(),
        qn: Some(32),
        codec: Some(bili_api::Codec::Avc),
        page,
        progress: false,
    };
    let prepared = crate::runtime::handle()
        .block_on(vod::prepare(&req, false))
        .context("prepare vod")?;
    let mut src = prepared.session.stream_source().context("no stream")?;
    src.start = Some(seek_to.max(0.0));
    let player = Player::new(&PlayerOptions {
        hwdec: "no".into(),
        extra: vec![
            ("vo".into(), "null".into()),
            ("ao".into(), "null".into()),
            ("sub-ass-override".into(), "no".into()),
            ("pause".into(), "yes".into()),
        ],
        ..Default::default()
    })
    .context("create headless player")?;
    let (tx, rx) = mpsc::channel();
    player
        .subscribe_events(move |ev| {
            let _ = tx.send(ev);
        })
        .context("subscribe")?;
    let entry = player.load_stream(&src).context("load_stream")?;
    wait_loaded(&rx, entry)?;

    let ass_str = ass.to_str().context("ass path")?;
    player
        .command("sub-add", &[ass_str, "select"])
        .context("sub-add ass")?;
    let ass_id = subtitles::track_id(&player, ass).context("ass track")?;
    let id = subtitles::show(&player, srt)?;
    let sid: String = player.get("sid").unwrap_or_default();
    let secondary: String = player.get("secondary-sid").unwrap_or_default();
    println!("sub mpv add ok ass_sid={ass_id} sid={sid} cc_id={id} secondary-sid={secondary}");
    if secondary != id.to_string() || sid != ass_id.to_string() {
        bail!("track selection mismatch");
    }
    let text = wait_sub_text(&player);
    println!("sub mpv secondary-sub-text non_empty={}", !text.is_empty());
    if shot {
        screenshot(&player, srt.with_extension("png"))?;
    }

    // Same-cid reload (quality switch): mpv drops external tracks.
    while rx.try_recv().is_ok() {}
    let entry = player.load_stream(&src).context("reload")?;
    wait_loaded(&rx, entry)?;
    let survived = subtitles::track_id(&player, srt).is_some();
    let secondary: String = player.get("secondary-sid").unwrap_or_default();
    let sid: String = player.get("sid").unwrap_or_default();
    println!("sub mpv reload track_survived={survived} sid={sid} secondary-sid={secondary}");
    let id2 = subtitles::show(&player, srt)?;
    let secondary: String = player.get("secondary-sid").unwrap_or_default();
    println!("sub mpv readd ok cc_id={id2} secondary-sid={secondary}");
    if secondary != id2.to_string() {
        bail!("re-add did not select the track");
    }
    subtitles::hide(&player);
    let secondary: String = player.get("secondary-sid").unwrap_or_default();
    println!("sub mpv hide secondary-sid={secondary}");
    Ok(())
}

fn wait_sub_text(player: &Player) -> String {
    for _ in 0..40 {
        if let Ok(t) = player.get::<String>("secondary-sub-text")
            && !t.is_empty()
        {
            return t;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    String::new()
}

fn screenshot(player: &Player, path: std::path::PathBuf) -> Result<()> {
    let p = path.to_str().context("png path")?;
    player
        .command("screenshot-to-file", &[p, "subtitles"])
        .context("screenshot")?;
    println!("sub mpv screenshot path={}", path.display());
    Ok(())
}

fn wait_loaded(rx: &mpsc::Receiver<PlayerEvent>, expected_entry: i64) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            bail!("timed out waiting for FileLoaded");
        }
        match rx.recv_timeout(left) {
            Ok(PlayerEvent::FileLoaded {
                playlist_entry_id: Some(id),
            }) if id == expected_entry => return Ok(()),
            Ok(PlayerEvent::EndFile {
                reason: EndReason::Error | EndReason::Other,
                playlist_entry_id,
            }) if playlist_entry_id == expected_entry => bail!("file did not load"),
            Ok(_) => {}
            Err(_) => bail!("timed out waiting for FileLoaded"),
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
        wait_loaded(&rx, 2).expect("current loaded");
        assert!(
            rx.try_recv().is_err(),
            "old Loaded must not finish the wait early"
        );
    }

    #[test]
    fn waiter_current_failure_and_unknown_only_disconnection_never_pass() {
        let (tx, rx) = mpsc::channel();
        tx.send(PlayerEvent::EndFile {
            reason: EndReason::Error,
            playlist_entry_id: 2,
        })
        .expect("current failure");
        assert!(wait_loaded(&rx, 2).is_err());
        tx.send(PlayerEvent::FileLoaded {
            playlist_entry_id: None,
        })
        .expect("unknown");
        tx.send(PlayerEvent::FileLoaded {
            playlist_entry_id: Some(1),
        })
        .expect("old");
        drop(tx);
        assert!(wait_loaded(&rx, 2).is_err());
    }
}
