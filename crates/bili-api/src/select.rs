//! Pure stream selection: quality fallback, codec preference, URL ranking.

use std::fmt;

use crate::playurl::{DashItem, PlayUrl};

/// Video codec as `codecid` (not the `codecs` string).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Avc = 7,
    Hevc = 12,
    Av1 = 13,
}

impl Codec {
    pub fn from_codecid(id: u32) -> Option<Self> {
        match id {
            7 => Some(Self::Avc),
            12 => Some(Self::Hevc),
            13 => Some(Self::Av1),
            _ => None,
        }
    }

    pub fn codecid(self) -> u32 {
        self as u32
    }
}

/// HDR (125) and Dolby Vision (126) are out of scope for M2 playback: no HDR
/// output, and the 10-bit 4K streams cost more than qn 120. They are only
/// picked when the caller asks for a `max_qn` at or above this value.
pub const HDR_QN_MIN: u32 = 125;
const HDR_QNS: [u32; 2] = [125, 126];

/// HDR (125) or Dolby Vision (126); not offered in quality menus.
pub fn is_hdr_qn(qn: u32) -> bool {
    HDR_QNS.contains(&qn)
}

/// Default codec order, from the M2 R9 power measurement (1080P, qn 80,
/// RTX 4060 NVDEC): CPU was equal, AV1 drew ~0.5 W more GPU power than
/// HEVC / AVC. HEVC precedes AVC at equal power for its lower bitrate.
pub const DEFAULT_CODECS: [Codec; 3] = [Codec::Hevc, Codec::Avc, Codec::Av1];

#[derive(Debug, Clone)]
pub struct Preference {
    pub max_qn: Option<u32>,
    pub codecs: Vec<Codec>,
}

impl Default for Preference {
    fn default() -> Self {
        Self {
            max_qn: None,
            codecs: DEFAULT_CODECS.to_vec(),
        }
    }
}

/// Chosen streams. `Debug` prints URL counts, not the URLs themselves.
#[derive(Clone)]
pub struct Selection {
    pub qn: u32,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: Option<f64>,
    pub video: Vec<String>,
    pub audio: Vec<String>,
}

impl fmt::Debug for Selection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Selection")
            .field("qn", &self.qn)
            .field("codec", &self.codec)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("fps", &self.fps)
            .field("video", &format!("<{} urls>", self.video.len()))
            .field("audio", &format!("<{} urls>", self.audio.len()))
            .finish()
    }
}

pub fn select(play: &PlayUrl, pref: &Preference) -> Option<Selection> {
    let dash = play.dash.as_ref()?;
    if dash.video.is_empty() {
        return None;
    }
    let qn = pick_qn(&dash.video, pref.max_qn)?;
    let item = pick_codec(&dash.video, qn, &pref.codecs)?;
    let codec = Codec::from_codecid(item.codecid)?;
    let video = url_candidates(&item.base_url, item.backup_url.as_deref().unwrap_or(&[]));
    let audio = dash
        .audio
        .as_deref()
        .and_then(pick_audio)
        .map(|a| url_candidates(&a.base_url, a.backup_url.as_deref().unwrap_or(&[])))
        .unwrap_or_default();
    Some(Selection {
        qn,
        codec,
        width: item.width,
        height: item.height,
        fps: item.frame_rate.as_deref().and_then(parse_frame_rate),
        video,
        audio,
    })
}

/// Rank `[base] + backup`: upos/bcache (`*.bilivideo.com` and not mcdn) first,
/// then mountaintoys / other, then mcdn. Same rank keeps original order.
pub fn url_candidates(base: &str, backup: &[String]) -> Vec<String> {
    let mut urls: Vec<(u8, usize, String)> = Vec::new();
    if !base.is_empty() {
        urls.push((rank_url(base), 0, base.to_owned()));
    }
    for (i, u) in backup.iter().enumerate() {
        if !u.is_empty() {
            urls.push((rank_url(u), i + 1, u.clone()));
        }
    }
    urls.sort_by_key(|(rank, orig, _)| (*rank, *orig));
    urls.into_iter().map(|(_, _, u)| u).collect()
}

pub fn parse_frame_rate(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((a, b)) = s.split_once('/') {
        let num: f64 = a.trim().parse().ok()?;
        let den: f64 = b.trim().parse().ok()?;
        if den == 0.0 {
            return None;
        }
        return Some(num / den);
    }
    s.parse().ok().filter(|v: &f64| v.is_finite() && *v > 0.0)
}

fn pick_qn(videos: &[DashItem], max_qn: Option<u32>) -> Option<u32> {
    let mut qns: Vec<u32> = videos.iter().map(|v| v.id).collect();
    qns.sort_unstable();
    qns.dedup();
    if qns.is_empty() {
        return None;
    }
    let hdr_opt_in = max_qn.is_some_and(|m| m >= HDR_QN_MIN);
    if !hdr_opt_in && qns.iter().any(|q| !HDR_QNS.contains(q)) {
        qns.retain(|q| !HDR_QNS.contains(q));
    }
    match max_qn {
        None => qns.last().copied(),
        Some(max) => qns
            .iter()
            .copied()
            .filter(|q| *q <= max)
            .max()
            .or_else(|| qns.first().copied()),
    }
}

fn pick_codec<'a>(videos: &'a [DashItem], qn: u32, codecs: &[Codec]) -> Option<&'a DashItem> {
    let same: Vec<&'a DashItem> = videos.iter().filter(|v| v.id == qn).collect();
    for codec in codecs {
        if let Some(item) = same.iter().copied().find(|v| v.codecid == codec.codecid()) {
            return Some(item);
        }
    }
    same.into_iter().next()
}

fn pick_audio(items: &[DashItem]) -> Option<&DashItem> {
    items.iter().max_by_key(|a| a.bandwidth)
}

fn rank_url(url: &str) -> u8 {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    let mcdn = host.contains("mcdn") || host.contains(".mcdn.");
    if host.ends_with(".bilivideo.com") && !mcdn && !host.contains("mcdn") {
        0
    } else if host.contains("mountaintoys") {
        1
    } else if mcdn || host.contains("mcdn") {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playurl::{Dash, PlayUrl};

    fn item(id: u32, codecid: u32, base: &str, backup: &[&str]) -> DashItem {
        DashItem {
            id,
            codecid,
            bandwidth: 1000,
            width: 1920,
            height: 1080,
            frame_rate: Some("30".into()),
            base_url: base.into(),
            backup_url: Some(backup.iter().map(|s| (*s).to_owned()).collect()),
        }
    }

    fn play(video: Vec<DashItem>, audio: Option<Vec<DashItem>>) -> PlayUrl {
        PlayUrl {
            dash: Some(Dash { video, audio }),
            support_formats: Vec::new(),
        }
    }

    #[test]
    fn select_quality_falls_back_to_highest_not_above_max() {
        let p = play(
            vec![
                item(80, 7, "https://a/v", &[]),
                item(32, 7, "https://a/v", &[]),
                item(16, 7, "https://a/v", &[]),
            ],
            None,
        );
        let s = select(
            &p,
            &Preference {
                max_qn: Some(64),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(s.qn, 32);
        let s = select(
            &p,
            &Preference {
                max_qn: Some(8),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(s.qn, 16);
        let s = select(&p, &Preference::default()).unwrap();
        assert_eq!(s.qn, 80);
    }

    #[test]
    fn codec_falls_back_hevc_avc_av1() {
        let all = play(
            vec![
                item(80, 7, "https://a/avc", &[]),
                item(80, 12, "https://a/hevc", &[]),
                item(80, 13, "https://a/av1", &[]),
            ],
            None,
        );
        let s = select(&all, &Preference::default()).unwrap();
        assert_eq!(s.codec, Codec::Hevc);
        let s = select(
            &all,
            &Preference {
                codecs: vec![Codec::Avc],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(s.codec, Codec::Avc);
        let p = play(
            vec![
                item(80, 7, "https://a/avc", &[]),
                item(80, 13, "https://a/av1", &[]),
            ],
            None,
        );
        let s = select(&p, &Preference::default()).unwrap();
        assert_eq!(s.codec, Codec::Avc);
        let p = play(vec![item(80, 13, "https://a/av1", &[])], None);
        let s = select(&p, &Preference::default()).unwrap();
        assert_eq!(s.codec, Codec::Av1);
    }

    #[test]
    fn hdr_and_dolby_vision_need_explicit_qn() {
        let p = play(
            vec![
                item(126, 12, "https://a/dv", &[]),
                item(125, 12, "https://a/hdr", &[]),
                item(120, 13, "https://a/4k", &[]),
                item(80, 13, "https://a/1080", &[]),
            ],
            None,
        );
        let qn = |max_qn| {
            select(
                &p,
                &Preference {
                    max_qn,
                    ..Default::default()
                },
            )
            .unwrap()
            .qn
        };
        assert_eq!(qn(None), 120);
        assert_eq!(qn(Some(120)), 120);
        assert_eq!(qn(Some(125)), 125);
        assert_eq!(qn(Some(126)), 126);
        assert_eq!(qn(Some(127)), 126);
    }

    #[test]
    fn hdr_only_streams_still_play() {
        let p = play(vec![item(126, 12, "https://a/dv", &[])], None);
        let s = select(&p, &Preference::default()).unwrap();
        assert_eq!(s.qn, 126);
    }

    #[test]
    fn no_audio_track_yields_empty_audio() {
        let p = play(vec![item(32, 7, "https://a/v", &[])], None);
        let s = select(&p, &Preference::default()).unwrap();
        assert!(s.audio.is_empty());
    }

    #[test]
    fn url_candidates_rank_upos_then_mountaintoys_then_mcdn() {
        let mcdn = "https://xy.mcdn.bilivideo.cn:8082/v1/resource/test.m4s?e=test";
        let toys = "https://foo.edge.mountaintoys.cn:4483/test.m4s?e=test";
        let upos = "https://upos-sz-mirrorcos.bilivideo.com/test.m4s?e=test";
        let ranked = url_candidates(mcdn, &[toys.to_owned(), upos.to_owned()]);
        assert_eq!(ranked[0], upos);
        assert_eq!(ranked[1], toys);
        assert_eq!(ranked[2], mcdn);
    }

    #[test]
    fn parse_frame_rate_forms() {
        assert_eq!(parse_frame_rate("29.963"), Some(29.963));
        let ratio = parse_frame_rate("30000/1001").unwrap();
        assert!((ratio - 30000.0 / 1001.0).abs() < 1e-9);
        assert_eq!(parse_frame_rate(""), None);
        assert_eq!(parse_frame_rate("  "), None);
    }

    #[test]
    fn selection_debug_hides_urls() {
        let p = play(
            vec![item(
                32,
                7,
                "https://upos-sz-mirrorcos.bilivideo.com/test.m4s?e=test",
                &[],
            )],
            None,
        );
        let s = select(&p, &Preference::default()).unwrap();
        let d = format!("{s:?}");
        assert!(!d.contains("e=test"), "{d}");
    }
}
