//! Live Super Chat set for the chat panel strip: dedupe, withdraw, expiry and
//! the page cursor. Pure logic; callers pass UNIX seconds, nothing here reads
//! a clock.
//!
//! Expiry follows the server's wall-clock `end_time`. It only decides when a
//! card leaves the strip, never any danmaku position (`frame-pacing.md`
//! rule 2 is about the danmaku layer).

use bili_api::LiveSuperChatItem;
use bili_live::LiveSuperChat;

/// One strip card / chat row source. `Debug` hides the user data.
#[derive(Clone, PartialEq, Eq)]
pub struct ScCard {
    pub id: u64,
    pub uname: String,
    pub face: String,
    pub price: u32,
    pub message: String,
    pub start_time: i64,
    pub end_time: i64,
}

impl std::fmt::Debug for ScCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScCard")
            .field("id", &self.id)
            .field("price", &self.price)
            .field("end_time", &self.end_time)
            .finish_non_exhaustive()
    }
}

impl From<&LiveSuperChat> for ScCard {
    fn from(sc: &LiveSuperChat) -> Self {
        Self {
            id: sc.id,
            uname: sc.uname.clone(),
            face: sc.face.clone(),
            price: sc.price,
            message: sc.message.clone(),
            start_time: sc.start_time,
            end_time: sc.end_time,
        }
    }
}

impl From<&LiveSuperChatItem> for ScCard {
    fn from(sc: &LiveSuperChatItem) -> Self {
        Self {
            id: sc.id,
            uname: sc.uname.clone(),
            face: sc.face.clone(),
            price: sc.price,
            message: sc.message.clone(),
            start_time: sc.start_time,
            end_time: sc.end_time,
        }
    }
}

/// Live Super Chats ordered by `(start_time, id)`, plus the card on show.
///
/// Invariant: `current` is `Some` exactly when there are cards, except right
/// after non-jumping inserts (see [`ScSet::ensure_current`]).
#[derive(Debug, Default)]
pub struct ScSet {
    cards: Vec<ScCard>,
    current: Option<u64>,
}

impl ScSet {
    /// Adds a card. Returns false (and changes nothing) for a duplicate `id`
    /// or a card already expired at `now`. `jump` shows the new card (live
    /// SCs); snapshot inserts pass false and call [`Self::ensure_current`]
    /// once afterwards.
    pub fn insert(&mut self, card: ScCard, now: i64, jump: bool) -> bool {
        if card.end_time <= now || self.cards.iter().any(|c| c.id == card.id) {
            return false;
        }
        let key = (card.start_time, card.id);
        let at = self.cards.partition_point(|c| (c.start_time, c.id) < key);
        if jump {
            self.current = Some(card.id);
        }
        self.cards.insert(at, card);
        true
    }

    /// Shows the first card when nothing is shown yet.
    pub fn ensure_current(&mut self) {
        if self.current.is_none() {
            self.current = self.cards.first().map(|c| c.id);
        }
    }

    /// Withdraws cards by id. Returns whether anything was removed.
    pub fn remove(&mut self, ids: &[u64]) -> bool {
        self.retain(|c| !ids.contains(&c.id))
    }

    /// Drops cards with `end_time <= now`.
    pub fn expire(&mut self, now: i64) -> bool {
        self.retain(|c| c.end_time > now)
    }

    /// Keeps cards matching `keep`. If the shown card goes, the card that
    /// followed it is shown, else the one before it, else nothing.
    fn retain(&mut self, keep: impl Fn(&ScCard) -> bool) -> bool {
        let before = self.cards.len();
        let cur_idx = self.index();
        // Surviving cards that were before the shown one.
        let kept_before = cur_idx.map(|i| self.cards[..i].iter().filter(|c| keep(c)).count());
        let cur_kept = cur_idx.is_some_and(|i| keep(&self.cards[i]));
        self.cards.retain(|c| keep(c));
        if self.cards.len() == before {
            return false;
        }
        if !cur_kept {
            self.current = kept_before.and_then(|i| {
                let i = i.min(self.cards.len().checked_sub(1)?);
                Some(self.cards[i].id)
            });
        }
        true
    }

    /// Earliest `end_time`: when the expiry timer should fire next.
    pub fn next_deadline(&self) -> Option<i64> {
        self.cards.iter().map(|c| c.end_time).min()
    }

    /// Moves the page cursor by `delta`, clamped to both ends (no wrap).
    pub fn step(&mut self, delta: i32) {
        let Some(i) = self.index() else {
            return;
        };
        let last = self.cards.len() - 1;
        let to = i.saturating_add_signed(delta as isize).min(last);
        self.current = Some(self.cards[to].id);
    }

    fn index(&self) -> Option<usize> {
        let id = self.current?;
        self.cards.iter().position(|c| c.id == id)
    }

    /// `(index, card)` on show.
    pub fn current(&self) -> Option<(usize, &ScCard)> {
        let i = self.index()?;
        Some((i, &self.cards[i]))
    }

    pub fn len(&self) -> usize {
        self.cards.len()
    }

    pub fn clear(&mut self) {
        self.cards.clear();
        self.current = None;
    }
}

/// Price tier 1..=6 (web client bands: <50, <100, <500, <1000, <2000, more).
pub fn price_tier(price: u32) -> u8 {
    match price {
        0..50 => 1,
        50..100 => 2,
        100..500 => 3,
        500..1000 => 4,
        1000..2000 => 5,
        _ => 6,
    }
}

/// CSS class for a price tier (see `theme.rs`).
pub fn tier_class(price: u32) -> &'static str {
    TIER_CLASSES[usize::from(price_tier(price)) - 1]
}

pub const TIER_CLASSES: [&str; 6] = [
    "bilinux-sc-tier-1",
    "bilinux-sc-tier-2",
    "bilinux-sc-tier-3",
    "bilinux-sc-tier-4",
    "bilinux-sc-tier-5",
    "bilinux-sc-tier-6",
];

/// `¥30`.
pub fn price_text(price: u32) -> String {
    format!("¥{price}")
}

/// Remaining lifetime fraction in `[0.0, 1.0]` for the top countdown bar.
/// Pure function: callers pass UNIX milliseconds.
pub fn remaining_fraction(start_time: i64, end_time: i64, now_ms: i64) -> f64 {
    let start_ms = start_time.saturating_mul(1_000);
    let end_ms = end_time.saturating_mul(1_000);
    let total_ms = end_ms.saturating_sub(start_ms);
    if total_ms <= 0 {
        return if now_ms < end_ms { 1.0 } else { 0.0 };
    }
    (end_ms.saturating_sub(now_ms) as f64 / total_ms as f64).clamp(0.0, 1.0)
}

/// Adaptive redraw interval (ms) for the continuous subpixel countdown bar:
/// about 0.5 device pixels of travel per redraw, clamped to `[33, 5_000]` ms
/// (`<= ~30 Hz` max, `>= 0.2 Hz` min).
pub fn countdown_interval_ms(start_time: i64, end_time: i64, width_dev_px: f64) -> u64 {
    let total_ms = end_time
        .saturating_sub(start_time)
        .max(1)
        .saturating_mul(1_000) as f64;
    let half_px = (width_dev_px * 2.0).max(1.0);
    (total_ms / half_px).round().clamp(33.0, 5_000.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: u64, start: i64, end: i64) -> ScCard {
        ScCard {
            id,
            uname: String::new(),
            face: String::new(),
            price: 30,
            message: "x".into(),
            start_time: start,
            end_time: end,
        }
    }

    fn ids(s: &ScSet) -> Vec<u64> {
        s.cards.iter().map(|c| c.id).collect()
    }

    fn cur(s: &ScSet) -> Option<(usize, u64)> {
        s.current().map(|(i, c)| (i, c.id))
    }

    #[test]
    fn live_sc_insert_sorts_dedupes_and_skips_expired() {
        let mut s = ScSet::default();
        assert!(s.insert(card(3, 20, 100), 0, false));
        assert!(s.insert(card(1, 10, 100), 0, false));
        assert!(s.insert(card(2, 20, 100), 0, false), "same start → by id");
        assert_eq!(ids(&s), [1, 2, 3]);
        assert!(!s.insert(card(1, 99, 200), 0, true), "duplicate id");
        assert!(!s.insert(card(9, 0, 50), 50, true), "already expired");
        assert_eq!(s.len(), 3);
        assert_eq!(cur(&s), None);
    }

    #[test]
    fn live_sc_snapshot_does_not_jump_live_does() {
        let mut s = ScSet::default();
        s.insert(card(5, 50, 100), 0, false);
        s.insert(card(4, 40, 100), 0, false);
        s.ensure_current();
        assert_eq!(cur(&s), Some((0, 4)), "snapshot shows the first card");
        s.insert(card(6, 60, 100), 0, true);
        assert_eq!(cur(&s), Some((2, 6)), "live SC jumps to itself");
        s.insert(card(7, 10, 100), 0, false);
        s.ensure_current();
        assert_eq!(cur(&s), Some((3, 6)), "non-jumping insert keeps the card");
    }

    #[test]
    fn live_sc_remove_moves_current_to_next_then_previous() {
        let mut s = ScSet::default();
        for id in 1..=4 {
            s.insert(card(id, id as i64, 100), 0, false);
        }
        s.ensure_current();
        s.step(1);
        assert_eq!(cur(&s), Some((1, 2)));
        assert!(s.remove(&[2]));
        assert_eq!(cur(&s), Some((1, 3)), "next card");
        assert!(!s.remove(&[42]));
        assert!(s.remove(&[1]));
        assert_eq!(cur(&s), Some((0, 3)), "other removals keep the card");
        s.step(5);
        assert_eq!(cur(&s), Some((1, 4)));
        assert!(s.remove(&[4]));
        assert_eq!(cur(&s), Some((0, 3)), "previous when nothing follows");
        assert!(s.remove(&[3]));
        assert_eq!(cur(&s), None);
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn live_sc_expire_and_next_deadline() {
        let mut s = ScSet::default();
        assert_eq!(s.next_deadline(), None);
        s.insert(card(1, 0, 300), 0, true);
        s.insert(card(2, 1, 60), 0, true);
        s.insert(card(3, 2, 120), 0, false);
        assert_eq!(s.next_deadline(), Some(60), "earliest end_time");
        assert!(!s.expire(59));
        assert!(s.expire(60));
        assert_eq!(ids(&s), [1, 3]);
        assert_eq!(cur(&s), Some((1, 3)), "shown card expired → next");
        assert_eq!(s.next_deadline(), Some(120));
        assert!(s.expire(1000));
        assert_eq!((s.len(), cur(&s), s.next_deadline()), (0, None, None));
    }

    #[test]
    fn live_sc_step_clamps() {
        let mut s = ScSet::default();
        s.step(1);
        assert_eq!(cur(&s), None);
        for id in 1..=3 {
            s.insert(card(id, id as i64, 100), 0, false);
        }
        s.ensure_current();
        s.step(-1);
        assert_eq!(cur(&s), Some((0, 1)));
        s.step(1);
        s.step(1);
        s.step(1);
        assert_eq!(cur(&s), Some((2, 3)));
        s.clear();
        assert_eq!((s.len(), cur(&s)), (0, None));
    }

    #[test]
    fn live_sc_price_tiers() {
        for (price, tier) in [
            (0, 1),
            (30, 1),
            (49, 1),
            (50, 2),
            (99, 2),
            (100, 3),
            (499, 3),
            (500, 4),
            (999, 4),
            (1000, 5),
            (1999, 5),
            (2000, 6),
            (u32::MAX, 6),
        ] {
            assert_eq!(price_tier(price), tier, "{price}");
        }
        assert_eq!(tier_class(30), "bilinux-sc-tier-1");
        assert_eq!(tier_class(2000), "bilinux-sc-tier-6");
        assert_eq!(price_text(30), "¥30");
    }

    #[test]
    fn live_sc_debug_is_redacted() {
        let mut c = card(42, 0, 1);
        c.uname = "测试用户".into();
        c.message = "秘密".into();
        c.face = "https://i0.hdslb.com/f.jpg".into();
        let d = format!("{c:?}");
        assert!(d.contains("42"));
        for needle in ["测试用户", "秘密", "hdslb"] {
            assert!(!d.contains(needle), "{d}");
        }
    }

    #[test]
    fn live_sc_remaining_fraction_and_interval() {
        assert!((remaining_fraction(10, 70, 10_000) - 1.0).abs() < 1e-9);
        assert!((remaining_fraction(10, 70, 40_000) - 0.5).abs() < 1e-9);
        assert!((remaining_fraction(10, 70, 70_000) - 0.0).abs() < 1e-9);
        assert!((remaining_fraction(10, 70, 0) - 1.0).abs() < 1e-9);
        assert!((remaining_fraction(10, 70, 90_000) - 0.0).abs() < 1e-9);
        // Degenerate start == end.
        assert!((remaining_fraction(50, 50, 49_999) - 1.0).abs() < 1e-9);
        assert!((remaining_fraction(50, 50, 50_000) - 0.0).abs() < 1e-9);

        // 4 s across 480 dev px (960 half-px) -> 4 ms -> clamped up to 33 ms.
        assert_eq!(countdown_interval_ms(0, 4, 480.0), 33);
        // 60 s across 480 dev px (960 half-px) -> 62.5 ms -> 63 ms.
        assert_eq!(countdown_interval_ms(0, 60, 480.0), 63);
        // 30 min across 480 dev px (960 half-px) -> 1875 ms.
        assert_eq!(countdown_interval_ms(0, 1_800, 480.0), 1_875);
        // 2 h across 480 dev px (960 half-px) -> 7500 ms -> clamped down to 5000 ms.
        assert_eq!(countdown_interval_ms(0, 7_200, 480.0), 5_000);
    }
}
