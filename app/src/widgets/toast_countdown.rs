//! Telegram-style toast countdown ring: a 22×22 circular progress indicator
//! with remaining integer seconds centered inside. Driven by GTK's frame clock
//! only while mapped and not paused; pausing on toast hover or dismissing
//! removes the tick callback immediately (0 paints while paused or idle).

use std::cell::{Cell, RefCell};
use std::f32::consts::{FRAC_PI_2, TAU};

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, graphene, gsk, pango};
use libadwaita as adw;

/// Default auto-dismiss duration for timed toasts (milliseconds).
pub const DEFAULT_TOAST_TIMEOUT_MS: u64 = 5_000;

/// Fixed logical width and height of the countdown ring widget (px).
const COUNTDOWN_SIZE: i32 = 22;
/// Ring stroke width (logical px).
const STROKE_WIDTH: f32 = 2.0;
/// Cap per-frame delta so system suspend or a long stall cannot skip the whole
/// countdown in one tick (250 ms).
const MAX_FRAME_DT_US: i64 = 250_000;

/// Pure countdown state machine, independent of GTK so transitions can be
/// unit-tested without a display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountdownState {
    total_us: i64,
    remaining_us: i64,
    paused: bool,
    last_frame_us: Option<i64>,
}

impl CountdownState {
    pub fn new(duration_ms: u64) -> Self {
        let total_us = i64::try_from(duration_ms.max(1))
            .unwrap_or(i64::MAX / 1_000)
            .saturating_mul(1_000);
        Self {
            total_us,
            remaining_us: total_us,
            paused: false,
            last_frame_us: None,
        }
    }

    /// Remaining fraction in `[0.0, 1.0]`.
    pub fn fraction(&self) -> f64 {
        (self.remaining_us.clamp(0, self.total_us) as f64) / (self.total_us as f64)
    }

    /// Remaining whole seconds, rounded up with a floor of `1` until dismissed
    /// (`5`..`1` for a 5 s toast).
    pub fn display_seconds(&self) -> u32 {
        let clamped = self.remaining_us.max(1);
        ((clamped + 999_999) / 1_000_000) as u32
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn is_finished(&self) -> bool {
        self.remaining_us <= 0
    }

    #[cfg(test)]
    pub fn remaining_us(&self) -> i64 {
        self.remaining_us
    }

    /// Advance using the GTK frame clock timestamp (microseconds). Returns
    /// `true` once the countdown has reached zero.
    pub fn advance(&mut self, frame_time_us: i64) -> bool {
        if self.paused {
            return false;
        }
        if self.remaining_us <= 0 {
            return true;
        }
        let Some(prev) = self.last_frame_us else {
            self.last_frame_us = Some(frame_time_us);
            return false;
        };
        let dt = frame_time_us.saturating_sub(prev).clamp(0, MAX_FRAME_DT_US);
        self.remaining_us = (self.remaining_us - dt).max(0);
        self.last_frame_us = Some(frame_time_us);
        self.remaining_us == 0
    }

    /// Pause or resume the countdown, resetting the frame timestamp anchor so
    /// time spent paused is never subtracted on the first frame after resume.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.last_frame_us = None;
    }
}

/// Build the remaining countdown arc path unwinding clockwise from 12 o'clock.
fn countdown_arc_path(cx: f32, cy: f32, r: f32, fraction: f64) -> Option<gsk::Path> {
    let p = fraction.clamp(0.0, 1.0) as f32;
    if p <= 0.0 || r <= 0.0 {
        return None;
    }
    let builder = gsk::PathBuilder::new();
    if p >= 0.999 {
        builder.add_circle(&graphene::Point::new(cx, cy), r);
    } else {
        let start_angle = -FRAC_PI_2 + (1.0 - p) * TAU;
        let sx = cx + r * start_angle.cos();
        let sy = cy + r * start_angle.sin();
        let ex = cx;
        let ey = cy - r;
        builder.move_to(sx, sy);
        builder.svg_arc_to(r, r, 0.0, p > 0.5, true, ex, ey);
    }
    Some(builder.to_path())
}

mod imp {
    use super::*;

    type HoverHost = (glib::WeakRef<gtk4::Widget>, gtk4::EventControllerMotion);

    pub struct ToastCountdown {
        pub(super) state: RefCell<CountdownState>,
        pub(super) tick_id: RefCell<Option<gtk4::TickCallbackId>>,
        pub(super) on_finish: RefCell<Option<Box<dyn FnOnce()>>>,
        pub(super) hover_host: RefCell<Option<HoverHost>>,
        pub(super) stopped: Cell<bool>,
    }

    impl Default for ToastCountdown {
        fn default() -> Self {
            Self {
                state: RefCell::new(CountdownState::new(DEFAULT_TOAST_TIMEOUT_MS)),
                tick_id: RefCell::new(None),
                on_finish: RefCell::new(None),
                hover_host: RefCell::new(None),
                stopped: Cell::new(false),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ToastCountdown {
        const NAME: &'static str = "BilinuxToastCountdown";
        type Type = super::ToastCountdown;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for ToastCountdown {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_halign(gtk4::Align::Center);
            obj.set_valign(gtk4::Align::Center);
            obj.set_accessible_role(gtk4::AccessibleRole::Presentation);
        }

        fn dispose(&self) {
            self.obj().stop();
        }
    }

    impl WidgetImpl for ToastCountdown {
        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            if self.stopped.get() {
                return;
            }
            obj.attach_hover_controller();
            obj.start_tick();
        }

        fn unmap(&self) {
            let obj = self.obj();
            // Detach hover controller before stopping the tick: GTK can emit
            // `leave` synchronously on controller removal, which would
            // otherwise re-arm the tick while `is_mapped()` is still true.
            obj.detach_hover_controller();
            obj.stop_tick();
            // Clear paused state and clock anchor so a later remap starts clean
            // (and re-pauses only if the pointer is still over the toast).
            self.state.borrow_mut().set_paused(false);
            self.parent_unmap();
        }

        fn measure(&self, _orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (COUNTDOWN_SIZE, COUNTDOWN_SIZE, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let (fraction, secs) = {
                let state = self.state.borrow();
                (state.fraction(), state.display_seconds())
            };

            let cx = w / 2.0;
            let cy = h / 2.0;
            let r = (w.min(h) / 2.0) - STROKE_WIDTH / 2.0 - 0.5;
            if r <= 0.0 {
                return;
            }

            let base = obj.color();
            let track_color =
                gdk::RGBA::new(base.red(), base.green(), base.blue(), base.alpha() * 0.24);
            let arc_color =
                gdk::RGBA::new(base.red(), base.green(), base.blue(), base.alpha() * 0.92);
            let text_color =
                gdk::RGBA::new(base.red(), base.green(), base.blue(), base.alpha() * 0.95);

            // Background track circle.
            let track_builder = gsk::PathBuilder::new();
            track_builder.add_circle(&graphene::Point::new(cx, cy), r);
            let track_stroke = gsk::Stroke::new(STROKE_WIDTH);
            snapshot.append_stroke(&track_builder.to_path(), &track_stroke, &track_color);

            // Smooth remaining progress arc.
            if let Some(arc_path) = countdown_arc_path(cx, cy, r, fraction) {
                let arc_stroke = gsk::Stroke::new(STROKE_WIDTH);
                arc_stroke.set_line_cap(gsk::LineCap::Round);
                snapshot.append_stroke(&arc_path, &arc_stroke, &arc_color);
            }

            // Centered remaining whole seconds (bold tabular numerals).
            let layout = obj.create_pango_layout(Some(&secs.to_string()));
            let mut desc = obj.pango_context().font_description().unwrap_or_default();
            desc.set_weight(pango::Weight::Bold);
            desc.set_absolute_size(10.0 * f64::from(pango::SCALE));
            layout.set_font_description(Some(&desc));
            let attrs = pango::AttrList::new();
            attrs.insert(pango::AttrFontFeatures::new("tnum=1"));
            layout.set_attributes(Some(&attrs));

            let (ink, _logical) = layout.pixel_extents();
            let tx = (w - ink.width() as f32) / 2.0 - ink.x() as f32;
            let ty = (h - ink.height() as f32) / 2.0 - ink.y() as f32;
            snapshot.save();
            snapshot.translate(&graphene::Point::new(tx, ty));
            snapshot.append_layout(&layout, &text_color);
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    pub struct ToastCountdown(ObjectSubclass<imp::ToastCountdown>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ToastCountdown {
    pub fn new(duration_ms: u64) -> Self {
        let obj: Self = glib::Object::new();
        *obj.imp().state.borrow_mut() = CountdownState::new(duration_ms);
        obj
    }

    /// Callback invoked once when the countdown reaches zero.
    pub fn set_on_finish(&self, f: impl FnOnce() + 'static) {
        *self.imp().on_finish.borrow_mut() = Some(Box::new(f));
    }

    /// Pause or resume the countdown; stops the tick callback immediately when
    /// paused so hovering over a toast emits 0 frames.
    pub fn set_paused(&self, paused: bool) {
        let imp = self.imp();
        if imp.stopped.get() {
            return;
        }
        let changed = {
            let mut state = imp.state.borrow_mut();
            if state.is_paused() == paused {
                false
            } else {
                state.set_paused(paused);
                true
            }
        };
        if !changed {
            return;
        }
        if paused {
            self.stop_tick();
        } else {
            self.start_tick();
        }
    }

    /// Permanently stop the countdown, remove any tick callback and hover
    /// controller, and release the finish callback.
    pub fn stop(&self) {
        let imp = self.imp();
        imp.stopped.set(true);
        self.stop_tick();
        self.detach_hover_controller();
        *imp.on_finish.borrow_mut() = None;
    }

    /// Find the full toast pill widget (direct child of `adw::ToastOverlay`)
    /// so hovering over the label or action button also pauses the countdown.
    fn find_hover_host(&self) -> gtk4::Widget {
        let mut cur: gtk4::Widget = self.clone().upcast();
        while let Some(parent) = cur.parent() {
            if parent.is::<adw::ToastOverlay>() {
                return cur;
            }
            cur = parent;
        }
        self.parent().unwrap_or_else(|| self.clone().upcast())
    }

    fn attach_hover_controller(&self) {
        self.detach_hover_controller();
        let host = self.find_hover_host();
        let motion = gtk4::EventControllerMotion::new();
        {
            let weak = self.downgrade();
            motion.connect_enter(move |_, _, _| {
                if let Some(this) = weak.upgrade() {
                    this.set_paused(true);
                }
            });
        }
        {
            let weak = self.downgrade();
            motion.connect_leave(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.set_paused(false);
                }
            });
        }
        host.add_controller(motion.clone());
        let already_hovered = motion.contains_pointer();
        *self.imp().hover_host.borrow_mut() = Some((host.downgrade(), motion));
        if already_hovered {
            self.set_paused(true);
        }
    }

    fn detach_hover_controller(&self) {
        // Drop the RefMut before calling into GTK (removing a hovered motion
        // controller can emit `leave` synchronously).
        let entry = self.imp().hover_host.borrow_mut().take();
        if let Some((weak_host, motion)) = entry
            && let Some(host) = weak_host.upgrade()
        {
            host.remove_controller(&motion);
        }
    }

    fn start_tick(&self) {
        let imp = self.imp();
        if imp.stopped.get() || !self.is_mapped() || imp.tick_id.borrow().is_some() {
            return;
        }
        let can_run = {
            let state = imp.state.borrow();
            !state.is_paused() && !state.is_finished()
        };
        if !can_run {
            return;
        }
        let id = self.add_tick_callback(|widget, frame_clock| {
            let imp = widget.imp();
            if imp.stopped.get() {
                *imp.tick_id.borrow_mut() = None;
                return glib::ControlFlow::Break;
            }
            let finished = imp.state.borrow_mut().advance(frame_clock.frame_time());
            widget.queue_draw();
            if finished {
                *imp.tick_id.borrow_mut() = None;
                imp.stopped.set(true);
                widget.detach_hover_controller();
                let on_finish = imp.on_finish.borrow_mut().take();
                if let Some(cb) = on_finish {
                    cb();
                }
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        *imp.tick_id.borrow_mut() = Some(id);
    }

    fn stop_tick(&self) {
        let id = self.imp().tick_id.borrow_mut().take();
        if let Some(id) = id {
            id.remove();
        }
    }

    #[cfg(test)]
    pub(crate) fn remaining_us(&self) -> i64 {
        self.imp().state.borrow().remaining_us()
    }

    #[cfg(test)]
    pub(crate) fn is_paused(&self) -> bool {
        self.imp().state.borrow().is_paused()
    }

    #[cfg(test)]
    pub(crate) fn is_ticking(&self) -> bool {
        self.imp().tick_id.borrow().is_some()
    }

    #[cfg(test)]
    pub(crate) fn hover_host_widget(&self) -> Option<gtk4::Widget> {
        self.imp()
            .hover_host
            .borrow()
            .as_ref()
            .and_then(|(w, _)| w.upgrade())
    }
}

impl Default for ToastCountdown {
    fn default() -> Self {
        Self::new(DEFAULT_TOAST_TIMEOUT_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_state_initial_values() {
        let state = CountdownState::new(DEFAULT_TOAST_TIMEOUT_MS);
        assert_eq!(state.remaining_us(), 5_000_000);
        assert!((state.fraction() - 1.0).abs() < 1e-9);
        assert_eq!(state.display_seconds(), 5);
        assert!(!state.is_paused());
        assert!(!state.is_finished());
    }

    #[test]
    fn countdown_state_display_seconds_ceil_and_min_one() {
        let mut state = CountdownState::new(5_000);
        assert_eq!(state.display_seconds(), 5);

        // First frame only anchors clock.
        assert!(!state.advance(1_000_000));
        assert_eq!(state.remaining_us(), 5_000_000);

        // 4.999999s -> 5
        assert!(!state.advance(1_000_001));
        assert_eq!(state.display_seconds(), 5);

        // Advance to exactly 4.0s (4 steps of 250ms, minus 1us already elapsed).
        let mut t = 1_000_001;
        for _ in 0..4 {
            t += 250_000;
            assert!(!state.advance(t));
        }
        // remaining_us = 3_999_999 -> 4
        assert_eq!(state.remaining_us(), 3_999_999);
        assert_eq!(state.display_seconds(), 4);

        // Advance down to under 1s.
        for _ in 0..14 {
            t += 250_000;
            assert!(!state.advance(t));
        }
        // remaining_us = 499_999 -> 1
        assert_eq!(state.remaining_us(), 499_999);
        assert_eq!(state.display_seconds(), 1);

        // Advance to 0: finished = true, display_seconds still floors at 1.
        t += 250_000;
        assert!(!state.advance(t));
        t += 250_000;
        assert!(state.advance(t));
        assert!(state.is_finished());
        assert_eq!(state.remaining_us(), 0);
        assert_eq!(state.fraction(), 0.0);
        assert_eq!(state.display_seconds(), 1);
    }

    #[test]
    fn countdown_state_clamps_large_single_frame_jump() {
        let mut state = CountdownState::new(1_000);
        assert!(!state.advance(100_000));
        // A 10-second sleep jump is clamped to 250ms.
        assert!(!state.advance(10_100_000));
        assert_eq!(state.remaining_us(), 750_000);
        assert!((state.fraction() - 0.75).abs() < 1e-9);
    }

    #[test]
    fn countdown_state_pause_and_resume_skips_paused_interval() {
        let mut state = CountdownState::new(1_000);
        assert!(!state.advance(1_000_000));
        assert!(!state.advance(1_200_000));
        assert_eq!(state.remaining_us(), 800_000);

        state.set_paused(true);
        assert!(state.is_paused());
        assert!(!state.advance(5_000_000));
        assert_eq!(state.remaining_us(), 800_000);

        // Resuming re-anchors on the first frame so paused time is not deducted.
        state.set_paused(false);
        assert!(!state.is_paused());
        assert!(!state.advance(8_000_000));
        assert_eq!(state.remaining_us(), 800_000);

        // Subsequent frame deducts only time after resume.
        assert!(!state.advance(8_150_000));
        assert_eq!(state.remaining_us(), 650_000);
    }

    #[test]
    fn countdown_state_non_monotonic_frame_time_safe() {
        let mut state = CountdownState::new(1_000);
        assert!(!state.advance(2_000_000));
        assert!(!state.advance(1_500_000));
        assert_eq!(state.remaining_us(), 1_000_000);
    }

    #[test]
    fn countdown_state_zero_duration_clamps_to_one_ms() {
        let mut state = CountdownState::new(0);
        assert_eq!(state.remaining_us(), 1_000);
        assert_eq!(state.display_seconds(), 1);
        assert!(!state.advance(10_000));
        assert!(state.advance(11_000));
        assert!(state.is_finished());
    }
}
