//! Share links for the detail page's share menu. Pure functions; no
//! tracking parameters (`share_source` etc.) are ever added.

use bili_api::VideoPage;

/// `https://www.bilibili.com/video/<bvid>`, plus `p=N` when `page > 1` and
/// `t=<secs>` when `t > 0` (joined with `?` / `&`).
pub fn video_link(bvid: &str, page: u32, t: u64) -> String {
    let mut url = format!("https://www.bilibili.com/video/{bvid}");
    let mut sep = '?';
    if page > 1 {
        url.push(sep);
        url.push_str(&format!("p={page}"));
        sep = '&';
    }
    if t > 0 {
        url.push(sep);
        url.push_str(&format!("t={t}"));
    }
    url
}

/// `https://www.bilibili.com/bangumi/play/ep<ep_id>`, plus `?t=<secs>` when `t > 0`.
pub fn pgc_link(ep_id: u64, t: u64) -> String {
    if t > 0 {
        format!("https://www.bilibili.com/bangumi/play/ep{ep_id}?t={t}")
    } else {
        format!("https://www.bilibili.com/bangumi/play/ep{ep_id}")
    }
}

/// 1-based part number of `cid` in a multi-part archive; 1 for single-part
/// archives and unknown cids (season episodes are separate archives).
pub fn part_number(pages: &[VideoPage], cid: u64) -> u32 {
    if pages.len() <= 1 {
        return 1;
    }
    pages
        .iter()
        .position(|p| p.cid == cid)
        .map(|i| {
            let page = pages[i].page;
            if page > 0 { page } else { i as u32 + 1 }
        })
        .unwrap_or(1)
}

/// Whole seconds of a playback position; unknown / negative / non-finite
/// positions count as 0 (no `t`).
pub fn whole_secs(pos: Option<f64>) -> u64 {
    match pos {
        Some(p) if p.is_finite() && p > 0.0 => p.floor() as u64,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BV: &str = "BV1GJ411x7h7";

    fn page(page: u32, cid: u64) -> VideoPage {
        VideoPage {
            page,
            cid,
            part: String::new(),
            duration: 0,
            width: 0,
            height: 0,
        }
    }

    #[test]
    fn single_part_link_has_no_query() {
        assert_eq!(
            video_link(BV, 1, 0),
            "https://www.bilibili.com/video/BV1GJ411x7h7"
        );
    }

    #[test]
    fn later_part_adds_p() {
        assert_eq!(
            video_link(BV, 2, 0),
            "https://www.bilibili.com/video/BV1GJ411x7h7?p=2"
        );
    }

    #[test]
    fn time_link_adds_t_and_skips_zero() {
        assert_eq!(
            video_link(BV, 1, 83),
            "https://www.bilibili.com/video/BV1GJ411x7h7?t=83"
        );
        assert!(!video_link(BV, 1, 0).contains("t="));
    }

    #[test]
    fn p_and_t_coexist() {
        assert_eq!(
            video_link(BV, 3, 10),
            "https://www.bilibili.com/video/BV1GJ411x7h7?p=3&t=10"
        );
    }

    #[test]
    fn whole_secs_floors_and_defaults_to_zero() {
        assert_eq!(whole_secs(Some(83.9)), 83);
        assert_eq!(whole_secs(Some(0.4)), 0);
        assert_eq!(whole_secs(Some(-1.0)), 0);
        assert_eq!(whole_secs(Some(f64::NAN)), 0);
        assert_eq!(whole_secs(None), 0);
    }

    #[test]
    fn part_number_follows_cid() {
        assert_eq!(part_number(&[page(1, 10)], 10), 1);
        let pages = [page(1, 10), page(2, 20), page(3, 30)];
        assert_eq!(part_number(&pages, 20), 2);
        assert_eq!(part_number(&pages, 30), 3);
        assert_eq!(part_number(&pages, 99), 1, "unknown cid");
    }

    #[test]
    fn pgc_link_formats_and_round_trips_through_parse_input() {
        use bili_api::{ParsedInput, PgcId, PgcRef, parse_input};

        let plain = pgc_link(3001, 0);
        assert_eq!(plain, "https://www.bilibili.com/bangumi/play/ep3001");
        assert_eq!(
            parse_input(&plain),
            Some(ParsedInput::Pgc(PgcRef {
                id: PgcId::Episode(3001),
                start: None,
            }))
        );

        let timed = pgc_link(3001, 83);
        assert_eq!(timed, "https://www.bilibili.com/bangumi/play/ep3001?t=83");
        assert_eq!(
            parse_input(&timed),
            Some(ParsedInput::Pgc(PgcRef {
                id: PgcId::Episode(3001),
                start: Some(83.0),
            }))
        );
    }
}
