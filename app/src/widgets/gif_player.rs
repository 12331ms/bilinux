//! Four-layer visibility-gated frame scheduler for animated GIF widgets.
//!
//! Frame advancement uses one-shot [`glib::timeout_add_local_once`] timers
//! driven solely by each frame's normalized GIF delay and triggers only
//! `queue_draw()` on the target widget (never `add_tick_callback`, never
//! `queue_resize()`).
//!
//! Playback runs only while all four gates hold:
//! 1. A multi-frame [`AnimatedImage`] is loaded.
//! 2. The widget is mapped and child-visible (`is_mapped() && is_child_visible()`).
//! 3. Its top-level surface is neither `MINIMIZED` nor `SUSPENDED`.
//! 4. When `check_viewport` is enabled, the widget has non-zero size and
//!    intersects every ancestor [`gtk4::ScrolledWindow`] viewport.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::gif_decode::AnimatedImage;

/// One-shot debounced post-scroll re-check delay (ms) so `ListView` / `GridView`
/// scroll transforms finish laying out after the final scroll event before
/// re-evaluating `compute_bounds`.
pub(crate) const SCROLL_RECHECK_MS: u64 = 50;

/// Reusable ancestor-scroll and toplevel-state signal watches for visibility-
/// gated animations. Callers hold only weak references inside the callbacks.
pub(crate) struct VisibilityWatchHandle {
    scroll_watches: Vec<(glib::WeakRef<gtk4::Adjustment>, glib::SignalHandlerId)>,
    surface_watch: Option<(glib::WeakRef<gdk::Toplevel>, glib::SignalHandlerId)>,
}

impl VisibilityWatchHandle {
    pub(crate) fn new() -> Self {
        Self {
            scroll_watches: Vec::new(),
            surface_watch: None,
        }
    }

    pub(crate) fn is_attached(&self) -> bool {
        !self.scroll_watches.is_empty() || self.surface_watch.is_some()
    }

    pub(crate) fn detach(&mut self) {
        for (weak_adj, handler) in std::mem::take(&mut self.scroll_watches) {
            if let Some(adj) = weak_adj.upgrade() {
                adj.disconnect(handler);
            }
        }
        if let Some((weak_toplevel, handler)) = self.surface_watch.take()
            && let Some(toplevel) = weak_toplevel.upgrade()
        {
            toplevel.disconnect(handler);
        }
    }

    pub(crate) fn attach(
        &mut self,
        widget: &gtk4::Widget,
        check_viewport: bool,
        on_scroll: impl Fn() + 'static,
        on_toplevel: impl Fn() + 'static,
    ) {
        self.detach();
        let on_scroll = Rc::new(on_scroll);
        if check_viewport {
            let mut ancestor = widget.parent();
            while let Some(parent) = ancestor {
                if let Ok(scrolled) = parent.clone().downcast::<gtk4::ScrolledWindow>() {
                    for adj in [scrolled.vadjustment(), scrolled.hadjustment()] {
                        for connect_value in [true, false] {
                            let cb = Rc::clone(&on_scroll);
                            let handler = if connect_value {
                                adj.connect_value_changed(move |_| cb())
                            } else {
                                adj.connect_changed(move |_| cb())
                            };
                            self.scroll_watches.push((adj.downgrade(), handler));
                        }
                    }
                }
                ancestor = parent.parent();
            }
        }

        self.surface_watch = widget
            .native()
            .and_then(|n| n.surface())
            .and_then(|s| s.downcast::<gdk::Toplevel>().ok())
            .map(|toplevel| {
                let handler = toplevel.connect_state_notify(move |_| on_toplevel());
                (toplevel.downgrade(), handler)
            });
    }
}

struct GifPlayerState {
    animation: Option<AnimatedImage>,
    frame_index: usize,
    #[cfg(test)]
    ticks: u64,
    timer: Option<glib::SourceId>,
    recheck_timer: Option<glib::SourceId>,
    check_viewport: bool,
    watches: VisibilityWatchHandle,
}

/// Main-thread animated GIF playback controller embedded in image widgets.
pub struct GifPlayer {
    state: Rc<RefCell<GifPlayerState>>,
}

impl GifPlayer {
    pub fn new(check_viewport: bool) -> Self {
        Self {
            state: Rc::new(RefCell::new(GifPlayerState {
                animation: None,
                frame_index: 0,
                #[cfg(test)]
                ticks: 0,
                timer: None,
                recheck_timer: None,
                check_viewport,
                watches: VisibilityWatchHandle::new(),
            })),
        }
    }

    /// Current frame texture if an animation is attached.
    pub fn current_frame(&self) -> Option<gdk::Texture> {
        let st = self.state.borrow();
        let anim = st.animation.as_ref()?;
        Some(anim.frame(st.frame_index).texture.clone())
    }

    /// Logical GIF dimensions `(width, height)` if an animation is attached.
    pub fn logical_size(&self) -> Option<(u32, u32)> {
        let st = self.state.borrow();
        let anim = st.animation.as_ref()?;
        Some((anim.width(), anim.height()))
    }

    /// Replace the active animation (or clear it with `None`).
    pub fn set_animation(&self, widget: &impl IsA<gtk4::Widget>, anim: Option<AnimatedImage>) {
        let widget = widget.upcast_ref::<gtk4::Widget>();
        stop_timers(&self.state);
        detach_watches(&self.state);
        let has_anim = {
            let mut st = self.state.borrow_mut();
            st.frame_index = 0;
            st.animation = anim.filter(AnimatedImage::is_animated);
            st.animation.is_some()
        };
        if has_anim && widget.is_mapped() {
            attach_watches(&self.state, widget);
            sync_state(&self.state, widget);
        }
    }

    /// Must be called from the host widget's `WidgetImpl::map`.
    pub fn on_map(&self, widget: &impl IsA<gtk4::Widget>) {
        let widget = widget.upcast_ref::<gtk4::Widget>();
        let has_anim = self.state.borrow().animation.is_some();
        if !has_anim {
            return;
        }
        detach_watches(&self.state);
        attach_watches(&self.state, widget);
        sync_state(&self.state, widget);
    }

    /// Must be called from the host widget's `WidgetImpl::unmap`.
    pub fn on_unmap(&self) {
        stop_timers(&self.state);
        detach_watches(&self.state);
    }

    /// Must be called from the host widget's `WidgetImpl::size_allocate`.
    pub fn on_allocated(&self, widget: &impl IsA<gtk4::Widget>) {
        let widget = widget.upcast_ref::<gtk4::Widget>();
        if self.state.borrow().animation.is_some() && widget.is_mapped() {
            sync_state(&self.state, widget);
        }
    }

    /// Stop playback timers immediately (e.g. when a pooled cell is hidden)
    /// without dropping the loaded animation unless [`Self::clear`] is called.
    pub fn stop(&self) {
        stop_timers(&self.state);
    }

    /// Stop playback, detach all signal handlers, and drop the animation.
    pub fn clear(&self) {
        stop_timers(&self.state);
        detach_watches(&self.state);
        let mut st = self.state.borrow_mut();
        st.animation = None;
        st.frame_index = 0;
    }

    /// Must be called from the host widget's `ObjectImpl::dispose`.
    pub fn dispose(&self) {
        self.clear();
    }

    #[cfg(test)]
    pub fn frame_ticks(&self) -> u64 {
        self.state.borrow().ticks
    }

    #[cfg(test)]
    pub fn is_playing(&self) -> bool {
        self.state.borrow().timer.is_some()
    }
}

fn stop_timers(state: &Rc<RefCell<GifPlayerState>>) {
    let (timer, recheck) = {
        let mut st = state.borrow_mut();
        (st.timer.take(), st.recheck_timer.take())
    };
    if let Some(id) = timer {
        id.remove();
    }
    if let Some(id) = recheck {
        id.remove();
    }
}

fn detach_watches(state: &Rc<RefCell<GifPlayerState>>) {
    let mut watches = std::mem::replace(
        &mut state.borrow_mut().watches,
        VisibilityWatchHandle::new(),
    );
    watches.detach();
}

fn attach_watches(state: &Rc<RefCell<GifPlayerState>>, widget: &gtk4::Widget) {
    let check_viewport = state.borrow().check_viewport;
    let mut watches = VisibilityWatchHandle::new();
    let weak_widget_s = widget.downgrade();
    let weak_state_s = Rc::downgrade(state);
    let weak_widget_t = widget.downgrade();
    let weak_state_t = Rc::downgrade(state);
    watches.attach(
        widget,
        check_viewport,
        move || {
            if let (Some(w), Some(st)) = (weak_widget_s.upgrade(), weak_state_s.upgrade()) {
                on_scroll_changed(&st, &w);
            }
        },
        move || {
            if let (Some(w), Some(st)) = (weak_widget_t.upgrade(), weak_state_t.upgrade()) {
                sync_state(&st, &w);
            }
        },
    );
    let mut old = std::mem::replace(&mut state.borrow_mut().watches, watches);
    old.detach();
}

fn on_scroll_changed(state: &Rc<RefCell<GifPlayerState>>, widget: &gtk4::Widget) {
    sync_state(state, widget);
    schedule_recheck(state, widget);
}

fn schedule_recheck(state: &Rc<RefCell<GifPlayerState>>, widget: &gtk4::Widget) {
    if !widget.is_mapped() || state.borrow().animation.is_none() {
        return;
    }
    let weak_widget = widget.downgrade();
    let weak_state = Rc::downgrade(state);
    let id = glib::timeout_add_local_once(Duration::from_millis(SCROLL_RECHECK_MS), move || {
        let Some(st) = weak_state.upgrade() else {
            return;
        };
        st.borrow_mut().recheck_timer = None;
        if let Some(w) = weak_widget.upgrade() {
            sync_state(&st, &w);
        }
    });
    let replaced = state.borrow_mut().recheck_timer.replace(id);
    if let Some(old) = replaced {
        old.remove();
    }
}

fn sync_state(state: &Rc<RefCell<GifPlayerState>>, widget: &gtk4::Widget) {
    let (has_anim, check_viewport, has_timer) = {
        let st = state.borrow();
        (
            st.animation
                .as_ref()
                .is_some_and(AnimatedImage::is_animated),
            st.check_viewport,
            st.timer.is_some(),
        )
    };
    if !has_anim {
        stop_timers(state);
        return;
    }

    if !can_play_widget(widget, check_viewport) {
        let old = state.borrow_mut().timer.take();
        if let Some(id) = old {
            id.remove();
        }
        return;
    }

    if !has_timer {
        arm_frame_timer(state, widget);
    }
}

fn arm_frame_timer(state: &Rc<RefCell<GifPlayerState>>, widget: &gtk4::Widget) {
    let delay_ms = {
        let st = state.borrow();
        let Some(anim) = st.animation.as_ref() else {
            return;
        };
        anim.frame(st.frame_index).delay_ms
    };
    let weak_widget = widget.downgrade();
    let weak_state = Rc::downgrade(state);
    let id = glib::timeout_add_local_once(Duration::from_millis(u64::from(delay_ms)), move || {
        let Some(st) = weak_state.upgrade() else {
            return;
        };
        st.borrow_mut().timer = None;
        let Some(w) = weak_widget.upgrade() else {
            return;
        };
        let (has_anim, check_viewport) = {
            let guard = st.borrow();
            (
                guard
                    .animation
                    .as_ref()
                    .is_some_and(AnimatedImage::is_animated),
                guard.check_viewport,
            )
        };
        if !has_anim || !can_play_widget(&w, check_viewport) {
            return;
        }
        {
            let mut guard = st.borrow_mut();
            let Some(anim) = guard.animation.as_ref() else {
                return;
            };
            guard.frame_index = (guard.frame_index + 1) % anim.frame_count();
            #[cfg(test)]
            {
                guard.ticks += 1;
            }
        }
        w.queue_draw();
        arm_frame_timer(&st, &w);
    });
    let replaced = state.borrow_mut().timer.replace(id);
    if let Some(old) = replaced {
        old.remove();
    }
}

/// Evaluate all four visibility gates (gates 2–4; gate 1 is checked by caller).
pub(crate) fn can_play_widget(widget: &gtk4::Widget, check_viewport: bool) -> bool {
    // Gate 2: mapped and child-visible (covers hidden widgets, inactive tabs,
    // stacked navigation pages, and collapsed panels).
    if !widget.is_mapped() || !widget.is_child_visible() {
        return false;
    }

    // Gate 3: top-level surface is visible (not minimized or compositor-suspended).
    let Some(surface) = widget.native().and_then(|n| n.surface()) else {
        return false;
    };
    if let Ok(toplevel) = surface.downcast::<gdk::Toplevel>() {
        let state = toplevel.state();
        if state.contains(gdk::ToplevelState::MINIMIZED)
            || state.contains(gdk::ToplevelState::SUSPENDED)
        {
            return false;
        }
    }

    if !check_viewport {
        return true;
    }

    // Gate 4: allocated non-zero size and intersects every ancestor ScrolledWindow.
    if widget.width() <= 0 || widget.height() <= 0 {
        return false;
    }
    let mut ancestor = widget.parent();
    while let Some(parent) = ancestor {
        if let Ok(scrolled) = parent.clone().downcast::<gtk4::ScrolledWindow>()
            && !intersects_scrolled_window(widget, &scrolled)
        {
            return false;
        }
        ancestor = parent.parent();
    }
    true
}

fn intersects_scrolled_window(widget: &gtk4::Widget, scrolled: &gtk4::ScrolledWindow) -> bool {
    // For GtkViewport children, compare against adjustment values directly so
    // scroll-out / scroll-in takes effect synchronously inside value-changed.
    if let Some(viewport) = scrolled.child().and_downcast::<gtk4::Viewport>()
        && let Some(content) = viewport.child()
    {
        let vadj = scrolled.vadjustment();
        let hadj = scrolled.hadjustment();
        let vp = vadj.page_size();
        if vp <= 0.0 {
            return false;
        }
        let Some(bounds) = widget.compute_bounds(&content) else {
            return false;
        };
        let vy = vadj.value();
        let y0 = f64::from(bounds.y());
        let y1 = f64::from(bounds.y() + bounds.height());
        if y1 <= vy || y0 >= vy + vp {
            return false;
        }
        let hp = hadj.page_size();
        if hp > 0.0 {
            let hx = hadj.value();
            let x0 = f64::from(bounds.x());
            let x1 = f64::from(bounds.x() + bounds.width());
            if x1 <= hx || x0 >= hx + hp {
                return false;
            }
        }
        return true;
    }

    // For GtkScrollable children like ListView / GridView, use bounds in the
    // ScrolledWindow's own visible coordinate space.
    let sw = scrolled.width() as f32;
    let sh = scrolled.height() as f32;
    if sw <= 0.0 || sh <= 0.0 {
        return false;
    }
    let Some(bounds) = widget.compute_bounds(scrolled) else {
        return false;
    };
    let x = bounds.x();
    let y = bounds.y();
    let w = bounds.width();
    let h = bounds.height();
    x + w > 0.0 && x < sw && y + h > 0.0 && y < sh
}

#[cfg(test)]
mod tests {
    use super::*;

    // One combined GTK test so GTK is initialized on a single thread per process.
    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1280x720x24' cargo test -p bilinux gif_ -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn gif_widget_and_frame_pacing_checks() {
        use std::cell::Cell as StdCell;
        use std::time::Instant;

        use bili_api::DynPic;

        use crate::cover_cache::CoverCache;
        use crate::gif_decode::{AnimatedFrame, DecodedImage};
        use crate::widgets::dyn_feed_pics::DynFeedPics;
        use crate::widgets::dyn_pics::PicTile;
        use crate::widgets::image_viewer::ImageViewer;

        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let make_solid = |r: u8, g: u8, b: u8| -> gdk::Texture {
            let mut bytes = Vec::with_capacity(16 * 16 * 4);
            for _ in 0..(16 * 16) {
                bytes.extend_from_slice(&[r, g, b, 255]);
            }
            gdk::MemoryTexture::new(
                16,
                16,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(bytes),
                16 * 4,
            )
            .upcast()
        };
        let make_anim = || {
            AnimatedImage::from_frames(
                vec![
                    AnimatedFrame {
                        texture: make_solid(255, 0, 0),
                        delay_ms: 40,
                    },
                    AnimatedFrame {
                        texture: make_solid(0, 255, 0),
                        delay_ms: 40,
                    },
                    AnimatedFrame {
                        texture: make_solid(0, 0, 255),
                        delay_ms: 40,
                    },
                ],
                200,
                200,
                16 * 16 * 4 * 3,
            )
        };

        let ctx = glib::MainContext::default();
        let run = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                glib::timeout_add_local_once(Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let count_paints = |win: &gtk4::Window, ms: u64| -> u32 {
            let clock = win.frame_clock().expect("frame clock");
            let paints = Rc::new(StdCell::new(0u32));
            let paints_c = Rc::clone(&paints);
            let id = clock.connect_after_paint(move |_| {
                paints_c.set(paints_c.get() + 1);
            });
            run(ms);
            clock.disconnect(id);
            paints.get()
        };

        // -----------------------------------------------------------------
        // 1. DynFeedPics: viewport scroll-out/in, clear, unmap, static idle
        // -----------------------------------------------------------------
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let gif_url = "https://i0.hdslb.com/bfs/new_dyn/test.gif";
        let static_base = "https://i0.hdslb.com/bfs/new_dyn/still.jpg";
        cache.insert_test_gif(gif_url, DecodedImage::Animated(make_anim()));
        for w in [120, 200, 240, 360] {
            cache.insert_test_texture(
                &bili_api::image_url_width(static_base, w),
                make_solid(120, 120, 120),
            );
        }

        let pics = DynFeedPics::new();
        let tile = PicTile::plain(0.0, 160, 0, 8.0);
        let spacer = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .height_request(1200)
            .build();
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        content.append(&pics);
        content.append(&tile);
        content.append(&spacer);

        // Disable overlay scrollbar fade-out timer so scrolled-out paint counts
        // measure only our GIF widgets.
        let scrolled = gtk4::ScrolledWindow::builder()
            .overlay_scrolling(false)
            .vexpand(true)
            .hexpand(true)
            .child(&content)
            .build();
        let win = gtk4::Window::builder()
            .default_width(400)
            .default_height(300)
            .child(&scrolled)
            .build();
        win.present();
        run(100);

        let gif_pic = vec![DynPic {
            url: format!("{gif_url}@360w.jpg"),
            width: 200,
            height: 200,
        }];
        pics.set_pics(&gif_pic, &cache);
        run(260);

        let (playing, f1) = pics.first_cell_gif_state();
        assert!(playing, "GIF must play in viewport");
        let active_paints = count_paints(&win, 220);
        let (_, f2) = pics.first_cell_gif_state();
        assert!(active_paints > 0, "visible GIF must trigger redraws");
        assert_ne!(f1, f2, "GIF frame index must advance while visible");

        // Scroll out of viewport -> stops immediately and paints 0 over 1.2s.
        scrolled.vadjustment().set_value(900.0);
        run(200);
        let (playing, f_out_start) = pics.first_cell_gif_state();
        assert!(!playing, "GIF scrolled out of viewport must stop");
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "off-screen GIF must produce 0 paints over 1.2s"
        );
        assert_eq!(pics.first_cell_gif_state().1, f_out_start);

        // Scroll back into viewport -> resumes automatically.
        scrolled.vadjustment().set_value(0.0);
        run(220);
        assert!(
            pics.first_cell_gif_state().0,
            "GIF scrolled back into viewport must resume"
        );

        // Clear (unbind) -> stops immediately and paints 0 over 1.2s.
        pics.clear();
        run(200);
        assert!(!pics.first_cell_gif_state().0);
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "cleared DynFeedPics must produce 0 paints over 1.2s"
        );

        // Unmap (hide) -> stops immediately and paints 0 over 1.2s.
        pics.set_pics(&gif_pic, &cache);
        run(200);
        assert!(pics.first_cell_gif_state().0);
        pics.set_visible(false);
        run(200);
        assert!(!pics.first_cell_gif_state().0, "unmapped GIF must stop");
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "hidden GIF must produce 0 paints over 1.2s"
        );

        // Static image -> never arms timers and paints 0 over 1.2s.
        pics.set_visible(true);
        pics.set_pics(
            &[DynPic {
                url: static_base.to_owned(),
                width: 200,
                height: 200,
            }],
            &cache,
        );
        run(220);
        assert!(!pics.first_cell_gif_state().0);
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "static picture must produce 0 paints over 1.2s"
        );

        // -----------------------------------------------------------------
        // 2. PicTile: unknown-ratio set_image + scroll-out gate
        // -----------------------------------------------------------------
        pics.set_visible(false);
        tile.set_image(DecodedImage::Animated(make_anim()));
        run(240);
        let (tile_playing, tf1) = tile.gif_state();
        assert!(tile_playing, "PicTile GIF must play when visible");
        run(200);
        assert_ne!(tf1, tile.gif_state().1, "PicTile GIF frame must advance");

        scrolled.vadjustment().set_value(900.0);
        run(200);
        assert!(!tile.gif_state().0, "off-screen PicTile GIF must stop");
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "off-screen PicTile GIF must produce 0 paints over 1.2s"
        );
        win.close();
        run(60);

        // -----------------------------------------------------------------
        // 3. ImageViewer: playback, zoom without upgrade, switch/close stop
        // -----------------------------------------------------------------
        let viewer = ImageViewer::new(client);
        let overlay = gtk4::Overlay::new();
        let bg = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        overlay.set_child(Some(&bg));
        overlay.add_overlay(viewer.widget());
        let viewer_win = gtk4::Window::builder()
            .default_width(500)
            .default_height(400)
            .child(&overlay)
            .build();
        viewer_win.present();
        run(100);

        let viewer_pics: Rc<[DynPic]> = Rc::from(vec![
            DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/anim.gif".to_owned(),
                width: 400,
                height: 400,
            },
            DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/still.jpg".to_owned(),
                width: 400,
                height: 400,
            },
        ]);
        viewer.open(viewer_pics, 0);
        viewer.seed_test_images(vec![
            (0, DecodedImage::Animated(make_anim()), u32::MAX),
            (1, DecodedImage::Static(make_solid(180, 180, 180)), 480),
        ]);
        run(240);

        let (v_playing, vf1, _, _) = viewer.test_gif_state();
        assert!(v_playing, "GIF must play in ImageViewer");
        assert!(
            count_paints(&viewer_win, 220) > 0,
            "playing GIF in ImageViewer must redraw"
        );
        let (_, vf2, _, _) = viewer.test_gif_state();
        assert_ne!(vf1, vf2, "ImageViewer GIF frame must advance");

        // Zoom keeps playing and never queues a @{w}w.jpg upgrade fetch.
        viewer.test_zoom_in();
        let (v_playing, vf3, zoom_pct, has_pending) = viewer.test_gif_state();
        assert_eq!(zoom_pct, 125);
        assert!(
            !has_pending,
            "GIF zoom must not queue a scaled jpg upgrade fetch"
        );
        assert!(v_playing);
        run(200);
        assert_ne!(vf3, viewer.test_gif_state().1);

        // Switching to a static picture immediately stops playback (0 paints over 1.2s).
        viewer.test_step(1);
        run(320);
        assert!(!viewer.test_gif_state().0);
        assert_eq!(
            count_paints(&viewer_win, 1200),
            0,
            "switching viewer to static picture must produce 0 paints over 1.2s"
        );

        // Switching back to GIF resumes, then close() stops (0 paints over 1.2s).
        viewer.test_step(-1);
        run(200);
        assert!(viewer.test_gif_state().0);
        viewer.close();
        run(320);
        assert!(!viewer.test_gif_state().0);
        assert_eq!(
            count_paints(&viewer_win, 1200),
            0,
            "closed ImageViewer must produce 0 paints over 1.2s"
        );

        viewer_win.close();
        run(60);
    }
}
