//! Reddit-style collapse control of a comment tree node, drawn on the
//! node's own guide line (`widgets/reply_row.rs` places it so its circle
//! centre is the node's line x).
//!
//! - Expanded: a [`SIZE`] px circle with a minus sign.
//! - Collapsed: a capsule of the same height whose left semicircle is that
//!   same circle (plus sign), followed by「展开 N 条回复」.
//!
//! Geometry: the allocation is exactly `SIZE` tall (and `SIZE` wide when
//! expanded; size request, CSS min size / padding / border 0). Everything
//! is drawn from the allocation: the circle's centre is the allocation's
//! centre (the capsule's left circle the same point), and the glyph's two
//! arms cross exactly there, with equal arms and the same 1 px stroke as
//! the outline. `SIZE` is odd so that centre is a half pixel: a 1 px
//! stroke through it fills whole device pixels at scale 1 and 2 (and the
//! row's guide line, also centred on a half pixel, goes through the same
//! point; see `reply_row::toggle_margins`). At fractional scales nothing
//! is pixel-aligned, but every part still shares that one centre.
//!
//! A real `gtk::Button` (flat), so it is focusable from the keyboard,
//! activates and claims its clicks (the list item does not activate). It
//! does not take focus on click: a focus grab inside the `ListView` makes
//! GTK scroll the row fully into view first (`set_focus_child`), which
//! moved a partly visible row for a frame before the panel re-anchored.
//! The outline and glyph are stroked in `snapshot` from `widget.color()`;
//! the hover tint is the flat button's CSS background, rounded by
//! `theme::REPLY_TOGGLE`.

use std::cell::Cell;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, graphene, gsk};

use crate::theme;

/// Circle diameter and capsule height (px); odd, see the module docs.
pub const SIZE: i32 = 21;
/// Outline and glyph stroke (px).
const STROKE: f32 = 1.0;
/// Outline: 1 px, a bit stronger than the guides (25 %).
const OUTLINE_ALPHA: f32 = 0.45;
const GLYPH_ALPHA: f32 = 0.75;
/// Half length of the minus / plus arms (px).
const GLYPH_ARM: f32 = 4.5;
/// Label spacing inside the capsule: after the circle, before the end cap.
const LABEL_START: i32 = SIZE + 1;
const LABEL_END: i32 = 8;

mod imp {
    use super::*;

    pub struct ReplyToggle {
        pub(super) label: gtk4::Label,
        pub(super) collapsed: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ReplyToggle {
        type ParentType = gtk4::Button;
        type Type = super::ReplyToggle;
        const NAME: &'static str = "BilinuxReplyToggle";

        fn new() -> Self {
            Self {
                label: gtk4::Label::builder()
                    .margin_start(LABEL_START)
                    .margin_end(LABEL_END)
                    .css_classes(["caption"])
                    .visible(false)
                    .build(),
                collapsed: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for ReplyToggle {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_has_frame(false);
            obj.set_focus_on_click(false);
            obj.set_size_request(SIZE, SIZE);
            obj.add_css_class(theme::REPLY_TOGGLE);
            obj.set_valign(gtk4::Align::Center);
            obj.set_halign(gtk4::Align::Start);
            obj.set_hexpand(false);
            obj.set_child(Some(&self.label));
            obj.set_cursor_from_name(Some("pointer"));
        }
    }

    impl WidgetImpl for ReplyToggle {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            // Hover / focus background from CSS, then the label.
            self.parent_snapshot(snapshot);
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            if w < 2.0 || h < 2.0 {
                return;
            }
            let fg = obj.color();
            let tint =
                |alpha: f32| gdk::RGBA::new(fg.red(), fg.green(), fg.blue(), fg.alpha() * alpha);
            let stroke = gsk::Stroke::new(STROKE);
            // Outline inset half a stroke: it covers exactly the
            // allocation's outer ring, so guide ends at the top / bottom
            // edge meet it.
            let half = STROKE / 2.0;
            let outline = gsk::PathBuilder::new();
            outline.add_rounded_rect(&gsk::RoundedRect::from_rect(
                graphene::Rect::new(half, half, w - STROKE, h - STROKE),
                h / 2.0 - half,
            ));
            snapshot.append_stroke(&outline.to_path(), &stroke, &tint(OUTLINE_ALPHA));
            // Glyph: arms crossing at the (left) circle's centre.
            let (cx, cy) = glyph_centre(w, h);
            let glyph = gsk::PathBuilder::new();
            glyph.move_to(cx - GLYPH_ARM, cy);
            glyph.line_to(cx + GLYPH_ARM, cy);
            if self.collapsed.get() {
                glyph.move_to(cx, cy - GLYPH_ARM);
                glyph.line_to(cx, cy + GLYPH_ARM);
            }
            snapshot.append_stroke(&glyph.to_path(), &stroke, &tint(GLYPH_ALPHA));
        }
    }

    impl ButtonImpl for ReplyToggle {}
}

glib::wrapper! {
    pub struct ReplyToggle(ObjectSubclass<imp::ReplyToggle>)
        @extends gtk4::Button, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Actionable, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for ReplyToggle {
    fn default() -> Self {
        Self::new()
    }
}

/// Centre of the circle (expanded) or of the capsule's left circle, in
/// allocation coordinates: `h / 2` on both axes (expanded `w == h`).
fn glyph_centre(_w: f32, h: f32) -> (f32, f32) {
    (h / 2.0, h / 2.0)
}

/// Accessible name (and capsule text when collapsed).
fn state_text(collapsed: bool, count: u32) -> String {
    if collapsed {
        format!("展开 {count} 条回复")
    } else {
        "收起回复".to_owned()
    }
}

impl ReplyToggle {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// `count`: loaded descendants (hidden ones included).
    pub fn set_state(&self, collapsed: bool, count: u32) {
        let imp = self.imp();
        imp.collapsed.set(collapsed);
        let text = state_text(collapsed, count);
        imp.label.set_visible(collapsed);
        imp.label.set_label(if collapsed { &text } else { "" });
        self.update_property(&[gtk4::accessible::Property::Label(&text)]);
        self.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_text_names_both_states() {
        assert_eq!(state_text(false, 3), "收起回复");
        assert_eq!(state_text(true, 3), "展开 3 条回复");
    }

    // The capsule text clears the circle; the centre is a half pixel.
    const _: () = assert!(LABEL_START >= SIZE && SIZE % 2 == 1);

    #[test]
    fn glyph_sits_at_the_allocation_centre() {
        let s = SIZE as f32;
        assert_eq!(glyph_centre(s, s), (s / 2.0, s / 2.0));
        // Capsule: the left circle's centre, same point as expanded.
        assert_eq!(glyph_centre(120.0, s), (s / 2.0, s / 2.0));
        // Arm ends on whole pixels (crisp caps at scale 1 and 2).
        let c = s / 2.0;
        assert_eq!((c - GLYPH_ARM).fract(), 0.0);
        assert_eq!((c + GLYPH_ARM).fract(), 0.0);
    }
}
