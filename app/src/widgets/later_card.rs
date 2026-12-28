//! Watch-later list item object (`LaterObject`) and `LibraryRow` binder.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use std::sync::OnceLock;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::cover_cache::CoverCache;
use crate::widgets::library_row::LibraryRow;

pub const BUSY: &str = "busy";

// gio list-store item wrapping a bili_api::ToviewItem.
glib::wrapper! {
    pub struct LaterObject(ObjectSubclass<imp::LaterObjectImp>);
}

mod imp {
    use super::*;

    pub struct LaterObjectImp {
        pub item: OnceCell<bili_api::ToviewItem>,
        pub busy: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LaterObjectImp {
        type ParentType = glib::Object;
        type Type = super::LaterObject;
        const NAME: &'static str = "BilinuxLaterObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
                busy: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for LaterObjectImp {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| vec![glib::ParamSpecBoolean::builder(BUSY).read_only().build()])
        }

        fn property(&self, _id: usize, _pspec: &glib::ParamSpec) -> glib::Value {
            self.busy.get().to_value()
        }
    }
}

impl LaterObject {
    pub(crate) fn new(item: bili_api::ToviewItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("later item set once");
        this
    }

    pub fn item(&self) -> &bili_api::ToviewItem {
        self.imp()
            .item
            .get()
            .expect("later item set in constructor")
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

pub(crate) fn later_progress(item: &bili_api::ToviewItem) -> Option<f64> {
    match item.watch_state() {
        bili_api::ToviewWatchState::Finished => Some(1.0),
        bili_api::ToviewWatchState::Watching if item.duration > 0 => {
            Some((item.progress as f64 / item.duration as f64).clamp(0.0, 1.0))
        }
        _ => None,
    }
}

pub(crate) fn later_sub2(item: &bili_api::ToviewItem, current_year: Option<i32>) -> String {
    let state = match item.watch_state() {
        bili_api::ToviewWatchState::Finished => "已看完".to_owned(),
        bili_api::ToviewWatchState::Watching => {
            format!(
                "看到 {}",
                crate::feed_model::format_duration(
                    u32::try_from(item.progress.max(0)).unwrap_or(u32::MAX)
                )
            )
        }
        bili_api::ToviewWatchState::Unseen => String::new(),
    };
    let added = (item.add_at > 0)
        .then(|| glib::DateTime::from_unix_local(item.add_at).ok())
        .flatten()
        .map(|date| {
            let format = if current_year == Some(date.year()) {
                "%m-%d"
            } else {
                "%Y-%m-%d"
            };
            format!("{} 加入", date.format(format).unwrap_or_default())
        });
    [state, added.unwrap_or_default()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub fn bind_later_row(object: &LaterObject, row: &LibraryRow, cache: &Rc<CoverCache>) {
    let item = object.item();
    row.set_cover(&item.cover, cache);
    row.set_duration(item.duration);
    row.set_progress(later_progress(item));
    let current_year = glib::DateTime::now_local().ok().map(|now| now.year());
    let sub2 = later_sub2(item, current_year);
    row.set_texts(&item.title, Some(&item.owner_name), &sub2);
    row.set_action(
        item.aid > 0,
        crate::icons::REMOVE,
        "移出稍后再看",
        !object.busy(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(progress: i64, duration: i64, add_at: i64) -> bili_api::ToviewItem {
        bili_api::ToviewItem {
            title: "t".into(),
            cover: String::new(),
            input: String::new(),
            aid: 1,
            owner_name: "up".into(),
            add_at,
            progress,
            duration,
        }
    }

    #[test]
    fn progress_and_sub2_format_watch_states_and_dates() {
        assert_eq!(later_progress(&item(-1, 100, 0)), Some(1.0));
        assert_eq!(later_progress(&item(120, 100, 0)), Some(1.0));
        assert_eq!(later_progress(&item(50, 100, 0)), Some(0.5));
        assert_eq!(later_progress(&item(50, 0, 0)), None);
        assert_eq!(later_progress(&item(0, 100, 0)), None);

        assert_eq!(later_sub2(&item(0, 100, 0), Some(2026)), "");
        assert_eq!(later_sub2(&item(-1, 100, 0), Some(2026)), "已看完");
        assert_eq!(later_sub2(&item(90, 200, 0), Some(2026)), "看到 1:30");

        let dt = glib::DateTime::from_local(2026, 5, 14, 10, 0, 0.0).expect("local dt");
        let ts = dt.to_unix();
        assert_eq!(
            later_sub2(&item(-1, 100, ts), Some(2026)),
            "已看完 · 05-14 加入"
        );
        assert_eq!(later_sub2(&item(0, 100, ts), Some(2027)), "2026-05-14 加入");
    }
}
