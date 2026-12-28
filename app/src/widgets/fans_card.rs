//! One fans-list row wrapping [`UserRow`] without an overflow menu.
//! Row activation is handled by the parent `ListView`.

use std::cell::OnceCell;
use std::rc::Rc;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::cover_cache::CoverCache;
use crate::widgets::user_row::{UserRow, UserRowData};

// gio list-store item wrapping a bili_api::FollowUser.
glib::wrapper! {
    pub struct FansObject(ObjectSubclass<imp::FansObjectImp>);
}

mod imp {
    use super::*;

    pub struct FansObjectImp {
        pub item: OnceCell<bili_api::FollowUser>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FansObjectImp {
        type ParentType = glib::Object;
        type Type = super::FansObject;
        const NAME: &'static str = "BilinuxFansObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
            }
        }
    }

    impl ObjectImpl for FansObjectImp {}
}

impl FansObject {
    pub(crate) fn new(item: bili_api::FollowUser) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("fans item set once");
        this
    }

    pub fn item(&self) -> &bili_api::FollowUser {
        self.imp().item.get().expect("fans item set in constructor")
    }
}

mod card_imp {
    use super::*;

    pub struct FansCard {
        pub(super) row: UserRow,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FansCard {
        type ParentType = gtk4::Box;
        type Type = super::FansCard;
        const NAME: &'static str = "BilinuxFansCard";

        fn new() -> Self {
            Self {
                row: UserRow::new(false),
            }
        }
    }

    impl ObjectImpl for FansCard {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            self.row.set_hexpand(true);
            obj.append(&self.row);
        }
    }

    impl WidgetImpl for FansCard {}
    impl BoxImpl for FansCard {}
}

glib::wrapper! {
    pub struct FansCard(ObjectSubclass<card_imp::FansCard>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl FansCard {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn user_row(&self) -> &UserRow {
        &self.imp().row
    }

    /// Fill the card from a fans item and fetch the avatar through the
    /// shared texture cache (initials remain until the texture lands).
    pub fn bind(&self, item: &FansObject, cache: &Rc<CoverCache>) {
        let data = item.item();
        self.imp().row.bind(
            UserRowData {
                mid: data.mid,
                uname: &data.uname,
                face: &data.face,
                sign: &data.sign,
                special: false,
                groups: "",
                busy: false,
            },
            cache,
        );
    }

    pub fn unbind(&self) {
        self.imp().row.unbind();
    }
}

impl Default for FansCard {
    fn default() -> Self {
        Self::new()
    }
}
