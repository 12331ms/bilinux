//! Own vs GTK presentation of one player page (default `--video-path
//! surface`).
//!
//! - **Own**: video frames go to the view's own subsurface
//!   ([`crate::widgets::video_surface`]), danmaku to the `dm-compose`
//!   subsurface above it ([`crate::widgets::dm_surface`]); GTK's surface is
//!   not redrawn per frame. Both subsurfaces sit *above* GTK's surface, so
//!   the compositor can cull what they cover, and therefore hide any GTK
//!   content over the video.
//! - **GTK**: the offload path (`GtkGraphicsOffload`, video lowered below
//!   GTK's surface); the own video subsurface attaches null and the danmaku
//!   subsurface, still drawing, is restacked directly below GTK's surface:
//!   above the video, below the OSD / toasts.
//!
//! One state, "GTK content covers the video", picks the presentation: the
//! OSD is visible, a toast is shown ([`crate::toasts`]), or the own path
//! failed (for good). Dialogs are separate toplevels (`adw::MessageDialog`)
//! and popovers / tooltips are popup surfaces, so neither is covered.
//!
//! Switch order (a frame of overlap is fine, a frame of nothing is not). The
//! danmaku subsurface draws throughout; only its stacking changes
//! ([`DanmakuOverlay::place_dm`], answered once a GTK commit carried it):
//! - GTK → own: the danmaku subsurface goes above the own video subsurface
//!   first, then the video switches ([`VideoView::set_own`]): its own frame
//!   is committed (desync, at once) before the GTK texture goes. The video
//!   waits for the restack because it would cover the danmaku otherwise.
//! - own → GTK: the video goes first ([`VideoView::set_own`]`(false)`
//!   re-renders at the picture size and unmaps the video subsurface after
//!   the GTK frame showing it); then the danmaku subsurface goes below GTK's
//!   surface (before that it would be hidden under the own video). Meanwhile
//!   it still covers the OSD for a frame or two.
//!
//! A switch re-renders the current video frame once at the other buffer
//! size (like a resize); it never changes when the video renders
//! (frame-pacing hard rule 1). Danmaku positions come from the same
//! [`crate::danmaku_clock::DmClock`] and the same placement functions on
//! both sides.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::{glib, prelude::*};
use libadwaita as adw;

use crate::widgets::danmaku_overlay::DanmakuOverlay;
use crate::widgets::dm_surface::DmPlace;
use crate::widgets::video_offload::VideoView;

/// Reasons GTK content covers the video (bits).
#[derive(Debug, Clone, Copy)]
pub enum Cover {
    Osd = 1,
    Toast = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Gtk,
    /// Waiting for the danmaku subsurface's restack above the own video.
    DmToOwn,
    /// Waiting for the video's own frame.
    VideoToOwn,
    Own,
    /// Waiting for the GTK video paint, then for the danmaku subsurface's
    /// restack below GTK's surface.
    ToGtk,
}

type ToastListener = Rc<dyn Fn(bool)>;

/// The presentation state machine of one page. Main thread only.
pub struct Presenter {
    view: glib::WeakRef<VideoView>,
    overlay: Option<glib::WeakRef<DanmakuOverlay>>,
    covers: Cell<u8>,
    failed: Cell<bool>,
    state: Cell<State>,
    video_done: Cell<bool>,
    dm_done: Cell<bool>,
    me: Weak<Presenter>,
    toast_listener: RefCell<Option<ToastListener>>,
}

impl Presenter {
    /// Hooks into `view` (and `overlay`) and decides once. `None` when the
    /// view has no own presentation. When `toast_overlay` is `Some`, only
    /// toasts shown on that window's overlay flip `Cover::Toast`; `None` falls
    /// back to the process-wide toast count (CLI windows).
    pub fn new(
        view: &VideoView,
        overlay: Option<&DanmakuOverlay>,
        toast_overlay: Option<&adw::ToastOverlay>,
    ) -> Option<Rc<Self>> {
        if !view.own_supported() {
            return None;
        }
        let this = Rc::new_cyclic(|me| Self {
            view: view.downgrade(),
            overlay: overlay.filter(|o| o.own_supported()).map(|o| o.downgrade()),
            covers: Cell::new(0),
            failed: Cell::new(false),
            state: Cell::new(State::Gtk),
            video_done: Cell::new(false),
            dm_done: Cell::new(false),
            me: me.clone(),
            toast_listener: RefCell::new(None),
        });
        let weak = Rc::downgrade(&this);
        let on_presented: Rc<dyn Fn(bool)> = Rc::new(move |own| {
            if let Some(p) = weak.upgrade() {
                p.video_presented(own);
            }
        });
        let weak = Rc::downgrade(&this);
        let on_failed: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(p) = weak.upgrade() {
                p.fail();
            }
        });
        view.set_presentation_hooks(on_presented, Rc::clone(&on_failed));
        if let Some(o) = this.overlay() {
            o.set_own_failed_hook(Some(on_failed));
        }
        let toast_cb: Rc<dyn Fn(bool)> = {
            let weak = Rc::downgrade(&this);
            Rc::new(move |any| {
                if let Some(p) = weak.upgrade() {
                    p.set_cover(Cover::Toast, any);
                }
            })
        };
        match toast_overlay {
            Some(toasts) => {
                this.set_cover(Cover::Toast, crate::toasts::any_on(toasts));
                crate::toasts::watch_on(toasts, Rc::downgrade(&toast_cb));
            }
            None => {
                this.set_cover(Cover::Toast, crate::toasts::any());
                crate::toasts::subscribe(&toast_cb);
            }
        }
        *this.toast_listener.borrow_mut() = Some(toast_cb);
        this.update();
        Some(this)
    }

    /// Detaches from the widgets (page teardown).
    pub fn teardown(&self) {
        *self.toast_listener.borrow_mut() = None;
        if let Some(v) = self.view.upgrade() {
            v.clear_presentation_hooks();
        }
        if let Some(o) = self.overlay() {
            o.set_own_failed_hook(None);
        }
    }

    pub fn set_cover(&self, cover: Cover, on: bool) {
        let bit = cover as u8;
        let covers = if on {
            self.covers.get() | bit
        } else {
            self.covers.get() & !bit
        };
        if self.covers.replace(covers) != covers {
            self.update();
        }
    }

    fn overlay(&self) -> Option<DanmakuOverlay> {
        self.overlay.as_ref().and_then(glib::WeakRef::upgrade)
    }

    fn want_own(&self) -> bool {
        !self.failed.get()
            && self.covers.get() == 0
            && self.view.upgrade().is_some_and(|v| v.own_supported())
    }

    fn update(&self) {
        let want = self.want_own();
        match (self.state.get(), want) {
            (State::Gtk, true) => self.start_own(),
            (State::DmToOwn, false) => {
                // The video never left GTK: just restack back below.
                self.state.set(State::Gtk);
                if let Some(o) = self.overlay() {
                    o.place_dm(DmPlace::BelowMain, || {});
                }
            }
            (State::VideoToOwn | State::Own, false) => self.start_gtk(),
            (State::ToGtk, true) => {
                if self.video_done.get() && self.overlay().is_some() {
                    // The restack below GTK's surface was requested: up
                    // again before the own video shows.
                    self.start_own();
                } else {
                    // The danmaku subsurface is still above: straight back.
                    self.state.set(State::VideoToOwn);
                    if let Some(v) = self.view.upgrade() {
                        v.set_own(true);
                    }
                }
            }
            _ => {}
        }
    }

    fn start_own(&self) {
        match self.overlay() {
            Some(o) => {
                self.state.set(State::DmToOwn);
                let me = self.me.clone();
                o.place_dm(DmPlace::AboveVideo, move || {
                    if let Some(p) = me.upgrade() {
                        p.dm_ready();
                    }
                });
            }
            None => {
                self.state.set(State::VideoToOwn);
                if let Some(v) = self.view.upgrade() {
                    v.set_own(true);
                }
            }
        }
    }

    fn dm_ready(&self) {
        if self.state.get() != State::DmToOwn {
            return;
        }
        self.state.set(State::VideoToOwn);
        if let Some(v) = self.view.upgrade() {
            v.set_own(true);
        }
    }

    fn start_gtk(&self) {
        self.state.set(State::ToGtk);
        self.video_done.set(false);
        self.dm_done.set(self.overlay().is_none());
        if let Some(v) = self.view.upgrade() {
            v.set_own(false);
        }
    }

    fn video_presented(&self, own: bool) {
        match (self.state.get(), own) {
            (State::VideoToOwn, true) => self.state.set(State::Own),
            (State::ToGtk, false) if !self.video_done.get() => {
                self.video_done.set(true);
                match self.overlay() {
                    // The own video (which would cover it) is gone: now the
                    // danmaku subsurface goes below GTK's surface.
                    Some(o) => {
                        let me = self.me.clone();
                        o.place_dm(DmPlace::BelowMain, move || {
                            if let Some(p) = me.upgrade() {
                                p.dm_placed_below();
                            }
                        });
                    }
                    None => self.finish_gtk(),
                }
            }
            _ => {}
        }
    }

    fn dm_placed_below(&self) {
        if self.state.get() != State::ToGtk {
            return;
        }
        self.dm_done.set(true);
        self.finish_gtk();
    }

    fn finish_gtk(&self) {
        if self.video_done.get() && self.dm_done.get() {
            self.state.set(State::Gtk);
        }
    }

    /// The own path failed somewhere: GTK presentation for good, at once.
    fn fail(&self) {
        if self.failed.replace(true) {
            return;
        }
        self.state.set(State::Gtk);
        if let Some(o) = self.overlay() {
            o.fail_own();
        }
        if let Some(v) = self.view.upgrade() {
            v.fail_own("danmaku subsurface failed");
        }
    }
}
