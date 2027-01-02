//! One fade per displayed image, independent of cache and GIF frame changes.

use std::cell::{Cell, OnceCell};

use gtk4::{gdk, graphene, prelude::*};
use libadwaita::{self as adw, prelude::*};

const FADE_MS: u32 = 240;

#[derive(Default)]
pub(super) struct ImageFade {
    started: Cell<bool>,
    animation: OnceCell<adw::TimedAnimation>,
}

impl ImageFade {
    /// Recycle the widget without carrying the old image's opacity forward.
    pub(super) fn reset(&self) {
        self.finish();
        self.started.set(false);
    }

    /// OSD thumbnails must appear immediately.
    pub(super) fn finish(&self) {
        self.started.set(true);
        if let Some(anim) = self.animation.get()
            && anim.state() == adw::AnimationState::Playing
        {
            anim.skip();
        }
    }

    // A recycled animation can still report 1.0 until the first draw.
    pub(super) fn is_opaque(&self) -> bool {
        self.started.get() && self.opacity() >= 1.0
    }

    pub(super) fn opacity(&self) -> f64 {
        self.animation.get().map_or(1.0, |anim| anim.value())
    }

    /// Start on the first actual draw. Images decoded before map and
    /// synchronous cache hits then follow the same path as network loads.
    pub(super) fn append_texture(
        &self,
        widget: &gtk4::Widget,
        snapshot: &gtk4::Snapshot,
        texture: &gdk::Texture,
        rect: &graphene::Rect,
    ) {
        if !self.started.replace(true) && widget.is_mapped() {
            let anim = self.animation.get_or_init(|| {
                let weak = widget.downgrade();
                let target = adw::CallbackAnimationTarget::new(move |_| {
                    if let Some(widget) = weak.upgrade() {
                        widget.queue_draw();
                    }
                });
                let anim = adw::TimedAnimation::new(widget, 0.0, 1.0, FADE_MS, target);
                anim.set_easing(adw::Easing::EaseInOutQuad);
                anim
            });
            // play() leaves a finished animation at 1 until its first tick.
            // Reset before sampling this snapshot, or recycled images flash
            // at full opacity for one frame before fading in from zero.
            anim.reset();
            anim.play();
        }
        let opacity = self.opacity();
        if opacity < 1.0 {
            snapshot.push_opacity(opacity);
        }
        // Preserve the source pixels until GTK applies the surface scale.
        snapshot.append_texture(texture, rect);
        if opacity < 1.0 {
            snapshot.pop();
        }
    }
}
