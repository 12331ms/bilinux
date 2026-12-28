//! Feed-card stats row: one `StatIcon` + number label per enabled
//! [`CardStat`], in the configured order. Items the bound entry lacks
//! create no widgets; an empty row hides itself. Labels ellipsize on a
//! single line so the row's minimum width stays far below the card width
//! (the row never widens the card or changes the column count).

use std::cell::RefCell;

use bili_api::FeedItem;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::appearance::CardStat;
use crate::feed_model::{format_card_pubdate, format_views};
use crate::widgets::stat_icon::{StatGlyph, StatIcon};

/// Gap between items.
const ITEM_SPACING: i32 = 12;
/// Gap between an icon and its label.
const ICON_GAP: i32 = 4;

/// Display texts for `order`, skipping items `item` does not carry.
/// `now` / `utc_offset` feed the relative publish time.
pub fn stat_entries(
    order: &[CardStat],
    item: &FeedItem,
    now: i64,
    utc_offset: i64,
) -> Vec<(CardStat, String)> {
    order
        .iter()
        .filter_map(|&stat| {
            let text = match stat {
                CardStat::View => Some(format_views(item.view)),
                CardStat::Danmaku => item.danmaku.map(format_views),
                CardStat::Like => item.like.map(format_views),
                CardStat::Pubdate => format_card_pubdate(item.pubdate, now, utc_offset),
            }?;
            Some((stat, text))
        })
        .collect()
}

fn glyph(stat: CardStat) -> StatGlyph {
    match stat {
        CardStat::View => StatGlyph::Play,
        CardStat::Danmaku => StatGlyph::Danmaku,
        CardStat::Like => StatGlyph::Like,
        CardStat::Pubdate => StatGlyph::Clock,
    }
}

/// Current unix time and the local UTC offset (seconds east).
pub fn local_now() -> (i64, i64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let offset = glib::DateTime::now_local().map_or(0, |d| d.utc_offset().as_seconds());
    (now, offset)
}

struct Slot {
    item: gtk4::Box,
    icon: StatIcon,
    label: gtk4::Label,
}

impl Slot {
    fn new() -> Self {
        let icon = StatIcon::new(StatGlyph::Play);
        let label = gtk4::Label::builder()
            .single_line_mode(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .build();
        let item = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(ICON_GAP)
            .build();
        item.append(&icon);
        item.append(&label);
        Self { item, icon, label }
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct StatsRow {
        /// Item widgets reused across binds; only the first
        /// `entries.len()` are parented.
        pub(super) slots: RefCell<Vec<Slot>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for StatsRow {
        const NAME: &'static str = "BilinuxStatsRow";
        type Type = super::StatsRow;
        type ParentType = gtk4::Box;
    }

    impl ObjectImpl for StatsRow {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_spacing(ITEM_SPACING);
            obj.set_halign(gtk4::Align::Start);
            obj.add_css_class("dim-label");
            obj.set_visible(false);
        }
    }

    impl WidgetImpl for StatsRow {}
    impl BoxImpl for StatsRow {}
}

glib::wrapper! {
    pub struct StatsRow(ObjectSubclass<imp::StatsRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl StatsRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Show `order` for `item` at the current time.
    pub fn show_item(&self, order: &[CardStat], item: &FeedItem) {
        let (now, offset) = local_now();
        self.set_entries(&stat_entries(order, item, now, offset));
    }

    /// Replace the row content; hides the row when `entries` is empty.
    pub fn set_entries(&self, entries: &[(CardStat, String)]) {
        let mut slots = self.imp().slots.borrow_mut();
        while slots.len() < entries.len() {
            let slot = Slot::new();
            slots.push(slot);
        }
        for (i, slot) in slots.iter().enumerate() {
            match entries.get(i) {
                Some((stat, text)) => {
                    slot.icon.set_glyph(glyph(*stat));
                    if slot.label.label() != text.as_str() {
                        slot.label.set_label(text);
                    }
                    if slot.item.parent().is_none() {
                        self.append(&slot.item);
                    }
                }
                None => {
                    if slot.item.parent().is_some() {
                        self.remove(&slot.item);
                    }
                }
            }
        }
        self.set_visible(!entries.is_empty());
    }

    /// Clear the row (unbind).
    pub fn clear(&self) {
        self.set_entries(&[]);
    }
}

impl Default for StatsRow {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> FeedItem {
        FeedItem {
            bvid: "BV1x".into(),
            cid: 0,
            title: String::new(),
            owner_name: String::new(),
            owner_mid: 0,
            cover: String::new(),
            duration: 0,
            view: 123_456,
            danmaku: Some(789),
            like: None,
            pubdate: 0,
            rank: None,
            dislike: None,
        }
    }

    #[test]
    fn entries_follow_order_and_skip_missing() {
        let order = [
            CardStat::Pubdate,
            CardStat::Like,
            CardStat::Danmaku,
            CardStat::View,
        ];
        let got = stat_entries(&order, &item(), 1_000_000, 0);
        assert_eq!(
            got,
            [
                (CardStat::Danmaku, "789".to_owned()),
                (CardStat::View, "12.3万".to_owned()),
            ],
            "no like, pubdate <= 0 is missing"
        );
        let mut it = item();
        it.like = Some(0);
        it.pubdate = 1_000_000 - 120;
        let got = stat_entries(&[CardStat::Pubdate, CardStat::Like], &it, 1_000_000, 0);
        assert_eq!(
            got,
            [
                (CardStat::Pubdate, "2分钟前".to_owned()),
                (CardStat::Like, "0".to_owned()),
            ]
        );
        assert!(stat_entries(&[], &it, 1_000_000, 0).is_empty());
    }
}
