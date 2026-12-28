//! 「播放全部」 play queue: the playable videos of a favourite folder or
//! the watch-later list, in the order the page showed them (current sort,
//! keyword, chip). Built once when 「播放全部」 is pressed; the detail page
//! keeps it and walks it at each end of file
//! (`playback_mode::next_in_queue`). Pure data, no GTK. Contracts:

use bili_api::{CollectionArchive, FavResourceItem, ParsedInput, ToviewItem, VideoId, parse_input};

/// At most this many items go into one queue; the rest are dropped.
pub const QUEUE_MAX: usize = 1000;

/// Server `type` of a UGC video inside a favourite folder.
const FAV_TYPE_VIDEO: i64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueItem {
    pub bvid: String,
    pub title: String,
    /// Seconds; 0 when unknown (the row hides it).
    pub duration: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayQueue {
    /// 「收藏夹：xx」 / 「稍后再看」, plus 「（前 1000 条）」 when cut.
    pub title: String,
    pub items: Vec<QueueItem>,
    /// The item last opened from the queue (start, advance or jump); the
    /// archive playing is always this item (see [`after_switch`]).
    pub pos: usize,
}

impl PlayQueue {
    /// `None` when nothing is playable. Over [`QUEUE_MAX`] items are cut
    /// and the title says so.
    pub fn new(title: &str, mut items: Vec<QueueItem>) -> Option<Self> {
        if items.is_empty() {
            return None;
        }
        let mut title = title.to_owned();
        if items.len() > QUEUE_MAX {
            tracing::debug!(
                items = items.len(),
                kept = QUEUE_MAX,
                "play queue truncated"
            );
            items.truncate(QUEUE_MAX);
            title.push_str(&format!("（前 {QUEUE_MAX} 条）"));
        }
        Some(Self {
            title,
            items,
            pos: 0,
        })
    }

    /// 「播放列表 n / N」 (1-based).
    pub fn header_label(&self) -> String {
        format!("播放列表 {} / {}", self.pos + 1, self.items.len())
    }
}

/// Queue bookkeeping once a switch succeeded. `queue_index`: the queue
/// item the switch opened (moves `pos`). Any other switch to a new
/// archive (related, season episode, link, autoplay related after the
/// queue ended) leaves the queue: it is dropped and the page acts as a
/// single-video open from then on. A part switch of the same archive
/// keeps it.
pub fn after_switch(queue: &mut Option<PlayQueue>, new_archive: bool, queue_index: Option<usize>) {
    match queue_index {
        Some(index) => {
            if let Some(queue) = queue.as_mut()
                && index < queue.items.len()
            {
                queue.pos = index;
            }
        }
        None if new_archive && queue.take().is_some() => {
            tracing::debug!("left the play queue");
        }
        None => {}
    }
}

/// The BV id of a BV input; `av…` inputs are not queued (switching needs
/// a BV id).
fn bvid_of(input: &str) -> Option<String> {
    match parse_input(input)? {
        ParsedInput::Video(r) => match r.id {
            VideoId::Bvid(bvid) => Some(bvid),
            VideoId::Aid(_) => None,
        },
        _ => None,
    }
}

fn clamp_secs(secs: i64) -> u32 {
    u32::try_from(secs.max(0)).unwrap_or(u32::MAX)
}

/// Favourite rows that can be queued: UGC videos (`type == 2`), not
/// expired, with a BV id.
pub fn from_fav(items: &[FavResourceItem]) -> Vec<QueueItem> {
    items
        .iter()
        .filter(|item| fav_queueable(item))
        .filter_map(|item| {
            Some(QueueItem {
                bvid: bvid_of(&item.input)?,
                title: item.title.clone(),
                duration: clamp_secs(item.duration),
            })
        })
        .collect()
}

/// A favourite row [`from_fav`] may keep (before the BV check).
pub fn fav_queueable(item: &FavResourceItem) -> bool {
    item.resource_type == FAV_TYPE_VIDEO && !item.invalid && item.playable()
}

/// A watch-later row [`from_later`] keeps.
pub fn later_queueable(item: &ToviewItem) -> bool {
    bvid_of(&item.input).is_some()
}

/// Watch-later rows with a BV id.
pub fn from_later(items: &[ToviewItem]) -> Vec<QueueItem> {
    items
        .iter()
        .filter_map(|item| {
            Some(QueueItem {
                bvid: bvid_of(&item.input)?,
                title: item.title.clone(),
                duration: clamp_secs(item.duration),
            })
        })
        .collect()
}

/// A collection archive row [`from_collection`] keeps.
pub fn collection_queueable(item: &CollectionArchive) -> bool {
    bvid_of(&item.bvid).is_some()
}

/// Season / series rows with a BV id, keeping display order.
pub fn from_collection(items: &[CollectionArchive]) -> Vec<QueueItem> {
    items
        .iter()
        .filter_map(|item| {
            Some(QueueItem {
                bvid: bvid_of(&item.bvid)?,
                title: item.title.clone(),
                duration: item.duration,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BV1: &str = "BV1xx411c7mD";
    const BV2: &str = "BV1GJ411x7h7";

    fn fav(input: &str, resource_type: i64, invalid: bool) -> FavResourceItem {
        FavResourceItem {
            title: format!("t {input}"),
            cover: String::new(),
            input: input.into(),
            aid: 1,
            resource_type,
            invalid,
            duration: 90,
            upper_name: String::new(),
            play_count: 0,
            fav_time: 0,
        }
    }

    fn later(input: &str) -> ToviewItem {
        ToviewItem {
            title: format!("t {input}"),
            cover: String::new(),
            input: input.into(),
            aid: 1,
            owner_name: String::new(),
            add_at: 0,
            progress: 0,
            duration: -3,
        }
    }

    fn item(bvid: &str) -> QueueItem {
        QueueItem {
            bvid: bvid.into(),
            title: bvid.into(),
            duration: 0,
        }
    }

    #[test]
    fn fav_keeps_only_valid_ugc_with_a_bvid() {
        let rows = vec![
            fav(BV1, 2, false),
            fav(BV2, 2, true),
            fav("BV1Ab411c7mE", 12, false),
            fav("av10", 2, false),
            fav("", 2, false),
        ];
        let q = from_fav(&rows);
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].bvid, BV1);
        assert_eq!(q[0].title, format!("t {BV1}"));
        assert_eq!(q[0].duration, 90);
    }

    #[test]
    fn later_keeps_bvid_rows_in_order() {
        let q = from_later(&[later(BV2), later("av5"), later(BV1)]);
        let ids: Vec<&str> = q.iter().map(|i| i.bvid.as_str()).collect();
        assert_eq!(ids, [BV2, BV1]);
        assert_eq!(q[0].duration, 0, "negative duration clamps to 0");
    }

    #[test]
    fn switch_to_a_non_queue_archive_leaves_the_queue() {
        let mut q = PlayQueue::new("稍后再看", vec![item(BV1), item(BV2)]);
        after_switch(&mut q, true, None);
        assert!(q.is_none(), "related / episode / link drops the queue");
        let mut none: Option<PlayQueue> = None;
        after_switch(&mut none, true, None);
        assert!(none.is_none());
    }

    #[test]
    fn part_switch_and_queue_steps_keep_the_queue() {
        let mut q = PlayQueue::new("稍后再看", vec![item(BV1), item(BV2)]);
        after_switch(&mut q, false, None);
        assert_eq!(q.as_ref().map(|q| q.pos), Some(0), "part switch keeps it");
        after_switch(&mut q, true, Some(1));
        assert_eq!(q.as_ref().map(|q| q.pos), Some(1), "queue step moves pos");
        after_switch(&mut q, false, Some(0));
        assert_eq!(q.as_ref().map(|q| q.pos), Some(0), "wrap to own P1");
        after_switch(&mut q, true, Some(9));
        assert_eq!(q.as_ref().map(|q| q.pos), Some(0), "out of range ignored");
    }

    fn archive(bvid: &str, duration: u32) -> CollectionArchive {
        CollectionArchive {
            aid: 1,
            bvid: bvid.into(),
            title: format!("t {bvid}"),
            cover: String::new(),
            duration,
            view: 0,
            danmaku: None,
            pubdate: 0,
        }
    }

    #[test]
    fn collection_keeps_valid_bvid_rows_in_order() {
        let rows = [
            archive(BV2, 120),
            archive("", 30),
            archive("av5", 45),
            archive(BV1, 90),
        ];
        assert!(collection_queueable(&rows[0]));
        assert!(!collection_queueable(&rows[1]));
        assert!(!collection_queueable(&rows[2]));
        let q = from_collection(&rows);
        let ids: Vec<&str> = q.iter().map(|i| i.bvid.as_str()).collect();
        assert_eq!(ids, [BV2, BV1]);
        assert_eq!(q[0].duration, 120);
        assert_eq!(q[1].duration, 90);
        let many: Vec<QueueItem> = (0..QUEUE_MAX + 5).map(|_| item(BV1)).collect();
        let truncated = PlayQueue::new("合集：x", many).expect("queue");
        assert_eq!(truncated.items.len(), QUEUE_MAX);
        assert_eq!(truncated.title, "合集：x（前 1000 条）");
    }

    #[test]
    fn new_rejects_empty_and_truncates() {
        assert!(PlayQueue::new("稍后再看", Vec::new()).is_none());
        let q = PlayQueue::new("稍后再看", vec![item(BV1), item(BV2)]).expect("queue");
        assert_eq!(q.title, "稍后再看");
        assert_eq!(q.pos, 0);
        assert_eq!(q.header_label(), "播放列表 1 / 2");
        let many: Vec<QueueItem> = (0..QUEUE_MAX + 5).map(|_| item(BV1)).collect();
        let q = PlayQueue::new("收藏夹：x", many).expect("queue");
        assert_eq!(q.items.len(), QUEUE_MAX);
        assert_eq!(q.title, "收藏夹：x（前 1000 条）");
        let exact: Vec<QueueItem> = (0..QUEUE_MAX).map(|_| item(BV1)).collect();
        let q = PlayQueue::new("收藏夹：x", exact).expect("queue");
        assert_eq!(q.title, "收藏夹：x", "exactly the limit is not cut");
    }
}
