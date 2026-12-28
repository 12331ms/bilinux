//! Shared card shadow and motion: the hover lift / press scale state machine
//! (`CardMotion`) and the shadow + transform drawing (`snapshot_card`) used
//! by hover-animated cards.
//!
//! A card is a `gtk::Widget` with a `BinLayout` and a single child
//! `surface` (the visible card, inset by its margin); the outer widget draws
//! the shadow in that margin and applies the transform. Motion is one-shot
//! libadwaita animations whose callbacks only write a progress value and
//! `queue_draw` the card.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{graphene, gsk};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::theme::{self, ShadowLayer};

/// Card surface corner radius (`.bilinux-feed-card` CSS); the shadow
/// outline uses the same radius.
pub const CARD_RADIUS: f32 = 14.0;
/// Outset padding of the hover / press backdrop behind frameless media cards.
pub const MEDIA_HOVER_PAD: f32 = 6.0;
/// Corner radius of the hover backdrop, concentric with the 10px cover radius.
pub const MEDIA_HOVER_RADIUS: f32 = 16.0;

/// Soft foreground-tinted hover overlay opacity for shadowless flat cards.
/// Strictly `0.0` at rest so idle cards show no overlay tint.
pub fn flat_hover_alpha(dark: bool, hover: f64) -> f32 {
    let h = hover.clamp(0.0, 1.0) as f32;
    let base = if dark { 0.04 } else { 0.03 };
    (base * h).clamp(0.0, 1.0)
}

/// Soft foreground-tinted backdrop opacity for frameless media cards.
/// Strictly `0.0` at rest so idle cards stay completely frameless.
pub fn media_backdrop_alpha(dark: bool, hover: f64, press: f64) -> f32 {
    let h = hover.clamp(0.0, 1.0) as f32;
    let p = press.clamp(0.0, 1.0) as f32;
    let hover_base = if dark { 0.08 } else { 0.06 };
    (hover_base * h + 0.05 * p).clamp(0.0, 1.0)
}

const HOVER_IN_MS: u32 = 180;
const HOVER_OUT_MS: u32 = 240;
const PRESS_MS: u32 = 90;
const SPRING_DAMPING_RATIO: f64 = 0.7;
const SPRING_MASS: f64 = 1.0;
const SPRING_STIFFNESS: f64 = 400.0;

/// Vertical offset of the card: up 3px at full hover, 1px when pressed.
pub fn card_lift(hover: f64, press: f64) -> f64 {
    -3.0 * hover * (1.0 - press) - press
}

/// Card scale about its centre: 0.97 at full press.
pub fn card_scale(press: f64) -> f64 {
    1.0 - 0.03 * press
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_layer(a: &ShadowLayer, b: &ShadowLayer, t: f32) -> ShadowLayer {
    ShadowLayer {
        inset: a.inset,
        dx: lerp(a.dx, b.dx, t),
        dy: lerp(a.dy, b.dy, t),
        blur: lerp(a.blur, b.blur, t).max(0.0),
        spread: lerp(a.spread, b.spread, t),
        rgb: a.rgb,
        alpha: lerp(a.alpha, b.alpha, t).clamp(0.0, 1.0),
    }
}

/// Shadow layers for a hover / press state: rest ↔ hover by `hover`, then
/// that ↔ pressed by `press`. Both factors are clamped to `[0, 1]` (the
/// release spring overshoots slightly below 0).
pub fn mix_shadows(set: &theme::CardShadows, hover: f64, press: f64) -> Vec<ShadowLayer> {
    let h = hover.clamp(0.0, 1.0) as f32;
    let p = press.clamp(0.0, 1.0) as f32;
    set.rest
        .iter()
        .zip(set.hover)
        .zip(set.pressed)
        .map(|((rest, hov), pressed)| lerp_layer(&lerp_layer(rest, hov, h), pressed, p))
        .collect()
}

/// Velocity (value / s) of an `EaseOutQuad` press animation from `from`
/// towards 1 that currently reads `value`, over `duration_s`; handed to the
/// release spring so a release mid-press keeps its momentum.
pub fn press_velocity(from: f64, value: f64, duration_s: f64) -> f64 {
    // value = from + (1 - from)(1 - (1 - t)²) ⇒ dv/dt = 2·√((1-v)(1-from)) / d
    let span = (1.0 - from).max(0.0);
    let left = (1.0 - value).max(0.0);
    if span <= 0.0 || duration_s <= 0.0 {
        return 0.0;
    }
    2.0 * (left * span).sqrt() / duration_s
}

fn rgba(l: &ShadowLayer) -> gdk::RGBA {
    gdk::RGBA::new(l.rgb[0], l.rgb[1], l.rgb[2], l.alpha)
}

/// Draw a card: shadow around `surface` (in `widget`'s coordinates), then
/// the surface, then inset highlights, all under the hover lift / press
/// scale about `widget`'s centre. `hover = press = 0` draws a static card
/// (rest shadow, no transform). Call from the card's `snapshot` vfunc.
pub fn snapshot_card(
    widget: &impl IsA<gtk4::Widget>,
    surface: &impl IsA<gtk4::Widget>,
    snapshot: &gtk4::Snapshot,
    hover: f64,
    press: f64,
) {
    let widget = widget.as_ref();
    let surface = surface.as_ref();
    let lift = card_lift(hover, press) as f32;
    let scale = card_scale(press) as f32;
    let moved = lift != 0.0 || scale != 1.0;
    if moved {
        let cx = widget.width() as f32 / 2.0;
        let cy = widget.height() as f32 / 2.0;
        snapshot.save();
        snapshot.translate(&graphene::Point::new(cx, cy + lift));
        snapshot.scale(scale, scale);
        snapshot.translate(&graphene::Point::new(-cx, -cy));
    }
    let outline = surface
        .compute_bounds(widget)
        .filter(|b| b.width() > 0.0 && b.height() > 0.0)
        .map(|b| gsk::RoundedRect::from_rect(b, CARD_RADIUS));
    let layers = outline.as_ref().map(|_| {
        let dark = adw::StyleManager::default().is_dark();
        mix_shadows(theme::card_shadows(dark), hover, press)
    });
    // Listed top layer first (CSS order): draw bottom-up.
    if let (Some(outline), Some(layers)) = (&outline, &layers) {
        for l in layers.iter().rev().filter(|l| !l.inset) {
            snapshot.append_outset_shadow(outline, &rgba(l), l.dx, l.dy, l.spread, l.blur);
        }
    }
    widget.snapshot_child(surface, snapshot);
    // Inset highlights sit over the surface background; card content
    // starts inside the padding, so the 1px top line never covers it.
    if let (Some(outline), Some(layers)) = (&outline, &layers) {
        for l in layers.iter().rev().filter(|l| l.inset) {
            snapshot.append_inset_shadow(outline, &rgba(l), l.dx, l.dy, l.spread, l.blur);
        }
    }
    if moved {
        snapshot.restore();
    }
}

/// Draw a frameless media card: same hover lift / press scale transform
/// about `widget`'s centre as [`snapshot_card`]. At rest it draws only the
/// child (frameless, zero shadow); while hovered or pressed it paints a
/// soft outset rounded backdrop (`MEDIA_HOVER_PAD` / `MEDIA_HOVER_RADIUS`)
/// with a gentle hover shadow following the active scheme and palette.
pub fn snapshot_media_card(
    widget: &impl IsA<gtk4::Widget>,
    surface: &impl IsA<gtk4::Widget>,
    snapshot: &gtk4::Snapshot,
    hover: f64,
    press: f64,
) {
    let widget = widget.as_ref();
    let surface = surface.as_ref();
    let h = hover.clamp(0.0, 1.0) as f32;
    let p = press.clamp(0.0, 1.0) as f32;
    let lift = card_lift(hover, press) as f32;
    let scale = card_scale(press) as f32;
    let moved = lift != 0.0 || scale != 1.0;
    if moved {
        let cx = widget.width() as f32 / 2.0;
        let cy = widget.height() as f32 / 2.0;
        snapshot.save();
        snapshot.translate(&graphene::Point::new(cx, cy + lift));
        snapshot.scale(scale, scale);
        snapshot.translate(&graphene::Point::new(-cx, -cy));
    }
    if (h > 0.0 || p > 0.0)
        && let Some(b) = surface
            .compute_bounds(widget)
            .filter(|b| b.width() > 0.0 && b.height() > 0.0)
    {
        let rect = graphene::Rect::new(
            b.x() - MEDIA_HOVER_PAD,
            b.y() - MEDIA_HOVER_PAD,
            b.width() + 2.0 * MEDIA_HOVER_PAD,
            b.height() + 2.0 * MEDIA_HOVER_PAD,
        );
        let outline = gsk::RoundedRect::from_rect(rect, MEDIA_HOVER_RADIUS);
        let dark = adw::StyleManager::default().is_dark();
        let shadow_alpha = (if dark { 0.16 } else { 0.07 }) * h * (1.0 - 0.4 * p);
        if shadow_alpha > 0.0 {
            let shadow_color = if dark {
                gdk::RGBA::new(0.0, 0.0, 0.0, shadow_alpha)
            } else {
                gdk::RGBA::new(0.0, 0.0, 6.0 / 255.0, shadow_alpha)
            };
            snapshot.append_outset_shadow(&outline, &shadow_color, 0.0, 4.0 * h, 0.0, 12.0 * h);
        }
        let fg = surface.color();
        let fill = gdk::RGBA::new(
            fg.red(),
            fg.green(),
            fg.blue(),
            media_backdrop_alpha(dark, hover, press),
        );
        snapshot.push_rounded_clip(&outline);
        snapshot.append_color(&fill, &rect);
        snapshot.pop();
    }
    widget.snapshot_child(surface, snapshot);
    if moved {
        snapshot.restore();
    }
}

/// Draw a shadowless flat card (no drop shadow, no hover lift, no press scale).
/// At rest it renders only `surface`; while hovered it overlays a subtle
/// foreground-tinted highlight inside the rounded `CARD_RADIUS` outline.
pub fn snapshot_flat_card(
    widget: &impl IsA<gtk4::Widget>,
    surface: &impl IsA<gtk4::Widget>,
    snapshot: &gtk4::Snapshot,
    hover: f64,
) {
    let widget = widget.as_ref();
    let surface = surface.as_ref();
    widget.snapshot_child(surface, snapshot);
    let h = hover.clamp(0.0, 1.0);
    if h > 0.0
        && let Some(b) = surface
            .compute_bounds(widget)
            .filter(|b| b.width() > 0.0 && b.height() > 0.0)
    {
        let dark = adw::StyleManager::default().is_dark();
        let alpha = flat_hover_alpha(dark, h);
        if alpha > 0.0 {
            let fg = surface.color();
            let tint = gdk::RGBA::new(fg.red(), fg.green(), fg.blue(), alpha);
            let outline = gsk::RoundedRect::from_rect(b, CARD_RADIUS);
            snapshot.push_rounded_clip(&outline);
            snapshot.append_color(&tint, &b);
            snapshot.pop();
        }
    }
}

/// Per-card reaction to the hover value.
type HoverHook = Box<dyn Fn(f64)>;

/// Hover / press progress of one card and the animations driving it. Held
/// as `Rc` in the card's imp; controllers and animation targets keep only
/// weak references to it and to the card widget.
#[derive(Default)]
pub struct CardMotion {
    /// The card being animated (set by `install`).
    widget: glib::WeakRef<gtk4::Widget>,
    /// Extra per-card reaction to the hover value (e.g. cover zoom).
    on_hover: RefCell<Option<HoverHook>>,
    /// Hover progress in `[0, 1]`.
    hover: Cell<f64>,
    /// Press progress (`[0, 1]`, the release spring may overshoot).
    press: Cell<f64>,
    /// A press is in progress (pressed seen, no release / cancel yet).
    pressing: Cell<bool>,
    /// `press` value the current press animation started from.
    press_from: Cell<f64>,
    hover_anim: RefCell<Option<adw::TimedAnimation>>,
    press_anim: RefCell<Option<adw::TimedAnimation>>,
    release_anim: RefCell<Option<adw::SpringAnimation>>,
}

impl CardMotion {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    pub fn hover(&self) -> f64 {
        self.hover.get()
    }

    pub fn press(&self) -> f64 {
        self.press.get()
    }

    #[cfg(test)]
    pub fn pressing(&self) -> bool {
        self.pressing.get()
    }

    /// Whether any of the animations is currently playing.
    #[cfg(test)]
    pub fn is_animating(&self) -> bool {
        let playing = |s: Option<adw::AnimationState>| s == Some(adw::AnimationState::Playing);
        playing(self.hover_anim.borrow().as_ref().map(|a| a.state()))
            || playing(self.press_anim.borrow().as_ref().map(|a| a.state()))
            || playing(self.release_anim.borrow().as_ref().map(|a| a.state()))
    }

    /// Hover (motion enter / leave) and press (non-claiming click)
    /// controllers on `widget`; `on_hover` sees every hover value. Call
    /// once, from the card's `constructed`.
    pub fn install(
        self: &Rc<Self>,
        widget: &impl IsA<gtk4::Widget>,
        on_hover: impl Fn(f64) + 'static,
    ) {
        let widget = widget.as_ref();
        self.install_motion(widget, on_hover);
        self.install_press(widget);
    }

    /// Hover only (motion enter / leave): no click gesture, so `press`
    /// stays 0 and the card never scales. For tall cards whose children
    /// claim their own clicks (dynamics cards). Call once, from the
    /// card's `constructed`.
    pub fn install_hover(
        self: &Rc<Self>,
        widget: &impl IsA<gtk4::Widget>,
        on_hover: impl Fn(f64) + 'static,
    ) {
        self.install_motion(widget.as_ref(), on_hover);
    }

    fn install_motion(self: &Rc<Self>, widget: &gtk4::Widget, on_hover: impl Fn(f64) + 'static) {
        self.widget.set(Some(widget));
        *self.on_hover.borrow_mut() = Some(Box::new(on_hover));

        let motion = gtk4::EventControllerMotion::new();
        {
            let weak = Rc::downgrade(self);
            motion.connect_enter(move |_, _, _| {
                if let Some(m) = weak.upgrade() {
                    m.animate_hover(true);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            motion.connect_leave(move |_| {
                if let Some(m) = weak.upgrade() {
                    m.animate_hover(false);
                }
            });
        }
        widget.add_controller(motion);
    }

    fn install_press(self: &Rc<Self>, widget: &gtk4::Widget) {
        // Never claims: the sequence stays available to the list item's
        // gesture (single-click activate on release). A claim elsewhere
        // (owner line, list item) cancels this one -> spring back.
        let click = gtk4::GestureClick::new();
        {
            let weak = Rc::downgrade(self);
            click.connect_pressed(move |_, _, _, _| {
                if let Some(m) = weak.upgrade() {
                    m.animate_press();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            click.connect_released(move |_, _, _, _| {
                if let Some(m) = weak.upgrade() {
                    m.animate_release();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            click.connect_stopped(move |_| {
                if let Some(m) = weak.upgrade() {
                    m.animate_release();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            click.connect_cancel(move |_, _| {
                if let Some(m) = weak.upgrade() {
                    m.animate_release();
                }
            });
        }
        // Any other end of the sequence (release outside the card).
        // `animate_release` runs once per press, so repeats are no-ops.
        {
            let weak = Rc::downgrade(self);
            click.connect_end(move |_, _| {
                if let Some(m) = weak.upgrade() {
                    m.animate_release();
                }
            });
        }
        widget.add_controller(click);
    }

    /// Animation target writing one progress value; redraw only.
    fn target(self: &Rc<Self>, write: fn(&CardMotion, f64)) -> adw::CallbackAnimationTarget {
        let weak: Weak<Self> = Rc::downgrade(self);
        adw::CallbackAnimationTarget::new(move |value| {
            let Some(m) = weak.upgrade() else {
                return;
            };
            write(&m, value);
            if let Some(widget) = m.widget.upgrade() {
                widget.queue_draw();
            }
        })
    }

    fn set_hover(&self, value: f64) {
        self.hover.set(value);
        if let Some(on_hover) = self.on_hover.borrow().as_ref() {
            on_hover(value);
        }
    }

    fn set_press(&self, value: f64) {
        self.press.set(value);
    }

    pub fn animate_hover(self: &Rc<Self>, entering: bool) {
        let Some(widget) = self.widget.upgrade() else {
            return;
        };
        let anim = self
            .hover_anim
            .borrow_mut()
            .get_or_insert_with(|| {
                adw::TimedAnimation::new(
                    &widget,
                    0.0,
                    1.0,
                    HOVER_IN_MS,
                    self.target(Self::set_hover),
                )
            })
            .clone();
        let (to, ms, easing) = if entering {
            (1.0, HOVER_IN_MS, adw::Easing::EaseOutCubic)
        } else {
            (0.0, HOVER_OUT_MS, adw::Easing::EaseInOutCubic)
        };
        // From the current value, so a reversal mid-way does not jump.
        anim.set_value_from(self.hover.get());
        anim.set_value_to(to);
        anim.set_duration(ms);
        anim.set_easing(easing);
        anim.play();
    }

    pub fn animate_press(self: &Rc<Self>) {
        let Some(widget) = self.widget.upgrade() else {
            return;
        };
        if let Some(spring) = self.release_anim.borrow().as_ref() {
            spring.pause();
        }
        let anim = self
            .press_anim
            .borrow_mut()
            .get_or_insert_with(|| {
                let anim = adw::TimedAnimation::new(
                    &widget,
                    0.0,
                    1.0,
                    PRESS_MS,
                    self.target(Self::set_press),
                );
                anim.set_easing(adw::Easing::EaseOutQuad);
                anim
            })
            .clone();
        self.pressing.set(true);
        let from = self.press.get().min(1.0);
        self.press_from.set(from);
        anim.set_value_from(from);
        anim.play();
    }

    fn animate_release(self: &Rc<Self>) {
        if !self.pressing.replace(false) {
            return;
        }
        let Some(widget) = self.widget.upgrade() else {
            return;
        };
        let press_anim = self.press_anim.borrow().clone();
        let velocity = match press_anim {
            Some(anim) if anim.state() == adw::AnimationState::Playing => {
                anim.pause();
                press_velocity(
                    self.press_from.get(),
                    self.press.get(),
                    f64::from(PRESS_MS) / 1000.0,
                )
            }
            _ => 0.0,
        };
        let spring = self
            .release_anim
            .borrow_mut()
            .get_or_insert_with(|| {
                adw::SpringAnimation::new(
                    &widget,
                    1.0,
                    0.0,
                    adw::SpringParams::new(SPRING_DAMPING_RATIO, SPRING_MASS, SPRING_STIFFNESS),
                    self.target(Self::set_press),
                )
            })
            .clone();
        spring.set_value_from(self.press.get());
        spring.set_value_to(0.0);
        spring.set_initial_velocity(velocity);
        spring.play();
    }

    /// Stop every animation (no further callbacks) and return hover /
    /// press to rest. `on_hover` is not called: the card resets its own
    /// extras (cover / avatar zoom) alongside.
    pub fn stop(&self) {
        if let Some(anim) = self.hover_anim.borrow_mut().take() {
            anim.pause();
        }
        if let Some(anim) = self.press_anim.borrow_mut().take() {
            anim.pause();
        }
        if let Some(anim) = self.release_anim.borrow_mut().take() {
            anim.pause();
        }
        self.pressing.set(false);
        self.hover.set(0.0);
        self.press.set(0.0);
        if let Some(widget) = self.widget.upgrade() {
            widget.queue_draw();
        }
    }

    /// Force progress values (tests only: simulate a mid-animation state).
    #[cfg(test)]
    pub fn set_progress(&self, hover: f64, press: f64) {
        self.hover.set(hover);
        self.press.set(press);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn lift_and_scale_follow_hover_and_press() {
        assert!(close(card_lift(0.0, 0.0), 0.0));
        assert!(close(card_lift(1.0, 0.0), -3.0));
        assert!(close(card_lift(0.5, 0.0), -1.5));
        // Pressed: 1px up whatever the hover state.
        assert!(close(card_lift(1.0, 1.0), -1.0));
        assert!(close(card_lift(0.0, 1.0), -1.0));
        assert!(close(card_lift(1.0, 0.5), -2.0));
        assert!(close(card_scale(0.0), 1.0));
        assert!(close(card_scale(1.0), 0.97));
        assert!(close(card_scale(0.5), 0.985));
    }

    fn assert_layers(got: &[ShadowLayer], want: &[ShadowLayer]) {
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            assert_eq!(g.inset, w.inset);
            assert_eq!(g.rgb, w.rgb);
            for (a, b) in [
                (g.dx, w.dx),
                (g.dy, w.dy),
                (g.blur, w.blur),
                (g.spread, w.spread),
                (g.alpha, w.alpha),
            ] {
                assert!((a - b).abs() < 1e-6, "{g:?} != {w:?}");
            }
        }
    }

    #[test]
    fn shadows_interpolate_rest_hover_pressed() {
        for set in [&theme::CARD_SHADOWS_DARK, &theme::CARD_SHADOWS_LIGHT] {
            assert_layers(&mix_shadows(set, 0.0, 0.0), set.rest);
            assert_layers(&mix_shadows(set, 1.0, 0.0), set.hover);
            assert_layers(&mix_shadows(set, 0.0, 1.0), set.pressed);
            assert_layers(&mix_shadows(set, 1.0, 1.0), set.pressed);
            // Spring overshoot below 0 is clamped.
            assert_layers(&mix_shadows(set, 0.0, -0.05), set.rest);
            let mid = mix_shadows(set, 0.5, 0.0);
            for ((m, r), h) in mid.iter().zip(set.rest).zip(set.hover) {
                assert!((m.alpha - (r.alpha + h.alpha) / 2.0).abs() < 1e-6);
                assert!((m.blur - (r.blur + h.blur) / 2.0).abs() < 1e-6);
                assert!((m.dy - (r.dy + h.dy) / 2.0).abs() < 1e-6);
                assert_eq!(m.inset, r.inset);
            }
            // Half-hovered, half-pressed: halfway from the hover mix to pressed.
            let both = mix_shadows(set, 0.5, 0.5);
            for ((b, m), p) in both.iter().zip(&mid).zip(set.pressed) {
                assert!((b.alpha - (m.alpha + p.alpha) / 2.0).abs() < 1e-6);
                assert!((b.blur - (m.blur + p.blur) / 2.0).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn press_velocity_matches_ease_out_quad() {
        // From 0: starts at 2/d, zero at the end.
        assert!(close(press_velocity(0.0, 0.0, 0.09), 2.0 / 0.09));
        assert!(close(press_velocity(0.0, 1.0, 0.09), 0.0));
        // Halfway in time (t = .5): v = .75, dv/dt = 2·.5/d.
        assert!(close(press_velocity(0.0, 0.75, 0.09), 1.0 / 0.09));
        assert!(close(press_velocity(1.0, 1.0, 0.09), 0.0));
    }

    #[test]
    fn media_backdrop_alpha_tracks_hover_press_and_rest() {
        assert_eq!(media_backdrop_alpha(true, 0.0, 0.0), 0.0);
        assert_eq!(media_backdrop_alpha(false, 0.0, 0.0), 0.0);
        assert!((media_backdrop_alpha(true, 1.0, 0.0) - 0.08).abs() < 1e-6);
        assert!((media_backdrop_alpha(false, 1.0, 0.0) - 0.06).abs() < 1e-6);
        assert!((media_backdrop_alpha(true, 1.0, 1.0) - 0.13).abs() < 1e-6);
        assert!((media_backdrop_alpha(false, 1.0, 1.0) - 0.11).abs() < 1e-6);
        // Overshoot below 0 clamps cleanly to 0.
        assert_eq!(media_backdrop_alpha(true, -0.2, -0.2), 0.0);
    }

    #[test]
    fn flat_hover_alpha_tracks_rest_and_hover() {
        assert_eq!(flat_hover_alpha(true, 0.0), 0.0);
        assert_eq!(flat_hover_alpha(false, 0.0), 0.0);
        assert!((flat_hover_alpha(true, 1.0) - 0.04).abs() < 1e-6);
        assert!((flat_hover_alpha(false, 1.0) - 0.03).abs() < 1e-6);
        assert!((flat_hover_alpha(true, 0.5) - 0.02).abs() < 1e-6);
        assert!((flat_hover_alpha(false, 0.5) - 0.015).abs() < 1e-6);
        assert_eq!(flat_hover_alpha(true, -0.2), 0.0);
        assert!((flat_hover_alpha(true, 1.5) - 0.04).abs() < 1e-6);
    }
}
