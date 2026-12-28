//! One followings-list row wrapping [`UserRow`] with an overflow menu
//! (设置分组… / 取关). Row activation is handled by the parent `ListView`.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::cover_cache::CoverCache;
use crate::widgets::user_row::{UserRow, UserRowData};

/// Custom group names for a row, in the row's id order; ids missing from
/// `tags` (stale list) and non-custom ids (default / special) are skipped.
pub fn group_names(ids: &[i64], tags: &[bili_api::FollowTag]) -> String {
    ids.iter()
        .filter(|&&id| bili_api::is_custom_follow_tag(id))
        .filter_map(|id| tags.iter().find(|t| t.id == *id))
        .filter(|t| !t.name.is_empty())
        .map(|t| t.name.as_str())
        .collect::<Vec<_>>()
        .join("、")
}

// gio list-store item wrapping a bili_api::FollowUser.
glib::wrapper! {
    pub struct FollowObject(ObjectSubclass<imp::FollowObjectImp>);
}

mod imp {
    use super::*;

    pub struct FollowObjectImp {
        pub item: OnceCell<bili_api::FollowUser>,
        pub busy: Cell<bool>,
        /// Current group set (`None` = unknown, e.g. group-view rows);
        /// starts from the response and changes after 设置分组.
        pub tags: RefCell<Option<Vec<i64>>>,
        pub special: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FollowObjectImp {
        type ParentType = glib::Object;
        type Type = super::FollowObject;
        const NAME: &'static str = "BilinuxFollowObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
                busy: Cell::new(false),
                tags: RefCell::new(None),
                special: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for FollowObjectImp {}
}

impl FollowObject {
    pub(crate) fn new(item: bili_api::FollowUser) -> Self {
        let this: Self = glib::Object::new();
        *this.imp().tags.borrow_mut() = item.tags.clone();
        this.imp().special.set(item.special);
        this.imp().item.set(item).expect("follow item set once");
        this
    }

    /// Return a new `FollowObject` preserving current mutable state so
    /// `ListStore::splice` triggers a fresh `SignalListItemFactory::bind`.
    pub fn clone_with_state(&self) -> Self {
        let copy = Self::new(self.item().clone());
        copy.set_busy(self.busy());
        copy.imp().special.set(self.special());
        *copy.imp().tags.borrow_mut() = self.tags();
        copy
    }

    pub fn tags(&self) -> Option<Vec<i64>> {
        self.imp().tags.borrow().clone()
    }

    pub fn special(&self) -> bool {
        self.imp().special.get()
    }

    /// Known to be special without a group set (listed in the special-follow
    /// group view, whose rows carry no `tag` / `special`).
    pub fn mark_special(&self) {
        self.imp().special.set(true);
    }

    /// Apply a group set written by 设置分组.
    pub fn set_groups(&self, tags: Vec<i64>) {
        self.imp()
            .special
            .set(tags.contains(&bili_api::FOLLOW_TAG_SPECIAL));
        *self.imp().tags.borrow_mut() = Some(tags);
    }

    pub fn item(&self) -> &bili_api::FollowUser {
        self.imp()
            .item
            .get()
            .expect("follow item set in constructor")
    }

    pub fn busy(&self) -> bool {
        self.imp().busy.get()
    }

    pub fn set_busy(&self, busy: bool) {
        self.imp().busy.set(busy);
    }
}

mod card_imp {
    use super::*;

    pub struct FollowCard {
        pub(super) row: UserRow,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FollowCard {
        type ParentType = gtk4::Box;
        type Type = super::FollowCard;
        const NAME: &'static str = "BilinuxFollowCard";

        fn new() -> Self {
            Self {
                row: UserRow::new(true),
            }
        }
    }

    impl ObjectImpl for FollowCard {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("unfollow")
                        .param_types([i64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("set-groups")
                        .param_types([i64::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            self.row.set_hexpand(true);
            obj.append(&self.row);

            {
                let weak = obj.downgrade();
                self.row.connect_set_groups(move |_, mid| {
                    if let Some(card) = weak.upgrade() {
                        card.emit_by_name::<()>("set-groups", &[&mid.to_value()]);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                self.row.connect_unfollow(move |_, mid| {
                    if let Some(card) = weak.upgrade() {
                        card.emit_by_name::<()>("unfollow", &[&mid.to_value()]);
                    }
                });
            }
        }
    }

    impl WidgetImpl for FollowCard {}
    impl BoxImpl for FollowCard {}
}

glib::wrapper! {
    pub struct FollowCard(ObjectSubclass<card_imp::FollowCard>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl FollowCard {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Emitted when the user chooses 设置分组… from the overflow menu.
    pub fn connect_set_groups<F: Fn(&Self, i64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("set-groups", false, move |values| {
            let card = values[0].get::<FollowCard>().expect("card arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            f(&card, mid);
            None
        })
    }

    /// Emitted when the user chooses 取关 from the overflow menu.
    pub fn connect_unfollow<F: Fn(&Self, i64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("unfollow", false, move |values| {
            let card = values[0].get::<FollowCard>().expect("card arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            f(&card, mid);
            None
        })
    }

    pub fn bound_mid(&self) -> Option<i64> {
        self.imp().row.bound_mid()
    }

    pub fn set_busy(&self, busy: bool) {
        self.imp().row.set_busy(busy);
    }

    pub fn user_row(&self) -> &UserRow {
        &self.imp().row
    }

    /// Fill the card from a followings item and fetch the avatar through
    /// the shared texture cache (initials remain until the texture lands).
    /// `tags` maps group ids to names for the group line.
    pub fn bind(&self, item: &FollowObject, cache: &Rc<CoverCache>, tags: &[bili_api::FollowTag]) {
        let data = item.item();
        let groups = item
            .tags()
            .map(|ids| group_names(&ids, tags))
            .unwrap_or_default();
        self.imp().row.bind(
            UserRowData {
                mid: data.mid,
                uname: &data.uname,
                face: &data.face,
                sign: &data.sign,
                special: item.special(),
                groups: &groups,
                busy: item.busy(),
            },
            cache,
        );
    }

    /// Refresh mutable row metadata (special star, group labels, busy state)
    /// in place so `FollowPage` does not have to splice `ListStore` items and
    /// disturb `ListView` focus or scroll position.
    pub fn refresh_meta(&self, item: &FollowObject, tags: &[bili_api::FollowTag]) {
        let groups = item
            .tags()
            .map(|ids| group_names(&ids, tags))
            .unwrap_or_default();
        self.imp()
            .row
            .refresh_meta(item.special(), &groups, item.busy());
    }

    pub fn unbind(&self) {
        self.imp().row.unbind();
    }
}

impl Default for FollowCard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(id: i64, name: &str) -> bili_api::FollowTag {
        bili_api::FollowTag {
            id,
            name: name.to_owned(),
            count: 0,
        }
    }

    #[test]
    fn group_names_skips_special_default_and_unknown() {
        let tags = [
            tag(-10, "特别关注"),
            tag(0, "默认分组"),
            tag(7, "甲"),
            tag(8, "乙"),
        ];
        assert_eq!(group_names(&[-10, 8, 99, 7, 0], &tags), "乙、甲");
        assert_eq!(group_names(&[-10], &tags), "");
        assert_eq!(group_names(&[], &tags), "");
    }
}
