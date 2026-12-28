//! @-mention suggestion list of the comment composer: a popover above the
//! input that never takes the keyboard (`autohide = false`, nothing in it
//! focusable), so typing goes on in the input. The composer drives it —
//! which keyword it shows, Up / Down ([`MentionPopup::move_selection`]),
//! Enter / Tab ([`MentionPopup::selected`]) — and a click picks a row.
//! Sections: the reply target first (no header), then the API's groups
//! (「我的关注」 before 「其他」), at most [`MAX_ROWS`] users; 「没有找到用户」
//! when empty. No timers.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::{MENTION_GROUP_FOLLOWING, MentionGroup, MentionUser};
use gtk4::prelude::*;
use gtk4::{gdk, graphene};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::theme;

/// List width and avatar size (px).
const WIDTH: i32 = 240;
const AVATAR: i32 = 24;
/// Avatar request size (device px, square; 2 × [`AVATAR`]).
const AVATAR_PX: u32 = 48;
/// Rows shown before the list scrolls (row ≈ 32 px, plus a header).
const VISIBLE_ROWS: i32 = 8;
const ROW_HEIGHT: i32 = 32;
/// Most users built (the pinned target included). An empty keyword lists
/// every followed user (700+ seen): rows and avatar requests beyond this
/// cost layout and a frame per arriving avatar for nobody to scroll to.
pub const MAX_ROWS: usize = 30;

/// Clamp a horizontal popover anchor coordinate inside `[0, parent_width - 1]`
/// (or `0` when the parent has no positive width yet).
pub fn clamp_anchor_x(x: i32, parent_width: i32) -> i32 {
    x.clamp(0, (parent_width - 1).max(0))
}

/// One block of the list; `title` `None` is the pinned reply target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionSection {
    pub title: Option<String>,
    pub users: Vec<MentionUser>,
}

/// Sections to show for `keyword`: `pinned` (the user being replied to)
/// first when the keyword is empty or its name contains it (ignoring
/// case), removed from the groups; then 「我的关注」 groups before the
/// others, each in response order. Only the first [`MAX_ROWS`] users are
/// kept; groups left empty are dropped.
pub fn mention_sections(
    groups: Vec<MentionGroup>,
    pinned: Option<MentionUser>,
    keyword: &str,
) -> Vec<MentionSection> {
    let keyword = keyword.to_lowercase();
    let pinned = pinned
        .filter(|p| p.mid > 0 && !p.name.is_empty() && p.name.to_lowercase().contains(&keyword));
    let mut groups = groups;
    // Stable: response order within each class.
    groups.sort_by_key(|g| g.kind != MENTION_GROUP_FOLLOWING);
    let mut sections = Vec::new();
    let pinned_mid = pinned.as_ref().map(|p| p.mid);
    if let Some(mut user) = pinned {
        // The API's copy has the fresher avatar if ours has none.
        if user.face.is_empty()
            && let Some(other) = groups
                .iter()
                .flat_map(|g| g.users.iter())
                .find(|u| u.mid == user.mid)
        {
            user.face.clone_from(&other.face);
        }
        sections.push(MentionSection {
            title: None,
            users: vec![user],
        });
    }
    let mut room = MAX_ROWS - sections.len();
    for group in groups {
        let users: Vec<MentionUser> = group
            .users
            .into_iter()
            .filter(|u| Some(u.mid) != pinned_mid)
            .take(room)
            .collect();
        room -= users.len();
        if !users.is_empty() {
            sections.push(MentionSection {
                title: Some(group.name),
                users,
            });
        }
    }
    sections
}

type PickFn = Rc<dyn Fn(&MentionUser)>;

pub struct MentionPopup {
    popover: gtk4::Popover,
    scroll: gtk4::ScrolledWindow,
    list: gtk4::Box,
    empty: gtk4::Label,
    cache: Rc<CoverCache>,
    /// Shown rows in order, with their user.
    rows: RefCell<Vec<(gtk4::Box, MentionUser)>>,
    selected: Cell<usize>,
    /// Bumped on every rebuild; late avatars drop.
    generation: Cell<u32>,
    on_pick: RefCell<Option<PickFn>>,
    slf: RefCell<Weak<Self>>,
}

impl MentionPopup {
    pub fn new(cache: Rc<CoverCache>) -> Rc<Self> {
        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let empty = gtk4::Label::builder()
            .label("没有找到用户")
            .margin_top(8)
            .margin_bottom(8)
            .css_classes(["dim-label"])
            .visible(false)
            .build();
        list.append(&empty);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(ROW_HEIGHT * VISIBLE_ROWS + 24)
            .width_request(WIDTH)
            .can_focus(false)
            .child(&list)
            .build();
        // Not autohide: no grab, no focus move; keys stay with the input.
        let popover = gtk4::Popover::builder()
            .position(gtk4::PositionType::Top)
            .autohide(false)
            .has_arrow(false)
            .can_focus(false)
            .child(&scroll)
            .css_classes([theme::MENTION_POPUP])
            .build();
        popover.set_offset(0, -4);
        let this = Rc::new(Self {
            popover,
            scroll,
            list,
            empty,
            cache,
            rows: RefCell::new(Vec::new()),
            selected: Cell::new(0),
            generation: Cell::new(0),
            on_pick: RefCell::new(None),
            slf: RefCell::new(Weak::new()),
        });
        *this.slf.borrow_mut() = Rc::downgrade(&this);
        this
    }

    pub fn popover(&self) -> &gtk4::Popover {
        &self.popover
    }

    /// Called with the clicked user.
    pub fn set_on_pick(&self, f: impl Fn(&MentionUser) + 'static) {
        *self.on_pick.borrow_mut() = Some(Rc::new(f));
    }

    pub fn is_open(&self) -> bool {
        self.popover.is_visible()
    }

    /// Replace the list with `sections` (first user selected) and show it
    /// pointing at `at` (in the popover parent's coordinates).
    pub fn show(&self, sections: &[MentionSection], at: gdk::Rectangle) {
        self.rebuild(sections);
        self.popover.set_pointing_to(Some(&at));
        if !self.popover.is_visible() {
            self.popover.popup();
        }
    }

    pub fn hide(&self) {
        if self.popover.is_visible() {
            self.popover.popdown();
        }
    }

    /// Reposition the open popover to `at` (no-op while closed or unmapped).
    pub fn reposition(&self, at: gdk::Rectangle) {
        if self.popover.is_visible() && self.popover.parent().is_some_and(|p| p.is_mapped()) {
            self.popover.set_pointing_to(Some(&at));
            self.popover.present();
        }
    }

    /// The selected user, if any.
    pub fn selected(&self) -> Option<MentionUser> {
        self.rows
            .borrow()
            .get(self.selected.get())
            .map(|(_, u)| u.clone())
    }

    /// Move the selection by `delta` rows, wrapping around.
    pub fn move_selection(&self, delta: i32) {
        let n = self.rows.borrow().len();
        if n == 0 {
            return;
        }
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        let cur = i64::try_from(self.selected.get()).unwrap_or(0);
        let next = (cur + i64::from(delta)).rem_euclid(n);
        self.select(usize::try_from(next).unwrap_or(0));
        self.scroll_to_selected();
    }

    fn select(&self, index: usize) {
        let rows = self.rows.borrow();
        if let Some((row, _)) = rows.get(self.selected.get()) {
            row.remove_css_class(theme::REPLY_HIGHLIGHT);
        }
        if let Some((row, _)) = rows.get(index) {
            row.add_css_class(theme::REPLY_HIGHLIGHT);
            self.selected.set(index);
        }
    }

    fn scroll_to_selected(&self) {
        let rows = self.rows.borrow();
        let Some((row, _)) = rows.get(self.selected.get()) else {
            return;
        };
        let Some(bounds) = row.compute_bounds(&self.list) else {
            return;
        };
        let adj = self.scroll.vadjustment();
        let (top, bottom) = (
            f64::from(bounds.y()),
            f64::from(bounds.y() + bounds.height()),
        );
        if top < adj.value() {
            adj.set_value(top);
        } else if bottom > adj.value() + adj.page_size() {
            adj.set_value(bottom - adj.page_size());
        }
    }

    fn rebuild(&self, sections: &[MentionSection]) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.rows.borrow_mut().clear();
        while let Some(child) = self.list.last_child() {
            if child == self.empty {
                break;
            }
            self.list.remove(&child);
        }
        let mut rows = Vec::new();
        for section in sections {
            if let Some(title) = &section.title {
                let header = gtk4::Label::builder()
                    .label(title)
                    .xalign(0.0)
                    .css_classes(["dim-label", theme::MENTION_GROUP])
                    .build();
                self.list.append(&header);
            }
            for user in &section.users {
                let row = self.build_row(user, rows.len());
                self.list.append(&row);
                rows.push((row, user.clone()));
            }
        }
        self.empty.set_visible(rows.is_empty());
        *self.rows.borrow_mut() = rows;
        self.selected.set(0);
        self.select(0);
        self.scroll.vadjustment().set_value(0.0);
    }

    fn build_row(&self, user: &MentionUser, index: usize) -> gtk4::Box {
        let avatar = adw::Avatar::new(AVATAR, Some(&user.name), true);
        let name = gtk4::Label::builder()
            .label(&user.name)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        let row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .css_classes([theme::MENTION_ROW])
            .build();
        row.append(&avatar);
        row.append(&name);
        {
            // Pressed, not released: the pick lands before anything can
            // move focus or close the list.
            let click = gtk4::GestureClick::new();
            let weak = self.slf.borrow().clone();
            click.connect_pressed(move |gesture, _, _, _| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                let Some(this) = weak.upgrade() else {
                    return;
                };
                this.select(index);
                let user = this.selected();
                // Bind before calling: the handler rebuilds / hides us.
                let handler = this.on_pick.borrow().clone();
                if let (Some(f), Some(user)) = (handler, user) {
                    f(&user);
                }
            });
            row.add_controller(click);
        }
        self.load_avatar(&avatar, &user.face);
        row
    }

    fn load_avatar(&self, avatar: &adw::Avatar, face: &str) {
        if face.is_empty() {
            return;
        }
        let url = bili_api::cover_url(face, AVATAR_PX, AVATAR_PX);
        let weak = avatar.downgrade();
        let popup = self.slf.borrow().clone();
        let generation = self.generation.get();
        self.cache.request_once(&url, move |texture| {
            let Some(avatar) = weak.upgrade() else {
                return;
            };
            let current = popup
                .upgrade()
                .is_some_and(|p| p.generation.get() == generation);
            if current && let Some(texture) = texture {
                avatar.set_custom_image(Some(texture));
            }
        });
    }

    /// Point at `x` (in `widget`'s coordinates) on the top edge of the
    /// popover's parent, clamped within the parent's width once allocated.
    pub fn anchor_at(&self, widget: &impl IsA<gtk4::Widget>, x: f32) -> gdk::Rectangle {
        let x = self
            .popover
            .parent()
            .and_then(|parent| {
                let pt = widget.compute_point(&parent, &graphene::Point::new(x, 0.0))?;
                let raw = pt.x().round() as i32;
                let width = parent.width();
                Some(if width > 0 {
                    clamp_anchor_x(raw, width)
                } else {
                    raw.max(0)
                })
            })
            .unwrap_or(0);
        gdk::Rectangle::new(x, 0, 1, 1)
    }

    /// Users shown, in order (tests).
    #[cfg(test)]
    pub fn shown(&self) -> Vec<String> {
        self.rows
            .borrow()
            .iter()
            .map(|(_, u)| u.name.clone())
            .collect()
    }
}

impl Drop for MentionPopup {
    fn drop(&mut self) {
        // Parented by the composer with `set_parent`: nothing else
        // unparents it, and a parent must not finalize with it attached.
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(mid: i64, name: &str) -> MentionUser {
        MentionUser {
            mid,
            name: name.to_owned(),
            face: String::new(),
        }
    }

    fn group(kind: i64, name: &str, users: Vec<MentionUser>) -> MentionGroup {
        MentionGroup {
            name: name.to_owned(),
            kind,
            users,
        }
    }

    fn names(sections: &[MentionSection]) -> Vec<(Option<&str>, Vec<&str>)> {
        sections
            .iter()
            .map(|s| {
                (
                    s.title.as_deref(),
                    s.users.iter().map(|u| u.name.as_str()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn sections_follow_first_and_pin_the_target() {
        let groups = || {
            vec![
                group(4, "其他", vec![user(3, "测试丙"), user(9, "测试Abc")]),
                group(2, "我的关注", vec![user(1, "测试甲"), user(2, "测试乙")]),
            ]
        };
        // No target: following first, response order kept.
        assert_eq!(
            names(&mention_sections(groups(), None, "")),
            [
                (Some("我的关注"), vec!["测试甲", "测试乙"]),
                (Some("其他"), vec!["测试丙", "测试Abc"]),
            ]
        );
        // Target pinned first and removed from its group; face borrowed.
        let mut target = user(2, "测试乙");
        let mut with_face = groups();
        with_face[1].users[1].face = "https://i0.hdslb.com/bfs/face/fixture-b.jpg".into();
        let s = mention_sections(with_face, Some(target.clone()), "");
        assert_eq!(
            names(&s),
            [
                (None, vec!["测试乙"]),
                (Some("我的关注"), vec!["测试甲"]),
                (Some("其他"), vec!["测试丙", "测试Abc"]),
            ]
        );
        assert!(s[0].users[0].face.ends_with("fixture-b.jpg"));
        // Keyword must be in the target's name (case-insensitive).
        target = user(9, "测试Abc");
        assert_eq!(
            names(&mention_sections(groups(), Some(target.clone()), "abc"))[0],
            (None, vec!["测试Abc"])
        );
        assert_eq!(
            names(&mention_sections(groups(), Some(target), "甲"))[0],
            (Some("我的关注"), vec!["测试甲", "测试乙"]),
            "not pinned when it does not match"
        );
        // Not in any group: still pinned; a group emptied by it goes.
        let only = vec![group(2, "我的关注", vec![user(5, "测试丁")])];
        assert_eq!(
            names(&mention_sections(only, Some(user(5, "测试丁")), "")),
            [(None, vec!["测试丁"])]
        );
        assert!(mention_sections(Vec::new(), None, "x").is_empty());
        // Capped at MAX_ROWS users, the pinned one included; groups past
        // the cap are dropped.
        let many = |n: i64| (1..=n).map(|i| user(i, &format!("测试{i}"))).collect();
        let capped = mention_sections(
            vec![group(2, "我的关注", many(704)), group(4, "其他", many(3))],
            Some(user(9999, "测试置顶")),
            "",
        );
        assert_eq!(
            capped.iter().map(|s| s.users.len()).sum::<usize>(),
            MAX_ROWS
        );
        assert_eq!(capped.len(), 2, "「其他」 past the cap");
        assert_eq!(capped[1].users.len(), MAX_ROWS - 1);
        assert!(
            mention_sections(Vec::new(), Some(user(0, "测试零")), "").is_empty(),
            "invalid target ignored"
        );
    }

    #[test]
    fn clamp_anchor_x_stays_within_parent_width() {
        assert_eq!(clamp_anchor_x(-10, 200), 0);
        assert_eq!(clamp_anchor_x(0, 200), 0);
        assert_eq!(clamp_anchor_x(80, 200), 80);
        assert_eq!(clamp_anchor_x(199, 200), 199);
        assert_eq!(clamp_anchor_x(200, 200), 199);
        assert_eq!(clamp_anchor_x(500, 200), 199);
        assert_eq!(clamp_anchor_x(42, 1), 0);
        assert_eq!(clamp_anchor_x(42, 0), 0);
        assert_eq!(clamp_anchor_x(-5, -10), 0);
    }
}
