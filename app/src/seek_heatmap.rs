//! Static, non-interactive playback activity behind the native seek scale.
//! Network work is target-driven; geometry is cached independently of position.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{Client, VideoHeatmap};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene, gsk};

use crate::seek_chapters::{ChapterTicks, tick_geometry};

/// Sample seconds are mapped to CID seconds, never stretched to array length.
/// Each pixel bucket retains its extrema in source order to preserve peaks.
fn curve_points(data: &VideoHeatmap, duration: f64, width: i32, radius: f64) -> Vec<(f64, f64)> {
    if !duration.is_finite() || duration <= 0.0 || width <= 0 {
        return Vec::new();
    }
    let span = (width as f64 - 2.0 * radius).max(0.0);
    if span <= 0.0 {
        return Vec::new();
    }
    let step = data.step_sec();
    let values = data.values();
    let mut samples = Vec::new();
    for (i, &value) in values.iter().enumerate() {
        let time = i as f64 * step;
        if time > duration {
            let previous = values[i - 1];
            let fraction = (duration - (i - 1) as f64 * step) / step;
            samples.push((duration, previous + (value - previous) * fraction));
            break;
        }
        samples.push((time, value));
    }
    let end = (values.len() as f64 * step).min(duration);
    if let Some(&(time, value)) = samples.last()
        && time < end
    {
        samples.push((end, value));
    }
    let max = samples.iter().map(|p| p.1).fold(0.0_f64, f64::max);
    if samples.len() < 2 || max <= 0.0 {
        return Vec::new();
    }
    let points: Vec<_> = samples
        .into_iter()
        .map(|(t, value)| (radius + t / duration * span, value / max))
        .collect();
    let mut output = Vec::new();
    let mut start = 0;
    while start < points.len() {
        let bucket = points[start].0.floor();
        let mut end = start + 1;
        while end < points.len() && points[end].0.floor() == bucket {
            end += 1;
        }
        let mut min = start;
        let mut max = start;
        for i in start..end {
            if points[i].1 < points[min].1 {
                min = i;
            }
            if points[i].1 > points[max].1 {
                max = i;
            }
        }
        // Keep both timeline endpoints, even when they share an extrema bucket.
        for index in [start, min.min(max), min.max(max), end - 1] {
            if output.last() != Some(&points[index]) {
                output.push(points[index]);
            }
        }
        start = end;
    }
    output
}

#[derive(Clone, PartialEq)]
struct RenderKey {
    width: i32,
    height: i32,
    color: gdk::RGBA,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SeekHeatmap {
        pub(super) data: RefCell<Option<VideoHeatmap>>,
        pub(super) duration: Cell<f64>,
        pub(super) fullscreen: Cell<bool>,
        pub(super) dragging: Cell<bool>,
        pub(super) cache: RefCell<Option<(RenderKey, gsk::RenderNode)>>,
        // Kept in every build: ui_audit's struct scanner does not handle cfg fields.
        pub(super) builds: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SeekHeatmap {
        type ParentType = gtk4::Widget;
        type Type = super::SeekHeatmap;
        const NAME: &'static str = "BilinuxSeekHeatmap";
    }

    impl ObjectImpl for SeekHeatmap {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_can_focus(false);
            obj.set_focusable(false);
            obj.set_hexpand(true);
            obj.set_vexpand(false);
            obj.add_css_class("bilinux-osd-heatmap");
        }
    }

    impl WidgetImpl for SeekHeatmap {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let key = RenderKey {
                width: obj.width(),
                height: obj.height(),
                color: obj.color(),
            };
            if key.width <= 0 || key.height <= 0 {
                return;
            }
            if let Some((cached, node)) = self.cache.borrow().as_ref()
                && cached == &key
            {
                snapshot.append_node(node);
                return;
            }
            let data = self.data.borrow();
            let Some(data) = data.as_ref() else {
                return;
            };
            let geom = tick_geometry(self.fullscreen.get(), self.dragging.get());
            let points = curve_points(data, self.duration.get(), key.width, geom.slider_r as f64);
            if points.is_empty() {
                return;
            }
            let extra = curve_height(self.fullscreen.get()) as f64;
            // The scale starts below the extra curve space. Its native track
            // is vertically centered in the remaining, unchanged hit target.
            let baseline = extra + (key.height as f64 - extra - geom.track_h as f64) * 0.5;
            let cached = gtk4::Snapshot::new();
            {
                let cr = cached.append_cairo(&graphene::Rect::new(
                    0.0,
                    0.0,
                    key.width as f32,
                    key.height as f32,
                ));
                cr.move_to(points[0].0, baseline);
                for &(x, value) in &points {
                    cr.line_to(x, baseline - value * extra);
                }
                cr.line_to(points.last().unwrap().0, baseline);
                cr.close_path();
                cr.set_source_rgba(
                    key.color.red() as f64,
                    key.color.green() as f64,
                    key.color.blue() as f64,
                    0.32,
                );
                let _ = cr.fill();
            }
            if let Some(node) = cached.to_node() {
                snapshot.append_node(&node);
                *self.cache.borrow_mut() = Some((key, node));
                self.builds.set(self.builds.get() + 1);
            }
        }
    }
}

glib::wrapper! {
    pub struct SeekHeatmap(ObjectSubclass<imp::SeekHeatmap>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

fn curve_height(fullscreen: bool) -> i32 {
    if fullscreen { 18 } else { 12 }
}

impl SeekHeatmap {
    fn new() -> Self {
        glib::Object::new()
    }

    fn invalidate(&self) {
        self.imp().cache.borrow_mut().take();
        self.queue_draw();
    }

    fn set_duration(&self, duration: Option<f64>) -> bool {
        let duration = duration
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(0.0);
        let changed = self.imp().duration.replace(duration) != duration;
        if changed {
            self.invalidate();
        }
        changed
    }
}

#[derive(Default)]
struct RequestState {
    target: Option<(u64, u64)>,
    generation: u64,
    identity: u64,
    alive: bool,
}

impl RequestState {
    fn accepts(&self, generation: u64, client: &Client) -> bool {
        self.alive && self.generation == generation && self.identity == client.identity_generation()
    }
}

pub(crate) struct HeatmapController {
    pub(crate) widget: SeekHeatmap,
    scale: gtk4::Scale,
    chapters: ChapterTicks,
    state: RefCell<RequestState>,
    pending: RefCell<Option<tokio::task::AbortHandle>>,
    ready: Cell<bool>,
}

impl HeatmapController {
    pub(crate) fn new(scale: &gtk4::Scale, chapters: &ChapterTicks) -> Rc<Self> {
        Rc::new(Self {
            widget: SeekHeatmap::new(),
            scale: scale.clone(),
            chapters: chapters.clone(),
            state: RefCell::new(RequestState {
                alive: true,
                ..Default::default()
            }),
            pending: RefCell::new(None),
            ready: Cell::new(false),
        })
    }

    pub(crate) fn set_target(self: &Rc<Self>, client: Client, target: Option<(u64, u64)>) {
        let identity = client.identity_generation();
        let generation = {
            let mut state = self.state.borrow_mut();
            if !state.alive || (state.target == target && state.identity == identity) {
                return;
            }
            state.target = target;
            state.identity = identity;
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        self.abort();
        self.file_pending();
        self.set_data(None);
        let Some((aid, cid)) = target else {
            return;
        };
        let request_client = client.clone();
        // Submit now so identity scoping occurs at the action, before GTK yields.
        let handle =
            crate::runtime::spawn(async move { request_client.video_heatmap(aid, cid).await });
        *self.pending.borrow_mut() = Some(handle.abort_handle());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle.await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            // Optional metadata errors never block playback or produce toasts.
            this.complete(
                generation,
                &client,
                result.ok().and_then(Result::ok).flatten(),
            );
        });
    }

    fn complete(&self, generation: u64, client: &Client, data: Option<VideoHeatmap>) {
        if !self.state.borrow().accepts(generation, client) {
            return;
        }
        self.pending.borrow_mut().take();
        self.set_data(data);
    }

    #[cfg(test)]
    pub(crate) fn test_duration(&self) -> f64 {
        self.widget.imp().duration.get()
    }

    #[cfg(test)]
    pub(crate) fn test_data(&self) -> Option<VideoHeatmap> {
        self.widget.imp().data.borrow().clone()
    }

    fn set_data(&self, data: Option<VideoHeatmap>) {
        if *self.widget.imp().data.borrow() == data {
            return;
        }
        *self.widget.imp().data.borrow_mut() = data;
        self.widget.invalidate();
        self.sync_layout();
    }

    pub(crate) fn file_pending(&self) {
        self.ready.set(false);
        self.widget.set_duration(None);
        self.sync_layout();
    }

    pub(crate) fn file_loaded(&self, duration: Option<f64>) {
        self.ready.set(true);
        self.sync_duration(duration);
    }

    pub(crate) fn sync_duration(&self, duration: Option<f64>) {
        if self.ready.get() && self.widget.set_duration(duration) {
            self.sync_layout();
        }
    }

    pub(crate) fn set_fullscreen(&self, on: bool) {
        if self.widget.imp().fullscreen.replace(on) != on {
            self.widget.invalidate();
            self.sync_layout();
        }
    }

    pub(crate) fn set_dragging(&self, on: bool) {
        if self.widget.imp().dragging.replace(on) != on {
            self.widget.invalidate();
        }
    }

    fn sync_layout(&self) {
        let show =
            self.widget.imp().data.borrow().is_some() && self.widget.imp().duration.get() > 0.0;
        let margin = if show {
            curve_height(self.widget.imp().fullscreen.get())
        } else {
            0
        };
        for widget in [
            self.scale.upcast_ref::<gtk4::Widget>(),
            self.chapters.upcast_ref(),
        ] {
            if widget.margin_top() != margin {
                widget.set_margin_top(margin);
            }
        }
    }

    fn abort(&self) {
        if let Some(handle) = self.pending.borrow_mut().take() {
            handle.abort();
        }
    }

    pub(crate) fn teardown(&self) {
        self.state.borrow_mut().alive = false;
        self.abort();
        self.file_pending();
        self.set_data(None);
    }
}

impl Drop for HeatmapController {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_mapping_clipping_and_tail() {
        let data = VideoHeatmap::new(3.0, vec![0.0, 2.0, 1.0]).unwrap();
        let points = curve_points(&data, 8.0, 92, 6.0);
        assert_eq!(points[0], (6.0, 0.0));
        assert!(points.contains(&(36.0, 1.0)));
        assert_eq!(points.last(), Some(&(86.0, 0.5)));
        let clipped = curve_points(&data, 4.0, 92, 6.0);
        assert_eq!(clipped.last().unwrap().0, 86.0);
        assert!((clipped.last().unwrap().1 - 5.0 / 6.0).abs() < 1e-9);
        let short = curve_points(&data, 100.0, 112, 6.0);
        assert_eq!(short.last().unwrap().0, 15.0);
        for duration in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(curve_points(&data, duration, 100, 6.0).is_empty());
        }
    }

    #[test]
    fn pixel_buckets_keep_peaks_with_bounded_output() {
        let mut values = vec![1.0; 20_000];
        values[1001] = 100.0;
        let data = VideoHeatmap::new(1.0, values).unwrap();
        let points = curve_points(&data, 20_000.0, 60, 6.0);
        assert!(points.iter().any(|p| p.1 == 1.0));
        assert!(points.len() <= 4 * 60);
        assert!(points.windows(2).all(|p| p[0].0 <= p[1].0));
    }

    #[test]
    fn stale_generation_account_and_teardown_rejected() {
        let client = Client::new(Default::default()).unwrap();
        let mut state = RequestState {
            target: Some((1, 2)),
            generation: 3,
            identity: client.identity_generation(),
            alive: true,
        };
        assert!(state.accepts(3, &client));
        assert!(!state.accepts(1, &client)); // A -> B -> A
        state.identity += 1;
        assert!(!state.accepts(3, &client));
        state.identity = client.identity_generation();
        state.alive = false;
        assert!(!state.accepts(3, &client));
    }

    #[test]
    #[ignore = "needs Xvfb + isolated config"]
    fn heatmap_controller_geometry_cache_and_lifecycle() {
        gtk4::test_synced(|| {
            libadwaita::init().unwrap();
            crate::theme::install();
            let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 100.0, 1.0);
            let chapters = ChapterTicks::new();
            let heatmap = HeatmapController::new(&scale, &chapters);
            let overlay = gtk4::Overlay::new();
            overlay.set_child(Some(&heatmap.widget));
            overlay.add_overlay(&scale);
            overlay.set_measure_overlay(&scale, true);
            overlay.add_overlay(&chapters);
            let provider = gtk4::CssProvider::new();
            provider.load_from_string(crate::pages::player::CSS);
            gtk4::style_context_add_provider_for_display(
                &gdk::Display::default().unwrap(),
                &provider,
                crate::theme::APP_STYLE_PRIORITY,
            );
            let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            root.add_css_class("bilinux-osd");
            root.append(&overlay);
            let win = gtk4::Window::builder()
                .child(&root)
                .default_width(300)
                .build();
            win.present();
            let settle = crate::pages::settings::tests::settle;
            settle(50);
            let base_height = overlay.height();
            assert!(!heatmap.widget.can_target());
            assert!(!heatmap.widget.is_focusable());
            let data = VideoHeatmap::new(3.0, vec![0.0, 2.0, 1.0]).unwrap();
            heatmap.set_data(Some(data.clone()));
            assert_eq!(
                scale.margin_top(),
                0,
                "data alone cannot use the previous duration"
            );
            heatmap.sync_duration(Some(8.0));
            assert_eq!(scale.margin_top(), 0, "FileLoaded gate is required");
            heatmap.file_loaded(Some(8.0));
            settle(50);
            assert_eq!(scale.margin_top(), 12);
            assert!(overlay.height() >= base_height + 12);
            let scale_bounds = scale.compute_bounds(&overlay).unwrap();
            assert!((scale_bounds.y() - 12.0).abs() <= 1.0);
            assert!(scale_bounds.height() >= 24.0);
            heatmap.widget.imp().snapshot(&gtk4::Snapshot::new());
            let builds = heatmap.widget.imp().builds.get();
            for _ in 0..20 {
                heatmap.sync_duration(Some(8.0));
                heatmap.widget.imp().snapshot(&gtk4::Snapshot::new());
            }
            assert_eq!(
                heatmap.widget.imp().builds.get(),
                builds,
                "unchanged input reuses render node"
            );
            assert!(heatmap.widget.imp().cache.borrow().is_some());
            heatmap.set_dragging(true);
            assert!(heatmap.widget.imp().cache.borrow().is_none());
            heatmap.set_fullscreen(true);
            assert_eq!(scale.margin_top(), 18);
            heatmap.file_pending();
            assert_eq!(scale.margin_top(), 0);
            heatmap.file_loaded(Some(8.0));
            assert_eq!(scale.margin_top(), 18);
            root.add_css_class("bilinux-osd-fullscreen");
            for scheme in [
                libadwaita::ColorScheme::ForceLight,
                libadwaita::ColorScheme::ForceDark,
            ] {
                libadwaita::StyleManager::default().set_color_scheme(scheme);
                for (style, palette) in [
                    (
                        crate::appearance::UiStyle::Bilinux,
                        crate::appearance::PaletteMode::Design,
                    ),
                    (
                        crate::appearance::UiStyle::Bilinux,
                        crate::appearance::PaletteMode::System,
                    ),
                    (
                        crate::appearance::UiStyle::System,
                        crate::appearance::PaletteMode::System,
                    ),
                ] {
                    crate::theme::apply_appearance(style, palette);
                    for width in [240, 640, 1280] {
                        win.set_default_size(width, -1);
                        settle(30);
                        let scale_bounds = scale.compute_bounds(&overlay).unwrap();
                        let curve_bounds = heatmap.widget.compute_bounds(&overlay).unwrap();
                        assert!((scale_bounds.x() - curve_bounds.x()).abs() <= 1.0);
                        assert!((scale_bounds.width() - curve_bounds.width()).abs() <= 1.0);
                        assert!((scale_bounds.y() - 18.0).abs() <= 1.0);
                        assert!(scale_bounds.height() >= 34.0);
                        // The curve is an underlay: native scale/slider receives picks.
                        let picked = overlay
                            .pick(
                                40.0,
                                18.0 + scale_bounds.height() as f64 * 0.5,
                                gtk4::PickFlags::DEFAULT,
                            )
                            .unwrap();
                        assert!(picked == scale || picked.is_ancestor(&scale));
                        heatmap.widget.imp().snapshot(&gtk4::Snapshot::new());
                        let cache = heatmap.widget.imp().cache.borrow();
                        assert_eq!(cache.as_ref().unwrap().0.color, heatmap.widget.color());
                    }
                }
            }
            heatmap.set_data(None);
            assert_eq!(scale.margin_top(), 0);

            // A completed network result can already be queued when abort runs.
            // The independent generation rejects both the first A and B on A2.
            let client = Client::new(Default::default()).unwrap();
            *heatmap.state.borrow_mut() = RequestState {
                target: Some((1, 2)),
                generation: 3,
                identity: client.identity_generation(),
                alive: true,
            };
            heatmap.complete(1, &client, Some(data.clone()));
            heatmap.complete(2, &client, Some(data.clone()));
            assert!(heatmap.test_data().is_none());
            heatmap.complete(3, &client, Some(data));
            assert!(heatmap.test_data().is_some());
            heatmap.complete(3, &client, None);
            assert!(
                heatmap.test_data().is_none(),
                "failure clears optional data"
            );
            heatmap.teardown();
            heatmap.complete(3, &client, VideoHeatmap::new(3.0, vec![1.0, 2.0]));
            assert!(heatmap.test_data().is_none());
            win.destroy();
        });
    }

    #[test]
    #[ignore = "needs Xvfb; held localhost requests only"]
    fn heatmap_pending_requests_cancel_and_a_b_a_generations() {
        gtk4::test_synced(|| {
            libadwaita::init().unwrap();
            use crate::vod::playback::tests::LocalMock;
            use serde_json::json;
            use std::sync::atomic::Ordering;
            let (server, release) = LocalMock::with_held_response(
                vec![(
                    "/pbp/data",
                    vec![json!({
                        "modules":[{"name":"pbp","params":{"data":{"step_sec":3,"events":{"default":[1,2]}}}}]
                    })],
                )],
                "/pbp/data",
            );
            let client = server.client();
            let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 100.0, 1.0);
            let heatmap = HeatmapController::new(&scale, &ChapterTicks::new());
            let settle = crate::pages::settings::tests::settle;
            let wait = |condition: &dyn Fn() -> bool| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while !condition() && std::time::Instant::now() < deadline {
                    settle(5);
                }
                assert!(condition(), "bounded held metadata request");
            };
            heatmap.set_target(client.clone(), Some((4001, 5001)));
            wait(&|| server.count("/pbp/data") == 1);
            let first = heatmap.state.borrow().generation;
            assert!(heatmap.pending.borrow().is_some());
            heatmap.set_target(client.clone(), Some((4001, 5002)));
            let second = heatmap.state.borrow().generation;
            heatmap.set_target(client.clone(), Some((4001, 5001)));
            let third = heatmap.state.borrow().generation;
            assert_eq!(second, first + 1);
            assert_eq!(third, second + 1);
            heatmap.complete(first, &client, VideoHeatmap::new(3.0, vec![9.0, 8.0]));
            heatmap.complete(second, &client, VideoHeatmap::new(3.0, vec![7.0, 6.0]));
            assert!(heatmap.test_data().is_none());
            release.store(true, Ordering::Release);
            wait(&|| heatmap.test_data().is_some());
            assert_eq!(heatmap.test_data().unwrap().values(), [1.0, 2.0]);
            assert!(heatmap.pending.borrow().is_none());
            let count = server.count("/pbp/data");
            heatmap.set_target(client.clone(), Some((4001, 5001)));
            settle(20);
            assert_eq!(
                server.count("/pbp/data"),
                count,
                "same target is not refreshed"
            );
            release.store(false, Ordering::Release);
            heatmap.set_target(client, Some((4001, 5002)));
            wait(&|| server.count("/pbp/data") == count + 1);
            assert!(heatmap.pending.borrow().is_some());
            heatmap.teardown();
            assert!(heatmap.pending.borrow().is_none());
            release.store(true, Ordering::Release);
            settle(20);
            assert!(heatmap.test_data().is_none());
        });
    }
}
