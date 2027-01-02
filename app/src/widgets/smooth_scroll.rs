//! Short, event-driven wheel animations shared by page scrolling containers.
//! Touchpad pixels and child widgets keep their native event handling.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::{gdk, glib, prelude::*};

// Critically damped spring, stiffness 1600 at mass 1 (omega = 40 rad/s).
const SCROLL_STIFFNESS: f64 = 1600.0;
// A continuing wheel stream uses the softer spring of Firefox's wheel
// physics (omega ~ 25.5 rad/s): detents 100-140 ms apart keep their speed
// between ticks instead of speeding up and nearly stopping on every one.
const CONTINUOUS_STIFFNESS: f64 = 650.0;
const SCROLL_EPSILON: f64 = 0.5;
// A virtual list can round both its anchor and its offset during allocation.
const ANCHOR_ROUNDING_PX: f64 = 2.0;
const CONTROLLER_NAME: &str = "bilinux-smooth-scroll";
// Restore child pointer targeting before the spring fully settles so clicks
// and hovers feel immediate right as scrolling slows to a stop.
const RESTORE_REMAINING_PX: f64 = 16.0;
const RESTORE_SPEED_PX_S: f64 = 120.0;
const RESTORE_POINTER_MOVE_PX: f64 = 4.0;

fn should_restore_child_targeting(remaining: f64, speed: f64, settled: bool) -> bool {
    settled || (remaining <= RESTORE_REMAINING_PX && speed <= RESTORE_SPEED_PX_S)
}

fn wheel_target(value: f64, pending: Option<f64>, delta: f64, step: f64) -> f64 {
    // Reversing must respond immediately rather than finishing old momentum.
    let base = pending
        .filter(|target| (target - value) * delta > 0.0)
        .unwrap_or(value);
    base + delta * step
}

/// Critically damped spring integrated in closed form. A new wheel detent
/// moves the target of the running motion instead of restarting the curve,
/// so rapid input keeps its speed and travels every detent. Position and
/// velocity only advance on frame clocks, never on event timestamps.
struct Motion {
    position: f64,
    velocity: f64,
    target: f64,
    omega: f64,
    sampled_at: Option<i64>,
}

impl Motion {
    fn new(position: f64, target: f64) -> Self {
        let mut motion = Self {
            position,
            velocity: 0.0,
            target,
            omega: SCROLL_STIFFNESS.sqrt(),
            sampled_at: None,
        };
        motion.limit_velocity();
        motion
    }

    fn retarget(&mut self, target: f64) {
        // Reversing drops old momentum and restarts from the snappy spring;
        // continuing keeps the current speed on the softer stream spring.
        if self.velocity * (target - self.position) < 0.0 {
            self.velocity = 0.0;
            self.omega = SCROLL_STIFFNESS.sqrt();
        } else {
            self.omega = CONTINUOUS_STIFFNESS.sqrt();
        }
        self.target = target;
        self.limit_velocity();
    }

    /// A critically damped spring must not be handed a speed that would
    /// carry it past the target; the rest of the curve would swing back.
    fn limit_velocity(&mut self) {
        let limit = self.omega * (self.target - self.position).abs();
        self.velocity = self.velocity.clamp(-limit, limit);
    }

    fn advance(&mut self, frame_time: i64) {
        let Some(sampled_at) = self.sampled_at else {
            self.sampled_at = Some(frame_time);
            return;
        };
        if frame_time <= sampled_at {
            return;
        }
        self.sampled_at = Some(frame_time);
        let dt = (frame_time - sampled_at) as f64 / 1_000_000.0;
        let omega = self.omega;
        let offset = self.position - self.target;
        let change = (self.velocity + omega * offset) * dt;
        let decay = (-omega * dt).exp();
        self.position = self.target + (offset + change) * decay;
        self.velocity = (self.velocity - omega * change) * decay;
        if (self.position - self.target).abs() <= SCROLL_EPSILON {
            self.position = self.target;
            self.velocity = 0.0;
        }
    }

    fn settled(&self) -> bool {
        self.position == self.target
    }
}

struct WheelScroll {
    scroll: glib::WeakRef<gtk4::ScrolledWindow>,
    motion: RefCell<Option<Motion>>,
    tick_id: RefCell<Option<gtk4::TickCallbackId>>,
    suppressed_child: RefCell<Option<glib::WeakRef<gtk4::Widget>>>,
    suppress_pointer_origin: Cell<Option<(f64, f64)>>,
    last_pointer: Cell<Option<(f64, f64)>>,
    writing: Cell<bool>,
    last_written: Cell<f64>,
}

impl Drop for WheelScroll {
    fn drop(&mut self) {
        self.restore_child_targeting();
    }
}

impl WheelScroll {
    fn cancel(&self) {
        self.motion.replace(None);
        if let Some(tick) = self.tick_id.borrow_mut().take() {
            tick.remove();
        }
        self.restore_child_targeting();
    }

    fn suppress_child_targeting(&self, scroll: &gtk4::ScrolledWindow) {
        if !scroll.settings().is_gtk_enable_animations() {
            return;
        }
        if self.suppressed_child.borrow().is_some() {
            return;
        }
        let Some(child) = scroll.child() else {
            return;
        };
        if !child.can_target() {
            return;
        }
        child.set_can_target(false);
        self.suppress_pointer_origin.set(self.last_pointer.get());
        *self.suppressed_child.borrow_mut() = Some(child.downgrade());
    }

    fn restore_child_targeting(&self) {
        self.suppress_pointer_origin.set(None);
        if let Some(child) = self
            .suppressed_child
            .borrow_mut()
            .take()
            .and_then(|weak| weak.upgrade())
        {
            child.set_can_target(true);
        }
    }

    fn handle_pointer_motion(&self, x: f64, y: f64) {
        if self.suppressed_child.borrow().is_none() {
            self.last_pointer.set(Some((x, y)));
            return;
        }
        if let Some((ox, oy)) = self.suppress_pointer_origin.get() {
            if (x - ox).hypot(y - oy) >= RESTORE_POINTER_MOVE_PX {
                self.last_pointer.set(Some((x, y)));
                self.restore_child_targeting();
            }
        } else {
            self.suppress_pointer_origin.set(Some((x, y)));
            self.last_pointer.set(Some((x, y)));
        }
    }

    fn handle_pointer_leave(&self) {
        self.last_pointer.set(None);
        self.restore_child_targeting();
    }

    fn write(&self, adj: &gtk4::Adjustment, value: f64) {
        self.writing.set(true);
        self.last_written.set(value);
        adj.set_value(value);
        self.writing.set(false);
    }

    fn scroll(
        self: &Rc<Self>,
        delta: f64,
        on_bottom: Option<&dyn Fn() -> bool>,
    ) -> glib::Propagation {
        let Some(scroll) = self.scroll.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let adj = scroll.vadjustment();
        if !scroll.is_mapped()
            || matches!(
                scroll.vscrollbar_policy(),
                gtk4::PolicyType::Never | gtk4::PolicyType::External
            )
            || adj.page_size() <= 0.0
            || !delta.is_finite()
            || delta == 0.0
        {
            return glib::Propagation::Proceed;
        }
        if adj.upper() - adj.lower() <= adj.page_size() {
            // A short first page may have failed to autofill.
            if delta > 0.0 && on_bottom.is_some_and(|load| load()) {
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        let from = adj.value();
        let step = adj.page_size().powf(2.0 / 3.0);
        let pending = self.motion.borrow().as_ref().map(|motion| motion.target);
        let target = wheel_target(from, pending, delta, step);
        let edge = adj.upper() - adj.page_size();
        let to = target.clamp(adj.lower(), edge);
        // A clamped wheel event produces no value-changed signal. Only
        // genuine downward input may bypass the list's scroll hysteresis.
        if delta > 0.0
            && target >= edge
            && let Some(load) = on_bottom
        {
            load();
        }
        // Discard excess free-spinning wheel travel at the current edge.
        // Filling a loading row must never move the viewport by itself.
        if scroll.settings().is_gtk_enable_animations() {
            self.animate(&scroll, from, to);
        } else {
            self.cancel();
            if (to - from).abs() > f64::EPSILON {
                self.write(&adj, to);
            }
        }
        glib::Propagation::Stop
    }

    fn animate(self: &Rc<Self>, scroll: &gtk4::ScrolledWindow, from: f64, to: f64) {
        if (to - from).abs() <= f64::EPSILON {
            self.cancel();
            return;
        }
        {
            let mut motion = self.motion.borrow_mut();
            match motion.as_mut() {
                Some(running) => running.retarget(to),
                None => *motion = Some(Motion::new(from, to)),
            }
        }
        self.suppress_child_targeting(scroll);
        self.start_tick(scroll);
    }

    fn start_tick(self: &Rc<Self>, scroll: &gtk4::ScrolledWindow) {
        if self.tick_id.borrow().is_some() {
            return;
        }
        self.suppress_child_targeting(scroll);
        let weak = Rc::downgrade(self);
        let id = scroll.add_tick_callback(move |scroll, clock| {
            let Some(state) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let mut motion = state.motion.borrow_mut();
            let Some(running) = motion.as_mut() else {
                state.tick_id.borrow_mut().take();
                drop(motion);
                state.restore_child_targeting();
                return glib::ControlFlow::Break;
            };
            running.advance(clock.frame_time());
            let value = running.position;
            let remaining = (running.target - running.position).abs();
            let speed = running.velocity.abs();
            let settled = running.settled();
            if settled {
                *motion = None;
            }
            drop(motion);
            state.write(&scroll.vadjustment(), value);
            if should_restore_child_targeting(remaining, speed, settled) {
                state.restore_child_targeting();
            }
            if settled {
                state.tick_id.borrow_mut().take();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        *self.tick_id.borrow_mut() = Some(id);
    }

    fn range_changed(&self, adj: &gtk4::Adjustment) {
        let edge = (adj.upper() - adj.page_size()).max(adj.lower());
        let target = self.motion.borrow().as_ref().map(|motion| motion.target);
        if let Some(target) = target
            && (adj.page_size() <= 0.0 || target < adj.lower() || target > edge)
        {
            self.cancel();
        }
    }
}

/// Install once on a vertical page or panel, without changing its child tree.
pub fn install(scroll: &gtk4::ScrolledWindow) {
    install_inner(scroll, None);
}

/// The callback returns true while more items are being fetched.
pub fn install_paginated(scroll: &gtk4::ScrolledWindow, on_bottom: impl Fn() -> bool + 'static) {
    install_inner(scroll, Some(Box::new(on_bottom)));
}

fn install_inner(scroll: &gtk4::ScrolledWindow, on_bottom: Option<Box<dyn Fn() -> bool>>) {
    let controllers = scroll.observe_controllers();
    if (0..controllers.n_items()).any(|i| {
        controllers
            .item(i)
            .and_downcast::<gtk4::EventController>()
            .is_some_and(|c| c.name().as_deref() == Some(CONTROLLER_NAME))
    }) {
        return;
    }
    let state = Rc::new(WheelScroll {
        scroll: scroll.downgrade(),
        motion: RefCell::new(None),
        tick_id: RefCell::new(None),
        suppressed_child: RefCell::new(None),
        suppress_pointer_origin: Cell::new(None),
        last_pointer: Cell::new(None),
        writing: Cell::new(false),
        last_written: Cell::new(scroll.vadjustment().value()),
    });

    // Bubble after child controls (nested scrollers, scales, spin buttons),
    // before GTK's original wheel controller on this same widget.
    let controller = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
    controller.set_name(Some(CONTROLLER_NAME));
    let wheel = Rc::clone(&state);
    controller.connect_scroll(move |controller, dx, dy| {
        if controller.unit() != gdk::ScrollUnit::Wheel
            || dx != 0.0
            || controller.current_event_state().intersects(
                gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK,
            )
        {
            wheel.cancel();
            return glib::Propagation::Proceed;
        }
        wheel.scroll(dy, on_bottom.as_deref())
    });
    scroll.add_controller(controller);

    // Direct navigation, refreshes and scrollbar dragging take priority.
    let weak = Rc::downgrade(&state);
    scroll.vadjustment().connect_value_changed(move |adj| {
        if let Some(state) = weak.upgrade()
            && !state.writing.get()
            && (adj.value() - state.last_written.get()).abs() > ANCHOR_ROUNDING_PX
        {
            state.cancel();
        }
    });
    let weak = Rc::downgrade(&state);
    scroll.vadjustment().connect_changed(move |adj| {
        if let Some(state) = weak.upgrade() {
            state.range_changed(adj);
        }
    });
    let click = gtk4::GestureClick::new();
    click.set_button(0);
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = Rc::downgrade(&state);
    click.connect_pressed(move |_, _, _, _| {
        if let Some(state) = weak.upgrade() {
            state.cancel();
        }
    });
    scroll.add_controller(click);
    let key = gtk4::EventControllerKey::new();
    key.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = Rc::downgrade(&state);
    key.connect_key_pressed(move |_, _, _, _| {
        if let Some(state) = weak.upgrade() {
            state.cancel();
        }
        glib::Propagation::Proceed
    });
    scroll.add_controller(key);
    let pointer = gtk4::EventControllerMotion::new();
    pointer.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = Rc::downgrade(&state);
    pointer.connect_motion(move |_, x, y| {
        if let Some(state) = weak.upgrade() {
            state.handle_pointer_motion(x, y);
        }
    });
    let weak = Rc::downgrade(&state);
    pointer.connect_leave(move |_| {
        if let Some(state) = weak.upgrade() {
            state.handle_pointer_leave();
        }
    });
    scroll.add_controller(pointer);
    scroll.connect_unmap(move |_| state.cancel());
}

#[cfg(test)]
mod tests {
    use super::*;
    use libadwaita as adw;

    /// Per-frame displacement of a steady wheel stream at 240 Hz, skipping
    /// the first half second of start-up.
    fn stream_steps(step: f64, cadence_us: i64) -> Vec<f64> {
        const FRAME_US: i64 = 4_167;
        let mut motion = Motion::new(0.0, step);
        let mut target = step;
        let mut next_event = cadence_us;
        let mut now = 0;
        let mut previous = 0.0;
        let mut steps = Vec::new();
        for _ in 0..(240 * 2) {
            now += FRAME_US;
            while next_event <= now {
                target += step;
                motion.retarget(target);
                next_event += cadence_us;
            }
            motion.advance(now);
            if now > 500_000 {
                steps.push(motion.position - previous);
            }
            previous = motion.position;
        }
        steps
    }

    fn spread(steps: &[f64]) -> (f64, f64) {
        let mut sorted = steps.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        (sorted[0], sorted[sorted.len() - 1])
    }

    #[test]
    fn continuous_stream_keeps_frame_steps_even() {
        // Wheel detents 100-140 ms apart are medium-speed scrolling: the
        // viewport must keep moving between detents instead of pulsing.
        for cadence_us in [100_000, 140_000] {
            let steps = stream_steps(110.0, cadence_us);
            let (min, max) = spread(&steps);
            assert!(
                min > 1.0 && max / min <= 4.0,
                "cadence {cadence_us} us: min={min}, max={max}"
            );
        }
        let steps = stream_steps(110.0, 100_000);
        let (min, max) = spread(&steps);
        assert!(max / min <= 2.5, "cadence 100 ms: min={min}, max={max}");
    }

    #[test]
    fn motion_advances_only_on_frames() {
        let mut motion = Motion::new(0.0, 300.0);
        motion.retarget(600.0);
        assert_eq!(motion.position, 0.0, "a wheel event alone moves nothing");
        motion.advance(1_000_000);
        assert_eq!(
            motion.position, 0.0,
            "the first frame only anchors the clock"
        );
        motion.advance(1_004_167);
        let moved = motion.position;
        assert!(moved > 0.0);
        // A stale or repeated timestamp must not rewind the clock.
        motion.advance(1_000_000);
        assert_eq!(motion.position, moved);
        let mut clean = Motion::new(0.0, 300.0);
        clean.retarget(600.0);
        clean.advance(1_000_000);
        clean.advance(1_004_167);
        clean.advance(1_008_334);
        motion.advance(1_008_334);
        assert_eq!(motion.position, clean.position);
    }

    #[test]
    fn continuous_stream_uses_softer_spring() {
        let mut motion = Motion::new(0.0, 100.0);
        assert_eq!(motion.omega, SCROLL_STIFFNESS.sqrt());
        motion.advance(0);
        motion.advance(8_000);
        assert!(motion.velocity > 0.0);
        motion.retarget(200.0);
        assert_eq!(motion.omega, CONTINUOUS_STIFFNESS.sqrt());
        // Reversing keeps the snappy start spring and drops old momentum.
        motion.retarget(0.0);
        assert_eq!(motion.omega, SCROLL_STIFFNESS.sqrt());
        assert_eq!(motion.velocity, 0.0);
    }

    #[test]
    fn motion_converges_without_overshoot() {
        let mut motion = Motion::new(0.0, 500.0);
        motion.advance(0);
        let mut at = 0;
        let mut previous = 0.0;
        for _ in 0..120 {
            at += 8_000;
            motion.advance(at);
            assert!(motion.position > previous);
            assert!(motion.position <= 500.0);
            previous = motion.position;
            if motion.settled() {
                break;
            }
        }
        assert!(motion.settled());
        assert_eq!(motion.position, 500.0);
    }

    #[test]
    fn retarget_keeps_velocity_while_continuing() {
        let mut motion = Motion::new(0.0, 300.0);
        motion.advance(0);
        motion.advance(8_000);
        let (position, velocity) = (motion.position, motion.velocity);
        assert!(velocity > 0.0);
        motion.retarget(600.0);
        assert_eq!(motion.velocity, velocity);
        motion.advance(16_000);
        assert!(motion.position > position);
    }

    #[test]
    fn retarget_drops_momentum_on_reversal() {
        let mut motion = Motion::new(0.0, 300.0);
        motion.advance(0);
        motion.advance(8_000);
        let position = motion.position;
        motion.retarget(position - 100.0);
        assert_eq!(motion.velocity, 0.0);
        motion.advance(16_000);
        assert!(motion.position < position);
    }

    #[test]
    fn velocity_is_clamped_to_avoid_overshoot() {
        let mut motion = Motion {
            position: 0.0,
            velocity: 1.0e6,
            target: 300.0,
            omega: SCROLL_STIFFNESS.sqrt(),
            sampled_at: Some(0),
        };
        motion.limit_velocity();
        assert!(motion.velocity <= SCROLL_STIFFNESS.sqrt() * 300.0);
        let mut at = 0;
        for _ in 0..240 {
            at += 4_000;
            motion.advance(at);
            assert!(motion.position <= 300.0 + 1e-6);
        }
        assert_eq!(motion.position, 300.0);
    }

    fn burst_window() -> (gtk4::Window, gtk4::ScrolledWindow) {
        adw::init().unwrap();
        let factory = gtk4::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
            item.set_child(Some(
                &gtk4::Label::builder()
                    .label("滚动测试")
                    .height_request(100)
                    .build(),
            ));
        });
        let model = gtk4::StringList::new(&["item"; 200]);
        let content = gtk4::GridView::new(Some(gtk4::NoSelection::new(Some(model))), Some(factory));
        content.set_min_columns(2);
        content.set_max_columns(2);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .overlay_scrolling(false)
            .child(&content)
            .build();
        let window = gtk4::Window::builder()
            .title(format!("bilinux-wheel-burst-{}", std::process::id()))
            .default_width(600)
            .default_height(500)
            .child(&scroll)
            .build();
        window.present();
        (window, scroll)
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool; real wheel input and frame pacing"]
    fn smooth_scroll_wheel_burst_keeps_moving() {
        use crate::pages::settings::tests::settle;
        use std::process::Command;

        let (window, scroll) = burst_window();
        install(&scroll);
        settle(150);
        let title = window.title().unwrap();
        let search = Command::new("xdotool")
            .args(["search", "--name", &title])
            .output()
            .unwrap();
        assert!(search.status.success());
        let ids = String::from_utf8(search.stdout).unwrap();
        let id = ids.lines().next().unwrap();
        assert!(
            Command::new("xdotool")
                .args(["mousemove", "--window", id, "100", "100"])
                .status()
                .unwrap()
                .success()
        );
        settle(30);
        let adj = scroll.vadjustment();
        let step = adj.page_size().powf(2.0 / 3.0);
        let start = adj.value();
        // 80 detents 6 ms apart while the main loop keeps painting. The burst
        // spans ~0.5 s, so the viewport must keep moving throughout it rather
        // than waiting for the input to stop.
        let clock = window.frame_clock().unwrap();
        let advancing = Rc::new(Cell::new(0));
        let count = Rc::clone(&advancing);
        let watched = adj.clone();
        let previous = Cell::new(start);
        let handler = clock.connect_after_paint(move |_| {
            let y = watched.value();
            if y > previous.replace(y) {
                count.set(count.get() + 1);
            }
        });
        let mut burst = Command::new("xdotool")
            .args(["click", "--repeat", "80", "--delay", "6", "5"])
            .spawn()
            .unwrap();
        settle(460);
        clock.disconnect(handler);
        let during = adj.value() - start;
        settle(160);
        assert!(burst.wait().unwrap().success());
        settle(400);
        let travelled = adj.value() - start;
        assert!(
            advancing.get() >= 10 && during > 20.0 * step,
            "wheel burst stalled: advancing={}, during={during}, step={step}",
            advancing.get()
        );
        assert!(
            (travelled - 80.0 * step).abs() <= 2.0,
            "wheel burst lost travel: travelled={travelled}, step={step}"
        );
        window.close();
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool; real wheel input and idle frame checks"]
    fn smooth_scroll_widget_checks() {
        use crate::pages::settings::tests::settle;
        use std::process::Command;

        adw::init().unwrap();
        let settings = gtk4::Settings::default().unwrap();
        settings.set_gtk_enable_animations(true);
        let factory = gtk4::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
            item.set_child(Some(
                &gtk4::Label::builder()
                    .label("滚动测试")
                    .height_request(100)
                    .build(),
            ));
        });
        let model = gtk4::StringList::new(&["item"; 200]);
        let content = gtk4::GridView::new(
            Some(gtk4::NoSelection::new(Some(model.clone()))),
            Some(factory),
        );
        content.set_min_columns(2);
        content.set_max_columns(2);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .overlay_scrolling(false)
            .child(&content)
            .build();
        let requests = Rc::new(Cell::new(0));
        let demand = requests.clone();
        let pending = Rc::new(Cell::new(false));
        let loading = pending.clone();
        install_paginated(&scroll, move || {
            if !loading.replace(true) {
                demand.set(demand.get() + 1);
            }
            true
        });
        install(&scroll);
        let controllers = scroll.observe_controllers();
        assert_eq!(
            (0..controllers.n_items())
                .filter(|&i| {
                    controllers
                        .item(i)
                        .and_downcast::<gtk4::EventController>()
                        .is_some_and(|c| c.name().as_deref() == Some(CONTROLLER_NAME))
                })
                .count(),
            1,
        );
        drop(controllers);
        let title = format!("bilinux-smooth-scroll-{}", std::process::id());
        let window = gtk4::Window::builder()
            .title(&title)
            .default_width(600)
            .default_height(500)
            .child(&scroll)
            .build();
        window.present();
        settle(150);
        let search = Command::new("xdotool")
            .args(["search", "--name", &title])
            .output()
            .unwrap();
        assert!(search.status.success());
        let ids = String::from_utf8(search.stdout).unwrap();
        let id = ids.lines().next().unwrap();
        assert!(
            Command::new("xdotool")
                .args(["mousemove", "--window", id, "100", "100"])
                .status()
                .unwrap()
                .success()
        );
        settle(30);
        let wheel = |button: &str| {
            assert!(
                Command::new("xdotool")
                    .args(["click", "--delay", "0", button])
                    .status()
                    .unwrap()
                    .success()
            );
        };
        let adj = scroll.vadjustment();
        let step = adj.page_size().powf(2.0 / 3.0);
        let values = Rc::new(std::cell::RefCell::new(Vec::new()));
        let samples = Rc::clone(&values);
        adj.connect_value_changed(move |adj| samples.borrow_mut().push(adj.value()));
        wheel("5");
        settle(240);
        assert!(
            (adj.value() - step).abs() <= 2.0,
            "one wheel detent: value={}, step={step}, samples={:?}",
            adj.value(),
            values.borrow(),
        );
        assert!(
            values.borrow().iter().any(|&v| v > 0.0 && v < step - 0.1),
            "native wheel must produce intermediate positions, not a jump"
        );
        assert!(
            values.borrow().iter().any(|v| v.fract().abs() > 0.01),
            "high refresh interpolation must preserve fractional positions"
        );
        let first_value = adj.value();
        wheel("5");
        settle(25);
        wheel("5");
        settle(240);
        assert!(
            (adj.value() - (first_value + 2.0 * step)).abs() <= 2.0,
            "accumulate rapid wheel input"
        );

        wheel("5");
        settle(25);
        let before_reverse = adj.value();
        wheel("4");
        settle(240);
        assert!(
            (adj.value() - (before_reverse - step)).abs() <= 2.0,
            "reverse from the current position without old momentum"
        );

        wheel("5");
        settle(25);
        adj.set_value(0.0);
        settle(240);
        assert_eq!(
            adj.value(),
            0.0,
            "refresh and direct navigation cancel scrolling"
        );
        wheel("5");
        settle(25);
        scroll.set_visible(false);
        let hidden_value = adj.value();
        settle(240);
        assert_eq!(adj.value(), hidden_value, "unmapped pages stop immediately");
        scroll.set_visible(true);
        settle(50);
        assert!(scroll.is_mapped());
        assert!(
            Command::new("xdotool")
                .args(["mousemove", "--window", id, "110", "110"])
                .status()
                .unwrap()
                .success()
        );
        settle(30);

        settings.set_gtk_enable_animations(false);
        adj.set_value(0.0);
        let step = adj.page_size().powf(2.0 / 3.0);
        wheel("5");
        settle(30);
        assert!(
            (adj.value() - step).abs() <= 2.0,
            "respect reduced motion: value={}, step={step}, page={}",
            adj.value(),
            adj.page_size(),
        );
        settings.set_gtk_enable_animations(true);
        adj.set_value(adj.upper() - adj.page_size() - 2.0);
        wheel("5");
        settle(240);
        assert_eq!(
            adj.value(),
            adj.upper() - adj.page_size(),
            "clamp at the end"
        );
        // The last page could have failed or yielded only duplicates.
        // No position change is possible at the clamp, even on a real wheel.
        assert!(pending.take(), "wheel reached the first edge");
        let before = requests.get();
        wheel("5");
        wheel("5");
        settle(30);
        assert_eq!(
            requests.get(),
            before + 1,
            "downward wheel at the clamp must request another page"
        );
        let edge = adj.value();
        assert!(pending.take());
        model.splice(model.n_items(), 0, &["item"; 12]);
        settle(300);
        assert!(adj.upper() - adj.page_size() > edge);
        assert!(
            (adj.value() - edge).abs() <= 2.0,
            "new content consumed old wheel input"
        );
        let resumed = adj.value();
        wheel("5");
        settle(240);
        assert!(adj.value() > resumed, "no upward detour needed");

        // An old request must not move the viewport after the user stops.
        let edge = adj.upper() - adj.page_size();
        adj.set_value(edge);
        wheel("5");
        settle(350);
        assert!(pending.take());
        model.splice(model.n_items(), 0, &["item"; 12]);
        settle(250);
        assert!((adj.value() - edge).abs() <= 2.0, "late append scrolled");

        // A page append must not interfere with a reversal.
        let edge = adj.upper() - adj.page_size();
        adj.set_value(edge);
        wheel("5");
        wheel("4");
        settle(35);
        assert!(pending.take());
        model.splice(model.n_items(), 0, &["item"; 12]);
        settle(300);
        assert!((adj.value() - (edge - step)).abs() <= 2.0, "reversal lost");

        // Include GTK's own hover/scrollbar transitions in the one-second
        // settling budget before checking that the whole window stays idle.
        settle(500);
        let paints = Rc::new(Cell::new(0));
        let count = Rc::clone(&paints);
        let clock = window.frame_clock().unwrap();
        let handler = clock.connect_after_paint(move |_| count.set(count.get() + 1));
        settle(180);
        assert_eq!(
            paints.get(),
            0,
            "no frames after the wheel animation settles"
        );
        clock.disconnect(handler);
        let weak = scroll.downgrade();
        window.set_child(None::<&gtk4::Widget>);
        window.close();
        drop(scroll);
        settle(30);
        assert!(
            weak.upgrade().is_none(),
            "animation must not retain the scrolling page"
        );
    }

    #[test]
    fn restore_threshold_matches_tail_of_motion() {
        assert!(!should_restore_child_targeting(60.0, 400.0, false));
        assert!(!should_restore_child_targeting(16.0, 121.0, false));
        assert!(!should_restore_child_targeting(16.1, 80.0, false));
        assert!(should_restore_child_targeting(16.0, 120.0, false));
        assert!(should_restore_child_targeting(0.0, 0.0, true));
        assert!(should_restore_child_targeting(40.0, 500.0, true));
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool; verifies child targeting suppression and restore"]
    fn smooth_scroll_suppresses_and_restores_child_targeting() {
        use crate::pages::settings::tests::settle;
        use std::process::Command;

        let (window, scroll) = burst_window();
        let settings = gtk4::Settings::default().unwrap();
        settings.set_gtk_enable_animations(true);
        install(&scroll);
        settle(150);
        let child = scroll.child().expect("scrolled window child");
        assert!(child.can_target());
        let title = window.title().unwrap();
        let search = Command::new("xdotool")
            .args(["search", "--name", &title])
            .output()
            .unwrap();
        assert!(search.status.success());
        let ids = String::from_utf8(search.stdout).unwrap();
        let id = ids.lines().next().unwrap();
        let xdo = |args: &[&str]| {
            assert!(
                Command::new("xdotool")
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "xdotool {args:?}"
            );
        };
        let start_burst = || {
            xdo(&["mousemove", "--window", id, "100", "100"]);
            settle(20);
            xdo(&["click", "--repeat", "4", "--delay", "0", "5"]);
            settle(16);
        };

        // Active wheel motion suppresses child targeting; settling restores it.
        start_burst();
        assert!(!child.can_target(), "wheel scroll must suppress child");
        settle(450);
        assert!(child.can_target(), "settling must restore child targeting");

        // Moving pointer >= 4 px during wheel motion restores immediately.
        start_burst();
        assert!(!child.can_target());
        xdo(&["mousemove", "--window", id, "112", "100"]);
        settle(30);
        assert!(child.can_target(), "pointer move must restore targeting");

        // Clicking restores child targeting.
        start_burst();
        assert!(!child.can_target());
        xdo(&["click", "1"]);
        settle(30);
        assert!(child.can_target(), "click must restore targeting");

        // Key press restores child targeting.
        start_burst();
        assert!(!child.can_target());
        xdo(&["key", "Shift_L"]);
        settle(30);
        assert!(child.can_target(), "key press must restore targeting");

        // Unmap restores child targeting.
        start_burst();
        assert!(!child.can_target());
        scroll.set_visible(false);
        settle(20);
        assert!(child.can_target(), "unmap must restore targeting");
        scroll.set_visible(true);
        settle(30);

        // Reduced motion never suppresses child targeting.
        settings.set_gtk_enable_animations(false);
        xdo(&["click", "--repeat", "3", "--delay", "0", "5"]);
        settle(16);
        assert!(child.can_target(), "reduced motion must not suppress");
        settings.set_gtk_enable_animations(true);

        window.close();
    }
}
