//! Watch-history list item object (`HistoryObject`), section model, and `LibraryRow` binder.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

use gtk4::gio;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::cover_cache::CoverCache;
use crate::widgets::library_row::LibraryRow;

pub const BUSY: &str = "busy";

// gio list-store item wrapping a bili_api::HistoryItem.
glib::wrapper! {
    pub struct HistoryObject(ObjectSubclass<imp::HistoryObjectImp>);
}

mod imp {
    use super::*;

    pub struct HistoryObjectImp {
        pub item: OnceCell<bili_api::HistoryItem>,
        pub busy: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HistoryObjectImp {
        type ParentType = glib::Object;
        type Type = super::HistoryObject;
        const NAME: &'static str = "BilinuxHistoryObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
                busy: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for HistoryObjectImp {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| vec![glib::ParamSpecBoolean::builder(BUSY).read_only().build()])
        }

        fn property(&self, _id: usize, _pspec: &glib::ParamSpec) -> glib::Value {
            self.busy.get().to_value()
        }
    }
}

impl HistoryObject {
    pub(crate) fn new(item: bili_api::HistoryItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("history item set once");
        this
    }

    pub fn item(&self) -> &bili_api::HistoryItem {
        self.imp()
            .item
            .get()
            .expect("history item set in constructor")
    }

    pub fn busy(&self) -> bool {
        self.imp().busy.get()
    }

    pub fn set_busy(&self, busy: bool) {
        if self.imp().busy.replace(busy) != busy {
            self.notify(BUSY);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryDateBucket {
    Today,
    Yesterday,
    Earlier,
}

#[derive(Clone, Copy)]
pub(crate) struct DateSnapshot {
    today: (i32, i32),
    yesterday: (i32, i32),
}

impl DateSnapshot {
    pub(crate) fn local_now() -> Self {
        let now = glib::DateTime::now_local().expect("local date available");
        let yesterday = glib::DateTime::from_unix_local(now.to_unix() - 86_400)
            .expect("previous local date available");
        Self {
            today: (now.year(), now.day_of_year()),
            yesterday: (yesterday.year(), yesterday.day_of_year()),
        }
    }

    pub(super) fn bucket(self, timestamp: i64) -> HistoryDateBucket {
        if timestamp <= 0 {
            return HistoryDateBucket::Earlier;
        }
        let Ok(date) = glib::DateTime::from_unix_local(timestamp) else {
            return HistoryDateBucket::Earlier;
        };
        let key = (date.year(), date.day_of_year());
        if key == self.today {
            HistoryDateBucket::Today
        } else if key == self.yesterday {
            HistoryDateBucket::Yesterday
        } else {
            HistoryDateBucket::Earlier
        }
    }

    pub(crate) fn format_time(self, timestamp: i64) -> String {
        if timestamp <= 0 {
            return String::new();
        }
        let Ok(date) = glib::DateTime::from_unix_local(timestamp) else {
            return String::new();
        };
        match self.bucket(timestamp) {
            HistoryDateBucket::Today => date.format("%H:%M").unwrap_or_default().to_string(),
            HistoryDateBucket::Yesterday => {
                format!("昨天 {}", date.format("%H:%M").unwrap_or_default())
            }
            HistoryDateBucket::Earlier => {
                let format = if date.year() == self.today.0 {
                    "%m-%d"
                } else {
                    "%Y-%m-%d"
                };
                date.format(format).unwrap_or_default().to_string()
            }
        }
    }
}

fn section_bounds(entries: &[(HistoryObject, HistoryDateBucket)], position: u32) -> (u32, u32) {
    let len = u32::try_from(entries.len()).unwrap_or(u32::MAX);
    let Some((_, target)) = usize::try_from(position)
        .ok()
        .and_then(|index| entries.get(index))
    else {
        return (len, u32::MAX);
    };
    let mut start = position;
    while start > 0
        && entries
            .get(usize::try_from(start - 1).unwrap_or(usize::MAX))
            .is_some_and(|(_, bucket)| bucket == target)
    {
        start -= 1;
    }
    let mut end = position + 1;
    while end < len
        && entries
            .get(usize::try_from(end).unwrap_or(usize::MAX))
            .is_some_and(|(_, bucket)| bucket == target)
    {
        end += 1;
    }
    (start, end)
}

mod section_model_imp {
    use super::*;

    pub struct HistorySectionModel {
        pub entries: RefCell<Vec<(HistoryObject, HistoryDateBucket)>>,
        pub(super) snapshot: Cell<DateSnapshot>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HistorySectionModel {
        const NAME: &'static str = "BilinuxHistorySectionModel";
        type Type = super::HistorySectionModel;
        type ParentType = glib::Object;
        type Interfaces = (gio::ListModel, gtk4::SectionModel);

        fn new() -> Self {
            Self {
                entries: RefCell::new(Vec::new()),
                snapshot: Cell::new(DateSnapshot::local_now()),
            }
        }
    }

    impl ObjectImpl for HistorySectionModel {}

    impl ListModelImpl for HistorySectionModel {
        fn item_type(&self) -> glib::Type {
            HistoryObject::static_type()
        }

        fn n_items(&self) -> u32 {
            u32::try_from(self.entries.borrow().len()).unwrap_or(u32::MAX)
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            self.entries
                .borrow()
                .get(usize::try_from(position).ok()?)
                .map(|(item, _)| item.clone().upcast())
        }
    }

    impl SectionModelImpl for HistorySectionModel {
        fn section(&self, position: u32) -> (u32, u32) {
            let entries = self.entries.borrow();
            section_bounds(&entries, position)
        }
    }
}

glib::wrapper! {
    pub struct HistorySectionModel(ObjectSubclass<section_model_imp::HistorySectionModel>)
        @implements gio::ListModel, gtk4::SectionModel;
}

impl HistorySectionModel {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn restart(&self) {
        self.imp().snapshot.set(DateSnapshot::local_now());
        self.remove_all();
    }

    pub fn append_batch(&self, items: Vec<HistoryObject>) {
        if items.is_empty() {
            return;
        }
        let snapshot = self.imp().snapshot.get();
        let mut entries = self.imp().entries.borrow_mut();
        let old_len = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let old_tail = entries.last().map(|(_, bucket)| *bucket);
        let mapped: Vec<_> = items
            .into_iter()
            .map(|item| {
                let bucket = snapshot.bucket(item.item().view_at);
                (item, bucket)
            })
            .collect();
        let merge_prefix = old_tail
            .zip(mapped.first().map(|(_, bucket)| *bucket))
            .is_some_and(|(old, new)| old == new);
        let previous_start = if merge_prefix {
            let mut start = old_len.saturating_sub(1);
            while start > 0 && entries[(start - 1) as usize].1 == old_tail.unwrap() {
                start -= 1;
            }
            Some(start)
        } else {
            None
        };
        let added = u32::try_from(mapped.len()).unwrap_or(u32::MAX);
        let merged_prefix = mapped
            .iter()
            .take_while(|(_, bucket)| Some(*bucket) == old_tail)
            .count();
        entries.extend(mapped);
        drop(entries);
        self.items_changed(old_len, 0, added);
        if let Some(start) = previous_start {
            self.sections_changed(
                start,
                old_len - start + u32::try_from(merged_prefix).unwrap_or(0),
            );
        }
    }

    pub fn insert_at(&self, position: u32, item: HistoryObject) {
        let mut entries = self.imp().entries.borrow_mut();
        let position = position.min(entries.len() as u32);
        let bucket = self.imp().snapshot.get().bucket(item.item().view_at);
        entries.insert(position as usize, (item, bucket));
        let (mut start, mut end) = section_bounds(&entries, position);
        if position > 0
            && (position as usize + 1) < entries.len()
            && entries[position as usize - 1].1 == entries[position as usize + 1].1
            && entries[position as usize - 1].1 != bucket
        {
            start = section_bounds(&entries, position - 1).0;
            end = section_bounds(&entries, position + 1).1;
        }
        drop(entries);
        self.items_changed(position, 0, 1);
        self.sections_changed(start, end - start);
    }

    pub fn remove_at(&self, position: u32) -> bool {
        let mut entries = self.imp().entries.borrow_mut();
        let Ok(index) = usize::try_from(position) else {
            return false;
        };
        if index >= entries.len() {
            return false;
        }
        entries.remove(index);
        let len = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let mut changed = Vec::new();
        if len > 0 {
            for candidate in [position.saturating_sub(1), position] {
                if candidate >= len {
                    continue;
                }
                let section = section_bounds(&entries, candidate);
                if !changed.contains(&section) {
                    changed.push(section);
                }
            }
        }
        drop(entries);
        self.items_changed(position, 1, 0);
        for (start, end) in changed {
            if end > start {
                self.sections_changed(start, end - start);
            }
        }
        true
    }

    pub fn remove_all(&self) {
        let mut entries = self.imp().entries.borrow_mut();
        let old_len = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        if old_len == 0 {
            return;
        }
        entries.clear();
        drop(entries);
        self.items_changed(0, old_len, 0);
    }

    pub fn bucket_at(&self, position: u32) -> Option<HistoryDateBucket> {
        self.imp()
            .entries
            .borrow()
            .get(usize::try_from(position).ok()?)
            .map(|(_, bucket)| *bucket)
    }

    pub fn is_section_start(&self, position: u32) -> bool {
        let entries = self.imp().entries.borrow();
        let Ok(index) = usize::try_from(position) else {
            return false;
        };
        if index >= entries.len() {
            return false;
        }
        index == 0 || entries[index - 1].1 != entries[index].1
    }

    pub fn section_title(bucket: HistoryDateBucket) -> &'static str {
        match bucket {
            HistoryDateBucket::Today => "今天",
            HistoryDateBucket::Yesterday => "昨天",
            HistoryDateBucket::Earlier => "更早",
        }
    }

    pub fn format_view_time(&self, timestamp: i64) -> String {
        self.imp().snapshot.get().format_time(timestamp)
    }
}

mod slot_imp {
    use super::*;

    pub struct HistorySlot {
        pub(super) row: LibraryRow,
        pub(super) header: RefCell<Option<gtk4::Label>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HistorySlot {
        const NAME: &'static str = "BilinuxHistorySlot";
        type Type = super::HistorySlot;
        type ParentType = gtk4::Box;

        fn new() -> Self {
            Self {
                row: LibraryRow::new(),
                header: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for HistorySlot {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Vertical);
            obj.set_spacing(0);
            obj.add_css_class(crate::theme::HISTORY_SLOT);
            obj.append(&self.row);
        }
    }

    impl WidgetImpl for HistorySlot {}
    impl BoxImpl for HistorySlot {}
}

glib::wrapper! {
    /// Virtual-list slot wrapping a [`LibraryRow`] with an optional section
    /// header label mounted only on section-start rows.
    pub struct HistorySlot(ObjectSubclass<slot_imp::HistorySlot>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl Default for HistorySlot {
    fn default() -> Self {
        Self::new()
    }
}

impl HistorySlot {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn row(&self) -> &LibraryRow {
        &self.imp().row
    }

    pub fn set_section_header(&self, header: Option<(&str, bool)>) {
        match header {
            Some((title, is_first)) => {
                let label = {
                    let mut slot = self.imp().header.borrow_mut();
                    if let Some(existing) = slot.as_ref() {
                        existing.clone()
                    } else {
                        let label = gtk4::Label::builder()
                            .xalign(0.0)
                            .css_classes([crate::theme::LIBRARY_SECTION_HEADER])
                            .build();
                        let click = gtk4::GestureClick::new();
                        click.set_button(gtk4::gdk::BUTTON_PRIMARY);
                        click.connect_pressed(|gesture, _, _, _| {
                            gesture.set_state(gtk4::EventSequenceState::Claimed);
                        });
                        label.add_controller(click);
                        self.prepend(&label);
                        *slot = Some(label.clone());
                        label
                    }
                };
                crate::widgets::set_label_if_changed(&label, title);
                if is_first {
                    label.add_css_class(crate::theme::LIBRARY_SECTION_FIRST);
                } else {
                    label.remove_css_class(crate::theme::LIBRARY_SECTION_FIRST);
                }
            }
            None => {
                if let Some(label) = self.imp().header.borrow_mut().take() {
                    self.remove(&label);
                }
            }
        }
    }

    pub fn unbind(&self) {
        self.row().unbind();
        self.set_section_header(None);
    }
}

pub(crate) fn history_progress(item: &bili_api::HistoryItem) -> Option<f64> {
    let is_live = item.business == "live";
    let is_article = matches!(item.business.as_str(), "article" | "article-list");
    if is_live || is_article {
        return None;
    }
    match item.watch_state() {
        bili_api::ToviewWatchState::Finished => Some(1.0),
        bili_api::ToviewWatchState::Watching if item.duration > 0 => {
            Some((item.progress as f64 / item.duration as f64).clamp(0.0, 1.0))
        }
        _ => None,
    }
}

pub(crate) fn history_sub2(item: &bili_api::HistoryItem, view_time: &str) -> String {
    let is_live = item.business == "live";
    let is_article = matches!(item.business.as_str(), "article" | "article-list");
    if is_live {
        let state = match item.live_status {
            Some(1) => "直播中",
            Some(0) => "已下播",
            _ => "",
        };
        return [state, view_time]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
    }
    if is_article {
        return view_time.to_owned();
    }
    let progress = match item.watch_state() {
        bili_api::ToviewWatchState::Finished => "已看完".to_owned(),
        bili_api::ToviewWatchState::Watching => format!(
            "看到 {}",
            crate::feed_model::format_duration(
                u32::try_from(item.progress.max(0)).unwrap_or(u32::MAX)
            )
        ),
        bili_api::ToviewWatchState::Unseen => String::new(),
    };
    [progress.as_str(), view_time]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub fn bind_history_row(
    object: &HistoryObject,
    row: &LibraryRow,
    cache: &Rc<CoverCache>,
    view_time: &str,
) {
    let item = object.item();
    row.set_cover(&item.cover, cache);
    let is_live = item.business == "live";
    let is_article = matches!(item.business.as_str(), "article" | "article-list");
    if is_live || is_article {
        row.set_duration(0);
        row.set_progress(None);
        row.set_type_badge_with_icon(
            Some(if is_live {
                crate::icons::VIDEO
            } else {
                crate::icons::ARTICLE
            }),
            Some(if is_live { "直播" } else { "专栏" }),
            false,
        );
    } else {
        row.set_duration(item.duration);
        row.set_progress(history_progress(item));
        row.set_type_badge(None, false);
    }
    let sub2 = history_sub2(item, view_time);
    row.set_texts(&item.title, Some(&item.author_name), &sub2);
    row.set_action(
        item.delete_kid().is_some(),
        crate::icons::DELETE,
        "删除观看记录",
        !object.busy(),
    );
}

#[cfg(test)]
pub(crate) mod section_tests {
    use super::*;

    fn item(view_at: i64) -> HistoryObject {
        HistoryObject::new(bili_api::HistoryItem {
            title: view_at.to_string(),
            cover: String::new(),
            input: String::new(),
            kid: 1,
            business: "archive".to_owned(),
            oid: 1,
            view_at,
            author_name: String::new(),
            duration: 0,
            progress: 0,
            live_status: None,
            pgc: None,
        })
    }

    pub(crate) fn history_section_model_merges_removes_and_clears() {
        let model = HistorySectionModel::new();
        let now = glib::DateTime::now_local().expect("local time").to_unix();
        model.append_batch(vec![item(now), item(now - 5 * 86_400), item(now)]);
        assert_eq!(model.n_items(), 3);
        assert_eq!(model.section(0), (0, 1));
        assert_eq!(model.section(1), (1, 2));
        assert_eq!(model.section(2), (2, 3));
        assert_eq!(model.section(3), (3, u32::MAX));
        assert!(model.is_section_start(0));
        assert!(model.is_section_start(1));
        assert!(model.is_section_start(2));
        assert!(!model.is_section_start(3));

        assert!(model.remove_at(1));
        assert_eq!(model.n_items(), 2);
        assert_eq!(model.section(0), (0, 2));
        assert_eq!(model.section(1), (0, 2));
        assert_eq!(model.section(2), (2, u32::MAX));
        assert!(model.is_section_start(0));
        assert!(!model.is_section_start(1));

        // Append same bucket merges with tail; remove head & tail works cleanly.
        model.append_batch(vec![item(now), item(now - 5 * 86_400)]);
        assert_eq!(model.n_items(), 4);
        assert_eq!(model.section(0), (0, 3));
        assert_eq!(model.section(3), (3, 4));
        assert!(model.is_section_start(0));
        assert!(!model.is_section_start(1));
        assert!(!model.is_section_start(2));
        assert!(model.is_section_start(3));
        assert!(model.remove_at(0));
        assert_eq!(model.section(0), (0, 2));
        assert!(model.is_section_start(0));
        assert!(!model.is_section_start(1));
        assert!(model.is_section_start(2));
        assert!(model.remove_at(2));
        assert_eq!(model.section(0), (0, 2));

        model.remove_all();
        assert_eq!(model.n_items(), 0);
        assert_eq!(model.section(0), (0, u32::MAX));
        assert!(!model.is_section_start(0));

        insertions_update_items_and_sections_at_every_boundary();
    }

    fn insertions_update_items_and_sections_at_every_boundary() {
        let now = glib::DateTime::now_local().unwrap().to_unix();
        let earlier = now - 5 * 86_400;
        let model = HistorySectionModel::new();
        let items: Rc<RefCell<Vec<(u32, u32, u32)>>> = Rc::default();
        let sections: Rc<RefCell<Vec<(u32, u32)>>> = Rc::default();
        let sink = Rc::clone(&items);
        model.connect_items_changed(move |_, pos, removed, added| {
            sink.borrow_mut().push((pos, removed, added))
        });
        let sink = Rc::clone(&sections);
        model.connect_sections_changed(move |_, pos, count| sink.borrow_mut().push((pos, count)));
        for (pos, timestamp, expected) in [
            (0, now, (0, 1)),
            (0, now, (0, 2)),
            (2, now, (0, 3)),
            (1, earlier, (0, 4)),
        ] {
            model.insert_at(pos, item(timestamp));
            assert_eq!(items.borrow().last(), Some(&(pos, 0, 1)));
            assert_eq!(sections.borrow().last(), Some(&expected));
        }
        assert_eq!(model.section(0), (0, 1));
        assert_eq!(model.section(1), (1, 2));
        assert_eq!(model.section(2), (2, 4));
        model.remove_at(1);
        assert_eq!(model.section(0), (0, 3));
        model.insert_at(1, item(now));
        assert_eq!(sections.borrow().last(), Some(&(0, 4)));
        assert_eq!(model.section(2), (0, 4));
        model.insert_at(u32::MAX, item(earlier));
        assert_eq!(items.borrow().last(), Some(&(4, 0, 1)));
        assert_eq!(sections.borrow().last(), Some(&(4, 1)));
    }

    #[test]
    fn date_snapshot_and_sub2_format_all_item_kinds() {
        let now_dt = glib::DateTime::from_local(2026, 6, 15, 14, 32, 0.0).expect("local");
        let yest_dt = glib::DateTime::from_local(2026, 6, 14, 22, 40, 0.0).expect("local");
        let earlier_dt = glib::DateTime::from_local(2026, 5, 1, 9, 0, 0.0).expect("local");
        let prev_year_dt = glib::DateTime::from_local(2025, 12, 31, 8, 0, 0.0).expect("local");
        let snap = DateSnapshot {
            today: (now_dt.year(), now_dt.day_of_year()),
            yesterday: (yest_dt.year(), yest_dt.day_of_year()),
        };

        assert_eq!(snap.bucket(now_dt.to_unix()), HistoryDateBucket::Today);
        assert_eq!(snap.bucket(yest_dt.to_unix()), HistoryDateBucket::Yesterday);
        assert_eq!(
            snap.bucket(earlier_dt.to_unix()),
            HistoryDateBucket::Earlier
        );
        assert_eq!(snap.bucket(0), HistoryDateBucket::Earlier);

        assert_eq!(snap.format_time(now_dt.to_unix()), "14:32");
        assert_eq!(snap.format_time(yest_dt.to_unix()), "昨天 22:40");
        assert_eq!(snap.format_time(earlier_dt.to_unix()), "05-01");
        assert_eq!(snap.format_time(prev_year_dt.to_unix()), "2025-12-31");
        assert_eq!(snap.format_time(0), "");

        let mut video = item(now_dt.to_unix()).item().clone();
        video.duration = 200;
        video.progress = 90;
        assert_eq!(history_progress(&video), Some(0.45));
        assert_eq!(history_sub2(&video, "14:32"), "看到 1:30 · 14:32");

        video.progress = -1;
        assert_eq!(history_progress(&video), Some(1.0));
        assert_eq!(history_sub2(&video, "14:32"), "已看完 · 14:32");

        video.progress = 0;
        assert_eq!(history_progress(&video), None);
        assert_eq!(history_sub2(&video, "14:32"), "14:32");

        let mut live = video.clone();
        live.business = "live".into();
        live.live_status = Some(1);
        assert_eq!(history_progress(&live), None);
        assert_eq!(history_sub2(&live, "14:32"), "直播中 · 14:32");
        live.live_status = Some(0);
        assert_eq!(history_sub2(&live, "14:32"), "已下播 · 14:32");
        live.live_status = None;
        assert_eq!(history_sub2(&live, "14:32"), "14:32");

        let mut article = video;
        article.business = "article".into();
        assert_eq!(history_progress(&article), None);
        assert_eq!(history_sub2(&article, "05-01"), "05-01");
    }
}
