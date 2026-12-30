//! "Recently updated" UP strip of the dynamics destination
//! (`pages/dyn_home.rs`): one horizontally scrolling row of grouped flat
//! toggle slots, 「全部」 first, then the UPs in server order. A slot is an
//! avatar (with an accent dot while the UP has unseen dynamics) over a
//! one-line, ellipsized name.
//!
//! Selection is decided in the slots' `clicked` handler (which also runs
//! for keyboard activation): clicking another UP selects it, clicking the
//! selected UP again or 「全部」 goes back to 全部. Programmatic changes
//! ([`DynUpStrip::select`], [`DynUpStrip::set_items`]) never emit.
//!
//! A plain vertical wheel over a `vscrollbar_policy(Never)` scrolled window
//! is not handled by GTK (its built-in controller only swaps the axes with
//! Shift held and ignores the vertical delta when it may not scroll
//! vertically), so a capture-phase controller turns vertical scrolls into
//! horizontal ones ([`wheel_to_h`]).
//!
//! Signals: `up-selected (mid: u64, 0 = 全部)`, `space-activated (mid: i64,
//! name)` on secondary click of a UP slot.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use bili_api::DynUpItem;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;

const AVATAR: i32 = 40;
/// Horizontal pixels per discrete wheel step.
pub const WHEEL_STEP_PX: f64 = 60.0;

/// Selection after a click on the slot of `clicked` (`None` = 「全部」)
/// while `selected` is selected: `Some(new)` when it changes, `None` when
/// it stays.
pub fn click_selection(selected: Option<u64>, clicked: Option<u64>) -> Option<Option<u64>> {
    match clicked {
        None => selected.is_some().then_some(None),
        Some(mid) if selected == Some(mid) => Some(None),
        Some(mid) => Some(Some(mid)),
    }
}

/// New horizontal adjustment value for a vertical scroll of `dy`, or
/// `None` when the row does not overflow (nothing to scroll). Discrete
/// wheels move [`WHEEL_STEP_PX`] per step; touchpads report pixels.
pub fn wheel_to_h(
    value: f64,
    dy: f64,
    unit: gtk4::gdk::ScrollUnit,
    lower: f64,
    upper: f64,
    page: f64,
) -> Option<f64> {
    if upper - lower <= page || dy == 0.0 {
        return None;
    }
    let step = if unit == gtk4::gdk::ScrollUnit::Wheel {
        WHEEL_STEP_PX
    } else {
        1.0
    };
    Some((value + dy * step).clamp(lower, upper - page))
}

/// One UP slot.
struct Slot {
    mid: u64,
    button: gtk4::ToggleButton,
    dot: gtk4::Box,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct DynUpStrip {
        pub(super) scrolled: OnceCell<gtk4::ScrolledWindow>,
        pub(super) clamp: OnceCell<adw::Clamp>,
        pub(super) row: OnceCell<gtk4::Box>,
        /// The 「全部」 slot (built once, group leader).
        pub(super) all: OnceCell<gtk4::ToggleButton>,
        pub(super) slots: RefCell<Vec<Slot>>,
        /// Current selection (`None` = 全部). May name a UP without a slot
        /// (after a reload that dropped it): then no slot is active.
        pub(super) selected: Cell<Option<u64>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynUpStrip {
        type ParentType = gtk4::Widget;
        type Type = super::DynUpStrip;
        const NAME: &'static str = "BilinuxDynUpStrip";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }
    }

    impl ObjectImpl for DynUpStrip {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("up-selected")
                        .param_types([u64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("space-activated")
                        .param_types([i64::static_type(), String::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            let row = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(8)
                .margin_end(8)
                .build();
            let avatar = adw::Avatar::new(AVATAR, None, false);
            avatar.set_icon_name(Some(crate::icons::GRID));
            avatar.add_css_class(crate::theme::UP_ALL_AVATAR);
            let all = slot_button(&avatar, None, "全部");
            all.set_active(true);
            {
                let weak = obj.downgrade();
                all.connect_clicked(move |_| {
                    if let Some(strip) = weak.upgrade() {
                        strip.on_click(None);
                    }
                });
            }
            row.append(&all);
            let scrolled = gtk4::ScrolledWindow::builder()
                .hscrollbar_policy(gtk4::PolicyType::Always)
                .vscrollbar_policy(gtk4::PolicyType::Never)
                .margin_start(32)
                .margin_end(32)
                .overlay_scrolling(false)
                .propagate_natural_height(true)
                .child(&row)
                .build();
            scrolled.add_css_class(crate::theme::UP_STRIP_SCROLL);
            install_wheel(&scrolled);
            let clamp = adw::Clamp::builder()
                .maximum_size(crate::feed_model::DYNAMICS_CLAMP_MAX)
                .tightening_threshold(crate::feed_model::DYNAMICS_CLAMP_MAX)
                .unit(adw::LengthUnit::Px)
                .child(&scrolled)
                .build();
            let shell = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            shell.add_css_class(crate::theme::UP_STRIP);
            shell.append(&clamp);
            shell.set_parent(&*obj);
            let _ = self.scrolled.set(scrolled);
            let _ = self.clamp.set(clamp);
            let _ = self.row.set(row);
            let _ = self.all.set(all);
        }

        fn dispose(&self) {
            self.slots.borrow_mut().clear();
            if let Some(scrolled) = self.scrolled.get()
                && let Some(clamp) = scrolled.parent()
                && let Some(shell) = clamp.parent()
            {
                shell.unparent();
            }
        }
    }

    impl WidgetImpl for DynUpStrip {}
}

glib::wrapper! {
    pub struct DynUpStrip(ObjectSubclass<imp::DynUpStrip>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl DynUpStrip {
    pub fn new() -> Self {
        crate::theme::install();
        glib::Object::new()
    }

    /// `f(Some(mid))` when a UP is selected, `f(None)` back to 全部.
    pub fn connect_up_selected<F: Fn(&Self, Option<u64>) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("up-selected", false, move |values| {
            let strip = values[0].get::<DynUpStrip>().expect("strip arg");
            let mid = values[1].get::<u64>().expect("mid arg");
            f(&strip, (mid != 0).then_some(mid));
            None
        })
    }

    pub fn connect_space_activated<F: Fn(&Self, i64, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("space-activated", false, move |values| {
            let strip = values[0].get::<DynUpStrip>().expect("strip arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            let name = values[2].get::<&str>().expect("name arg");
            f(&strip, mid, name);
            None
        })
    }

    /// Replace the UP slots (「全部」 stays) and show `selected` (no
    /// signal). A selected UP without a slot leaves every slot inactive.
    pub fn set_items(&self, items: &[DynUpItem], selected: Option<u64>, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let row = imp.row.get().expect("built in constructed");
        for slot in imp.slots.borrow_mut().drain(..) {
            row.remove(&slot.button);
        }
        let slots: Vec<Slot> = items.iter().map(|up| self.slot(up, cache)).collect();
        for slot in &slots {
            row.append(&slot.button);
        }
        *imp.slots.borrow_mut() = slots;
        self.select(selected);
    }

    /// Show `selected` as the selection without emitting.
    pub fn select(&self, selected: Option<u64>) {
        let imp = self.imp();
        imp.selected.set(selected);
        let all = imp.all.get().expect("built in constructed");
        let Some(mid) = selected else {
            all.set_active(true);
            return;
        };
        let button = imp
            .slots
            .borrow()
            .iter()
            .find(|s| s.mid == mid)
            .map(|s| s.button.clone());
        match button {
            Some(button) => button.set_active(true),
            // Grouped toggles may be deactivated programmatically.
            None => {
                all.set_active(false);
                for slot in imp.slots.borrow().iter() {
                    slot.button.set_active(false);
                }
            }
        }
    }

    pub fn set_columns(&self, columns: u8) {
        let imp = self.imp();
        let clamp = imp.clamp.get().expect("built in constructed");
        let row = imp.row.get().expect("built in constructed");
        let maximum = crate::feed_model::dyn_clamp_max(columns);
        let inset = crate::feed_model::FEED_CARD_MARGIN;
        clamp.set_maximum_size(maximum);
        clamp.set_tightening_threshold(maximum);
        if row.margin_start() != inset {
            row.set_margin_start(inset);
        }
        if row.margin_end() != inset {
            row.set_margin_end(inset);
        }
    }

    /// Hide `mid`'s "has update" dot (the UP's feed was just opened).
    pub fn clear_dot(&self, mid: u64) {
        if let Some(slot) = self.imp().slots.borrow().iter().find(|s| s.mid == mid) {
            slot.dot.set_visible(false);
        }
    }

    /// UP mids in slot order (tests).
    pub fn mids(&self) -> Vec<u64> {
        self.imp().slots.borrow().iter().map(|s| s.mid).collect()
    }

    fn on_click(&self, clicked: Option<u64>) {
        let imp = self.imp();
        let Some(next) = click_selection(imp.selected.get(), clicked) else {
            return;
        };
        // Re-clicking the selected UP: the group keeps it active, so move
        // the highlight to 「全部」 by hand.
        self.select(next);
        self.emit_by_name::<()>("up-selected", &[&next.unwrap_or(0)]);
    }

    fn slot(&self, up: &DynUpItem, cache: &Rc<CoverCache>) -> Slot {
        let imp = self.imp();
        let avatar = adw::Avatar::new(AVATAR, Some(&up.uname), true);
        let dot = gtk4::Box::builder()
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Start)
            .margin_top(5)
            .margin_end(5)
            .css_classes([crate::theme::UP_DOT])
            .visible(up.has_update)
            .can_target(false)
            .build();
        let button = slot_button(&avatar, Some(&dot), &up.uname);
        button.set_group(imp.all.get());

        let mid = up.mid;
        let weak = self.downgrade();
        button.connect_clicked(move |_| {
            if let Some(strip) = weak.upgrade() {
                strip.on_click(Some(mid));
            }
        });
        let secondary = gtk4::GestureClick::builder()
            .button(gtk4::gdk::BUTTON_SECONDARY)
            .build();
        let (space_mid, uname) = (i64::try_from(up.mid).unwrap_or(0), up.uname.clone());
        let weak = self.downgrade();
        secondary.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            if space_mid <= 0 {
                return;
            }
            if let Some(strip) = weak.upgrade() {
                strip.emit_by_name::<()>("space-activated", &[&space_mid, &uname]);
            }
        });
        button.add_controller(secondary);

        if !up.face.is_empty() {
            let url = crate::cover_cache::avatar_url(&up.face);
            let weak = avatar.downgrade();
            cache.request_once(&url, move |texture| {
                if let (Some(avatar), Some(texture)) = (weak.upgrade(), texture) {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
            });
        }
        Slot { mid, button, dot }
    }
}

impl Default for DynUpStrip {
    fn default() -> Self {
        Self::new()
    }
}

/// Flat toggle: avatar (with an optional dot overlay) over a caption.
fn slot_button(avatar: &adw::Avatar, dot: Option<&gtk4::Box>, name: &str) -> gtk4::ToggleButton {
    let ring = gtk4::Box::builder()
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes([crate::theme::UP_AVATAR_RING])
        .build();
    ring.append(avatar);
    let overlay = gtk4::Overlay::builder()
        .child(&ring)
        .halign(gtk4::Align::Center)
        .build();
    if let Some(dot) = dot {
        overlay.add_overlay(dot);
    }
    let label = gtk4::Label::builder()
        .label(name)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .width_request(48)
        .max_width_chars(4)
        .single_line_mode(true)
        .css_classes([crate::theme::UP_SLOT_NAME])
        .build();
    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .valign(gtk4::Align::Start)
        .build();
    content.append(&overlay);
    content.append(&label);
    let button = gtk4::ToggleButton::builder()
        .child(&content)
        .width_request(56)
        .css_classes(["flat", crate::theme::UP_SLOT])
        .tooltip_text(name)
        // A mouse pick must not park focus in the strip: focus inside it
        // keeps the strip from collapsing (`top_row_reveal`). Keyboard
        // focus (Tab) still reaches the slots.
        .focus_on_click(false)
        .build();
    button.update_property(&[gtk4::accessible::Property::Label(name)]);
    button
}

/// Vertical scroll over the row scrolls it horizontally (see the module
/// docs). Capture phase: runs before the scrolled window's own controller.
fn install_wheel(scrolled: &gtk4::ScrolledWindow) {
    let controller = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
    controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = scrolled.downgrade();
    controller.connect_scroll(move |controller, _dx, dy| {
        let Some(scrolled) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let adj = scrolled.hadjustment();
        match wheel_to_h(
            adj.value(),
            dy,
            controller.unit(),
            adj.lower(),
            adj.upper(),
            adj.page_size(),
        ) {
            Some(value) => {
                adj.set_value(value);
                glib::Propagation::Stop
            }
            None => glib::Propagation::Proceed,
        }
    });
    scrolled.add_controller(controller);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk4::gdk::ScrollUnit;

    #[test]
    fn click_selection_toggles_and_returns_to_all() {
        assert_eq!(click_selection(None, Some(5)), Some(Some(5)));
        assert_eq!(click_selection(Some(5), Some(6)), Some(Some(6)));
        assert_eq!(
            click_selection(Some(5), Some(5)),
            Some(None),
            "re-click → 全部"
        );
        assert_eq!(click_selection(Some(5), None), Some(None));
        assert_eq!(click_selection(None, None), None, "全部 again: no change");
    }

    #[test]
    fn wheel_to_h_steps_and_clamps() {
        // 1000 px of content in a 400 px view: values 0..=600.
        let at = |value, dy, unit| wheel_to_h(value, dy, unit, 0.0, 1000.0, 400.0);
        assert_eq!(at(0.0, 1.0, ScrollUnit::Wheel), Some(WHEEL_STEP_PX));
        assert_eq!(
            at(100.0, -1.0, ScrollUnit::Wheel),
            Some(100.0 - WHEEL_STEP_PX)
        );
        assert_eq!(
            at(0.0, -1.0, ScrollUnit::Wheel),
            Some(0.0),
            "clamped at start"
        );
        assert_eq!(
            at(590.0, 1.0, ScrollUnit::Wheel),
            Some(600.0),
            "clamped at end"
        );
        assert_eq!(
            at(10.0, 12.5, ScrollUnit::Surface),
            Some(22.5),
            "touchpad px"
        );
        assert_eq!(at(10.0, 0.0, ScrollUnit::Wheel), None);
        // No overflow: let the event go.
        assert_eq!(
            wheel_to_h(0.0, 1.0, ScrollUnit::Wheel, 0.0, 300.0, 400.0),
            None
        );
        assert_eq!(
            wheel_to_h(0.0, 1.0, ScrollUnit::Wheel, 0.0, 400.0, 400.0),
            None
        );
    }

    fn up(mid: u64, has_update: bool) -> DynUpItem {
        DynUpItem {
            mid,
            uname: format!("UP{mid}"),
            face: String::new(),
            has_update,
        }
    }

    // GDK_BACKEND=x11 xvfb-run -a cargo test -p bilinux dyn_up_strip -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn dyn_up_strip_widget_checks() {
        adw::init().expect("display");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let strip = DynUpStrip::new();
        assert!(
            strip
                .imp()
                .scrolled
                .get()
                .unwrap()
                .has_css_class(crate::theme::UP_STRIP_SCROLL)
        );
        let scrolled = strip.imp().scrolled.get().unwrap();
        assert!(
            !scrolled.is_overlay_scrolling(),
            "scrollbar must reserve its own lane"
        );
        assert_eq!(scrolled.hscrollbar_policy(), gtk4::PolicyType::Always);
        strip.set_items(&[up(1, true), up(2, false)], None, &cache);
        strip.set_columns(1);
        assert_eq!(
            strip.imp().row.get().unwrap().margin_start(),
            crate::feed_model::FEED_CARD_MARGIN
        );
        assert_eq!(strip.imp().clamp.get().unwrap().maximum_size(), 560);
        strip.set_columns(2);
        assert_eq!(
            strip.imp().row.get().unwrap().margin_start(),
            crate::feed_model::FEED_CARD_MARGIN
        );
        assert_eq!(strip.imp().clamp.get().unwrap().maximum_size(), 1064);
        strip.set_columns(3);
        assert_eq!(
            strip.imp().row.get().unwrap().margin_start(),
            crate::feed_model::FEED_CARD_MARGIN
        );
        assert_eq!(strip.imp().clamp.get().unwrap().maximum_size(), 1568);
        assert_eq!(strip.mids(), [1, 2]);
        let hits = Rc::new(RefCell::new(Vec::new()));
        {
            let hits = Rc::clone(&hits);
            strip.connect_up_selected(move |_, mid| hits.borrow_mut().push(mid));
        }
        let button = |i: usize| strip.imp().slots.borrow()[i].button.clone();
        let all = strip.imp().all.get().expect("all").clone();
        fn find_avatar(root: &gtk4::Widget) -> Option<adw::Avatar> {
            if let Some(avatar) = root.downcast_ref::<adw::Avatar>() {
                return Some(avatar.clone());
            }
            let mut child = root.first_child();
            while let Some(c) = child {
                if let Some(found) = find_avatar(&c) {
                    return Some(found);
                }
                child = c.next_sibling();
            }
            None
        }
        assert!(
            find_avatar(all.upcast_ref())
                .expect("all avatar")
                .has_css_class(crate::theme::UP_ALL_AVATAR),
            "「全部」 slot avatar must use flat neutral class"
        );
        assert!(
            !find_avatar(button(0).upcast_ref())
                .expect("up avatar")
                .has_css_class(crate::theme::UP_ALL_AVATAR),
            "UP slot avatar must not carry UP_ALL_AVATAR"
        );
        let (_, nat_w, _, _) = button(0).measure(gtk4::Orientation::Horizontal, -1);
        assert_eq!(nat_w, 56, "slot button width stays locked at 56px");
        let dot = strip.imp().slots.borrow()[0].dot.clone();
        let (_, dot_w, _, _) = dot.measure(gtk4::Orientation::Horizontal, -1);
        let (_, dot_h, _, _) = dot.measure(gtk4::Orientation::Vertical, -1);
        assert_eq!(
            (
                dot_w - dot.margin_start() - dot.margin_end(),
                dot_h - dot.margin_top() - dot.margin_bottom(),
            ),
            (10, 10),
            "update dot box is 10x10 excluding its 45-degree offset margins"
        );
        button(0).emit_clicked();
        assert!(button(0).is_active() && !all.is_active());
        button(0).emit_clicked();
        assert!(all.is_active() && !button(0).is_active(), "re-click → 全部");
        button(1).emit_clicked();
        all.emit_clicked();
        all.emit_clicked();
        assert_eq!(*hits.borrow(), vec![Some(1), None, Some(2), None]);

        assert!(strip.imp().slots.borrow()[0].dot.is_visible());
        assert!(button(0).has_css_class(crate::theme::UP_SLOT));
        strip.clear_dot(1);
        assert!(!strip.imp().slots.borrow()[0].dot.is_visible());

        // Reload without the selected UP: nothing highlighted, no signal.
        strip.select(Some(2));
        strip.set_items(&[up(1, false)], Some(2), &cache);
        assert!(!all.is_active() && !button(0).is_active());
        all.emit_clicked();
        assert_eq!(hits.borrow().last(), Some(&None));
        assert_eq!(hits.borrow().len(), 5);

        // Exercise both native edge fades while overflowing, in each palette
        // and colour scheme. Only observe after-paint; never drive the clock.
        let items: Vec<_> = (1..=24).map(|mid| up(mid, false)).collect();
        strip.set_items(&items, None, &cache);
        strip.set_columns(1);
        let win = adw::Window::builder()
            .decorated(false)
            .default_width(800)
            .default_height(180)
            .content(&strip)
            .build();
        win.present();
        let pump = |ms| {
            let ctx = glib::MainContext::default();
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_millis(ms) {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let paints = Rc::new(std::cell::Cell::new(0));
        let clock = win.frame_clock().expect("frame clock");
        let after_paint = {
            let paints = Rc::clone(&paints);
            clock.connect_after_paint(move |_| paints.set(paints.get() + 1))
        };
        let manager = adw::StyleManager::default();
        let saved_scheme = manager.color_scheme();
        let saved_appearance = crate::theme::current_appearance();
        use crate::appearance::{PaletteMode, UiStyle};
        for (style, palette) in [
            (UiStyle::Bilinux, PaletteMode::Design),
            (UiStyle::Bilinux, PaletteMode::System),
            (UiStyle::System, PaletteMode::System),
        ] {
            for scheme in [adw::ColorScheme::ForceLight, adw::ColorScheme::ForceDark] {
                manager.set_color_scheme(scheme);
                crate::theme::apply_appearance(style, palette);
                pump(250);
                let adj = strip.imp().scrolled.get().unwrap().hadjustment();
                assert!(adj.upper() > adj.page_size(), "strip must overflow");
                adj.set_value((adj.upper() - adj.page_size()) / 2.0);
                // GTK's native overlay scrollbar waits before fading out.
                // Let that finite animation finish before the idle sample.
                pump(4000);
                assert!(adj.value() > 0.0 && adj.value() < adj.upper() - adj.page_size());
                paints.set(0);
                pump(1200);
                assert_eq!(
                    paints.get(),
                    0,
                    "idle edge fades must not paint: {style:?}/{palette:?}/{scheme:?}"
                );
            }
        }
        // Verify the 「全部」 slot's inner `avatar` gizmo actually receives
        // flat styling (no `LinearGradientNode` from libadwaita's `.colorN`).
        let all_avatar = find_avatar(all.upcast_ref()).expect("all avatar");
        let gizmo = all_avatar.first_child().expect("adw::Avatar inner gizmo");
        assert_eq!(gizmo.css_name(), "avatar");
        let snap = gtk4::Snapshot::new();
        all_avatar.snapshot_child(&gizmo, &snap);
        fn has_linear_gradient(node: &gtk4::gsk::RenderNode) -> bool {
            use gtk4::gsk::{
                ContainerNode, LinearGradientNode, RenderNodeType, RepeatingLinearGradientNode,
            };
            if node.is::<LinearGradientNode>() || node.is::<RepeatingLinearGradientNode>() {
                return true;
            }
            if let Some(container) = node.downcast_ref::<ContainerNode>() {
                return (0..container.n_children())
                    .any(|i| has_linear_gradient(&container.child(i)));
            }
            match node.node_type() {
                RenderNodeType::TransformNode => node
                    .downcast_ref::<gtk4::gsk::TransformNode>()
                    .is_some_and(|n| has_linear_gradient(&n.child())),
                RenderNodeType::ClipNode => node
                    .downcast_ref::<gtk4::gsk::ClipNode>()
                    .is_some_and(|n| has_linear_gradient(&n.child())),
                RenderNodeType::RoundedClipNode => node
                    .downcast_ref::<gtk4::gsk::RoundedClipNode>()
                    .is_some_and(|n| has_linear_gradient(&n.child())),
                RenderNodeType::OpacityNode => node
                    .downcast_ref::<gtk4::gsk::OpacityNode>()
                    .is_some_and(|n| has_linear_gradient(&n.child())),
                _ => false,
            }
        }
        let all_node = snap.to_node().expect("all avatar render node");
        assert!(
            !has_linear_gradient(&all_node),
            "「全部」 avatar must render flat (no libadwaita LinearGradientNode)"
        );
        // Positive control: a regular imageless UP avatar still renders its
        // libadwaita gradient so we know the render-node check is non-vacuous.
        let up_avatar = find_avatar(button(0).upcast_ref()).expect("up avatar");
        let up_gizmo = up_avatar.first_child().expect("up avatar gizmo");
        let up_snap = gtk4::Snapshot::new();
        up_avatar.snapshot_child(&up_gizmo, &up_snap);
        let up_node = up_snap.to_node().expect("up avatar render node");
        assert!(
            has_linear_gradient(&up_node),
            "regular imageless UP avatar should still render a gradient (positive control)"
        );
        clock.disconnect(after_paint);
        win.close();
        manager.set_color_scheme(saved_scheme);
        crate::theme::apply_appearance(saved_appearance.0, saved_appearance.1);
    }
}
