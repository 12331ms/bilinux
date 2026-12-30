//! Lightweight height-for-width flow-wrapping container built on a custom
//! `gtk4::LayoutManager` (no dependency on `libadwaita` `v1_7` `AdwWrapBox`).
//!
//! Two layout modes:
//! - Pack mode (`justify_between = false`, default): items stay at their natural
//!   widths (clamped to container width) and wrap cleanly onto the next row,
//!   leaving tag chips compact and symmetrically padded.
//! - Justify-between mode (`justify_between = true`): used for `IntroPanel`'s
//!   metadata and interaction rows so the trailing item aligns flush to the
//!   right edge when both fit (allowing long ellipsizable items down to
//!   [`JUSTIFY_FIT_FLOOR`]) and wraps cleanly to the next row on narrow widths.

use std::cell::Cell;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

/// Minimum width allotted to a trailing ellipsizable item before wrapping in
/// `justify_between` mode (short items still fit at their exact `nat_w`).
const JUSTIFY_FIT_FLOOR: i32 = 180;

/// Width bounds of one layout child for [`plan_wrap_rows`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapItem {
    pub min_w: i32,
    pub nat_w: i32,
}

/// Computed row and horizontal placement of one child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapPlacement {
    pub index: usize,
    pub row: usize,
    pub x: i32,
    pub width: i32,
}

/// Plan horizontal positions and row breaks for `items` inside `avail_w`.
pub fn plan_wrap_rows(
    items: &[WrapItem],
    avail_w: i32,
    col_spacing: i32,
    justify_between: bool,
) -> Vec<WrapPlacement> {
    if items.is_empty() {
        return Vec::new();
    }
    let avail_w = avail_w.max(0);
    let col_spacing = col_spacing.max(0);

    let mut placements: Vec<WrapPlacement> = Vec::with_capacity(items.len());
    let mut row: usize = 0;
    let mut row_start: usize = 0;
    let mut cursor_x: i32 = 0;

    for (index, item) in items.iter().enumerate() {
        let min_w = item.min_w.max(0);
        let nat_w = item.nat_w.max(min_w);
        let row_has_items = index > row_start;

        let (x, width) = if !row_has_items {
            let w = nat_w.min(avail_w).max(min_w);
            (0, w)
        } else if justify_between {
            let remaining = avail_w - cursor_x - col_spacing;
            let fit_floor = nat_w.min(min_w.max(JUSTIFY_FIT_FLOOR));
            if remaining >= fit_floor && remaining >= min_w {
                let w = nat_w.min(remaining).max(min_w);
                (cursor_x + col_spacing, w)
            } else {
                flush_justify_row(&mut placements[row_start..], avail_w, col_spacing);
                row += 1;
                row_start = index;
                let w = nat_w.min(avail_w).max(min_w);
                (0, w)
            }
        } else {
            let w = nat_w.min(avail_w).max(min_w);
            if cursor_x + col_spacing + w <= avail_w {
                (cursor_x + col_spacing, w)
            } else {
                row += 1;
                row_start = index;
                (0, w)
            }
        };

        cursor_x = x + width;
        placements.push(WrapPlacement {
            index,
            row,
            x,
            width,
        });
    }

    if justify_between {
        flush_justify_row(&mut placements[row_start..], avail_w, col_spacing);
    }

    placements
}

/// Push the trailing item of a row with >= 2 items flush to `avail_w`.
fn flush_justify_row(row_items: &mut [WrapPlacement], avail_w: i32, col_spacing: i32) {
    if row_items.len() < 2 {
        return;
    }
    let last_idx = row_items.len() - 1;
    let prev_end = row_items[last_idx - 1].x + row_items[last_idx - 1].width;
    let last = &mut row_items[last_idx];
    last.x = (avail_w - last.width).max(prev_end + col_spacing);
}

fn collect_layout_children(widget: &gtk4::Widget) -> Vec<gtk4::Widget> {
    let mut children = Vec::new();
    let mut cur = widget.first_child();
    while let Some(child) = cur {
        let next = child.next_sibling();
        if child.should_layout() {
            children.push(child);
        }
        cur = next;
    }
    children
}

fn measure_items(children: &[gtk4::Widget]) -> Vec<WrapItem> {
    children
        .iter()
        .map(|child| {
            let (min_w, nat_w, _, _) = child.measure(gtk4::Orientation::Horizontal, -1);
            WrapItem {
                min_w: min_w.max(0),
                nat_w: nat_w.max(min_w).max(0),
            }
        })
        .collect()
}

mod layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct WrapLayout {
        pub(super) row_spacing: Cell<i32>,
        pub(super) column_spacing: Cell<i32>,
        pub(super) justify_between: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WrapLayout {
        const NAME: &'static str = "BilinuxWrapLayout";
        type Type = super::WrapLayout;
        type ParentType = gtk4::LayoutManager;
    }

    impl ObjectImpl for WrapLayout {}

    impl LayoutManagerImpl for WrapLayout {
        fn request_mode(&self, _widget: &gtk4::Widget) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk4::Widget,
            orientation: gtk4::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let children = collect_layout_children(widget);
            if children.is_empty() {
                return (0, 0, -1, -1);
            }
            let items = measure_items(&children);
            let col_spacing = self.column_spacing.get().max(0);
            let row_spacing = self.row_spacing.get().max(0);

            if orientation == gtk4::Orientation::Horizontal {
                let min_w = items.iter().map(|i| i.min_w).max().unwrap_or(0);
                let sum_nat: i32 = items.iter().map(|i| i.nat_w).sum();
                let nat_w = sum_nat + col_spacing * (items.len().saturating_sub(1) as i32);
                return (min_w, nat_w.max(min_w), -1, -1);
            }

            let min_w = items.iter().map(|i| i.min_w).max().unwrap_or(0);
            let sum_nat: i32 = items.iter().map(|i| i.nat_w).sum();
            let nat_w = (sum_nat + col_spacing * (items.len().saturating_sub(1) as i32)).max(min_w);
            let avail_w = if for_size < 0 {
                nat_w
            } else {
                for_size.max(min_w)
            };
            let placements =
                plan_wrap_rows(&items, avail_w, col_spacing, self.justify_between.get());

            let row_count = placements.last().map_or(0, |p| p.row + 1);
            let mut row_min = vec![0i32; row_count];
            let mut row_nat = vec![0i32; row_count];

            for p in &placements {
                let for_w = p.width.max(items[p.index].min_w);
                let (c_min, c_nat, _, _) =
                    children[p.index].measure(gtk4::Orientation::Vertical, for_w);
                row_min[p.row] = row_min[p.row].max(c_min.max(0));
                row_nat[p.row] = row_nat[p.row].max(c_nat.max(c_min).max(0));
            }

            let gaps = row_spacing * (row_count.saturating_sub(1) as i32);
            let total_min = row_min.iter().sum::<i32>() + gaps;
            let total_nat = row_nat.iter().sum::<i32>() + gaps;
            (total_min, total_nat.max(total_min), -1, -1)
        }

        fn allocate(&self, widget: &gtk4::Widget, width: i32, _height: i32, _baseline: i32) {
            let children = collect_layout_children(widget);
            if children.is_empty() {
                return;
            }
            let items = measure_items(&children);
            let col_spacing = self.column_spacing.get().max(0);
            let row_spacing = self.row_spacing.get().max(0);
            let placements = plan_wrap_rows(&items, width, col_spacing, self.justify_between.get());

            let row_count = placements.last().map_or(0, |p| p.row + 1);
            let mut child_heights = vec![0i32; placements.len()];
            let mut row_heights = vec![0i32; row_count];

            for (slot, p) in placements.iter().enumerate() {
                let for_w = p.width.max(items[p.index].min_w);
                let (c_min, c_nat, _, _) =
                    children[p.index].measure(gtk4::Orientation::Vertical, for_w);
                let h = c_nat.max(c_min).max(0);
                child_heights[slot] = h;
                row_heights[p.row] = row_heights[p.row].max(h);
            }

            let mut row_y = vec![0i32; row_count];
            let mut y_acc = 0i32;
            for r in 0..row_count {
                row_y[r] = y_acc;
                y_acc += row_heights[r] + row_spacing;
            }

            for (slot, p) in placements.iter().enumerate() {
                let for_w = p.width.max(items[p.index].min_w);
                let h = child_heights[slot];
                let y = row_y[p.row] + (row_heights[p.row] - h) / 2;
                let child = &children[p.index];
                // A trailing group with explicit end alignment keeps its
                // edge even when it wraps onto a row of its own.
                let x = if self.justify_between.get()
                    && p.index + 1 == children.len()
                    && child.halign() == gtk4::Align::End
                {
                    (width - for_w).max(p.x)
                } else {
                    p.x
                };
                child.size_allocate(&gtk4::Allocation::new(x, y, for_w, h), -1);
            }
        }
    }
}

glib::wrapper! {
    pub struct WrapLayout(ObjectSubclass<layout_imp::WrapLayout>)
        @extends gtk4::LayoutManager;
}

impl WrapLayout {
    pub fn new(row_spacing: i32, column_spacing: i32) -> Self {
        let this: Self = glib::Object::new();
        let imp = this.imp();
        imp.row_spacing.set(row_spacing.max(0));
        imp.column_spacing.set(column_spacing.max(0));
        this
    }
}

mod box_imp {
    use super::*;

    #[derive(Default)]
    pub struct WrapBox {}

    #[glib::object_subclass]
    impl ObjectSubclass for WrapBox {
        const NAME: &'static str = "BilinuxWrapBox";
        type Type = super::WrapBox;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for WrapBox {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for WrapBox {}
}

glib::wrapper! {
    /// Flow-wrapping container widget that keeps children at their natural
    /// widths instead of forcing equal-width columns like `gtk4::FlowBox`.
    pub struct WrapBox(ObjectSubclass<box_imp::WrapBox>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl WrapBox {
    pub fn new(row_spacing: i32, column_spacing: i32) -> Self {
        let this: Self = glib::Object::new();
        let layout = WrapLayout::new(row_spacing, column_spacing);
        this.set_layout_manager(Some(layout));
        this
    }

    /// Enable or disable right-edge alignment for the trailing item on rows
    /// containing two or more items. An explicit end-aligned last child
    /// keeps that alignment when wrapped onto its own row.
    pub fn set_justify_between(&self, enabled: bool) {
        if let Some(layout) = self.layout_manager().and_downcast::<WrapLayout>()
            && layout.imp().justify_between.replace(enabled) != enabled
        {
            self.queue_resize();
        }
    }

    pub fn append(&self, child: &impl IsA<gtk4::Widget>) {
        child.as_ref().set_parent(self);
    }

    pub fn remove_all(&self) {
        while let Some(child) = self.first_child() {
            child.unparent();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(min_w: i32, nat_w: i32) -> WrapItem {
        WrapItem { min_w, nat_w }
    }

    #[test]
    fn pack_empty_and_single_item() {
        assert!(plan_wrap_rows(&[], 300, 8, false).is_empty());
        assert_eq!(
            plan_wrap_rows(&[item(20, 80)], 300, 8, false),
            vec![WrapPlacement {
                index: 0,
                row: 0,
                x: 0,
                width: 80,
            }]
        );
    }

    #[test]
    fn pack_wraps_at_exact_boundary_and_keeps_natural_widths() {
        let items = [item(20, 60), item(20, 80), item(20, 40)];
        // Exact fit: 60 + 8 + 80 = 148, third item wraps.
        assert_eq!(
            plan_wrap_rows(&items, 148, 8, false),
            vec![
                WrapPlacement {
                    index: 0,
                    row: 0,
                    x: 0,
                    width: 60,
                },
                WrapPlacement {
                    index: 1,
                    row: 0,
                    x: 68,
                    width: 80,
                },
                WrapPlacement {
                    index: 2,
                    row: 1,
                    x: 0,
                    width: 40,
                },
            ]
        );
        // 1 px tighter breaks the second item onto row 1, where item 2 shares row 1.
        assert_eq!(
            plan_wrap_rows(&items, 147, 8, false),
            vec![
                WrapPlacement {
                    index: 0,
                    row: 0,
                    x: 0,
                    width: 60,
                },
                WrapPlacement {
                    index: 1,
                    row: 1,
                    x: 0,
                    width: 80,
                },
                WrapPlacement {
                    index: 2,
                    row: 1,
                    x: 88,
                    width: 40,
                },
            ]
        );
    }

    #[test]
    fn pack_handles_oversized_item_without_shrinking_below_min() {
        let items = [item(120, 260), item(20, 50)];
        assert_eq!(
            plan_wrap_rows(&items, 100, 8, false),
            vec![
                WrapPlacement {
                    index: 0,
                    row: 0,
                    x: 0,
                    width: 120,
                },
                WrapPlacement {
                    index: 1,
                    row: 1,
                    x: 0,
                    width: 50,
                },
            ]
        );
    }

    #[test]
    fn justify_between_right_aligns_on_wide_row() {
        let items = [item(100, 180), item(100, 150)];
        assert_eq!(
            plan_wrap_rows(&items, 500, 12, true),
            vec![
                WrapPlacement {
                    index: 0,
                    row: 0,
                    x: 0,
                    width: 180,
                },
                WrapPlacement {
                    index: 1,
                    row: 0,
                    x: 350,
                    width: 150,
                },
            ]
        );
    }

    #[test]
    fn justify_between_ellipsizes_long_trailing_item_before_wrapping() {
        // Remaining = 420 - 180 - 12 = 228 (>= 180 floor, < 300 nat_w): stays on row 0.
        let items = [item(100, 180), item(120, 300)];
        assert_eq!(
            plan_wrap_rows(&items, 420, 12, true),
            vec![
                WrapPlacement {
                    index: 0,
                    row: 0,
                    x: 0,
                    width: 180,
                },
                WrapPlacement {
                    index: 1,
                    row: 0,
                    x: 192,
                    width: 228,
                },
            ]
        );
    }

    #[test]
    fn justify_between_wraps_when_below_fit_floor() {
        // Remaining = 350 - 180 - 12 = 158 (< 180 floor): wraps to row 1 at x = 0.
        let items = [item(100, 180), item(120, 300)];
        assert_eq!(
            plan_wrap_rows(&items, 350, 12, true),
            vec![
                WrapPlacement {
                    index: 0,
                    row: 0,
                    x: 0,
                    width: 180,
                },
                WrapPlacement {
                    index: 1,
                    row: 1,
                    x: 0,
                    width: 300,
                },
            ]
        );
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn wrap_box_allocates_compact_tags_justify_row_and_drops_cleanly() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        // Pack mode: short and long buttons stay at natural widths (not equal columns).
        let tags = WrapBox::new(8, 8);
        let weak_tags = tags.downgrade();
        let short_btn = gtk4::Button::builder()
            .label("AI")
            .halign(gtk4::Align::Start)
            .css_classes(["flat", crate::theme::DETAIL_TAG])
            .build();
        let long_btn = gtk4::Button::builder()
            .label("非常非常长的标签名称测试")
            .halign(gtk4::Align::Start)
            .css_classes(["flat", crate::theme::DETAIL_TAG])
            .build();
        tags.append(&short_btn);
        tags.append(&long_btn);

        // Justify-between mode: right-aligns trailing item on wide width and wraps when narrow.
        let meta = WrapBox::new(8, 12);
        meta.set_justify_between(true);
        let stats = gtk4::Label::new(Some("12.3万  3456  2026-12-25"));
        let owner = gtk4::Label::new(Some("UP主 + 关注"));
        meta.append(&stats);
        meta.append(&owner);

        let col = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        col.append(&tags);
        col.append(&meta);

        let window = gtk4::Window::builder()
            .default_width(600)
            .default_height(240)
            .child(&col)
            .build();
        window.present();

        let pump = |ms: u64| {
            let ctx = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < deadline {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        pump(120);

        let short_w = short_btn.width();
        let long_w = long_btn.width();
        assert!(
            long_w > short_w + 40,
            "tags must fit text naturally instead of equal columns ({short_w} vs {long_w})"
        );
        let meta_w = meta.width() as f32;
        let stats_b = stats.compute_bounds(&meta).expect("stats bounds");
        let owner_b = owner.compute_bounds(&meta).expect("owner bounds");
        assert!(
            (owner_b.x() + owner_b.width() - meta_w).abs() <= 1.0,
            "owner must align flush right on wide row: {owner_b:?} in width {meta_w}"
        );
        assert!(
            (stats_b.y() - owner_b.y()).abs() <= 2.0,
            "stats and owner must share row 0 when wide"
        );

        // Narrow window forces `owner` onto row 1 flush left.
        window.set_default_size(240, 240);
        pump(150);
        let stats_n = stats.compute_bounds(&meta).expect("stats narrow");
        let owner_n = owner.compute_bounds(&meta).expect("owner narrow");
        assert!(
            owner_n.y() >= stats_n.y() + stats_n.height(),
            "owner must wrap below stats on narrow width: {stats_n:?} vs {owner_n:?}"
        );
        assert!(
            owner_n.x().abs() <= 1.0,
            "wrapped owner must start at x=0: {owner_n:?}"
        );

        window.set_child(gtk4::Widget::NONE);
        window.destroy();
        drop(window);
        drop(short_btn);
        drop(long_btn);
        drop(stats);
        drop(owner);
        drop(tags);
        drop(meta);
        drop(col);
        pump(50);
        assert!(weak_tags.upgrade().is_none(), "WrapBox must drop cleanly");
    }
}
