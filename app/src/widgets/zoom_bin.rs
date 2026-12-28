//! Single-child container that draws its child scaled about the centre by
//! `1 + 0.03 · zoom` (hover zoom).
//! Layout is untouched: the zoom is a snapshot transform only, so setting it
//! queues a redraw and never a resize.

use std::cell::{Cell, RefCell};

use gtk4::glib;
use gtk4::graphene;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

/// Scale gained at full zoom (`1 + ZOOM_GAIN · zoom`), same as the cover.
const ZOOM_GAIN: f64 = 0.03;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ZoomBin {
        pub(super) child: RefCell<Option<gtk4::Widget>>,
        /// Hover zoom in `[0, 1]`; 0 draws the child unscaled.
        pub(super) zoom: Cell<f64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ZoomBin {
        type ParentType = gtk4::Widget;
        type Type = super::ZoomBin;
        const NAME: &'static str = "BilinuxZoomBin";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }
    }

    impl ObjectImpl for ZoomBin {
        fn dispose(&self) {
            if let Some(child) = self.child.borrow_mut().take() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for ZoomBin {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let Some(child) = self.child.borrow().clone() else {
                return;
            };
            let obj = self.obj();
            let zoom = (1.0 + ZOOM_GAIN * self.zoom.get()) as f32;
            if zoom == 1.0 {
                obj.snapshot_child(&child, snapshot);
                return;
            }
            let cx = obj.width() as f32 / 2.0;
            let cy = obj.height() as f32 / 2.0;
            snapshot.save();
            snapshot.translate(&graphene::Point::new(cx, cy));
            snapshot.scale(zoom, zoom);
            snapshot.translate(&graphene::Point::new(-cx, -cy));
            obj.snapshot_child(&child, snapshot);
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    pub struct ZoomBin(ObjectSubclass<imp::ZoomBin>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ZoomBin {
    pub fn new(child: &impl IsA<gtk4::Widget>) -> Self {
        let this: Self = glib::Object::new();
        child.set_parent(&this);
        *this.imp().child.borrow_mut() = Some(child.clone().upcast());
        this
    }

    /// Hover zoom in `[0, 1]`; redraw only.
    pub fn set_zoom(&self, zoom: f64) {
        if self.imp().zoom.replace(zoom) != zoom {
            self.queue_draw();
        }
    }

    #[cfg(test)]
    pub fn zoom(&self) -> f64 {
        self.imp().zoom.get()
    }
}
