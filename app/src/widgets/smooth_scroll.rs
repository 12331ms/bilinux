//! Short, event-driven wheel animations shared by page scrolling containers.
//! Touchpad pixels and child widgets keep their native event handling.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::{gdk, glib, prelude::*};
use libadwaita::{self as adw, prelude::*};

const SCROLL_STIFFNESS: f64 = 1600.0;
const SCROLL_EPSILON: f64 = 0.5;
// A virtual list can round both its anchor and its offset during allocation.
const ANCHOR_ROUNDING_PX: f64 = 2.0;
const CONTROLLER_NAME: &str = "bilinux-smooth-scroll";

// Carry at most one detent across a prompt page append. A late network
// response must never restart scrolling after the gesture has settled.
const CONTINUATION_WINDOW: Duration = Duration::from_millis(200);

#[derive(Clone, Copy)]
struct Continuation {
    at: Instant,
    page: f64,
    edge: f64,
    target: f64,
}

fn wheel_target(value: f64, pending: Option<f64>, delta: f64, step: f64) -> f64 {
    // Reversing must respond immediately rather than finishing old momentum.
    let base = pending
        .filter(|target| (target - value) * delta > 0.0)
        .unwrap_or(value);
    base + delta * step
}

struct WheelScroll {
    scroll: glib::WeakRef<gtk4::ScrolledWindow>,
    animation: OnceCell<adw::SpringAnimation>,
    pending: Cell<Option<f64>>,
    writing: Cell<bool>,
    last_written: Cell<f64>,
    continuation: Cell<Option<Continuation>>,
}

impl WheelScroll {
    fn cancel(&self) {
        self.continuation.set(None);
        self.pending.set(None);
        if let Some(animation) = self.animation.get() {
            animation.pause();
        }
    }

    fn scroll(&self, delta: f64, on_bottom: Option<&dyn Fn() -> bool>) -> glib::Propagation {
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
        let target = wheel_target(from, self.pending.get(), delta, step);
        let edge = adj.upper() - adj.page_size();
        let to = target.clamp(adj.lower(), edge);
        // A clamped wheel event produces no value-changed signal. Only
        // genuine downward input may bypass the list's scroll hysteresis.
        let paging = delta > 0.0 && target >= edge && on_bottom.is_some_and(|load| load());
        self.animate(from, to);
        if paging && target > edge {
            self.continuation.set(Some(Continuation {
                at: Instant::now(),
                page: adj.page_size(),
                edge,
                target: target.min(edge + step),
            }));
        }
        glib::Propagation::Stop
    }

    fn animate(&self, from: f64, to: f64) {
        let animation = self.animation.get().expect("installed animation");
        let velocity = if self.pending.get().is_some() && animation.velocity() * (to - from) > 0.0 {
            animation.velocity()
        } else {
            0.0
        };
        self.cancel();
        if (to - from).abs() > f64::EPSILON {
            animation.set_value_from(from);
            animation.set_value_to(to);
            animation.set_initial_velocity(velocity);
            self.pending.set(Some(to));
            animation.play();
        }
    }

    fn range_changed(&self, adj: &gtk4::Adjustment) {
        let edge = (adj.upper() - adj.page_size()).max(adj.lower());
        if let Some(target) = self.pending.get()
            && (adj.page_size() <= 0.0 || target < adj.lower() || target > edge)
        {
            self.cancel();
        }
        if let Some(next) = self.continuation.take()
            && next.page == adj.page_size()
            && edge > next.edge
            && next.at.elapsed() <= CONTINUATION_WINDOW
            && adj.value() <= next.edge
        {
            self.animate(adj.value(), next.target.min(edge));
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
        animation: OnceCell::new(),
        pending: Cell::new(None),
        writing: Cell::new(false),
        last_written: Cell::new(scroll.vadjustment().value()),
        continuation: Cell::new(None),
    });
    let weak = Rc::downgrade(&state);
    let target = adw::CallbackAnimationTarget::new(move |value| {
        if let Some(state) = weak.upgrade()
            && let Some(scroll) = state.scroll.upgrade()
        {
            state.writing.set(true);
            state.last_written.set(value);
            scroll.vadjustment().set_value(value);
            state.writing.set(false);
        }
    });
    let animation = adw::SpringAnimation::new(
        scroll,
        0.0,
        0.0,
        adw::SpringParams::new(1.0, 1.0, SCROLL_STIFFNESS),
        target,
    );
    animation.set_clamp(true);
    animation.set_epsilon(SCROLL_EPSILON);
    let weak = Rc::downgrade(&state);
    animation.connect_done(move |_| {
        if let Some(state) = weak.upgrade() {
            state.pending.set(None);
        }
    });
    state.animation.set(animation).expect("one animation");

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
    scroll.connect_unmap(move |_| state.cancel());
}

#[cfg(test)]
mod tests {
    use super::*;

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
            (adj.value() - edge - step).abs() <= 2.0,
            "resume one detent after paging: {} vs {}",
            adj.value(),
            edge + step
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

        // Reversing direction also cancels unconsumed motion immediately.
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
}
