//! Stat glyphs (play / danmaku / like / clock for the card stats rows,
//! forward / comment for the dynamics card, coin / star for the detail and
//! article interaction bars, like / dislike for comment rows). Built-in path
//! data parsed once per thread with `gsk::Path::parse` and drawn with the
//! widget's CSS colour, so it follows the text colour and dark / light without
//! an icon theme, GResource or build script.
//!
//! All 10 glyphs use rounded corners and round stroke caps/joins to match the
//! bundled Material Symbols Rounded (`wght=500`) icon set. Interactive glyphs
//! (`Like`, `Dislike`, `Coin`, `Star`) support dual-state outline (`filled =
//! false`) and solid (`filled = true`) rendering via [`StatIcon::set_filled`].

use std::cell::Cell;
use std::f32::consts::FRAC_PI_2;
use std::fmt::Write as _;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{graphene, gsk};

/// Logical size of the glyph box (and default path coordinate space).
pub const STAT_ICON_SIZE: i32 = 14;
/// ViewBox size for the coin glyph (circle + letter B).
const COIN_VIEWBOX: f32 = 16.0;
/// Rounded stroke width for 14×14 stroked glyphs (matches Material Symbols `wght=500`).
const STAT_STROKE_WIDTH: f32 = 1.3;
/// Rounded stroke width for the 16×16 outline coin glyph.
const COIN_STROKE_WIDTH: f32 = 1.5;
/// Diagonal slash for `DanmakuOff`, stroked separately with round caps so
/// even-odd intersections cannot cut through the frame.
const DANMAKU_SLASH: &str = "M 1.6 1.6 L 12.4 12.4";

/// Which glyph to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatGlyph {
    #[default]
    Play,
    Danmaku,
    DanmakuOff,
    Like,
    Clock,
    Forward,
    Comment,
    Coin,
    Star,
    /// [`Self::Like`] upside down.
    Dislike,
}

impl StatGlyph {
    const ALL: [StatGlyph; 10] = [
        Self::Play,
        Self::Danmaku,
        Self::Like,
        Self::Clock,
        Self::Forward,
        Self::Comment,
        Self::Coin,
        Self::Star,
        Self::Dislike,
        Self::DanmakuOff,
    ];

    fn index(self) -> usize {
        match self {
            Self::Play => 0,
            Self::Danmaku => 1,
            Self::Like => 2,
            Self::Clock => 3,
            Self::Forward => 4,
            Self::Comment => 5,
            Self::Coin => 6,
            Self::Star => 7,
            Self::Dislike => 8,
            Self::DanmakuOff => 9,
        }
    }

    /// True if this glyph has distinct outline (`filled = false`) and solid
    /// (`filled = true`) states.
    pub fn supports_filled(self) -> bool {
        matches!(self, Self::Like | Self::Dislike | Self::Coin | Self::Star)
    }

    /// SVG path data in the glyph's logical box (`14×14`, or `16×16` for
    /// [`Self::Coin`]).
    fn path_data(self, filled: bool) -> String {
        let frame = format!(
            "{} {}",
            rounded_rect(1.0, 2.0, 13.0, 12.0, 2.5),
            rounded_rect(2.3, 3.3, 11.7, 10.7, 1.3)
        );
        match (self, filled) {
            (Self::Play, _) => format!(
                "{frame} {}",
                rounded_polygon(&[(5.5, 4.9), (9.7, 7.0), (5.5, 9.1)], &[0.55, 0.55, 0.55])
            ),
            (Self::Danmaku | Self::DanmakuOff, _) => format!(
                "{frame} {} {}",
                rounded_rect(4.0, 5.2, 10.0, 6.4, 0.6),
                rounded_rect(4.0, 7.6, 8.4, 8.8, 0.6)
            ),
            (Self::Like, false) => concat!(
                // Rounded outline hand + thumb (closed) with attached cuff.
                "M 4.4 6.2 L 7.1 2.2 Q 8.3 1.4 8.6 2.7 L 8.1 5.5 L 11.0 5.5 ",
                "Q 12.3 5.5 12.0 6.8 L 11.0 10.9 Q 10.7 12.0 9.5 12.0 L 4.4 12.0 Z ",
                "M 4.4 6.2 L 2.5 6.2 Q 1.7 6.2 1.7 7.0 L 1.7 11.2 Q 1.7 12.0 2.5 12.0 L 4.4 12.0"
            )
            .to_owned(),
            (Self::Like, true) => format!(
                "{} {}",
                rounded_rect(1.1, 5.6, 3.6, 12.6, 0.9),
                concat!(
                    "M 4.7 6.4 Q 4.7 5.9 5.0 5.5 L 7.3 1.9 Q 8.8 1.1 9.0 2.8 ",
                    "L 8.5 5.0 L 11.2 5.0 Q 12.9 5.0 12.5 6.6 L 11.4 11.2 ",
                    "Q 11.0 12.6 9.6 12.6 L 5.5 12.6 Q 4.7 12.6 4.7 11.8 Z"
                )
            ),
            (Self::Dislike, false) => concat!(
                // Vertical mirror of outline `Like` (y → 14 − y).
                "M 4.4 7.8 L 7.1 11.8 Q 8.3 12.6 8.6 11.3 L 8.1 8.5 L 11.0 8.5 ",
                "Q 12.3 8.5 12.0 7.2 L 11.0 3.1 Q 10.7 2.0 9.5 2.0 L 4.4 2.0 Z ",
                "M 4.4 7.8 L 2.5 7.8 Q 1.7 7.8 1.7 7.0 L 1.7 2.8 Q 1.7 2.0 2.5 2.0 L 4.4 2.0"
            )
            .to_owned(),
            (Self::Dislike, true) => format!(
                "{} {}",
                rounded_rect(1.1, 1.4, 3.6, 8.4, 0.9),
                concat!(
                    "M 4.7 7.6 Q 4.7 8.1 5.0 8.5 L 7.3 12.1 Q 8.8 12.9 9.0 11.2 ",
                    "L 8.5 9.0 L 11.2 9.0 Q 12.9 9.0 12.5 7.4 L 11.4 2.8 ",
                    "Q 11.0 1.4 9.6 1.4 L 5.5 1.4 Q 4.7 1.4 4.7 2.2 Z"
                )
            ),
            // Stroked clock: circle + round-capped hands.
            (Self::Clock, _) => concat!(
                "M 12.35 7 A 5.35 5.35 0 1 0 1.65 7 A 5.35 5.35 0 1 0 12.35 7 Z ",
                "M 7 4.0 L 7 7 L 9.4 7"
            )
            .to_owned(),
            // Stroked rounded share/forward arrow: curved shaft + chevron head.
            (Self::Forward, _) => {
                "M 2.0 11.4 Q 2.4 5.6 11.6 5.6 M 8.4 2.4 L 11.8 5.6 L 8.4 8.8".to_owned()
            }
            // Stroked rounded speech bubble with bottom-left tail.
            (Self::Comment, _) => concat!(
                "M 3.9 2.3 L 10.1 2.3 Q 12.1 2.3 12.1 4.3 L 12.1 8.1 ",
                "Q 12.1 10.1 10.1 10.1 L 4.4 10.1 L 1.9 12.3 L 1.9 4.3 ",
                "Q 1.9 2.3 3.9 2.3 Z"
            )
            .to_owned(),
            // Coin outline: 16×16 stroked circle + letter B (1.5 px round stroke).
            (Self::Coin, false) => concat!(
                "M 14.25 8 A 6.25 6.25 0 1 0 1.75 8 A 6.25 6.25 0 1 0 14.25 8 Z ",
                "M 6.1 5 v 6 M 6.1 5 h 2.1 a 1.5 1.5 0 0 1 0 3 H 6.1 ",
                "M 6.1 8 h 2.4 a 1.5 1.5 0 0 1 0 3 H 6.1"
            )
            .to_owned(),
            // Coin filled: solid 16×16 disc with even-odd carved-out rounded B
            // (outer disc + B outer contour + upper/lower bowl counters).
            (Self::Coin, true) => concat!(
                "M 15 8 A 7 7 0 1 0 1 8 A 7 7 0 1 0 15 8 Z ",
                "M 6.0 4.2 L 8.0 4.2 A 2.0 2.0 0 0 1 9.2 7.8 ",
                "L 9.5 8.2 A 2.0 2.0 0 0 1 8.3 11.8 ",
                "L 6.0 11.8 Q 5.3 11.8 5.3 11.1 L 5.3 4.9 Q 5.3 4.2 6.0 4.2 Z ",
                "M 6.6 5.45 L 7.8 5.45 A 0.95 0.95 0 0 1 7.8 7.35 L 6.6 7.35 Z ",
                "M 6.6 8.65 L 8.1 8.65 A 0.95 0.95 0 0 1 8.1 10.55 L 6.6 10.55 Z"
            )
            .to_owned(),
            // Five-point star: stroked round-join outline when inactive,
            // smooth rounded-tip solid star when active.
            (Self::Star, false) => star_outline_path(7.0, 7.3, 5.3, 2.45),
            (Self::Star, true) => {
                let pts = star_vertices(7.0, 7.3, 5.95, 2.85);
                let radii = [0.65, 0.3, 0.65, 0.3, 0.65, 0.3, 0.65, 0.3, 0.65, 0.3];
                rounded_polygon(&pts, &radii)
            }
        }
    }

    fn viewbox(self) -> f32 {
        match self {
            Self::Coin => COIN_VIEWBOX,
            _ => STAT_ICON_SIZE as f32,
        }
    }

    /// Stroke width when the `(glyph, filled)` variant is stroked; `None` means
    /// `gsk::FillRule::EvenOdd` fill.
    fn stroke_width(self, filled: bool) -> Option<f32> {
        match (self, filled) {
            (Self::Coin, false) => Some(COIN_STROKE_WIDTH),
            (Self::Clock | Self::Forward | Self::Comment, _) => Some(STAT_STROKE_WIDTH),
            (Self::Like | Self::Dislike | Self::Star, false) => Some(STAT_STROKE_WIDTH),
            _ => None,
        }
    }

    fn round_stroke(width: f32) -> gsk::Stroke {
        let stroke = gsk::Stroke::new(width);
        stroke.set_line_cap(gsk::LineCap::Round);
        stroke.set_line_join(gsk::LineJoin::Round);
        stroke
    }

    /// The parsed path for `(self, filled)`, cached per thread (`gsk::Path` is
    /// not `Send`).
    pub(crate) fn path(self, filled: bool) -> gsk::Path {
        thread_local! {
            static PATHS: [gsk::Path; StatGlyph::ALL.len() * 2] = std::array::from_fn(|slot| {
                let glyph = StatGlyph::ALL[slot / 2];
                let filled = slot % 2 == 1;
                gsk::Path::parse(&glyph.path_data(filled)).expect("built-in stat glyph path")
            });
        }
        let slot = self.index() * 2 + usize::from(filled);
        PATHS.with(|paths| paths[slot].clone())
    }
}

/// Closed rounded rectangle `(x0, y0)–(x1, y1)` with corner radius `r`,
/// as quadratic-corner SVG path data.
fn rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> String {
    format!(
        "M {a} {y0} L {b} {y0} Q {x1} {y0} {x1} {c} L {x1} {d} Q {x1} {y1} {b} {y1} \
         L {a} {y1} Q {x0} {y1} {x0} {d} L {x0} {c} Q {x0} {y0} {a} {y0} Z",
        a = x0 + r,
        b = x1 - r,
        c = y0 + r,
        d = y1 - r,
    )
}

/// 10 alternating outer/inner vertices of a 5-point star centered at `(cx, cy)`.
fn star_vertices(cx: f32, cy: f32, outer_r: f32, inner_r: f32) -> [(f32, f32); 10] {
    std::array::from_fn(|i| {
        let angle = -FRAC_PI_2 + (i as f32) * (std::f32::consts::TAU / 10.0);
        let r = if i % 2 == 0 { outer_r } else { inner_r };
        (cx + r * angle.cos(), cy + r * angle.sin())
    })
}

/// Closed 5-point star polygon path (for round-join stroking).
fn star_outline_path(cx: f32, cy: f32, outer_r: f32, inner_r: f32) -> String {
    let pts = star_vertices(cx, cy, outer_r, inner_r);
    let mut out = String::new();
    for (i, (x, y)) in pts.iter().enumerate() {
        let cmd = if i == 0 { "M" } else { " L" };
        let _ = write!(out, "{cmd} {x:.3} {y:.3}");
    }
    out.push_str(" Z");
    out
}

/// Closed polygon with each vertex rounded via a quadratic Bezier corner inset
/// by `radii[i]` along the adjacent edges.
fn rounded_polygon(pts: &[(f32, f32)], radii: &[f32]) -> String {
    debug_assert_eq!(pts.len(), radii.len());
    let n = pts.len();
    let mut out = String::new();
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let curr = pts[i];
        let next = pts[(i + 1) % n];
        let (dx1, dy1) = (curr.0 - prev.0, curr.1 - prev.1);
        let len1 = dx1.hypot(dy1);
        let d1 = radii[i].min(len1 * 0.45);
        let entry = (curr.0 - dx1 * (d1 / len1), curr.1 - dy1 * (d1 / len1));

        let (dx2, dy2) = (next.0 - curr.0, next.1 - curr.1);
        let len2 = dx2.hypot(dy2);
        let d2 = radii[i].min(len2 * 0.45);
        let exit = (curr.0 + dx2 * (d2 / len2), curr.1 + dy2 * (d2 / len2));

        let cmd = if i == 0 { "M" } else { " L" };
        let _ = write!(
            out,
            "{cmd} {:.3} {:.3} Q {:.3} {:.3} {:.3} {:.3}",
            entry.0, entry.1, curr.0, curr.1, exit.0, exit.1
        );
    }
    out.push_str(" Z");
    out
}

mod imp {
    use super::*;

    pub struct StatIcon {
        pub(super) glyph: Cell<StatGlyph>,
        pub(super) size: Cell<i32>,
        pub(super) filled: Cell<bool>,
    }

    impl Default for StatIcon {
        fn default() -> Self {
            Self {
                glyph: Cell::new(StatGlyph::default()),
                size: Cell::new(STAT_ICON_SIZE),
                filled: Cell::new(false),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for StatIcon {
        const NAME: &'static str = "BilinuxStatIcon";
        type Type = super::StatIcon;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for StatIcon {}

    impl WidgetImpl for StatIcon {
        fn measure(&self, _orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = self.size.get().max(1);
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let glyph = self.glyph.get();
            let filled = self.filled.get();
            let size = glyph.viewbox();
            let scale = (w / size).min(h / size);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(
                (w - size * scale) / 2.0,
                (h - size * scale) / 2.0,
            ));
            snapshot.scale(scale, scale);
            let path = glyph.path(filled);
            if let Some(stroke_width) = glyph.stroke_width(filled) {
                let stroke = StatGlyph::round_stroke(stroke_width);
                snapshot.append_stroke(&path, &stroke, &obj.color());
            } else {
                snapshot.append_fill(&path, gsk::FillRule::EvenOdd, &obj.color());
                if glyph == StatGlyph::DanmakuOff {
                    // Stroke separately with round caps so even-odd intersections
                    // cannot cut through the frame.
                    thread_local! {
                        static SLASH: gsk::Path = gsk::Path::parse(DANMAKU_SLASH)
                            .expect("built-in danmaku slash");
                    }
                    let stroke = StatGlyph::round_stroke(STAT_STROKE_WIDTH);
                    SLASH.with(|slash| {
                        snapshot.append_stroke(slash, &stroke, &obj.color());
                    });
                }
            }
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    pub struct StatIcon(ObjectSubclass<imp::StatIcon>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl StatIcon {
    pub fn new(glyph: StatGlyph) -> Self {
        Self::with_size(glyph, STAT_ICON_SIZE)
    }

    pub fn with_size(glyph: StatGlyph, size: i32) -> Self {
        let icon: Self = glib::Object::builder()
            .property("valign", gtk4::Align::Center)
            .property("accessible-role", gtk4::AccessibleRole::Presentation)
            .build();
        icon.imp().glyph.set(glyph);
        icon.imp().size.set(size.max(1));
        icon
    }

    pub fn glyph(&self) -> StatGlyph {
        self.imp().glyph.get()
    }

    pub fn set_glyph(&self, glyph: StatGlyph) {
        if self.imp().glyph.replace(glyph) != glyph {
            self.queue_draw();
        }
    }

    pub fn filled(&self) -> bool {
        self.imp().filled.get()
    }

    pub fn set_filled(&self, filled: bool) {
        if self.imp().filled.replace(filled) != filled {
            self.queue_draw();
        }
    }

    pub fn set_size(&self, size: i32) {
        let size = size.max(1);
        if self.imp().size.replace(size) != size {
            self.queue_resize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_icon_keeps_the_logical_size() {
        let icon = imp::StatIcon::default();
        assert_eq!(icon.size.get(), STAT_ICON_SIZE);
        assert_eq!(icon.glyph.get(), StatGlyph::Play);
        assert!(!icon.filled.get());
    }

    #[test]
    fn danmaku_off_slash_parses_inside_the_box() {
        let path = gsk::Path::parse(DANMAKU_SLASH).expect("slash");
        let stroke = StatGlyph::round_stroke(STAT_STROKE_WIDTH);
        let bounds = path.stroke_bounds(&stroke).expect("slash stroke bounds");
        assert!(bounds.x() >= 0.0 && bounds.y() >= 0.0, "{bounds:?}");
        assert!(
            bounds.x() + bounds.width() <= 14.0 && bounds.y() + bounds.height() <= 14.0,
            "{bounds:?}"
        );
    }

    #[test]
    fn every_glyph_and_fill_state_parses_inside_the_box() {
        for glyph in StatGlyph::ALL {
            for filled in [false, true] {
                let path = gsk::Path::parse(&glyph.path_data(filled)).expect("parse");
                assert!(!path.is_empty(), "{glyph:?} filled={filled}");
                let bounds = if let Some(width) = glyph.stroke_width(filled) {
                    path.stroke_bounds(&StatGlyph::round_stroke(width))
                        .expect("stroke bounds")
                } else {
                    path.bounds().expect("bounds")
                };
                let size = glyph.viewbox();
                assert!(
                    bounds.x() >= 0.0 && bounds.y() >= 0.0,
                    "{glyph:?} filled={filled} {bounds:?}"
                );
                assert!(
                    bounds.x() + bounds.width() <= size && bounds.y() + bounds.height() <= size,
                    "{glyph:?} filled={filled} {bounds:?}"
                );
            }
        }
    }

    #[test]
    fn dual_state_glyphs_switch_between_outline_and_filled() {
        let dual = [
            StatGlyph::Like,
            StatGlyph::Dislike,
            StatGlyph::Coin,
            StatGlyph::Star,
        ];
        for glyph in StatGlyph::ALL {
            let expected_dual = dual.contains(&glyph);
            assert_eq!(glyph.supports_filled(), expected_dual, "{glyph:?}");
            let outline_stroke = glyph.stroke_width(false);
            let filled_stroke = glyph.stroke_width(true);
            let outline_data = glyph.path_data(false);
            let filled_data = glyph.path_data(true);
            if expected_dual {
                assert!(
                    outline_stroke.is_some(),
                    "{glyph:?} outline must be stroked"
                );
                assert!(filled_stroke.is_none(), "{glyph:?} active must be filled");
                assert_ne!(
                    outline_data, filled_data,
                    "{glyph:?} must use distinct paths for outline vs filled"
                );
            } else {
                assert_eq!(outline_stroke, filled_stroke, "{glyph:?}");
                assert_eq!(outline_data, filled_data, "{glyph:?}");
            }
        }
    }
}
