//! Static non-interactive chapter boundary ticks overlaid on the OSD seek bar.
//! Zero timers, zero animations; only redraws when chapters, duration,
//! fullscreen/drag sizing, or the slider-occluded tick changes.

use std::cell::{Cell, RefCell};

use bili_api::VideoChapter;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene};

use crate::osd;

const TICK_COLOR: gdk::RGBA = gdk::RGBA::new(0.0, 0.0, 0.0, 0.65);
const TICK_WIDTH: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TickGeometry {
    pub track_h: i32,
    pub slider_r: i32,
}

pub(crate) fn tick_geometry(fullscreen: bool, dragging: bool) -> TickGeometry {
    match (fullscreen, dragging) {
        (false, false) => TickGeometry {
            track_h: 4,
            slider_r: 6,
        },
        (false, true) => TickGeometry {
            track_h: 4,
            slider_r: 7,
        },
        (true, false) => TickGeometry {
            track_h: 6,
            slider_r: 8,
        },
        (true, true) => TickGeometry {
            track_h: 6,
            slider_r: 9,
        },
    }
}

fn hidden_tick_index(
    ticks: &[f64],
    duration: f64,
    pos: f64,
    width: i32,
    slider_r: f32,
) -> Option<usize> {
    if ticks.is_empty() || !duration.is_finite() || duration <= 0.0 || width <= 0 {
        return None;
    }
    let w = width as f32;
    let frac = if pos.is_finite() {
        (pos / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let slider_x = osd::tick_x(frac, w, slider_r);
    ticks
        .iter()
        .position(|&f| osd::tick_overlaps_slider(osd::tick_x(f, w, slider_r), slider_x, slider_r))
}

mod imp {
    use super::*;

    pub struct ChapterTicks {
        pub(super) chapters: RefCell<Vec<VideoChapter>>,
        pub(super) ticks: RefCell<Vec<f64>>,
        pub(super) duration: Cell<f64>,
        pub(super) pos: Cell<f64>,
        pub(super) fullscreen: Cell<bool>,
        pub(super) dragging: Cell<bool>,
        pub(super) hidden_tick: Cell<Option<usize>>,
        pub(super) last_width: Cell<i32>,
        #[cfg(test)]
        pub(super) draw_count: Cell<u32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChapterTicks {
        type ParentType = gtk4::Widget;
        type Type = super::ChapterTicks;
        const NAME: &'static str = "BilinuxChapterTicks";

        fn new() -> Self {
            Self {
                chapters: RefCell::new(Vec::new()),
                ticks: RefCell::new(Vec::new()),
                duration: Cell::new(0.0),
                pos: Cell::new(0.0),
                fullscreen: Cell::new(false),
                dragging: Cell::new(false),
                hidden_tick: Cell::new(None),
                last_width: Cell::new(0),
                #[cfg(test)]
                draw_count: Cell::new(0),
            }
        }
    }

    impl ObjectImpl for ChapterTicks {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_can_focus(false);
            obj.set_focusable(false);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_visible(false);
        }
    }

    impl WidgetImpl for ChapterTicks {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let w = obj.width();
            let h = obj.height();
            if w <= 0 || h <= 0 {
                return;
            }
            self.last_width.set(w);
            let ticks = self.ticks.borrow();
            if ticks.is_empty() {
                return;
            }
            let duration = self.duration.get();
            if !duration.is_finite() || duration <= 0.0 {
                return;
            }
            let geom = tick_geometry(self.fullscreen.get(), self.dragging.get());
            let slider_r = geom.slider_r as f32;
            let track_h = geom.track_h as f32;
            let y = ((h as f32) - track_h) * 0.5;
            let pos = self.pos.get();
            let slider_frac = if pos.is_finite() {
                (pos / duration).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let wf = w as f32;
            let slider_x = osd::tick_x(slider_frac, wf, slider_r);
            let mut hidden = None;
            for (idx, &frac) in ticks.iter().enumerate() {
                let x = osd::tick_x(frac, wf, slider_r);
                if osd::tick_overlaps_slider(x, slider_x, slider_r) {
                    if hidden.is_none() {
                        hidden = Some(idx);
                    }
                    continue;
                }
                let rect = graphene::Rect::new(x - TICK_WIDTH * 0.5, y, TICK_WIDTH, track_h);
                snapshot.append_color(&TICK_COLOR, &rect);
            }
            self.hidden_tick.set(hidden);
        }
    }
}

glib::wrapper! {
    pub struct ChapterTicks(ObjectSubclass<imp::ChapterTicks>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for ChapterTicks {
    fn default() -> Self {
        Self::new()
    }
}

impl ChapterTicks {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_chapters(&self, chapters: &[VideoChapter]) {
        let imp = self.imp();
        if *imp.chapters.borrow() == chapters {
            return;
        }
        *imp.chapters.borrow_mut() = chapters.to_vec();
        self.recompute_ticks();
    }

    pub fn set_duration(&self, duration: Option<f64>) {
        let d = duration
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        let imp = self.imp();
        if (imp.duration.get() - d).abs() < 1e-6 {
            return;
        }
        imp.duration.set(d);
        self.recompute_ticks();
    }

    pub fn set_pos(&self, pos: f64) {
        let p = if pos.is_finite() && pos >= 0.0 {
            pos
        } else {
            0.0
        };
        let imp = self.imp();
        imp.pos.set(p);
        if !self.is_visible() {
            return;
        }
        let geom = tick_geometry(imp.fullscreen.get(), imp.dragging.get());
        let w = self.width().max(imp.last_width.get());
        let next_hidden = hidden_tick_index(
            &imp.ticks.borrow(),
            imp.duration.get(),
            p,
            w,
            geom.slider_r as f32,
        );
        if imp.hidden_tick.replace(next_hidden) != next_hidden {
            self.request_redraw();
        }
    }

    pub fn set_fullscreen(&self, on: bool) {
        let imp = self.imp();
        if imp.fullscreen.replace(on) != on {
            self.refresh_hidden_and_redraw();
        }
    }

    pub fn set_dragging(&self, on: bool) {
        let imp = self.imp();
        if imp.dragging.replace(on) != on {
            self.refresh_hidden_and_redraw();
        }
    }

    fn recompute_ticks(&self) {
        let imp = self.imp();
        let next = osd::chapter_tick_fractions(&imp.chapters.borrow(), imp.duration.get());
        let changed = *imp.ticks.borrow() != next;
        let show = !next.is_empty();
        if changed {
            *imp.ticks.borrow_mut() = next;
        }
        if self.get_visible() != show {
            self.set_visible(show);
        }
        if show && changed {
            self.refresh_hidden_and_redraw();
        } else if !show {
            imp.hidden_tick.set(None);
        }
    }

    fn refresh_hidden_and_redraw(&self) {
        let imp = self.imp();
        let geom = tick_geometry(imp.fullscreen.get(), imp.dragging.get());
        let w = self.width().max(imp.last_width.get());
        let next_hidden = hidden_tick_index(
            &imp.ticks.borrow(),
            imp.duration.get(),
            imp.pos.get(),
            w,
            geom.slider_r as f32,
        );
        imp.hidden_tick.set(next_hidden);
        if self.is_visible() {
            self.request_redraw();
        }
    }

    fn request_redraw(&self) {
        #[cfg(test)]
        self.imp().draw_count.set(self.imp().draw_count.get() + 1);
        self.queue_draw();
    }

    #[cfg(test)]
    pub(crate) fn test_ticks(&self) -> Vec<f64> {
        self.imp().ticks.borrow().clone()
    }

    #[cfg(test)]
    pub(crate) fn test_draw_count(&self) -> u32 {
        self.imp().draw_count.get()
    }

    #[cfg(test)]
    pub(crate) fn test_set_last_width(&self, width: i32) {
        self.imp().last_width.set(width);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_chapters() -> Vec<VideoChapter> {
        vec![
            VideoChapter {
                from_s: 0,
                to_s: 50,
                title: "A".into(),
                img_url: String::new(),
                kind: 2,
            },
            VideoChapter {
                from_s: 50,
                to_s: 100,
                title: "B".into(),
                img_url: String::new(),
                kind: 2,
            },
        ]
    }

    #[test]
    fn tick_geometry_matches_window_and_fullscreen_css() {
        assert_eq!(
            tick_geometry(false, false),
            TickGeometry {
                track_h: 4,
                slider_r: 6
            }
        );
        assert_eq!(
            tick_geometry(false, true),
            TickGeometry {
                track_h: 4,
                slider_r: 7
            }
        );
        assert_eq!(
            tick_geometry(true, false),
            TickGeometry {
                track_h: 6,
                slider_r: 8
            }
        );
        assert_eq!(
            tick_geometry(true, true),
            TickGeometry {
                track_h: 6,
                slider_r: 9
            }
        );
    }

    #[test]
    #[ignore = "needs Xvfb + GDK_BACKEND=x11"]
    fn chapters_ticks_widget_visibility_and_redraw_suppression() {
        gtk4::test_synced(|| {
            gtk4::init().expect("display");
            let ticks = ChapterTicks::new();
            assert!(!ticks.can_target());
            assert!(!ticks.is_focusable());
            assert!(!ticks.get_visible());

            let win = gtk4::Window::builder()
                .default_width(300)
                .default_height(40)
                .child(&ticks)
                .build();
            win.present();
            while gtk4::glib::MainContext::default().iteration(false) {}

            // No chapters or duration stays hidden and emits no redraws.
            ticks.set_pos(20.0);
            assert_eq!(ticks.test_draw_count(), 0);
            ticks.set_chapters(&sample_chapters());
            assert!(!ticks.get_visible());
            ticks.set_duration(Some(100.0));
            assert!(ticks.get_visible());
            assert_eq!(ticks.test_ticks(), vec![0.5]);
            ticks.test_set_last_width(200);
            while gtk4::glib::MainContext::default().iteration(false) {}

            let base = ticks.test_draw_count();
            // Moving far from the midpoint tick must NOT trigger redraws.
            ticks.set_pos(5.0);
            ticks.set_pos(10.0);
            ticks.set_pos(20.0);
            assert_eq!(ticks.test_draw_count(), base);

            // Crossing into slider clearance hides the tick -> 1 redraw.
            ticks.set_pos(50.0);
            assert_eq!(ticks.test_draw_count(), base + 1);
            // Staying inside clearance -> no extra redraw.
            ticks.set_pos(50.5);
            assert_eq!(ticks.test_draw_count(), base + 1);
            // Leaving clearance -> 1 redraw.
            ticks.set_pos(80.0);
            assert_eq!(ticks.test_draw_count(), base + 2);

            // Fullscreen switches track height and redraws once.
            ticks.set_fullscreen(true);
            assert_eq!(ticks.test_draw_count(), base + 3);
            ticks.set_fullscreen(true);
            assert_eq!(ticks.test_draw_count(), base + 3);

            // Clearing chapters hides the overlay.
            ticks.set_chapters(&[]);
            assert!(!ticks.get_visible());

            // Starting directly on a tick, then rendering snapshot, syncs hidden_tick
            // so moving away redraws immediately.
            ticks.imp().hidden_tick.set(None);
            ticks.set_pos(50.0);
            ticks.set_duration(Some(100.0));
            ticks.set_chapters(&sample_chapters());
            assert!(ticks.get_visible());
            let snap = gtk4::Snapshot::new();
            ticks.imp().snapshot(&snap);
            assert_eq!(ticks.imp().hidden_tick.get(), Some(0));
            let after_snap = ticks.test_draw_count();
            ticks.set_pos(80.0);
            assert_eq!(ticks.test_draw_count(), after_snap + 1);
            assert_eq!(ticks.imp().hidden_tick.get(), None);
            win.destroy();
        });
    }
}
