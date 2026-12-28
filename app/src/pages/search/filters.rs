//! Filter dropdown options of the search tabs and their mapping to API
//! parameters. Pure: the dropdown index is the only input besides the
//! clock, so every mapping is unit-tested.

use bili_api::{ArticleOrder, SearchDuration, SearchOrder, UserOrder, UserType};

pub const VIDEO_ORDERS: [(&str, SearchOrder); 5] = [
    ("综合排序", SearchOrder::TotalRank),
    ("最多播放", SearchOrder::Click),
    ("最新发布", SearchOrder::Pubdate),
    ("最多弹幕", SearchOrder::Dm),
    ("最多收藏", SearchOrder::Stow),
];

pub const VIDEO_DURATIONS: [(&str, SearchDuration); 5] = [
    ("全部时长", SearchDuration::All),
    ("10 分钟以下", SearchDuration::Under10),
    ("10-30 分钟", SearchDuration::Min10To30),
    ("30-60 分钟", SearchDuration::Min30To60),
    ("60 分钟以上", SearchDuration::Over60),
];

/// Publish-date presets: label and how many days before today the window
/// starts (`None` = any time).
pub const VIDEO_DATES: [(&str, Option<i64>); 4] = [
    ("全部日期", None),
    ("最近一天", Some(0)),
    ("最近一周", Some(6)),
    ("最近半年", Some(179)),
];

/// Zone filter: the web search page's list of *old* zone ids (`tids`; not
/// the new ids of the home 分区 tab). 0 = all zones (not sent).
pub const VIDEO_ZONES: [(&str, u32); 22] = [
    ("全部分区", 0),
    ("动画", 1),
    ("番剧", 13),
    ("国创", 167),
    ("音乐", 3),
    ("舞蹈", 129),
    ("游戏", 4),
    ("知识", 36),
    ("科技", 188),
    ("运动", 234),
    ("汽车", 223),
    ("生活", 160),
    ("美食", 221),
    ("动物", 217),
    ("鬼畜", 119),
    ("时尚", 115),
    ("资讯", 202),
    ("娱乐", 5),
    ("影视", 181),
    ("纪录", 177),
    ("电影", 23),
    ("电视", 11),
];

pub const USER_ORDERS: [(&str, UserOrder); 4] = [
    ("默认排序", UserOrder::Default),
    ("粉丝从多到少", UserOrder::FansDesc),
    ("粉丝从少到多", UserOrder::FansAsc),
    ("等级从高到低", UserOrder::LevelDesc),
];

pub const USER_TYPES: [(&str, UserType); 3] = [
    ("全部用户", UserType::All),
    ("UP 主", UserType::Up),
    ("认证用户", UserType::Verified),
];

pub const ARTICLE_ORDERS: [(&str, ArticleOrder); 3] = [
    ("综合排序", ArticleOrder::TotalRank),
    ("最新发布", ArticleOrder::Pubdate),
    ("最多阅读", ArticleOrder::Click),
];

/// Sub-view of the live search tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveType {
    Room,
    User,
}

pub const LIVE_TYPES: [(&str, LiveType); 2] =
    [("直播间", LiveType::Room), ("主播", LiveType::User)];

/// Labels of an option table, for `DropDown::from_strings`.
pub fn labels<T>(options: &[(&'static str, T)]) -> Vec<&'static str> {
    options.iter().map(|(label, _)| *label).collect()
}

/// Value at dropdown index `selected`; out of range (incl.
/// `GTK_INVALID_LIST_POSITION`) falls back to the first option.
pub fn pick<T: Copy>(options: &[(&'static str, T)], selected: u32) -> T {
    options
        .get(selected as usize)
        .or_else(|| options.first())
        .map(|(_, value)| *value)
        .expect("option tables are non-empty")
}

/// Publish-time window for a date preset, in Unix seconds, computed at
/// request time: from local midnight `days_back` days before today to
/// today 23:59:59 local. `utc_offset` is seconds east of UTC at `now`.
pub fn pubtime_window(days_back: Option<i64>, now: i64, utc_offset: i64) -> Option<(i64, i64)> {
    let back = days_back?;
    let today = (now + utc_offset).div_euclid(86_400);
    let begin = (today - back) * 86_400 - utc_offset;
    let end = (today + 1) * 86_400 - utc_offset - 1;
    Some((begin, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CST: i64 = 8 * 3600;

    #[test]
    fn pick_maps_indexes_and_falls_back() {
        assert_eq!(pick(&VIDEO_ORDERS, 3), SearchOrder::Dm);
        assert_eq!(pick(&VIDEO_ORDERS, 4), SearchOrder::Stow);
        assert_eq!(pick(&VIDEO_ORDERS, u32::MAX), SearchOrder::TotalRank);
        assert_eq!(pick(&VIDEO_DURATIONS, 4), SearchDuration::Over60);
        assert_eq!(pick(&VIDEO_ZONES, 0), 0, "全部 is not sent");
        assert_eq!(pick(&VIDEO_ZONES, 6), 4, "游戏 is old zone 4");
        assert_eq!(pick(&USER_ORDERS, 2), UserOrder::FansAsc);
        assert_eq!(pick(&USER_TYPES, 2), UserType::Verified);
        assert_eq!(pick(&ARTICLE_ORDERS, 2), ArticleOrder::Click);
        assert_eq!(
            labels(&ARTICLE_ORDERS),
            ["综合排序", "最新发布", "最多阅读"]
        );
        assert_eq!(pick(&LIVE_TYPES, 0), LiveType::Room);
        assert_eq!(pick(&LIVE_TYPES, 1), LiveType::User);
        assert_eq!(pick(&LIVE_TYPES, u32::MAX), LiveType::Room);
        assert_eq!(labels(&LIVE_TYPES), ["直播间", "主播"]);
    }

    #[test]
    fn pubtime_windows_start_at_local_midnight() {
        // 2026-11-23 15:30:00 CST = 07:30:00 UTC.
        let now = 1_795_419_000;
        let midnight = now - (15 * 3600 + 30 * 60);
        let end = midnight + 86_400 - 1;
        assert_eq!(pubtime_window(None, now, CST), None);
        assert_eq!(pubtime_window(Some(0), now, CST), Some((midnight, end)));
        assert_eq!(
            pubtime_window(Some(6), now, CST),
            Some((midnight - 6 * 86_400, end))
        );
        assert_eq!(
            pubtime_window(Some(179), now, CST),
            Some((midnight - 179 * 86_400, end))
        );
        // Just after local midnight the window is the new day.
        assert_eq!(
            pubtime_window(Some(0), midnight + 1, CST),
            Some((midnight, end))
        );
        assert_eq!(
            pubtime_window(Some(0), midnight - 1, CST),
            Some((midnight - 86_400, midnight - 1))
        );
    }
}
