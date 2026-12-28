//! `bilinux --dm-selftest <BV>` — headless danmaku fetch + `sub-add`. No window.

use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bili_api::Codec;
use danmaku::{CompiledFilter, Danmaku, LayoutConfig, SEGMENT_MS, WidthCache, segment_index};
use gtk4::glib;
use player::{EndReason, Player, PlayerEvent, PlayerOptions};

use crate::danmaku_feed;
use crate::danmaku_filter::{self, BlockKind, BlockRule};
use crate::danmaku_layer;
use crate::danmaku_settings::{self, DanmakuSettings, FpsCap, SettingsSource};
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
    let cid = prepared.session.cid();
    let client = prepared.session.client();
    println!("dm cid={cid}");

    let loaded = danmaku_settings::load_report(&danmaku_settings::settings_path());
    let source = match loaded.source {
        SettingsSource::File => "file",
        SettingsSource::Default => "default",
    };
    println!("dm settings source={source}");
    let settings = loaded.settings;

    let src = prepared
        .session
        .stream_source()
        .context("no stream after select")?;
    let player = Player::new(&PlayerOptions {
        hwdec: "nvdec-copy".into(),
        extra: vec![
            ("vo".into(), "null".into()),
            ("ao".into(), "null".into()),
            ("sub-ass-override".into(), "no".into()),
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
    match wait_loaded(&rx, entry, Duration::from_secs(30)) {
        Ok(true) => {}
        Ok(false) => {
            println!("dm play fail file did not load");
            println!("RESULT dm-selftest FAIL");
            return Ok(glib::ExitCode::from(1));
        }
        Err(e) => {
            println!("dm play fail {e}");
            println!("RESULT dm-selftest FAIL");
            return Ok(glib::ExitCode::from(1));
        }
    }

    let pos = player.get::<f64>("time-pos").unwrap_or(0.0);
    let idx = segment_index(if pos.is_finite() && pos > 0.0 {
        (pos * 1000.0) as u32
    } else {
        0
    });
    let mut all = Vec::new();
    for segment in [idx, idx.saturating_add(1)] {
        if segment == 0 {
            continue;
        }
        let elems = crate::runtime::handle()
            .block_on(client.dm_segment(cid, segment))
            .with_context(|| format!("dm_segment {segment}"))?;
        let n = elems.len();
        let kept: Vec<_> = elems
            .into_iter()
            .filter_map(danmaku_feed::from_elem)
            .collect();
        println!("dm fetch ok segment={segment} n={n} kept={}", kept.len());
        all.extend(kept);
    }
    if all.is_empty() {
        println!("dm fetch fail no comments");
        println!("RESULT dm-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }

    let cache = Arc::new(WidthCache::default());
    let cfg = settings.layout_config();
    let one = danmaku_layer::layout_timed(&all, &cache, &cfg);
    println!(
        "dm layout 1-seg n={} placed={} ms={:.1}",
        all.len(),
        one.placed,
        one.elapsed.as_secs_f64() * 1e3
    );
    let three_items = triplicate_segments(&all);
    let three = danmaku_layer::layout_timed(&three_items, &cache, &cfg);
    println!(
        "dm layout 3-seg n={} placed={} ms={:.1}",
        three_items.len(),
        three.placed,
        three.elapsed.as_secs_f64() * 1e3
    );
    if !filter_check(&all, &cache, &cfg, one.placed) {
        println!("RESULT dm-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }
    let placed_n = one.placed;
    let ass = one.ass;
    println!("dm layout ok n={} placed={placed_n}", all.len());

    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("bilinux");
    std::fs::create_dir_all(&dir).context("runtime dir")?;
    let path = dir.join(format!("dm-{cid}.ass"));
    let tmp = path.with_extension("ass.tmp");
    std::fs::write(&tmp, &ass).context("write ass")?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, &path).context("rename ass")?;
    let path_str = path.to_str().context("ass path utf-8")?;
    player
        .command("sub-add", &[path_str, "select"])
        .context("sub-add")?;
    let sid = danmaku_layer::sid_for_path(&player, path_str)
        .or_else(|| player.get::<i64>("sid").ok().filter(|&v| v > 0))
        .unwrap_or(0);
    if sid <= 0 {
        println!("dm sub-add fail sid={sid}");
        println!("RESULT dm-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }
    if let Err(e) = player.set("sid", sid) {
        println!("dm sub-add fail set sid: {e}");
        println!("RESULT dm-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }
    println!("dm sub-add ok sid={sid}");

    while rx.try_recv().is_ok() {}
    let entry = player.load_stream(&src).context("reload stream")?;
    match wait_loaded(&rx, entry, Duration::from_secs(30)) {
        Ok(true) => {}
        Ok(false) => {
            println!("dm reload-readd fail file did not load");
            println!("RESULT dm-selftest FAIL");
            return Ok(glib::ExitCode::from(1));
        }
        Err(e) => {
            println!("dm reload-readd fail {e}");
            println!("RESULT dm-selftest FAIL");
            return Ok(glib::ExitCode::from(1));
        }
    }
    if danmaku_layer::sid_for_path(&player, path_str).is_some() {
        println!("dm reload-readd fail track survived FileLoaded");
        println!("RESULT dm-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }
    player
        .command("sub-add", &[path_str, "select"])
        .context("sub-add after reload")?;
    let sid2 = danmaku_layer::sid_for_path(&player, path_str)
        .or_else(|| player.get::<i64>("sid").ok().filter(|&v| v > 0))
        .unwrap_or(0);
    if sid2 <= 0 {
        println!("dm reload-readd fail sid={sid2}");
        println!("RESULT dm-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }
    if let Err(e) = player.set("sid", sid2) {
        println!("dm reload-readd fail set sid: {e}");
        println!("RESULT dm-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }
    let selected: i64 = player.get("sid").unwrap_or(0);
    if selected != sid2 {
        println!("dm reload-readd fail selected={selected} want={sid2}");
        println!("RESULT dm-selftest FAIL");
        return Ok(glib::ExitCode::from(1));
    }
    println!("dm reload-readd ok sid={sid2}");

    let relayout_items = all.clone();
    let relayout_cfg = settings.layout_config();
    let relayout_cache = Arc::clone(&cache);
    let relayout = crate::runtime::handle()
        .block_on(crate::runtime::spawn_blocking(move || {
            danmaku_layer::layout_timed(&relayout_items, &relayout_cache, &relayout_cfg)
        }))
        .context("settings relayout")?;
    std::fs::write(&tmp, &relayout.ass).context("write relayout ass")?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, &path).context("rename relayout ass")?;
    let sid2_s = sid2.to_string();
    player
        .command("sub-reload", &[&sid2_s])
        .context("sub-reload after settings relayout")?;
    println!(
        "dm settings-relayout ok ms={:.1} placed={}",
        relayout.elapsed.as_secs_f64() * 1e3,
        relayout.placed
    );

    let area_items = all.clone();
    let mut area_cfg = settings.layout_config();
    area_cfg.display_area = 0.5;
    let area_cache = Arc::clone(&cache);
    let area = crate::runtime::handle()
        .block_on(crate::runtime::spawn_blocking(move || {
            danmaku_layer::layout_timed(&area_items, &area_cache, &area_cfg)
        }))
        .context("settings area")?;
    println!(
        "dm settings-area ok max_y={} bottom={}",
        area.max_y, area.bottom
    );

    let fps_state = Cell::new(None);
    // 30 fps sample so every non-Off cap actually attaches, matching A8.
    let fpscap_container = 30.0;
    let display_hz = 240.0;
    for (cap, name) in [
        (FpsCap::Off, "off"),
        (FpsCap::Hz60, "hz60"),
        (FpsCap::Hz120, "hz120"),
        (FpsCap::Display, "display"),
    ] {
        let desired = danmaku_layer::desired_fps_filter(true, fpscap_container, display_hz, cap);
        danmaku_layer::apply_fps_filter(&player, &fps_state, desired, fpscap_container, display_hz);
        let vf = match fps_state.get() {
            None => "none".to_owned(),
            Some(n) => format!("fps={n}"),
        };
        println!("dm fpscap cap={name} display_hz=240 vf={vf}");
    }

    let fps = player.get::<f64>("container-fps").unwrap_or(0.0);
    if fps > 0.0 && fps < 59.0 {
        let desired = danmaku_layer::desired_fps_filter(true, fps, 60.0, FpsCap::Hz60);
        danmaku_layer::apply_fps_filter(&player, &fps_state, desired, fps, 60.0);
        println!("dm fps-filter ok container-fps={fps:.3}");
    } else {
        println!("dm fps-filter skip container-fps={fps:.3}");
    }

    let _ = std::fs::remove_file(&path);
    println!("RESULT dm-selftest PASS");
    Ok(glib::ExitCode::from(0))
}

/// Block filter on the fetched comments: the default filter keeps the
/// layout identical; a keyword taken from the first comment blocks at
/// least one and none of the placed texts contain it. Prints counts only
/// (never the keyword).
fn filter_check(all: &[Danmaku], cache: &WidthCache, cfg: &LayoutConfig, placed: usize) -> bool {
    let render = danmaku_layer::DmRender::Ass;
    let noop = CompiledFilter::new(&danmaku_filter::filter_rules(
        &[],
        &DanmakuSettings::default(),
    ));
    let same = danmaku_layer::layout_filtered(all.to_vec(), &noop, cache, cfg, render);
    if !noop.is_noop() || same.placed != placed || same.blocked.total() != 0 {
        println!(
            "dm filter fail default placed={} want={placed} blocked={}",
            same.placed,
            same.blocked.total()
        );
        return false;
    }
    let Some(keyword) = all
        .iter()
        .find_map(|d| d.text.chars().find(|c| !c.is_whitespace()))
        .map(String::from)
    else {
        println!("dm filter fail no keyword");
        return false;
    };
    let rules = [BlockRule::new(BlockKind::Keyword, keyword.clone())];
    let filter = CompiledFilter::new(&danmaku_filter::filter_rules(
        &rules,
        &DanmakuSettings::default(),
    ));
    let out = danmaku_layer::layout_filtered(all.to_vec(), &filter, cache, cfg, render);
    let lower = keyword.to_lowercase();
    let leaked = out
        .items
        .iter()
        .filter(|p| p.text.to_lowercase().contains(&lower))
        .count();
    if out.blocked.keyword == 0 || leaked > 0 {
        println!(
            "dm filter fail keyword blocked={} leaked={leaked}",
            out.blocked.keyword
        );
        return false;
    }
    // The viewer's own comment passes the same keyword rule and is placed.
    let Some(first) = all
        .iter()
        .find(|d| d.text.to_lowercase().contains(&lower))
        .cloned()
    else {
        println!("dm filter fail no keyword source");
        return false;
    };
    let own_id = all
        .iter()
        .map(|d| d.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let mut with_own = all.to_vec();
    with_own.push(Danmaku {
        id: own_id,
        own: true,
        ..first
    });
    let own_out = danmaku_layer::layout_filtered(with_own, &filter, cache, cfg, render);
    let own_placed = own_out
        .items
        .iter()
        .filter(|p| p.id == own_id && p.own)
        .count();
    if own_placed != 1 || own_out.blocked.keyword != out.blocked.keyword {
        println!(
            "dm filter fail own placed={own_placed} blocked={} want={}",
            own_out.blocked.keyword, out.blocked.keyword
        );
        return false;
    }
    let level = CompiledFilter::new(&danmaku_filter::filter_rules(
        &[],
        &DanmakuSettings {
            block_level: danmaku_settings::BLOCK_LEVEL_MAX,
            ..DanmakuSettings::default()
        },
    ));
    let (_, level_counts) = level.apply(all.to_vec());
    let min_w = all.iter().map(|d| d.weight).min().unwrap_or(0);
    let max_w = all.iter().map(|d| d.weight).max().unwrap_or(0);
    let with_hash = all.iter().filter(|d| !d.mid_hash.is_empty()).count();
    println!(
        "dm filter ok keyword_blocked={} own_kept=1 placed={} default_placed={placed} level10_blocked={} weight={min_w}..{max_w} mid_hash={with_hash}/{}",
        out.blocked.keyword,
        out.placed,
        level_counts.level,
        all.len()
    );
    true
}

fn triplicate_segments(items: &[Danmaku]) -> Vec<Danmaku> {
    let mut out = Vec::with_capacity(items.len().saturating_mul(3));
    for k in 0..3u32 {
        let id_off = u64::from(k) * 1_000_000_000_000;
        let t_off = k.saturating_mul(SEGMENT_MS);
        for d in items {
            let mut copy = d.clone();
            copy.id = d.id.saturating_add(id_off);
            copy.time_ms = d.time_ms.saturating_add(t_off);
            out.push(copy);
        }
    }
    out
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
