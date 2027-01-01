//! Zoomable, pannable image canvas for [`super::image_viewer::ImageViewer`].
//!
//! Renders both regular pictures (contain-fitted at 1×) and tall pictures
//! (`height / width > LONG_RATIO`, fitted to view width and scrolled
//! vertically) in a single custom widget without a `GtkScrolledWindow`, so
//! there are no hidden scrollbar or kinetic-scroll timers running at rest.

use std::cell::{Cell, RefCell};

use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{graphene, gsk};

use crate::gif_decode::DecodedImage;
use crate::widgets::gif_player::GifPlayer;
use crate::widgets::image_fade::ImageFade;

/// Height / width above which a picture is treated as a long picture
/// (fitted to view width and scrolled vertically at 1×).
pub(crate) const LONG_RATIO: f64 = 2.5;
pub(crate) const MIN_ZOOM: f64 = 1.0;
pub(crate) const MAX_ZOOM: f64 = 8.0;
pub(crate) const DOUBLE_CLICK_ZOOM: f64 = 2.0;
pub(crate) const ZOOM_STEP: f64 = 1.25;

/// Zooming back down close to 1× snaps cleanly to `MIN_ZOOM`.
const SNAP_MIN_EPS: f64 = 0.02;
/// Touchpad smooth-scroll pixels per 2× zoom change.
const SMOOTH_ZOOM_PIXELS: f64 = 160.0;
/// Vertical step (logical pixels) per discrete wheel notch on long pictures.
const LONG_SCROLL_STEP: f64 = 96.0;
/// Pointer movement (logical pixels) before a press becomes a pan drag.
const DRAG_THRESHOLD: f64 = 3.0;
/// Width / margin / minimum thumb height of the static vertical indicator.
const SCROLLBAR_WIDTH: f32 = 4.0;
const SCROLLBAR_MARGIN: f32 = 6.0;
const SCROLLBAR_MIN_THUMB: f64 = 24.0;

pub(crate) fn is_long(w: u32, h: u32) -> bool {
    w > 0 && f64::from(h) / f64::from(w) > LONG_RATIO
}

/// Pure geometry and zoom/pan state (no GTK dependency; unit-tested offline).
#[derive(Debug, Clone)]
pub(crate) struct ZoomState {
    view_w: f64,
    view_h: f64,
    aspect_w: u32,
    aspect_h: u32,
    long: bool,
    has_image: bool,
    zoom: f64,
    x: f64,
    y: f64,
}

impl Default for ZoomState {
    fn default() -> Self {
        Self {
            view_w: 0.0,
            view_h: 0.0,
            aspect_w: 0,
            aspect_h: 0,
            long: false,
            has_image: false,
            zoom: MIN_ZOOM,
            x: 0.0,
            y: 0.0,
        }
    }
}

impl ZoomState {
    pub(crate) fn set_image(&mut self, aspect_w: u32, aspect_h: u32, long: bool) {
        self.aspect_w = aspect_w.max(1);
        self.aspect_h = aspect_h.max(1);
        self.long = long;
        self.has_image = true;
        self.zoom = MIN_ZOOM;
        self.x = 0.0;
        self.y = 0.0;
        self.clamp_offset();
    }

    pub(crate) fn clear(&mut self) {
        self.has_image = false;
        self.aspect_w = 0;
        self.aspect_h = 0;
        self.long = false;
        self.zoom = MIN_ZOOM;
        self.x = 0.0;
        self.y = 0.0;
    }

    pub(crate) fn zoom(&self) -> f64 {
        self.zoom
    }

    pub(crate) fn zoom_percent(&self) -> u32 {
        (self.zoom * 100.0).round() as u32
    }

    pub(crate) fn is_zoomed(&self) -> bool {
        self.zoom > MIN_ZOOM + 1e-4
    }

    pub(crate) fn is_long(&self) -> bool {
        self.long
    }

    pub(crate) fn view_size(&self) -> (f64, f64) {
        (self.view_w, self.view_h)
    }

    #[cfg(test)]
    pub(crate) fn offset(&self) -> (f64, f64) {
        (self.x, self.y)
    }

    /// Logical size of the image at 1.0× zoom inside the current viewport.
    pub(crate) fn base_size(&self) -> Option<(f64, f64)> {
        if !self.has_image || self.view_w <= 0.0 || self.view_h <= 0.0 {
            return None;
        }
        let aw = f64::from(self.aspect_w.max(1));
        let ah = f64::from(self.aspect_h.max(1));
        if self.long {
            Some((self.view_w, self.view_w * ah / aw))
        } else {
            let s = (self.view_w / aw).min(self.view_h / ah);
            Some((aw * s, ah * s))
        }
    }

    /// Logical `(x, y, width, height)` of the drawn image rectangle.
    pub(crate) fn drawn_rect(&self) -> Option<(f64, f64, f64, f64)> {
        let (bw, bh) = self.base_size()?;
        Some((self.x, self.y, bw * self.zoom, bh * self.zoom))
    }

    /// Whether the image currently overflows the viewport on at least one axis.
    pub(crate) fn can_pan(&self) -> bool {
        let Some((_, _, dw, dh)) = self.drawn_rect() else {
            return false;
        };
        dw > self.view_w + 0.5 || dh > self.view_h + 0.5
    }

    pub(crate) fn clamp_offset(&mut self) {
        let Some((bw, bh)) = self.base_size() else {
            self.x = 0.0;
            self.y = 0.0;
            return;
        };
        let dw = bw * self.zoom;
        let dh = bh * self.zoom;
        self.x = clamp_axis(self.x, dw, self.view_w);
        self.y = clamp_axis(self.y, dh, self.view_h);
    }

    /// Zoom to `target_zoom` keeping `(anchor_x, anchor_y)` stationary on
    /// screen when bounds allow. Returns `true` if zoom or offset changed.
    pub(crate) fn zoom_at(&mut self, target_zoom: f64, anchor_x: f64, anchor_y: f64) -> bool {
        if !self.has_image || !target_zoom.is_finite() {
            return false;
        }
        let clamped = target_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let new_zoom =
            if clamped <= MIN_ZOOM || (clamped < self.zoom && clamped <= MIN_ZOOM + SNAP_MIN_EPS) {
                MIN_ZOOM
            } else {
                clamped
            };
        let old_zoom = self.zoom;
        let old_x = self.x;
        let old_y = self.y;

        if let Some((_, _, old_dw, old_dh)) = self.drawn_rect()
            && old_dw > 0.0
            && old_dh > 0.0
        {
            let u = (anchor_x - old_x) / old_dw;
            let v = (anchor_y - old_y) / old_dh;
            self.zoom = new_zoom;
            if let Some((bw, bh)) = self.base_size() {
                let new_dw = bw * new_zoom;
                let new_dh = bh * new_zoom;
                self.x = anchor_x - u * new_dw;
                self.y = anchor_y - v * new_dh;
            }
        } else {
            self.zoom = new_zoom;
        }
        self.clamp_offset();
        (self.zoom - old_zoom).abs() > 1e-6
            || (self.x - old_x).abs() > 1e-3
            || (self.y - old_y).abs() > 1e-3
    }

    pub(crate) fn zoom_by(&mut self, factor: f64, anchor_x: f64, anchor_y: f64) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        self.zoom_at(self.zoom * factor, anchor_x, anchor_y)
    }

    pub(crate) fn zoom_center(&mut self, factor: f64) -> bool {
        let (ax, ay) = (self.view_w / 2.0, self.view_h / 2.0);
        self.zoom_by(factor, ax, ay)
    }

    pub(crate) fn reset_zoom(&mut self) -> bool {
        let (ax, ay) = (self.view_w / 2.0, self.view_h / 2.0);
        self.zoom_at(MIN_ZOOM, ax, ay)
    }

    pub(crate) fn toggle_double_click(&mut self, anchor_x: f64, anchor_y: f64) -> bool {
        let target = if self.is_zoomed() {
            MIN_ZOOM
        } else {
            DOUBLE_CLICK_ZOOM
        };
        self.zoom_at(target, anchor_x, anchor_y)
    }

    pub(crate) fn pan_by(&mut self, dx: f64, dy: f64) -> bool {
        if !self.has_image {
            return false;
        }
        let (old_x, old_y) = (self.x, self.y);
        self.x += dx;
        self.y += dy;
        self.clamp_offset();
        (self.x - old_x).abs() > 1e-3 || (self.y - old_y).abs() > 1e-3
    }

    pub(crate) fn pan_to(&mut self, start_x: f64, start_y: f64, dx: f64, dy: f64) -> bool {
        if !self.has_image {
            return false;
        }
        let (old_x, old_y) = (self.x, self.y);
        self.x = start_x + dx;
        self.y = start_y + dy;
        self.clamp_offset();
        (self.x - old_x).abs() > 1e-3 || (self.y - old_y).abs() > 1e-3
    }

    /// Update viewport size, preserving reading position (for unzoomed long
    /// pictures) or viewport center. Returns `true` when size meaningfully changed.
    pub(crate) fn set_view_size(&mut self, new_w: f64, new_h: f64) -> bool {
        if new_w <= 0.0 || new_h <= 0.0 {
            return false;
        }
        if (new_w - self.view_w).abs() < 0.5 && (new_h - self.view_h).abs() < 0.5 {
            return false;
        }
        let old_w = self.view_w;
        let old_h = self.view_h;
        let old_rect = self.drawn_rect();

        self.view_w = new_w;
        self.view_h = new_h;

        if old_w <= 0.0 || old_h <= 0.0 {
            self.x = 0.0;
            self.y = 0.0;
            self.clamp_offset();
            return true;
        }

        if let Some((ox, oy, odw, odh)) = old_rect
            && let Some((bw, bh)) = self.base_size()
            && odw > 0.0
            && odh > 0.0
        {
            let ndw = bw * self.zoom;
            let ndh = bh * self.zoom;
            if self.long && !self.is_zoomed() {
                let v_top = (-oy / odh).clamp(0.0, 1.0);
                self.y = -v_top * ndh;
            } else {
                let uc = (old_w / 2.0 - ox) / odw;
                let vc = (old_h / 2.0 - oy) / odh;
                self.x = new_w / 2.0 - uc * ndw;
                self.y = new_h / 2.0 - vc * ndh;
            }
        }
        self.clamp_offset();
        true
    }

    /// Static vertical scrollbar thumb `(y, height)` in widget coordinates
    /// when the image overflows vertically.
    pub(crate) fn vscroll_thumb(&self) -> Option<(f64, f64)> {
        let (_, y, _, dh) = self.drawn_rect()?;
        if dh <= self.view_h + 1.0 || self.view_h <= f64::from(SCROLLBAR_MARGIN) * 2.0 {
            return None;
        }
        let track = self.view_h - f64::from(SCROLLBAR_MARGIN) * 2.0;
        let thumb_h = (track * (self.view_h / dh)).clamp(SCROLLBAR_MIN_THUMB.min(track), track);
        let max_scroll = dh - self.view_h;
        let progress = (-y / max_scroll).clamp(0.0, 1.0);
        let thumb_y = f64::from(SCROLLBAR_MARGIN) + progress * (track - thumb_h);
        Some((thumb_y, thumb_h))
    }
}

fn clamp_axis(offset: f64, drawn: f64, view: f64) -> f64 {
    if drawn <= view {
        (view - drawn) / 2.0
    } else {
        offset.clamp(view - drawn, 0.0)
    }
}

type StateChangeCallback = Box<dyn Fn(f64)>;

mod imp {
    use super::*;

    pub struct ImageCanvas {
        pub(super) fade: ImageFade,
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        pub(super) player: GifPlayer,
        pub(super) state: RefCell<ZoomState>,
        pub(super) pointer: Cell<Option<(f64, f64)>>,
        pub(super) drag_start_offset: Cell<(f64, f64)>,
        pub(super) drag_active: Cell<bool>,
        pub(super) pinch_start_zoom: Cell<f64>,
        pub(super) pending_resize_notify: Cell<bool>,
        pub(super) on_state_change: RefCell<Option<StateChangeCallback>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ImageCanvas {
        type ParentType = gtk4::Widget;
        type Type = super::ImageCanvas;
        const NAME: &'static str = "BilinuxImageCanvas";

        fn new() -> Self {
            Self {
                fade: ImageFade::default(),
                texture: RefCell::new(None),
                player: GifPlayer::new(false),
                state: RefCell::new(ZoomState::default()),
                pointer: Cell::new(None),
                drag_start_offset: Cell::new((0.0, 0.0)),
                drag_active: Cell::new(false),
                pinch_start_zoom: Cell::new(MIN_ZOOM),
                pending_resize_notify: Cell::new(false),
                on_state_change: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for ImageCanvas {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.install_controllers();
        }

        fn dispose(&self) {
            self.player.dispose();
        }
    }

    impl WidgetImpl for ImageCanvas {
        fn map(&self) {
            self.parent_map();
            self.player.on_map(&*self.obj());
        }

        fn unmap(&self) {
            self.player.on_unmap();
            self.parent_unmap();
        }

        fn measure(&self, _orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let w = f64::from(obj.width());
            let h = f64::from(obj.height());
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let resized = self.state.borrow_mut().set_view_size(w, h);
            if resized && !self.pending_resize_notify.replace(true) {
                let weak = obj.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(canvas) = weak.upgrade() {
                        canvas.imp().pending_resize_notify.set(false);
                        canvas.sync_cursor();
                        canvas.emit_state_change();
                    }
                });
            }

            let texture = self
                .player
                .current_frame()
                .or_else(|| self.texture.borrow().clone());
            let Some(texture) = texture else {
                return;
            };
            let (rect, thumb) = {
                let st = self.state.borrow();
                (st.drawn_rect(), st.vscroll_thumb())
            };
            let Some((x, y, dw, dh)) = rect else {
                return;
            };

            let bounds = graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
            snapshot.push_clip(&bounds);
            self.fade.append_texture(
                self.obj().upcast_ref(),
                snapshot,
                &texture,
                &graphene::Rect::new(x as f32, y as f32, dw as f32, dh as f32),
            );
            if let Some((ty, th)) = thumb {
                let pill = graphene::Rect::new(
                    (w as f32) - SCROLLBAR_WIDTH - 4.0,
                    ty as f32,
                    SCROLLBAR_WIDTH,
                    th as f32,
                );
                snapshot
                    .push_rounded_clip(&gsk::RoundedRect::from_rect(pill, SCROLLBAR_WIDTH / 2.0));
                snapshot.append_color(&gdk::RGBA::new(1.0, 1.0, 1.0, 0.35), &pill);
                snapshot.pop();
            }
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct ImageCanvas(ObjectSubclass<imp::ImageCanvas>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ImageCanvas {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_decoded_image(&self, image: DecodedImage, aspect_w: u32, aspect_h: u32, long: bool) {
        let imp = self.imp();
        imp.fade.reset();
        match image {
            DecodedImage::Static(texture) => {
                imp.player.clear();
                *imp.texture.borrow_mut() = Some(texture);
            }
            DecodedImage::Animated(anim) => {
                *imp.texture.borrow_mut() = None;
                imp.player.set_animation(self, Some(anim));
            }
        }
        imp.drag_active.set(false);
        {
            let mut st = imp.state.borrow_mut();
            let w = f64::from(self.width());
            let h = f64::from(self.height());
            if w > 0.0 && h > 0.0 {
                st.set_view_size(w, h);
            }
            st.set_image(aspect_w, aspect_h, long);
        }
        self.sync_cursor();
        self.queue_draw();
    }

    /// Replace the displayed image in place (higher-res upgrade) without
    /// altering zoom, pan offset, or logical aspect ratio.
    pub fn replace_image(&self, image: DecodedImage) {
        let imp = self.imp();
        match image {
            DecodedImage::Static(texture) => {
                imp.player.clear();
                *imp.texture.borrow_mut() = Some(texture);
            }
            DecodedImage::Animated(anim) => {
                *imp.texture.borrow_mut() = None;
                imp.player.set_animation(self, Some(anim));
            }
        }
        self.queue_draw();
    }

    pub fn clear(&self) {
        let imp = self.imp();
        imp.fade.reset();
        imp.player.clear();
        *imp.texture.borrow_mut() = None;
        imp.drag_active.set(false);
        imp.state.borrow_mut().clear();
        self.set_cursor_from_name(None);
        self.queue_draw();
    }

    #[cfg(test)]
    pub(crate) fn gif_frame_ticks(&self) -> u64 {
        self.imp().player.frame_ticks()
    }

    #[cfg(test)]
    pub(crate) fn is_gif_playing(&self) -> bool {
        self.imp().player.is_playing()
    }

    pub fn zoom(&self) -> f64 {
        self.imp().state.borrow().zoom()
    }

    pub fn zoom_percent(&self) -> u32 {
        self.imp().state.borrow().zoom_percent()
    }

    pub fn is_zoomed(&self) -> bool {
        self.imp().state.borrow().is_zoomed()
    }

    #[cfg(test)]
    pub(crate) fn can_pan(&self) -> bool {
        self.imp().state.borrow().can_pan()
    }

    pub fn zoom_step(&self, factor: f64) -> bool {
        let changed = self.imp().state.borrow_mut().zoom_center(factor);
        if changed {
            self.sync_cursor();
            self.queue_draw();
            self.emit_state_change();
        }
        changed
    }

    pub fn reset_zoom(&self) -> bool {
        let changed = self.imp().state.borrow_mut().reset_zoom();
        if changed {
            self.sync_cursor();
            self.queue_draw();
            self.emit_state_change();
        }
        changed
    }

    pub fn toggle_double_click_at(&self, anchor_x: f64, anchor_y: f64) -> bool {
        let changed = self
            .imp()
            .state
            .borrow_mut()
            .toggle_double_click(anchor_x, anchor_y);
        if changed {
            self.sync_cursor();
            self.queue_draw();
            self.emit_state_change();
        }
        changed
    }

    /// Callback notified whenever zoom or view size changes (receives new zoom).
    /// Must hold only weak references to the owner.
    pub fn set_on_state_change(&self, f: impl Fn(f64) + 'static) {
        *self.imp().on_state_change.borrow_mut() = Some(Box::new(f));
    }

    fn emit_state_change(&self) {
        let zoom = self.zoom();
        let cb = self.imp().on_state_change.borrow();
        if let Some(f) = cb.as_ref() {
            f(zoom);
        }
    }

    fn sync_cursor(&self) {
        let imp = self.imp();
        let cursor = if imp.drag_active.get() {
            Some("grabbing")
        } else if imp.state.borrow().can_pan() {
            Some("grab")
        } else {
            None
        };
        self.set_cursor_from_name(cursor);
    }

    fn anchor_or_center(&self) -> (f64, f64) {
        if let Some(pos) = self.imp().pointer.get() {
            return pos;
        }
        let (vw, vh) = self.imp().state.borrow().view_size();
        if vw > 0.0 && vh > 0.0 {
            (vw / 2.0, vh / 2.0)
        } else {
            (
                f64::from(self.width()) / 2.0,
                f64::from(self.height()) / 2.0,
            )
        }
    }

    fn install_controllers(&self) {
        // Pointer tracking (no redraws).
        let motion = gtk4::EventControllerMotion::new();
        {
            let weak = self.downgrade();
            motion.connect_enter(move |_, x, y| {
                if let Some(canvas) = weak.upgrade() {
                    canvas.imp().pointer.set(Some((x, y)));
                }
            });
        }
        {
            let weak = self.downgrade();
            motion.connect_motion(move |_, x, y| {
                if let Some(canvas) = weak.upgrade() {
                    canvas.imp().pointer.set(Some((x, y)));
                }
            });
        }
        {
            let weak = self.downgrade();
            motion.connect_leave(move |_| {
                if let Some(canvas) = weak.upgrade() {
                    canvas.imp().pointer.set(None);
                }
            });
        }
        self.add_controller(motion);

        // Scroll: normal pictures zoom on wheel; long pictures scroll on wheel
        // and zoom on Ctrl+wheel.
        let scroll = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
        {
            let weak = self.downgrade();
            scroll.connect_scroll(move |ctrl, dx, dy| {
                let Some(canvas) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let ctrl_held = ctrl
                    .current_event_state()
                    .contains(gdk::ModifierType::CONTROL_MASK);
                let is_wheel = ctrl.unit() == gdk::ScrollUnit::Wheel;
                let long = canvas.imp().state.borrow().is_long();

                if ctrl_held || !long {
                    if dy.abs() <= f64::EPSILON {
                        return glib::Propagation::Stop;
                    }
                    let factor = if is_wheel {
                        ZOOM_STEP.powf(-dy)
                    } else {
                        2.0_f64.powf(-dy / SMOOTH_ZOOM_PIXELS).clamp(0.5, 2.0)
                    };
                    let (ax, ay) = canvas.anchor_or_center();
                    let changed = canvas.imp().state.borrow_mut().zoom_by(factor, ax, ay);
                    if changed {
                        canvas.sync_cursor();
                        canvas.queue_draw();
                        canvas.emit_state_change();
                    }
                    return glib::Propagation::Stop;
                }

                let step = if is_wheel { LONG_SCROLL_STEP } else { 1.0 };
                let changed = canvas
                    .imp()
                    .state
                    .borrow_mut()
                    .pan_by(-dx * step, -dy * step);
                if changed {
                    canvas.queue_draw();
                }
                glib::Propagation::Stop
            });
        }
        self.add_controller(scroll);

        // Primary drag to pan when overflowing. Do not claim on drag_begin so
        // double-click still resolves cleanly.
        let drag = gtk4::GestureDrag::builder()
            .button(gdk::BUTTON_PRIMARY)
            .build();
        {
            let weak = self.downgrade();
            drag.connect_drag_begin(move |_, _, _| {
                let Some(canvas) = weak.upgrade() else {
                    return;
                };
                let offset = {
                    let st = canvas.imp().state.borrow();
                    (st.x, st.y)
                };
                canvas.imp().drag_start_offset.set(offset);
                canvas.imp().drag_active.set(false);
            });
        }
        {
            let weak = self.downgrade();
            drag.connect_drag_update(move |_, dx, dy| {
                let Some(canvas) = weak.upgrade() else {
                    return;
                };
                let imp = canvas.imp();
                if !imp.drag_active.get() {
                    if dx.hypot(dy) < DRAG_THRESHOLD || !imp.state.borrow().can_pan() {
                        return;
                    }
                    imp.drag_active.set(true);
                    canvas.sync_cursor();
                }
                let (sx, sy) = imp.drag_start_offset.get();
                if imp.state.borrow_mut().pan_to(sx, sy, dx, dy) {
                    canvas.queue_draw();
                }
            });
        }
        {
            let weak = self.downgrade();
            drag.connect_drag_end(move |_, _, _| {
                let Some(canvas) = weak.upgrade() else {
                    return;
                };
                canvas.imp().drag_active.set(false);
                canvas.sync_cursor();
            });
        }
        self.add_controller(drag);

        // Double-click toggles between fit (1×) and 2× around the click point.
        let click = gtk4::GestureClick::builder()
            .button(gdk::BUTTON_PRIMARY)
            .build();
        {
            let weak = self.downgrade();
            click.connect_released(move |_, n_press, x, y| {
                let Some(canvas) = weak.upgrade() else {
                    return;
                };
                if n_press == 2 && !canvas.imp().drag_active.get() {
                    canvas.toggle_double_click_at(x, y);
                }
            });
        }
        self.add_controller(click);

        // Touchpad pinch-to-zoom.
        let pinch = gtk4::GestureZoom::new();
        {
            let weak = self.downgrade();
            pinch.connect_begin(move |_, _| {
                let Some(canvas) = weak.upgrade() else {
                    return;
                };
                let z = canvas.zoom();
                canvas.imp().pinch_start_zoom.set(z);
            });
        }
        {
            let weak = self.downgrade();
            pinch.connect_scale_changed(move |gesture, scale| {
                let Some(canvas) = weak.upgrade() else {
                    return;
                };
                let start = canvas.imp().pinch_start_zoom.get();
                let (ax, ay) = gesture
                    .bounding_box_center()
                    .unwrap_or_else(|| canvas.anchor_or_center());
                let changed = canvas
                    .imp()
                    .state
                    .borrow_mut()
                    .zoom_at(start * scale, ax, ay);
                if changed {
                    canvas.sync_cursor();
                    canvas.queue_draw();
                    canvas.emit_state_change();
                }
            });
        }
        self.add_controller(pinch);
    }
}

impl Default for ImageCanvas {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn normal_picture_fits_centered_and_cannot_pan_at_1x() {
        let mut s = ZoomState::default();
        s.set_view_size(1280.0, 720.0);
        // 16:9 image fits 1280x720 exactly.
        s.set_image(1920, 1080, false);
        assert_eq!(s.zoom(), 1.0);
        assert_eq!(s.zoom_percent(), 100);
        assert!(!s.can_pan());
        let (x, y, dw, dh) = s.drawn_rect().unwrap();
        assert!(approx(x, 0.0) && approx(y, 0.0));
        assert!(approx(dw, 1280.0) && approx(dh, 720.0));

        // Square image in 1280x720 fits 720x720 centered horizontally.
        s.set_image(1000, 1000, false);
        let (x, y, dw, dh) = s.drawn_rect().unwrap();
        assert!(approx(x, 280.0) && approx(y, 0.0));
        assert!(approx(dw, 720.0) && approx(dh, 720.0));
        assert!(!s.pan_by(50.0, 50.0));
        assert!(approx(s.offset().0, 280.0));
    }

    #[test]
    fn long_picture_fits_width_top_aligned_and_scrolls_vertically() {
        let mut s = ZoomState::default();
        s.set_view_size(1000.0, 700.0);
        s.set_image(1000, 3000, true);
        assert!(s.can_pan());
        let (x, y, dw, dh) = s.drawn_rect().unwrap();
        assert!(approx(x, 0.0) && approx(y, 0.0));
        assert!(approx(dw, 1000.0) && approx(dh, 3000.0));

        // Pan past bottom clamps to view_h - dh = -2300.
        assert!(s.pan_by(-40.0, -5000.0));
        assert!(approx(s.offset().0, 0.0));
        assert!(approx(s.offset().1, -2300.0));
        // Scrollbar thumb should be at bottom.
        let (ty, th) = s.vscroll_thumb().unwrap();
        assert!(approx(ty + th, 700.0 - f64::from(SCROLLBAR_MARGIN)));
    }

    #[test]
    fn zoom_at_keeps_anchor_point_fixed_and_clamps_bounds() {
        let mut s = ZoomState::default();
        s.set_view_size(1000.0, 600.0);
        s.set_image(2000, 1200, false); // fills 1000x600 at 1x
        assert!(s.zoom_at(2.0, 250.0, 150.0));
        // Anchor (250, 150) is u=0.25, v=0.25 -> new top-left = 250 - 0.25*2000 = -250, 150 - 0.25*1200 = -150
        let (x, y, dw, dh) = s.drawn_rect().unwrap();
        assert!(approx(dw, 2000.0) && approx(dh, 1200.0));
        assert!(approx(x, -250.0) && approx(y, -150.0));

        // Bounds clamp at max and snap to 1.0 near min.
        assert!(s.zoom_at(99.0, 500.0, 300.0));
        assert_eq!(s.zoom(), MAX_ZOOM);
        assert!(s.zoom_at(1.01, 500.0, 300.0));
        assert_eq!(s.zoom(), MIN_ZOOM);
        assert!(!s.is_zoomed());
    }

    #[test]
    fn pan_never_exposes_black_margins_when_zoomed() {
        let mut s = ZoomState::default();
        s.set_view_size(1000.0, 600.0);
        s.set_image(2000, 1200, false);
        s.zoom_at(2.0, 500.0, 300.0); // drawn 2000x1200
        s.pan_by(5000.0, 5000.0);
        assert!(approx(s.offset().0, 0.0) && approx(s.offset().1, 0.0));
        s.pan_by(-5000.0, -5000.0);
        assert!(approx(s.offset().0, -1000.0) && approx(s.offset().1, -600.0));
    }

    #[test]
    fn double_click_toggles_between_fit_and_2x() {
        let mut s = ZoomState::default();
        s.set_view_size(1000.0, 600.0);
        s.set_image(2000, 1200, false);
        assert!(s.toggle_double_click(400.0, 300.0));
        assert_eq!(s.zoom(), DOUBLE_CLICK_ZOOM);
        assert!(s.toggle_double_click(400.0, 300.0));
        assert_eq!(s.zoom(), MIN_ZOOM);
        assert!(approx(s.offset().0, 0.0) && approx(s.offset().1, 0.0));
    }

    #[test]
    fn resize_reclamps_and_preserves_long_scroll_progress() {
        let mut s = ZoomState::default();
        s.set_view_size(1000.0, 500.0);
        s.set_image(1000, 3000, true);
        s.pan_by(0.0, -1500.0); // halfway down (v_top = 0.5)
        assert!(s.set_view_size(800.0, 400.0)); // new dh = 2400 -> y = -1200
        assert!(approx(s.offset().1, -1200.0));
    }
}
