//! OSD bottom-bar volume button with click-to-open vertical slider popover,
//! scroll-wheel ±5% stepping, and middle-click mute toggle.

use std::rc::Rc;

use gtk4::{gdk, glib, prelude::*};

use crate::osd;
use crate::osd_more::{gate_menu_button, icon_button};

pub struct VolumeMenu {
    pub button: gtk4::MenuButton,
    icon: gtk4::Image,
    label: gtk4::Label,
    popover: gtk4::Popover,
    pop_label: gtk4::Label,
    scale: gtk4::Scale,
    mute_btn: gtk4::Button,
    on_set_volume: Rc<dyn Fn(f64)>,
    on_step: Rc<dyn Fn(f64)>,
    on_toggle_mute: Rc<dyn Fn()>,
}

impl VolumeMenu {
    pub fn new(
        on_set_volume: Rc<dyn Fn(f64)>,
        on_step: Rc<dyn Fn(f64)>,
        on_toggle_mute: Rc<dyn Fn()>,
        on_hold: impl Fn(bool) + 'static,
    ) -> Rc<Self> {
        let label = gtk4::Label::builder()
            .label("100%")
            .css_classes(["bilinux-osd-time"])
            .build();
        let icon = gtk4::Image::from_icon_name(crate::icons::VOLUME_UP);
        let btn_content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::Center)
            .build();
        btn_content.append(&icon);
        btn_content.append(&label);

        let pop_label = gtk4::Label::builder()
            .label("100%")
            .xalign(0.5)
            .width_chars(4)
            .max_width_chars(4)
            .css_classes(["bilinux-osd-time"])
            .build();
        let scale = gtk4::Scale::with_range(gtk4::Orientation::Vertical, 0.0, 100.0, 1.0);
        scale.set_inverted(true);
        scale.set_draw_value(false);
        scale.set_can_focus(false);
        scale.set_focusable(false);
        scale.set_height_request(112);
        scale.set_halign(gtk4::Align::Center);
        scale.add_css_class("bilinux-osd-volume-scale");
        scale.set_value(100.0);

        let mute_btn = icon_button(crate::icons::VOLUME_UP, "静音（m）");
        mute_btn.set_halign(gtk4::Align::Center);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .halign(gtk4::Align::Center)
            .build();
        content.append(&pop_label);
        content.append(&scale);
        content.append(&mute_btn);

        let host = crate::controls::popover_focus_host(&content);
        let popover = gtk4::Popover::builder()
            .child(&host)
            .focusable(false)
            .has_arrow(false)
            .autohide(true)
            .css_classes(["bilinux-osd-popover", "bilinux-osd-volume-popover"])
            .build();
        popover.set_offset(0, -6);
        popover.connect_unmap(crate::controls::release_popover_focus);

        // Keep can-focus enabled on MenuButton because the popover focus host
        // is a descendant; `gate_menu_button` keeps the toggle non-focusable.
        let button = gtk4::MenuButton::builder()
            .child(&btn_content)
            .height_request(32)
            .width_request(76)
            .direction(gtk4::ArrowType::Up)
            .has_frame(false)
            .focusable(false)
            .tooltip_text("音量 100%（点击调节，滚轮 ±5%，中键 / m 静音）")
            .popover(&popover)
            .css_classes(["bilinux-osd-volume"])
            .build();
        gate_menu_button(&button);

        let this = Rc::new(Self {
            button: button.clone(),
            icon,
            label,
            popover: popover.clone(),
            pop_label,
            scale: scale.clone(),
            mute_btn: mute_btn.clone(),
            on_set_volume,
            on_step,
            on_toggle_mute,
        });

        let weak = Rc::downgrade(&this);
        let mid_click = gtk4::GestureClick::new();
        mid_click.set_button(gdk::BUTTON_MIDDLE);
        mid_click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        mid_click.connect_pressed(move |gesture, n_press, _, _| {
            if n_press != 1 {
                return;
            }
            if let Some(this) = weak.upgrade() {
                (this.on_toggle_mute)();
                gesture.set_state(gtk4::EventSequenceState::Claimed);
            }
        });
        button.add_controller(mid_click);

        let weak = Rc::downgrade(&this);
        let btn_scroll = gtk4::EventControllerScroll::new(
            gtk4::EventControllerScrollFlags::VERTICAL | gtk4::EventControllerScrollFlags::DISCRETE,
        );
        btn_scroll.connect_scroll(move |_, _, dy| {
            let Some(delta) = osd::volume_wheel_delta(dy) else {
                return glib::Propagation::Proceed;
            };
            if let Some(this) = weak.upgrade() {
                (this.on_step)(delta);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        button.add_controller(btn_scroll);

        let weak = Rc::downgrade(&this);
        let pop_scroll = gtk4::EventControllerScroll::new(
            gtk4::EventControllerScrollFlags::VERTICAL | gtk4::EventControllerScrollFlags::DISCRETE,
        );
        pop_scroll.set_propagation_phase(gtk4::PropagationPhase::Capture);
        pop_scroll.connect_scroll(move |_, _, dy| {
            let Some(delta) = osd::volume_wheel_delta(dy) else {
                return glib::Propagation::Proceed;
            };
            if let Some(this) = weak.upgrade() {
                (this.on_step)(delta);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        content.add_controller(pop_scroll);

        let weak = Rc::downgrade(&this);
        scale.connect_change_value(move |_, _, value| {
            if value.is_finite()
                && let Some(this) = weak.upgrade()
            {
                let clamped = value.clamp(0.0, 100.0).round();
                (this.on_set_volume)(clamped);
            }
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(&this);
        mute_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                (this.on_toggle_mute)();
            }
        });

        let on_hold: Rc<dyn Fn(bool)> = Rc::new(on_hold);
        {
            let weak = Rc::downgrade(&this);
            let hold = Rc::clone(&on_hold);
            popover.connect_show(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.button.add_css_class("bilinux-osd-open");
                    hold(true);
                }
            });
        }
        let weak = Rc::downgrade(&this);
        popover.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.button.remove_css_class("bilinux-osd-open");
                on_hold(false);
            }
        });

        this
    }

    pub fn sync(&self, vol_i: i64, muted: bool) {
        let clamped = vol_i.clamp(0, 100);
        let effective = if muted { 0 } else { clamped };
        let bar_text = if muted {
            "静音".to_owned()
        } else {
            format!("{clamped}%")
        };
        if self.label.label().as_str() != bar_text {
            self.label.set_label(&bar_text);
        }
        let icon = if muted || clamped == 0 {
            crate::icons::VOLUME_OFF
        } else {
            crate::icons::VOLUME_UP
        };
        if self.icon.icon_name().as_deref() != Some(icon) {
            self.icon.set_icon_name(Some(icon));
        }
        if self.mute_btn.icon_name().as_deref() != Some(icon) {
            self.mute_btn.set_icon_name(icon);
        }
        let bar_tip = if muted {
            "已静音（点击调节，滚轮 ±5%，中键 / m 取消静音）".to_owned()
        } else {
            format!("音量 {clamped}%（点击调节，滚轮 ±5%，中键 / m 静音）")
        };
        if self.button.tooltip_text().as_deref() != Some(bar_tip.as_str()) {
            self.button.set_tooltip_text(Some(&bar_tip));
        }
        let pop_text = format!("{effective}%");
        if self.pop_label.label().as_str() != pop_text {
            self.pop_label.set_label(&pop_text);
        }
        if muted {
            if !self.pop_label.has_css_class("bilinux-osd-dim") {
                self.pop_label.add_css_class("bilinux-osd-dim");
            }
        } else if self.pop_label.has_css_class("bilinux-osd-dim") {
            self.pop_label.remove_css_class("bilinux-osd-dim");
        }
        if (self.scale.value() - effective as f64).abs() > f64::EPSILON {
            self.scale.set_value(effective as f64);
        }
        let mute_tip = if muted {
            "取消静音（m）"
        } else {
            "静音（m）"
        };
        if self.mute_btn.tooltip_text().as_deref() != Some(mute_tip) {
            self.mute_btn.set_tooltip_text(Some(mute_tip));
        }
    }

    pub fn set_layout(&self, narrow: bool, fullscreen: bool) {
        if self.label.get_visible() == narrow {
            self.label.set_visible(!narrow);
        }
        let width = match (narrow, fullscreen) {
            (true, true) => 42,
            (true, false) => 32,
            (false, true) => 92,
            (false, false) => 76,
        };
        if self.button.width_request() != width {
            self.button.set_width_request(width);
        }
    }

    pub fn is_open(&self) -> bool {
        self.popover.is_visible()
    }

    pub fn popdown(&self) {
        self.popover.popdown();
    }

    pub fn teardown(&self) {
        self.popdown();
        self.button.set_popover(None::<&gtk4::Popover>);
        self.popover.set_child(None::<&gtk4::Widget>);
    }

    #[cfg(test)]
    pub(crate) fn test_label_visible(&self) -> bool {
        self.label.get_visible()
    }

    #[cfg(test)]
    pub(crate) fn test_pop_label(&self) -> String {
        self.pop_label.label().to_string()
    }

    #[cfg(test)]
    pub(crate) fn test_scale_inverted(&self) -> bool {
        self.scale.is_inverted()
    }

    #[cfg(test)]
    pub(crate) fn test_scale_value(&self) -> f64 {
        self.scale.value()
    }

    #[cfg(test)]
    pub(crate) fn test_mute_btn(&self) -> &gtk4::Button {
        &self.mute_btn
    }

    #[cfg(test)]
    pub(crate) fn test_emit_scale_change(&self, value: f64) {
        self.scale
            .emit_by_name::<bool>("change-value", &[&gtk4::ScrollType::Jump, &value]);
    }
}
