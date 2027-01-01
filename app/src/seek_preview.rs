//! Pointer-driven timeline thumbnails. Never reads or seeks the media player.

use crate::cover_cache::LruCache;
use crate::seek_chapters::tick_geometry;
use bili_api::{Client, StoryboardFrame, VideoStoryboard};
use gtk4::{gdk, glib, graphene, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

const SHEET_BYTES: usize = 16 * 1024 * 1024;
const CACHE_BYTES: usize = 24 * 1024 * 1024;

fn sheet_divisor((w, h): (u32, u32)) -> u32 {
    if u64::from(w) * u64::from(h) * 4 > SHEET_BYTES as u64 {
        2
    } else {
        1
    }
}

fn texture_frame(data: &VideoStoryboard, time: f64) -> Option<StoryboardFrame> {
    let mut frame = data.frame_at(time)?;
    let divisor = sheet_divisor(data.sheet_size());
    if !frame.width.is_multiple_of(divisor) || !frame.height.is_multiple_of(divisor) {
        return None;
    }
    frame.x /= divisor;
    frame.y /= divisor;
    frame.width /= divisor;
    frame.height /= divisor;
    Some(frame)
}

// The permit belongs to the blocking closure, whose lifetime can outlast its
// cancelled async caller. Acquire before download to bound the whole pipeline.
async fn load_sheet<B, T>(
    gate: Arc<tokio::sync::Semaphore>,
    download: impl std::future::Future<Output = Option<B>>,
    decode: impl FnOnce(B) -> Option<T> + Send + 'static,
) -> Option<T>
where
    B: Send + 'static,
    T: Send + 'static,
{
    let permit = gate.acquire_owned().await.ok()?;
    let bytes = download.await?;
    crate::runtime::spawn_blocking(move || {
        let _permit = permit;
        decode(bytes)
    })
    .await
    .ok()?
}

type PendingSheet = (usize, u64, tokio::task::AbortHandle);

pub(crate) struct SeekPreview {
    pub(crate) root: gtk4::Fixed,
    card: gtk4::Box,
    picture: gtk4::Picture,
    label: gtk4::Label,
    overlay: glib::WeakRef<gtk4::Overlay>,
    scale: gtk4::Scale,
    client: RefCell<Option<Client>>,
    target: Cell<Option<(u64, u64)>>,
    identity: Cell<u64>,
    generation: Cell<u64>,
    alive: Cell<bool>,
    requested: Cell<bool>,
    metadata_pending: RefCell<Option<tokio::task::AbortHandle>>,
    sheet_pending: RefCell<Option<PendingSheet>>,
    sheet_serial: Cell<u64>,
    sheet_gate: Arc<tokio::sync::Semaphore>,
    data: RefCell<Option<Arc<VideoStoryboard>>>,
    cache: RefCell<LruCache<usize, gdk::Texture>>,
    failed: RefCell<HashSet<usize>>,
    painted: RefCell<Option<(StoryboardFrame, gdk::Texture)>>,
    duration: Cell<f64>,
    ready: Cell<bool>,
    fullscreen: Cell<bool>,
    osd_visible: Cell<bool>,
    hover: Cell<Option<f64>>,
    dragging: Cell<bool>,
    drag_target: Cell<Option<f64>>,
    position: Cell<Option<(i32, i32)>>,
}

fn hover_seconds(x: f64, width: i32, duration: f64, radius: f64) -> Option<f64> {
    let span = width as f64 - radius * 2.0;
    (x.is_finite() && duration.is_finite() && duration > 0.0 && span > 0.0)
        .then(|| ((x - radius) / span).clamp(0.0, 1.0) * duration)
}

fn card_position(
    anchor: f64,
    scale_y: f64,
    width: i32,
    height: i32,
    card_w: i32,
    card_h: i32,
) -> Option<(i32, i32)> {
    if width < card_w + 16 || height < card_h + 16 || !anchor.is_finite() || !scale_y.is_finite() {
        return None;
    }
    Some((
        (anchor - card_w as f64 * 0.5)
            .round()
            .clamp(8.0, (width - card_w - 8) as f64) as i32,
        (scale_y - card_h as f64 - 8.0)
            .round()
            .clamp(8.0, (height - card_h - 8) as f64) as i32,
    ))
}

impl SeekPreview {
    pub(crate) fn new(scale: &gtk4::Scale, overlay: &gtk4::Overlay) -> Rc<Self> {
        let root = gtk4::Fixed::new();
        root.set_hexpand(true);
        root.set_vexpand(false);
        root.set_halign(gtk4::Align::Fill);
        root.set_valign(gtk4::Align::Fill);
        root.set_can_target(false);
        root.set_focusable(false);
        let picture = gtk4::Picture::new();
        picture.set_overflow(gtk4::Overflow::Hidden);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk4::ContentFit::Contain);
        picture.set_visible(false);
        let label = gtk4::Label::new(None);
        label.add_css_class("bilinux-osd-time");
        let card = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        card.add_css_class("bilinux-osd");
        card.add_css_class("bilinux-osd-seek-preview");
        card.append(&picture);
        card.append(&label);
        for widget in [
            card.upcast_ref::<gtk4::Widget>(),
            picture.upcast_ref(),
            label.upcast_ref(),
        ] {
            widget.set_can_target(false);
            widget.set_focusable(false);
        }
        card.set_visible(false);
        root.put(&card, 0.0, 0.0);
        overlay.add_overlay(&root);
        overlay.set_measure_overlay(&root, false);
        let this = Rc::new(Self {
            root,
            card,
            picture,
            label,
            overlay: overlay.downgrade(),
            scale: scale.clone(),
            client: RefCell::new(None),
            target: Cell::new(None),
            identity: Cell::new(0),
            generation: Cell::new(0),
            alive: Cell::new(true),
            requested: Cell::new(false),
            metadata_pending: RefCell::new(None),
            sheet_pending: RefCell::new(None),
            sheet_serial: Cell::new(0),
            sheet_gate: Arc::new(tokio::sync::Semaphore::new(1)),
            data: RefCell::new(None),
            cache: RefCell::new(LruCache::new(3, CACHE_BYTES)),
            failed: RefCell::new(HashSet::new()),
            painted: RefCell::new(None),
            duration: Cell::new(0.0),
            ready: Cell::new(false),
            fullscreen: Cell::new(false),
            osd_visible: Cell::new(false),
            hover: Cell::new(None),
            dragging: Cell::new(false),
            drag_target: Cell::new(None),
            position: Cell::new(None),
        });
        let motion = gtk4::EventControllerMotion::new();
        let weak = Rc::downgrade(&this);
        motion.connect_enter(move |_, x, _| {
            if let Some(this) = weak.upgrade() {
                this.hover_at(x);
            }
        });
        let weak = Rc::downgrade(&this);
        motion.connect_motion(move |_, x, _| {
            if let Some(this) = weak.upgrade() {
                this.hover_at(x);
            }
        });
        let weak = Rc::downgrade(&this);
        motion.connect_leave(move |_| {
            if let Some(this) = weak.upgrade() {
                this.leave();
            }
        });
        scale.add_controller(motion);
        let weak = Rc::downgrade(&this);
        scale.connect_unmap(move |_| {
            if let Some(this) = weak.upgrade() {
                this.hover.set(None);
                this.dismiss();
            }
        });
        this
    }

    pub(crate) fn set_target(self: &Rc<Self>, client: Client, target: Option<(u64, u64)>) {
        let identity = client.identity_generation();
        if !self.alive.get()
            || (self.target.get() == target
                && self.identity.get() == identity
                && self.client.borrow().is_some())
        {
            return;
        }
        let retained_duration =
            (self.target.get() == target && self.ready.get()).then_some(self.duration.get());
        self.abort_metadata();
        self.abort_sheet();
        self.generation.set(self.generation.get().wrapping_add(1));
        self.target.set(target);
        self.identity.set(identity);
        *self.client.borrow_mut() = Some(client);
        self.requested.set(false);
        self.data.borrow_mut().take();
        *self.cache.borrow_mut() = LruCache::new(3, CACHE_BYTES);
        self.failed.borrow_mut().clear();
        self.file_pending();
        self.clear_picture();
        if let Some(duration) = retained_duration {
            self.ready.set(true);
            self.duration.set(duration);
        }
    }

    fn accepts(&self, generation: u64, client: &Client) -> bool {
        self.alive.get()
            && self.generation.get() == generation
            && self.identity.get() == client.identity_generation()
    }

    fn ensure_metadata(self: &Rc<Self>) {
        if self.requested.get() {
            return;
        }
        let Some((aid, cid)) = self.target.get() else {
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        self.requested.set(true);
        let generation = self.generation.get();
        let request_client = client.clone();
        let handle =
            crate::runtime::spawn(async move { request_client.video_storyboard(aid, cid).await });
        *self.metadata_pending.borrow_mut() = Some(handle.abort_handle());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle.await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.accepts(generation, &client) {
                return;
            }
            this.metadata_pending.borrow_mut().take();
            *this.data.borrow_mut() = result.ok().and_then(Result::ok).flatten().map(Arc::new);
            this.refresh();
        });
    }

    pub(crate) fn file_pending(&self) {
        self.ready.set(false);
        self.duration.set(0.0);
        self.dismiss();
    }

    pub(crate) fn file_loaded(self: &Rc<Self>, duration: Option<f64>) {
        self.ready.set(true);
        self.sync_duration(duration);
    }

    pub(crate) fn sync_duration(self: &Rc<Self>, duration: Option<f64>) {
        let d = duration
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(0.0);
        if self.ready.get() && self.duration.replace(d) != d {
            self.refresh();
        }
    }

    pub(crate) fn set_fullscreen(self: &Rc<Self>, on: bool) {
        if self.fullscreen.replace(on) != on {
            self.dismiss();
        }
    }

    pub(crate) fn set_osd_visible(&self, on: bool) {
        self.osd_visible.set(on);
        if !on {
            self.hover.set(None);
            self.dismiss();
        }
    }

    pub(crate) fn begin_drag(&self) {
        self.dragging.set(true);
        self.drag_target.set(None);
    }

    pub(crate) fn show_drag(self: &Rc<Self>, target: f64) {
        if self.dragging.get() {
            self.drag_target.set(Some(target));
            self.refresh();
        }
    }

    pub(crate) fn end_drag(self: &Rc<Self>) {
        self.dragging.set(false);
        self.drag_target.set(None);
        self.refresh();
    }

    pub(crate) fn cancel_drag(&self) {
        self.dragging.set(false);
        self.drag_target.set(None);
        self.hover.set(None);
        self.dismiss();
    }

    fn hover_at(self: &Rc<Self>, x: f64) {
        self.hover.set(Some(x));
        self.refresh();
    }
    fn leave(self: &Rc<Self>) {
        self.hover.set(None);
        if !self.dragging.get() {
            self.dismiss();
        }
    }

    pub(crate) fn dismiss(&self) {
        if self.card.get_visible() {
            self.card.set_visible(false);
        }
        self.abort_sheet();
    }

    fn clear_picture(&self) {
        if self.painted.borrow().is_none()
            && self.picture.paintable().is_none()
            && !self.picture.get_visible()
        {
            return;
        }
        self.painted.borrow_mut().take();
        self.picture.set_paintable(None::<&gdk::Paintable>);
        self.picture.set_visible(false);
    }

    fn refresh(self: &Rc<Self>) {
        if !self.alive.get()
            || !self.scale.is_mapped()
            || !self.osd_visible.get()
            || !self.ready.get()
            || self.duration.get() <= 0.0
        {
            self.dismiss();
            return;
        }
        let radius = tick_geometry(self.fullscreen.get(), self.dragging.get()).slider_r as f64;
        let time = if self.dragging.get() {
            self.drag_target.get()
        } else {
            self.hover
                .get()
                .and_then(|x| hover_seconds(x, self.scale.width(), self.duration.get(), radius))
        };
        let Some(time) = time else {
            self.dismiss();
            return;
        };
        let current_client = self.client.borrow().clone();
        if let Some(client) = current_client
            && client.identity_generation() != self.identity.get()
        {
            self.set_target(client, self.target.get());
            return;
        }
        self.ensure_metadata();
        let text = crate::osd::format_time(time);
        if self.label.label().as_str() != text {
            self.label.set_label(&text);
        }
        let data = self.data.borrow().clone();
        let frame = data.as_ref().and_then(|d| texture_frame(d, time));
        if let (Some(data), Some(frame)) = (&data, frame) {
            let texture = self.cache.borrow_mut().get(&frame.sheet).cloned();
            if let Some(texture) = texture {
                if frame.x + frame.width <= texture.width() as u32
                    && frame.y + frame.height <= texture.height() as u32
                {
                    let same = self
                        .painted
                        .borrow()
                        .as_ref()
                        .is_some_and(|(f, t)| *f == frame && *t == texture);
                    if !same {
                        let snapshot = gtk4::Snapshot::new();
                        snapshot.push_clip(&graphene::Rect::new(
                            0.0,
                            0.0,
                            frame.width as f32,
                            frame.height as f32,
                        ));
                        snapshot.append_texture(
                            &texture,
                            &graphene::Rect::new(
                                -(frame.x as f32),
                                -(frame.y as f32),
                                texture.width() as f32,
                                texture.height() as f32,
                            ),
                        );
                        snapshot.pop();
                        let paintable = snapshot.to_paintable(Some(&graphene::Size::new(
                            frame.width as f32,
                            frame.height as f32,
                        )));
                        self.picture.set_paintable(paintable.as_ref());
                        *self.painted.borrow_mut() = Some((frame, texture));
                    }
                    self.picture.set_visible(true);
                } else {
                    self.clear_picture();
                }
            } else {
                self.clear_picture();
                self.request_sheet(data.clone(), frame.sheet);
            }
        } else {
            self.clear_picture();
        }
        let Some(overlay) = self.overlay.upgrade() else {
            self.dismiss();
            return;
        };
        let Some(bounds) = self.scale.compute_bounds(&overlay) else {
            self.dismiss();
            return;
        };
        let image_w =
            (if self.fullscreen.get() { 224 } else { 192 }).min((overlay.width() - 28).max(0));
        if image_w < 80 {
            self.dismiss();
            return;
        }
        let image_h = frame.map_or(0, |f| {
            (image_w as f64 * f.height as f64 / f.width as f64).round() as i32
        });
        if self.picture.width_request() != image_w || self.picture.height_request() != image_h {
            self.picture.set_size_request(image_w, image_h);
        }
        let content_w = if self.picture.get_visible() {
            image_w
        } else {
            self.label
                .measure(gtk4::Orientation::Horizontal, -1)
                .1
                .max(48)
        };
        if self.card.width_request() != content_w {
            self.card.set_size_request(content_w, -1);
        }
        // GtkFixed allocates the minimum requisition. A large sprite's
        // natural dimensions can exceed the actual, shrinkable picture.
        if !self.card.get_visible() {
            self.card.set_visible(true);
        }
        let outer_w = self.card.measure(gtk4::Orientation::Horizontal, -1).0;
        let card_h = self.card.measure(gtk4::Orientation::Vertical, outer_w).0;
        let anchor = bounds.x() as f64
            + if self.dragging.get() {
                radius
                    + (time / self.duration.get()).clamp(0.0, 1.0)
                        * (self.scale.width() as f64 - 2.0 * radius).max(0.0)
            } else {
                self.hover.get().unwrap_or_default()
            };
        let Some(position) = card_position(
            anchor,
            bounds.y() as f64,
            overlay.width(),
            overlay.height(),
            outer_w,
            card_h,
        ) else {
            self.dismiss();
            return;
        };
        if self.position.replace(Some(position)) != Some(position) {
            self.root
                .move_(&self.card, position.0 as f64, position.1 as f64);
        }
    }

    fn request_sheet(self: &Rc<Self>, data: Arc<VideoStoryboard>, sheet: usize) {
        if self.sheet_pending.borrow().is_some() || self.failed.borrow().contains(&sheet) {
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let generation = self.generation.get();
        let serial = self.sheet_serial.get().wrapping_add(1);
        self.sheet_serial.set(serial);
        let request_client = client.clone();
        let size = data.sheet_size();
        let divisor = sheet_divisor(size);
        let gate = self.sheet_gate.clone();
        let handle = crate::runtime::spawn(async move {
            load_sheet(
                gate,
                async move {
                    request_client
                        .video_storyboard_image(&data, sheet)
                        .await
                        .ok()
                },
                move |bytes| {
                    crate::gif_decode::decode_storyboard_texture(bytes, size, divisor, SHEET_BYTES)
                },
            )
            .await
        });
        *self.sheet_pending.borrow_mut() = Some((sheet, serial, handle.abort_handle()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle.await.ok().flatten();
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.accepts(generation, &client) || this.sheet_serial.get() != serial {
                return;
            }
            this.sheet_pending.borrow_mut().take();
            match result.filter(|t| {
                t.width() > 0
                    && t.height() > 0
                    && t.width() as u32 == size.0 / divisor
                    && t.height() as u32 <= size.1 / divisor
            }) {
                Some(texture) => {
                    let bytes = texture.width() as usize * texture.height() as usize * 4;
                    this.cache.borrow_mut().insert(sheet, texture, bytes);
                }
                None => {
                    this.failed.borrow_mut().insert(sheet);
                }
            }
            this.refresh();
        });
    }

    fn abort_metadata(&self) {
        if let Some(handle) = self.metadata_pending.borrow_mut().take() {
            handle.abort();
        }
    }
    fn abort_sheet(&self) {
        if let Some((_, _, handle)) = self.sheet_pending.borrow_mut().take() {
            self.sheet_serial
                .set(self.sheet_serial.get().wrapping_add(1));
            handle.abort();
        }
    }
    pub(crate) fn teardown(&self) {
        self.alive.set(false);
        self.generation.set(self.generation.get().wrapping_add(1));
        self.abort_metadata();
        self.dismiss();
        self.clear_picture();
        self.data.borrow_mut().take();
        *self.cache.borrow_mut() = LruCache::new(3, CACHE_BYTES);
        if let Some(overlay) = self.overlay.upgrade()
            && self.root.parent().is_some()
        {
            overlay.remove_overlay(&self.root);
        }
    }

    #[cfg(test)]
    pub(crate) fn test_target(&self) -> Option<(u64, u64)> {
        self.target.get()
    }

    #[cfg(test)]
    pub(crate) fn test_assert_hover_visible(self: &Rc<Self>) {
        self.hover_at(self.scale.width() as f64 * 0.3);
        assert!(
            self.card.is_visible(),
            "normal page preview: alive={} mapped={} osd={} ready={} duration={} target={:?}",
            self.alive.get(),
            self.scale.is_mapped(),
            self.osd_visible.get(),
            self.ready.get(),
            self.duration.get(),
            self.target.get()
        );
    }
}
impl Drop for SeekPreview {
    fn drop(&mut self) {
        self.abort_metadata();
        self.abort_sheet();
        if let Some(overlay) = self.overlay.upgrade()
            && self.root.parent().is_some()
        {
            overlay.remove_overlay(&self.root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pointer_mapping_and_card_edges_follow_the_native_track() {
        assert_eq!(hover_seconds(6.0, 112, 30.0, 6.0), Some(0.0));
        assert_eq!(hover_seconds(56.0, 112, 30.0, 6.0), Some(15.0));
        assert_eq!(hover_seconds(200.0, 112, 30.0, 6.0), Some(30.0));
        assert!(hover_seconds(f64::NAN, 112, 30.0, 6.0).is_none());
        assert!(hover_seconds(10.0, 12, 30.0, 6.0).is_none());
        assert_eq!(
            card_position(0.0, 300.0, 800, 400, 204, 140),
            Some((8, 152))
        );
        assert_eq!(
            card_position(800.0, 300.0, 800, 400, 204, 140),
            Some((588, 152))
        );
        assert!(card_position(0.0, 20.0, 100, 40, 204, 140).is_none());
    }
    #[test]
    fn cancelled_sheet_decode_holds_pipeline_permit_until_completion() {
        crate::runtime::handle().block_on(async {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::time::Duration;
            let gate = Arc::new(tokio::sync::Semaphore::new(1));
            let active = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let count = active.clone();
            let maximum = peak.clone();
            let first =
                crate::runtime::spawn(load_sheet(gate.clone(), async { Some(1) }, move |value| {
                    maximum.fetch_max(count.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                    count.fetch_sub(1, Ordering::SeqCst);
                    Some(value)
                }));
            tokio::time::timeout(Duration::from_secs(3), started_rx)
                .await
                .unwrap()
                .unwrap();
            first.abort();
            assert!(
                first.await.is_err(),
                "old decoded image cannot be delivered"
            );
            let downloads = Arc::new(AtomicUsize::new(0));
            let downloaded = downloads.clone();
            let count = active.clone();
            let maximum = peak.clone();
            let second = crate::runtime::spawn(load_sheet(
                gate.clone(),
                async move {
                    downloaded.fetch_add(1, Ordering::SeqCst);
                    Some(2)
                },
                move |value| {
                    maximum.fetch_max(count.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    count.fetch_sub(1, Ordering::SeqCst);
                    Some(value)
                },
            ));
            let cancelled_download = downloads.clone();
            let waiting = crate::runtime::spawn(load_sheet(
                gate,
                async move {
                    cancelled_download.fetch_add(100, Ordering::SeqCst);
                    Some(3)
                },
                Some,
            ));
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(
                downloads.load(Ordering::SeqCst),
                0,
                "new download waits for old decoder"
            );
            waiting.abort();
            assert!(waiting.await.is_err());
            release_tx.send(()).unwrap();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(3), second)
                    .await
                    .unwrap()
                    .unwrap(),
                Some(2)
            );
            assert_eq!(downloads.load(Ordering::SeqCst), 1);
            assert_eq!(peak.load(Ordering::SeqCst), 1);
        });
    }

    fn install_preview_theme() {
        crate::theme::install();
        let provider = gtk4::CssProvider::new();
        provider.load_from_string(crate::pages::player::CSS);
        gtk4::style_context_add_provider_for_display(
            &gdk::Display::default().unwrap(),
            &provider,
            crate::theme::APP_STYLE_PRIORITY,
        );
    }

    fn sprite_bytes() -> Vec<u8> {
        let mut rgba = Vec::new();
        for y in 0..18 {
            for x in 0..32 {
                let color = match (x / 16, y / 9) {
                    (0, 0) => [255, 0, 0, 255],
                    (1, 0) => [0, 255, 0, 255],
                    (0, 1) => [0, 0, 255, 255],
                    _ => [255, 255, 0, 255],
                };
                rgba.extend_from_slice(&color);
            }
        }
        gdk::MemoryTexture::new(
            32,
            18,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(rgba),
            128,
        )
        .save_to_png_bytes()
        .to_vec()
    }

    fn storyboard_body(image: String) -> serde_json::Value {
        serde_json::json!({"code":0,"data":{"img_x_len":2,"img_y_len":2,"img_x_size":16,"img_y_size":9,
            "image":[image.clone(),image],"index":[0,0,5,10,15,20,25]}})
    }

    #[test]
    #[ignore = "Xvfb and isolated config; localhost sprites and silent null-output media only"]
    fn hover_and_drag_thumbnails_leave_main_playback_running() {
        gtk4::test_synced(|| {
            use crate::vod::playback::tests::LocalMock;
            use std::sync::atomic::{AtomicUsize, Ordering};
            libadwaita::init().unwrap();
            install_preview_theme();
            let images = LocalMock::media(sprite_bytes());
            let body = storyboard_body(images.media_url());
            let api = LocalMock::new(vec![(
                "/x/player/videoshot",
                vec![body.clone(), serde_json::json!({"code":10008})],
            )]);
            let (controls, window, layer) = crate::controls::osd_test_controls(false);
            let preview = controls.seek_preview.clone();
            let player = controls.test_player();
            let seeks = Arc::new(AtomicUsize::new(0));
            let seen = seeks.clone();
            player
                .subscribe_events(move |event| {
                    if matches!(event, player::PlayerEvent::Seeking) {
                        seen.fetch_add(1, Ordering::AcqRel);
                    }
                })
                .unwrap();
            let settle = crate::pages::settings::tests::settle;
            let wait = |condition: &dyn Fn() -> bool| {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while !condition() && std::time::Instant::now() < until {
                    settle(5);
                }
                assert!(condition(), "bounded thumbnail delivery");
            };
            window.present();
            settle(80);
            let overlay = preview.overlay.upgrade().unwrap();
            let base = overlay.child().unwrap().compute_bounds(&overlay).unwrap();
            let path =
                std::env::temp_dir().join(format!("bilinux-thumbnail-{}.wav", std::process::id()));
            crate::vod::page_tests::silent_wav(&path);
            player
                .load_stream(&player::StreamSource {
                    video_url: path.to_string_lossy().into_owned(),
                    audio_url: None,
                    start: None,
                    title: "local fixture".into(),
                    user_agent: String::new(),
                    referrer: String::new(),
                    extra_opts: None,
                })
                .unwrap();
            player.set_pause(false).unwrap();
            wait(&|| player.get::<f64>("duration").unwrap_or(0.0) > 0.0);
            preview.set_target(api.client(), Some((4001, 5001)));
            preview.file_loaded(Some(30.0));
            controls.test_show_osd();
            controls.hold_osd(true);
            settle(50);
            assert_eq!(api.count("/x/player/videoshot"), 0, "metadata is lazy");
            let motion = preview
                .scale
                .observe_controllers()
                .iter::<glib::Object>()
                .filter_map(Result::ok)
                .find_map(|c| c.downcast::<gtk4::EventControllerMotion>().ok())
                .unwrap();
            let hover = |time: f64| {
                let radius = tick_geometry(preview.fullscreen.get(), false).slider_r as f64;
                let x = radius + time / 30.0 * (preview.scale.width() as f64 - 2.0 * radius);
                motion.emit_by_name::<()>("motion", &[&x, &8.0f64]);
            };
            hover(7.0);
            wait(&|| preview.picture.is_visible());
            settle(20);
            assert_eq!(api.count("/x/player/videoshot"), 1);
            assert_eq!(images.count("/p6-local.wav"), 1);
            assert_eq!(preview.painted.borrow().as_ref().unwrap().0.x, 16);
            assert_eq!(preview.painted.borrow().as_ref().unwrap().0.y, 0);
            assert_eq!(preview.picture.paintable().unwrap().intrinsic_width(), 16);
            assert_eq!(preview.picture.paintable().unwrap().intrinsic_height(), 9);
            let paintable = preview.picture.paintable();
            hover(7.2);
            assert_eq!(
                preview.picture.paintable(),
                paintable,
                "same tile reuses its paintable"
            );
            hover(22.0);
            wait(&|| {
                preview
                    .painted
                    .borrow()
                    .as_ref()
                    .is_some_and(|(f, _)| f.sheet == 1)
            });
            assert_eq!(images.count("/p6-local.wav"), 2);
            assert_eq!(seeks.load(Ordering::Acquire), 0);
            assert!(!player.get::<bool>("pause").unwrap());
            let position = player.get::<f64>("time-pos").unwrap();
            settle(180);
            assert!(
                player.get::<f64>("time-pos").unwrap() > position,
                "hover cannot stop playback"
            );

            // Motion and drag controllers share the original Scale; the overlay
            // is not an input target and does not resize the video child.
            let scale = preview.scale.compute_bounds(&overlay).unwrap();
            let picked = overlay
                .pick(
                    (scale.x() + 40.0) as f64,
                    (scale.y() + scale.height() * 0.5) as f64,
                    gtk4::PickFlags::DEFAULT,
                )
                .unwrap();
            assert!(picked == preview.scale || picked.is_ancestor(&preview.scale));
            assert_eq!(
                base,
                overlay.child().unwrap().compute_bounds(&overlay).unwrap()
            );
            controls.test_set_dragging(true);
            controls.test_drag_to(18.0);
            motion.emit_by_name::<()>("leave", &[]);
            assert!(
                preview.card.is_visible(),
                "drag preview follows slider outside hover"
            );
            let position = player.get::<f64>("time-pos").unwrap();
            settle(180);
            assert!(player.get::<f64>("time-pos").unwrap() > position);
            assert!(!player.get::<bool>("pause").unwrap());
            assert_eq!(
                seeks.load(Ordering::Acquire),
                0,
                "dragging does not seek the main player"
            );
            assert_eq!(preview.label.label(), "0:18");
            controls.test_set_dragging(false);
            wait(&|| {
                seeks.load(Ordering::Acquire) == 1
                    && (player.get::<f64>("time-pos").unwrap_or(0.0) - 18.0).abs() < 0.5
            });
            assert!(!player.get::<bool>("pause").unwrap());
            assert!(!preview.card.is_visible());
            controls.ensure_paused("test-paused-thumbnail");
            controls.test_set_dragging(true);
            controls.test_drag_to(8.0);
            settle(100);
            assert_eq!(seeks.load(Ordering::Acquire), 1);
            assert!(player.get::<bool>("pause").unwrap());
            controls.test_set_dragging(false);
            wait(&|| seeks.load(Ordering::Acquire) == 2);
            assert!(player.get::<bool>("pause").unwrap());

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
                    for width in [240, 640, 1400] {
                        window.set_default_size(width, 420);
                        settle(40);
                        for fullscreen in [false, true] {
                            preview.set_fullscreen(fullscreen);
                            for time in [0.0, 15.0, 30.0] {
                                // A fixed delay can sample the previous allocation on
                                // Xvfb. Check the first painted frame after the move.
                                let clock = window.frame_clock().unwrap();
                                let painted = Rc::new(Cell::new(false));
                                let seen = painted.clone();
                                let id = clock.connect_after_paint(move |_| seen.set(true));
                                hover(time);
                                wait(&|| painted.get());
                                clock.disconnect(id);
                                let bounds = preview.card.compute_bounds(&overlay).unwrap();
                                let scale = preview.scale.compute_bounds(&overlay).unwrap();
                                assert!(preview.card.is_visible());
                                assert!(
                                    bounds.x() >= -1.0
                                        && bounds.x() + bounds.width()
                                            <= overlay.width() as f32 + 1.0,
                                    "thumbnail stays inside viewport: card={bounds:?} viewport={} target={:?} width={width} fullscreen={fullscreen} time={time}",
                                    overlay.width(),
                                    preview.position.get()
                                );
                                assert!(
                                    bounds.y() + bounds.height() <= scale.y() + 1.0,
                                    "thumbnail stays above seek bar: card={bounds:?} scale={scale:?} width={width} fullscreen={fullscreen} time={time}"
                                );
                            }
                        }
                    }
                }
            }
            let count = images.count("/p6-local.wav");
            preview.set_osd_visible(false);
            settle(100);
            assert!(!preview.card.is_visible());
            assert!(preview.sheet_pending.borrow().is_none());
            assert_eq!(images.count("/p6-local.wav"), count);
            preview.set_target(api.client(), Some((4001, 5002)));
            preview.file_loaded(Some(30.0));
            preview.set_osd_visible(true);
            hover(7.0);
            wait(&|| {
                api.count("/x/player/videoshot") == 2 && preview.metadata_pending.borrow().is_none()
            });
            assert!(preview.card.is_visible());
            assert!(!preview.picture.is_visible());
            assert!(
                preview.painted.borrow().is_none(),
                "missing data cannot show the previous part's image"
            );
            assert_eq!(seeks.load(Ordering::Acquire), 2);
            let requests = api.requests();
            assert!(
                requests
                    .iter()
                    .any(|r| r.contains("cid=5001") && r.contains("index=1"))
            );
            assert!(
                requests
                    .iter()
                    .any(|r| r.contains("cid=5002") && r.contains("index=1"))
            );
            controls.teardown();
            player.command("stop", &[]).unwrap();
            layer.teardown();
            window.destroy();
            std::fs::remove_file(path).unwrap();
        });
    }

    #[test]
    #[ignore = "Xvfb; held localhost metadata and generated sprite only"]
    fn thumbnail_target_generations_cancel_and_reject_late_replies() {
        gtk4::test_synced(|| {
            use crate::vod::playback::tests::LocalMock;
            use std::sync::atomic::Ordering;
            libadwaita::init().unwrap();
            let images = LocalMock::media(sprite_bytes());
            let (api, release) = LocalMock::with_held_response(
                vec![(
                    "/x/player/videoshot",
                    vec![storyboard_body(images.media_url())],
                )],
                "/x/player/videoshot",
            );
            let client = api.client();
            let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 30.0, 1.0);
            scale.set_valign(gtk4::Align::End);
            let overlay = gtk4::Overlay::new();
            overlay.set_child(Some(&scale));
            let preview = SeekPreview::new(&scale, &overlay);
            let window = gtk4::Window::builder()
                .child(&overlay)
                .default_width(640)
                .default_height(400)
                .build();
            window.present();
            crate::pages::settings::tests::settle(50);
            let wait = |condition: &dyn Fn() -> bool| {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while !condition() && std::time::Instant::now() < until {
                    crate::pages::settings::tests::settle(5);
                }
                assert!(condition(), "bounded held metadata request");
            };
            preview.set_osd_visible(true);
            for (i, cid) in [5001, 5002, 5001].into_iter().enumerate() {
                preview.set_target(client.clone(), Some((4001, cid)));
                assert!(!preview.ready.get());
                preview.file_loaded(Some(30.0));
                preview.hover_at(100.0);
                wait(&|| api.count("/x/player/videoshot") == i + 1);
                assert!(preview.painted.borrow().is_none());
            }
            assert!(!preview.accepts(preview.generation.get() - 2, &client));
            release.store(true, Ordering::Release);
            wait(&|| preview.data.borrow().is_some());
            assert_eq!(preview.data.borrow().as_ref().unwrap().frame_count(), 6);
            assert_eq!(api.count("/x/player/videoshot"), 3);
            let old = preview.generation.get();
            client.adopt_session(&api.logged_in_client());
            preview.set_target(client.clone(), Some((4001, 5001)));
            assert!(
                preview.ready.get(),
                "same-file account invalidation retains FileLoaded readiness"
            );
            assert!(!preview.accepts(old, &client));
            preview.hover_at(100.0);
            wait(&|| api.count("/x/player/videoshot") == 4);
            let task = crate::runtime::spawn(std::future::pending::<()>());
            let serial = preview.sheet_serial.get().wrapping_add(1);
            preview.sheet_serial.set(serial);
            preview.abort_sheet();
            *preview.sheet_pending.borrow_mut() = Some((0, serial, task.abort_handle()));
            preview.leave();
            wait(&|| task.is_finished());
            assert!(preview.sheet_pending.borrow().is_none());
            let weak = Rc::downgrade(&preview);
            preview.teardown();
            drop(preview);
            assert!(weak.upgrade().is_none());
            window.destroy();
        });
    }

    #[test]
    #[ignore = "Xvfb with BILINUX_NATIVE_POINTER_TEST=1; xdotool targets this test window only"]
    fn thumbnail_native_pointer_after_hidden_parent_initialization() {
        assert_eq!(
            std::env::var("BILINUX_NATIVE_POINTER_TEST").as_deref(),
            Ok("1")
        );
        assert_eq!(std::env::var("GDK_BACKEND").as_deref(), Ok("x11"));
        gtk4::test_synced(|| {
            use crate::vod::playback::tests::LocalMock;
            libadwaita::init().unwrap();
            install_preview_theme();
            let (controls, window, layer) = crate::controls::osd_test_controls(false);
            let preview = controls.seek_preview.clone();
            let overlay = preview.overlay.upgrade().unwrap();
            let images = LocalMock::media(sprite_bytes());
            let api = LocalMock::new(vec![(
                "/x/player/videoshot",
                vec![storyboard_body(images.media_url())],
            )]);
            preview.set_target(api.client(), Some((4001, 5001)));
            let player = controls.test_player();
            let path = std::env::temp_dir()
                .join(format!("bilinux-native-preview-{}.wav", std::process::id()));
            crate::vod::page_tests::silent_wav(&path);
            player
                .load_stream(&player::StreamSource {
                    video_url: path.to_string_lossy().into_owned(),
                    audio_url: None,
                    start: None,
                    title: "local fixture".into(),
                    user_agent: String::new(),
                    referrer: String::new(),
                    extra_opts: None,
                })
                .unwrap();
            let settle = crate::pages::settings::tests::settle;
            let wait = |condition: &dyn Fn() -> bool| {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while !condition() && std::time::Instant::now() < until {
                    settle(5);
                }
                assert!(condition(), "bounded native preview delivery");
            };
            wait(&|| player.get::<f64>("duration").unwrap_or(0.0) > 0.0);
            let title = format!("bilinux-thumbnail-pointer-{}", std::process::id());
            window.set_title(Some(&title));
            // Normal navigation prepares pages before exposing their parent.
            overlay.set_visible(false);
            controls.test_show_osd();
            controls.hold_osd(true);
            preview.file_loaded(Some(30.0));
            overlay.set_visible(true);
            window.present();
            settle(100);
            preview.scale.set_range(0.0, 30.0);
            let search = std::process::Command::new("xdotool")
                .args(["search", "--name", &title])
                .output()
                .unwrap();
            assert!(search.status.success());
            let ids = String::from_utf8(search.stdout).unwrap();
            let id = ids.lines().next().unwrap();
            let move_pointer = |x: i32, y: i32| {
                assert!(
                    std::process::Command::new("xdotool")
                        .args(["mousemove", "--window", id, &x.to_string(), &y.to_string()])
                        .status()
                        .unwrap()
                        .success()
                );
                settle(40);
            };
            move_pointer(40, 80);
            let bounds = preview.scale.compute_bounds(&window).unwrap();
            move_pointer(
                (bounds.x() + bounds.width() * 0.3) as i32,
                (bounds.y() + bounds.height() * 0.5) as i32,
            );
            assert!(
                preview.hover.get().is_some(),
                "native motion must reach the Scale's preview controller"
            );
            assert!(
                preview.card.is_visible(),
                "native hover after parent becomes visible: osd={} ready={} duration={} hover={:?}",
                preview.osd_visible.get(),
                preview.ready.get(),
                preview.duration.get(),
                preview.hover.get()
            );
            wait(&|| preview.picture.is_visible());
            settle(60);
            let picture_bounds = preview.picture.compute_bounds(&overlay).unwrap();
            let snapshot = gtk4::Snapshot::new();
            gtk4::WidgetPaintable::new(Some(&overlay)).snapshot(
                &snapshot,
                overlay.width() as f64,
                overlay.height() as f64,
            );
            let texture = window.renderer().unwrap().render_texture(
                snapshot.to_node().unwrap(),
                Some(&graphene::Rect::new(
                    0.0,
                    0.0,
                    overlay.width() as f32,
                    overlay.height() as f32,
                )),
            );
            let stride = texture.width() as usize * 4;
            let mut pixels = vec![0; stride * texture.height() as usize];
            texture.download(&mut pixels, stride);
            let x = (picture_bounds.x() + picture_bounds.width() * 0.5) as usize;
            let y = (picture_bounds.y() + picture_bounds.height() * 0.5) as usize;
            let pixel = &pixels[y * stride + x * 4..][..4];
            assert!(
                pixel[1] > 200 && pixel[0] < 30 && pixel[2] < 30,
                "the green thumbnail tile must reach the final overlay snapshot: pixel={pixel:?} picture={picture_bounds:?} root={}x{}",
                preview.root.width(),
                preview.root.height()
            );
            // Check the rendered pixels, including the image itself. A radius
            // on the background alone would leave the sprite corners square.
            let card = preview.card.compute_bounds(&overlay).unwrap();
            let pointer = preview.hover.get().unwrap()
                + preview.scale.compute_bounds(&overlay).unwrap().x() as f64;
            assert!((f64::from(card.x() + card.width() / 2.0) - pointer).abs() <= 1.0);
            let at = |x: usize, y: usize| &pixels[y * stride + x * 4..][..4];
            for right in [false, true] {
                for bottom in [false, true] {
                    let sample = |rect: &graphene::Rect, dx: usize, dy: usize| {
                        let x = if right {
                            rect.width() as usize - 1 - dx
                        } else {
                            dx
                        };
                        let y = if bottom {
                            rect.height() as usize - 1 - dy
                        } else {
                            dy
                        };
                        at(rect.x() as usize + x, rect.y() as usize + y)
                    };
                    assert!(
                        sample(&card, 2, 2)[3] < 80,
                        "outer corner must reveal the video"
                    );
                    assert!(
                        sample(&card, 14, 2)[3] > 160,
                        "card edge must retain its background"
                    );
                    assert!(
                        sample(&picture_bounds, 0, 0)[1] < 40,
                        "image corner must reveal the card"
                    );
                    assert!(
                        sample(&picture_bounds, 6, 6)[1] > 170,
                        "image interior must remain visible"
                    );
                }
            }
            assert_eq!(api.count("/x/player/videoshot"), 1);
            assert_eq!(images.count("/p6-local.wav"), 1);
            assert!(
                std::process::Command::new("xdotool")
                    .args(["mousedown", "1"])
                    .status()
                    .unwrap()
                    .success()
            );
            move_pointer(
                (bounds.x() + bounds.width() * 0.6) as i32,
                (bounds.y() + bounds.height() * 0.5) as i32,
            );
            assert!(
                preview.drag_target.get().is_some(),
                "native drag must feed the preview target"
            );
            assert!(
                preview.card.is_visible(),
                "native dragging keeps the preview visible"
            );
            let knob = crate::pages::settings::tests::descendants(preview.scale.upcast_ref())
                .into_iter()
                .find(|widget| widget.css_name() == "slider")
                .expect("native scale slider")
                .compute_bounds(&overlay)
                .unwrap();
            let dragged = preview.card.compute_bounds(&overlay).unwrap();
            assert!(
                (dragged.x() + dragged.width() / 2.0 - knob.x() - knob.width() / 2.0).abs() <= 1.0,
                "dragged card must follow the actual slider"
            );
            controls.cancel_drag_seek();
            assert!(
                std::process::Command::new("xdotool")
                    .args(["mouseup", "1"])
                    .status()
                    .unwrap()
                    .success()
            );
            settle(20);
            move_pointer(40, 80);
            move_pointer(
                (bounds.x() + bounds.width() * 0.4) as i32,
                (bounds.y() + bounds.height() * 0.5) as i32,
            );
            assert!(preview.card.is_visible());
            overlay.set_visible(false);
            settle(20);
            assert!(
                !preview.card.get_visible(),
                "unmapping an ancestor clears the card's own visible state"
            );
            preview.refresh();
            assert!(
                !preview.card.get_visible(),
                "late refresh cannot show a card while the Scale is unmapped"
            );
            overlay.set_visible(true);
            settle(40);
            move_pointer(40, 80);
            move_pointer(
                (bounds.x() + bounds.width() * 0.4) as i32,
                (bounds.y() + bounds.height() * 0.5) as i32,
            );
            assert!(
                preview.card.is_visible(),
                "native hover works after navigation returns"
            );
            controls.teardown();
            player.command("stop", &[]).unwrap();
            layer.teardown();
            window.destroy();
            std::fs::remove_file(path).unwrap();
        });
    }

    #[test]
    #[ignore = "opt-in Xvfb and public storyboard CDN; no media playback"]
    fn live_thumbnail_reaches_the_production_preview_widget() {
        gtk4::test_synced(|| {
            libadwaita::init().unwrap();
            install_preview_theme();
            let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 200.0, 1.0);
            scale.set_valign(gtk4::Align::End);
            let overlay = gtk4::Overlay::new();
            scale.add_css_class("bilinux-osd-seek");
            overlay.add_css_class("bilinux-osd");
            overlay.set_child(Some(&scale));
            let preview = SeekPreview::new(&scale, &overlay);
            let window = gtk4::Window::builder()
                .child(&overlay)
                .default_width(640)
                .default_height(400)
                .build();
            window.present();
            crate::pages::settings::tests::settle(50);
            preview.set_osd_visible(true);
            let client = Client::new(Default::default()).unwrap();
            for (target, duration, expected_tile, sheets) in [
                ((170001, 279786), 200.0, (160, 90), 2),
                ((117840531294399, 44732583271), 663.0, (240, 135), 2),
            ] {
                preview.leave();
                preview.set_target(client.clone(), Some(target));
                preview.file_loaded(Some(duration));
                for (x, sheet, fullscreen) in [
                    (0.0, 0, false),
                    (scale.width() as f64 * 0.31, 0, false),
                    (scale.width() as f64 * 0.5, 0, true),
                    (scale.width() as f64, sheets - 1, true),
                ] {
                    preview.set_fullscreen(fullscreen);
                    preview.hover_at(x);
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while !preview.picture.is_visible() && std::time::Instant::now() < until {
                        crate::pages::settings::tests::settle(10);
                    }
                    assert!(
                        preview.picture.is_visible(),
                        "real sprite must reach the UI"
                    );
                    crate::pages::settings::tests::settle(60);
                    let card = preview.card.compute_bounds(&overlay).unwrap();
                    let track = scale.compute_bounds(&overlay).unwrap();
                    let expected = (track.x() + x as f32).clamp(
                        8.0 + card.width() / 2.0,
                        overlay.width() as f32 - 8.0 - card.width() / 2.0,
                    );
                    assert!(
                        (card.x() + card.width() / 2.0 - expected).abs() <= 1.0,
                        "center preview on pointer unless constrained: {card:?} expected={expected}"
                    );
                    assert!(
                        (track.y() - card.y() - card.height() - 8.0).abs() <= 1.0,
                        "maintain the gap above the track: {card:?} track={track:?}"
                    );
                    let painted = preview.painted.borrow();
                    let (frame, texture) = painted.as_ref().unwrap();
                    assert_eq!(frame.sheet, sheet);
                    assert_eq!((frame.width, frame.height), expected_tile);
                    assert_eq!(texture.width() as u32, expected_tile.0 * 10);
                    assert_eq!(texture.height() as u32, expected_tile.1 * 10);
                    assert!(preview.cache.borrow().total_bytes() <= CACHE_BYTES);
                    if expected_tile == (240, 135) && sheet == 1 {
                        assert_eq!((frame.x, frame.y), (240, 405));
                    }
                    println!(
                        "Live thumbnail: tile={expected_tile:?} page={sheet} texture={}x{}",
                        texture.width(),
                        texture.height()
                    );
                }
            }
            preview.teardown();
            window.destroy();
        });
    }
}
