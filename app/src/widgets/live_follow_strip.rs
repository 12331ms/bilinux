//! Avatars of the followed streamers who are live now, at most two rows
//! (the 直播 tab's 我的关注 block, `pages/live_discover.rs`).
//!
//! Each slot is a flat button: avatar in an accent ring plus a one-line,
//! ellipsized name. Slots are a fixed width; the width the strip gets
//! decides how many fit in a row (it never asks for more than one slot of
//! width, so it never widens the window and never scrolls sideways). When
//! two rows cannot hold every streamer, the last slot becomes a 「…」 slot.
//! A resize only re-allocates: slots that do not fit are hidden with
//! `set_child_visible(false)`, never rebuilt.
//!
//! Signals: `room-activated (room_id)` on click / Enter / Space,
//! `space-activated (mid, name)` on secondary click, `more-activated ()`
//! on the 「…」 slot.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use bili_api::LiveRoomItem;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;

/// Minimum slot width (px); the slot grows if a button needs more.
pub const SLOT_W: i32 = 80;
/// Gap between the two rows (px).
pub const ROW_SPACING: i32 = 6;
/// Rows at most.
pub const MAX_ROWS: usize = 2;
const AVATAR: i32 = 48;

/// Slots per row at `width` (at least one).
pub fn per_row(width: i32, slot_w: i32) -> usize {
    if slot_w <= 0 {
        return 1;
    }
    usize::try_from(width / slot_w).unwrap_or(0).max(1)
}

/// `(streamer slots shown, overflow 「…」 slot shown)` for `n` streamers
/// with `per_row` slots per row.
pub fn layout_slots(n: usize, per_row: usize) -> (usize, bool) {
    let cap = MAX_ROWS * per_row.max(1);
    if n <= cap {
        (n, false)
    } else {
        (cap - 1, true)
    }
}

/// Rows used by `n` streamers.
pub fn row_count(n: usize, per_row: usize) -> usize {
    match n {
        0 => 0,
        n if n <= per_row.max(1) => 1,
        _ => MAX_ROWS,
    }
}

pub fn overflow_count(total: usize, shown: usize) -> usize {
    total.saturating_sub(shown)
}

pub fn overflow_label(hidden: usize) -> String {
    format!("还有 {hidden} 人")
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct LiveFollowStrip {
        /// One button per streamer, in list order.
        pub(super) slots: RefCell<Vec<gtk4::Button>>,
        /// The 「…」 slot (built once).
        pub(super) more: OnceCell<gtk4::Button>,
        pub(super) more_hidden: Cell<usize>,
        pub(super) more_label: OnceCell<gtk4::Label>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LiveFollowStrip {
        type ParentType = gtk4::Widget;
        type Type = super::LiveFollowStrip;
        const NAME: &'static str = "BilinuxLiveFollowStrip";
    }

    impl ObjectImpl for LiveFollowStrip {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("room-activated")
                        .param_types([i64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("room-middle-activated")
                        .param_types([i64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("space-activated")
                        .param_types([i64::static_type(), String::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("more-activated")
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            let icon = gtk4::Image::builder()
                .icon_name(crate::icons::MORE_HORIZ)
                .pixel_size(24)
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .hexpand(true)
                .vexpand(true)
                .build();
            let dot = gtk4::Box::builder()
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .css_classes([crate::theme::LIVE_MORE_DOT])
                .build();
            dot.append(&icon);
            let content = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .valign(gtk4::Align::Start)
                .build();
            let label = gtk4::Label::builder()
                .label("还有 0 人")
                .css_classes([crate::theme::LIVE_SLOT_NAME])
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .max_width_chars(6)
                .build();
            content.append(&dot);
            content.append(&label);
            let more = gtk4::Button::builder()
                .child(&content)
                .css_classes(["flat", crate::theme::LIVE_SLOT])
                .tooltip_text("查看全部")
                .build();
            let weak = obj.downgrade();
            more.connect_clicked(move |_| {
                if let Some(strip) = weak.upgrade() {
                    strip.emit_by_name::<()>("more-activated", &[]);
                }
            });
            more.set_parent(&*obj);
            more.set_child_visible(false);
            let _ = self.more.set(more);
            let _ = self.more_label.set(label);
        }

        fn dispose(&self) {
            for slot in self.slots.borrow_mut().drain(..) {
                slot.unparent();
            }
            if let Some(more) = self.more.get() {
                more.unparent();
            }
        }
    }

    impl WidgetImpl for LiveFollowStrip {
        fn request_mode(&self) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (slot_w, slot_h) = self.slot_size();
            if orientation == gtk4::Orientation::Horizontal {
                return (slot_w, slot_w, -1, -1);
            }
            let n = self.slots.borrow().len();
            let width = if for_size < 0 { slot_w } else { for_size };
            let rows = row_count(n, per_row(width, slot_w)) as i32;
            let h = if rows == 0 {
                0
            } else {
                rows * slot_h + (rows - 1) * ROW_SPACING
            };
            (h, h, -1, -1)
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            let (slot_w, slot_h) = self.slot_size();
            let per_row = per_row(width, slot_w);
            let slots = self.slots.borrow();
            let (shown, overflow) = layout_slots(slots.len(), per_row);
            let place = |widget: &gtk4::Button, index: usize| {
                let x = (index % per_row) as i32 * slot_w;
                let y = (index / per_row) as i32 * (slot_h + ROW_SPACING);
                widget.size_allocate(&gtk4::Allocation::new(x, y, slot_w, slot_h), -1);
            };
            for (i, slot) in slots.iter().enumerate() {
                let visible = i < shown;
                if slot.is_child_visible() != visible {
                    slot.set_child_visible(visible);
                }
                if visible {
                    place(slot, i);
                }
            }
            if let Some(more) = self.more.get() {
                if more.is_child_visible() != overflow {
                    more.set_child_visible(overflow);
                }
                if overflow {
                    place(more, shown);
                }
            }
            let hidden = overflow_count(slots.len(), shown);
            if overflow && self.more_hidden.replace(hidden) != hidden {
                let weak = self.obj().downgrade();
                glib::idle_add_local_once(move || {
                    let Some(strip) = weak.upgrade() else {
                        return;
                    };
                    if let Some(label) = strip.imp().more_label.get() {
                        label.set_label(&overflow_label(hidden));
                    }
                });
            }
        }
    }

    impl LiveFollowStrip {
        /// `(width, height)` of one slot: at least [`SLOT_W`] wide, as tall
        /// as the tallest of a streamer slot and the 「…」 slot.
        pub(super) fn slot_size(&self) -> (i32, i32) {
            let slots = self.slots.borrow();
            let probes = slots.first().into_iter().chain(self.more.get());
            let mut w = SLOT_W;
            let mut h = 0;
            for probe in probes {
                let (min_w, _, _, _) = probe.measure(gtk4::Orientation::Horizontal, -1);
                w = w.max(min_w);
            }
            let probes = slots.first().into_iter().chain(self.more.get());
            for probe in probes {
                let (_, nat_h, _, _) = probe.measure(gtk4::Orientation::Vertical, w);
                h = h.max(nat_h);
            }
            (w, h)
        }
    }
}

glib::wrapper! {
    pub struct LiveFollowStrip(ObjectSubclass<imp::LiveFollowStrip>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl LiveFollowStrip {
    pub fn new() -> Self {
        crate::theme::install();
        glib::Object::new()
    }

    pub fn connect_room_activated<F: Fn(&Self, i64) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("room-activated", false, move |values| {
            let strip = values[0].get::<LiveFollowStrip>().expect("strip arg");
            let room = values[1].get::<i64>().expect("room arg");
            f(&strip, room);
            None
        })
    }

    pub fn connect_room_middle_activated<F: Fn(&Self, i64) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("room-middle-activated", false, move |values| {
            let strip = values[0].get::<LiveFollowStrip>().expect("strip arg");
            let room = values[1].get::<i64>().expect("room arg");
            f(&strip, room);
            None
        })
    }

    pub fn connect_space_activated<F: Fn(&Self, i64, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("space-activated", false, move |values| {
            let strip = values[0].get::<LiveFollowStrip>().expect("strip arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            let name = values[2].get::<&str>().expect("name arg");
            f(&strip, mid, name);
            None
        })
    }

    pub fn connect_more_activated<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("more-activated", false, move |values| {
            let strip = values[0].get::<LiveFollowStrip>().expect("strip arg");
            f(&strip);
            None
        })
    }

    /// Replace the streamers (rebuilds the slots; avatars load through
    /// `cache`).
    pub fn set_rooms(&self, rooms: &[LiveRoomItem], cache: &Rc<CoverCache>) {
        let imp = self.imp();
        for slot in imp.slots.borrow_mut().drain(..) {
            slot.unparent();
        }
        let slots: Vec<gtk4::Button> = rooms.iter().map(|r| self.slot(r, cache)).collect();
        // Keep the 「…」 slot last in focus order.
        let more = imp.more.get();
        for slot in &slots {
            match more {
                Some(more) => slot.insert_before(self, Some(more)),
                None => slot.set_parent(self),
            }
        }
        *imp.slots.borrow_mut() = slots;
        imp.more_hidden.set(0);
        self.queue_resize();
    }

    /// Streamer slots, in list order (tests).
    pub fn slots(&self) -> Vec<gtk4::Button> {
        self.imp().slots.borrow().clone()
    }

    /// The 「…」 slot (tests).
    pub fn more_button(&self) -> gtk4::Button {
        self.imp().more.get().expect("built in constructed").clone()
    }

    pub fn more_label_text(&self) -> String {
        self.imp()
            .more_label
            .get()
            .map_or_else(String::new, |label| label.label().to_string())
    }

    fn slot(&self, room: &LiveRoomItem, cache: &Rc<CoverCache>) -> gtk4::Button {
        let avatar = adw::Avatar::new(AVATAR, Some(&room.uname), true);
        let ring = ring_box(&avatar);
        let name = gtk4::Label::builder()
            .label(&room.uname)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(6)
            .css_classes([crate::theme::LIVE_SLOT_NAME])
            .build();
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .valign(gtk4::Align::Start)
            .build();
        content.append(&ring);
        content.append(&name);
        let button = gtk4::Button::builder()
            .child(&content)
            .css_classes(["flat", crate::theme::LIVE_SLOT])
            .tooltip_text(&room.uname)
            .build();

        let room_id = room.room_id;
        let weak = self.downgrade();
        button.connect_clicked(move |_| {
            if let Some(strip) = weak.upgrade() {
                strip.emit_by_name::<()>("room-activated", &[&room_id]);
            }
        });
        let secondary = gtk4::GestureClick::builder()
            .button(gtk4::gdk::BUTTON_SECONDARY)
            .build();
        let (mid, uname) = (room.uid, room.uname.clone());
        let weak = self.downgrade();
        secondary.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            if mid <= 0 {
                return;
            }
            if let Some(strip) = weak.upgrade() {
                strip.emit_by_name::<()>("space-activated", &[&mid, &uname]);
            }
        });
        let weak = self.downgrade();
        crate::tab_open::install_middle_click(
            &button,
            move || room_id > 0,
            move || {
                if let Some(strip) = weak.upgrade() {
                    strip.emit_by_name::<()>("room-middle-activated", &[&room_id]);
                }
            },
        );
        button.add_controller(secondary);

        if !room.face.is_empty() {
            let url = crate::cover_cache::avatar_url(&room.face);
            let weak = avatar.downgrade();
            cache.request_once(&url, move |texture| {
                if let (Some(avatar), Some(texture)) = (weak.upgrade(), texture) {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
            });
        }
        button
    }
}

impl Default for LiveFollowStrip {
    fn default() -> Self {
        Self::new()
    }
}

/// Accent ring around `child` (centered in the slot).
fn ring_box(child: &impl IsA<gtk4::Widget>) -> gtk4::Box {
    let ring = gtk4::Box::builder()
        .halign(gtk4::Align::Center)
        .css_classes([crate::theme::LIVE_RING])
        .build();
    ring.append(child);
    ring
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_row_is_at_least_one() {
        assert_eq!(per_row(0, SLOT_W), 1);
        assert_eq!(per_row(SLOT_W - 1, SLOT_W), 1);
        assert_eq!(per_row(SLOT_W * 5 + 3, SLOT_W), 5);
        assert_eq!(per_row(100, 0), 1);
    }

    #[test]
    fn layout_slots_fills_two_rows_then_overflows() {
        assert_eq!(layout_slots(0, 4), (0, false));
        assert_eq!(layout_slots(3, 4), (3, false));
        assert_eq!(layout_slots(8, 4), (8, false), "exactly two rows");
        assert_eq!(layout_slots(9, 4), (7, true), "last slot is 「…」");
        assert_eq!(layout_slots(100, 1), (1, true));
        assert_eq!(layout_slots(2, 1), (2, false));
        assert_eq!(layout_slots(5, 0), (1, true), "zero per row counts as one");
    }

    #[test]
    fn row_count_is_one_or_two() {
        assert_eq!(row_count(0, 4), 0);
        assert_eq!(row_count(4, 4), 1);
        assert_eq!(row_count(5, 4), 2);
        assert_eq!(row_count(50, 4), 2);
    }

    #[test]
    fn overflow_label_counts_hidden_rooms() {
        assert_eq!(overflow_count(9, 7), 2);
        assert_eq!(overflow_label(2), "还有 2 人");
    }

    fn room(id: i64) -> LiveRoomItem {
        LiveRoomItem {
            room_id: id,
            uid: 100 + id,
            uname: format!("主播{id}"),
            title: String::new(),
            cover: String::new(),
            area: String::new(),
            online: 0,
            face: String::new(),
        }
    }

    fn visible(strip: &LiveFollowStrip) -> (usize, bool) {
        let shown = strip
            .slots()
            .iter()
            .filter(|s| s.is_child_visible())
            .count();
        (shown, strip.more_button().is_child_visible())
    }

    // GDK_BACKEND=x11 xvfb-run -a cargo test -p bilinux live_follow_strip -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn live_follow_strip_widget_checks() {
        adw::init().expect("display");
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let strip = LiveFollowStrip::new();
        let rooms: Vec<LiveRoomItem> = (1..=9).map(room).collect();
        strip.set_rooms(&rooms, &cache);
        assert_eq!(strip.slots().len(), 9);

        let (slot_w, slot_h) = strip.imp().slot_size();
        assert!(slot_w >= SLOT_W && slot_h > 0, "{slot_w}x{slot_h}");
        let (min_w, nat_w, _, _) = strip.measure(gtk4::Orientation::Horizontal, -1);
        assert_eq!((min_w, nat_w), (slot_w, slot_w), "never widens the window");

        let alloc = |per: i32| {
            let width = slot_w * per + slot_w / 2;
            let (_, h, _, _) = strip.measure(gtk4::Orientation::Vertical, width);
            strip.size_allocate(&gtk4::Allocation::new(0, 0, width, h), -1);
            h
        };
        // 4 per row: 9 > 8 → 7 streamers + 「还有 2 人」, two rows.
        let h = alloc(4);
        assert_eq!(visible(&strip), (7, true));
        assert_eq!(h, 2 * slot_h + ROW_SPACING);
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        assert_eq!(strip.more_label_text(), "还有 2 人");
        // 5 per row: all 9 fit in two rows.
        alloc(5);
        assert_eq!(visible(&strip), (9, false));
        // 10 per row: one row.
        let h = alloc(10);
        assert_eq!(visible(&strip), (9, false));
        assert_eq!(h, slot_h);
        // Narrow again: hidden, not rebuilt.
        let before = strip.slots();
        alloc(2);
        assert_eq!(visible(&strip), (3, true));
        assert_eq!(strip.slots(), before, "resize does not rebuild");
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        assert_eq!(strip.more_label_text(), "还有 6 人");

        let rooms_hit = Rc::new(RefCell::new(Vec::new()));
        let spaces = Rc::new(RefCell::new(Vec::new()));
        let more = Rc::new(std::cell::Cell::new(0));
        {
            let rooms_hit = Rc::clone(&rooms_hit);
            strip.connect_room_activated(move |_, room| rooms_hit.borrow_mut().push(room));
        }
        {
            let spaces = Rc::clone(&spaces);
            strip.connect_space_activated(move |_, mid, name| {
                spaces.borrow_mut().push((mid, name.to_owned()))
            });
        }
        {
            let more = Rc::clone(&more);
            strip.connect_more_activated(move |_| more.set(more.get() + 1));
        }
        strip.slots()[1].emit_clicked();
        strip.more_button().emit_clicked();
        strip.emit_by_name::<()>("space-activated", &[&7i64, &"主播7"]);
        assert_eq!(*rooms_hit.borrow(), vec![2]);
        assert_eq!(more.get(), 1);
        assert_eq!(*spaces.borrow(), vec![(7, "主播7".to_owned())]);
        assert!(strip.slots()[0].is_focusable());

        strip.set_rooms(&[], &cache);
        let (_, h, _, _) = strip.measure(gtk4::Orientation::Vertical, 400);
        assert_eq!(h, 0, "no streamers: no rows");
    }
}
