//! In-page image viewer shared across dynamic/article/home/space/comments:
//! a black overlay that displays one picture at a time on [`ImageCanvas`],
//! supports zoom/pan, on-demand higher-res `@{w}w.jpg` reload, and saving
//! the bare original image via `gtk4::FileDialog`.
//!
//! Textures stay out of `CoverCache`: only the current picture and its
//! immediate neighbours remain cached, and closing drops all of them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use bili_api::{Client, DynPic};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::cover_cache::{decode_cover, decode_gif_cover};
use crate::gif_decode::{DecodedImage, VIEWER_GIF_MAX_BYTES};
use crate::runtime;
use crate::toasts;
use crate::widgets::image_canvas::{ImageCanvas, MAX_ZOOM, MIN_ZOOM, ZOOM_STEP, is_long};

/// Request widths are rounded up to this step.
const WIDTH_STEP: u32 = 160;
/// Cap when the original width is unknown.
const UNKNOWN_WIDTH_CAP: u32 = 2560;
/// The CDN caps scaled heights here (narrowing the result instead); never
/// ask for a width whose proportional height would exceed it.
const MAX_HEIGHT: u64 = 16000;
/// View size assumed before the overlay has ever been allocated.
const FALLBACK_VIEW: (f64, f64) = (1280.0, 720.0);

thread_local! {
    /// Weak refs to overlays of open [`ImageViewer`] instances.
    static OPEN_VIEWERS: RefCell<Vec<glib::WeakRef<gtk4::Overlay>>> =
        const { RefCell::new(Vec::new()) };
}

/// Whether any [`ImageViewer`] overlay is currently visible and mapped inside `window`.
pub fn any_open_in(window: &gtk4::Window) -> bool {
    OPEN_VIEWERS.with(|list| {
        let mut list = list.borrow_mut();
        let mut open = false;
        list.retain(|weak| {
            let Some(root) = weak.upgrade() else {
                return false;
            };
            if !root.is_visible() {
                return false;
            }
            if root.is_mapped()
                && root
                    .root()
                    .and_then(|r| r.downcast::<gtk4::Window>().ok())
                    .is_some_and(|w| w == *window)
            {
                open = true;
            }
            true
        });
        open
    })
}

#[derive(Clone)]
struct LoadedImage {
    image: DecodedImage,
    requested_width: u32,
}

pub struct ImageViewer {
    root: gtk4::Overlay,
    stack: gtk4::Stack,
    canvas: ImageCanvas,
    spinner: gtk4::Spinner,
    status_label: gtk4::Label,
    prev: gtk4::Button,
    next: gtk4::Button,
    close_btn: gtk4::Button,
    counter: gtk4::Label,
    zoom_out_btn: gtk4::Button,
    zoom_reset_btn: gtk4::Button,
    zoom_in_btn: gtk4::Button,
    save_btn: gtk4::Button,
    client: Client,
    pics: RefCell<Rc<[DynPic]>>,
    index: Cell<usize>,
    textures: RefCell<HashMap<usize, LoadedImage>>,
    pending: RefCell<HashMap<usize, u32>>,
    /// Bumped by `open` and `close`; fetches of an older session drop.
    generation: Cell<u32>,
    save_dialog_open: Cell<bool>,
    saving: Cell<bool>,
    save_toast: RefCell<Option<adw::Toast>>,
    /// Navigation view whose Esc-to-pop was suspended while open.
    nav: RefCell<Option<glib::WeakRef<adw::NavigationView>>>,
    /// Focus outside the viewer when it opened; `close` gives it back.
    return_focus: RefCell<Option<glib::WeakRef<gtk4::Widget>>>,
}

impl ImageViewer {
    pub fn new(client: Client) -> Rc<Self> {
        let canvas = ImageCanvas::new();
        let spinner = gtk4::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .build();
        let status_label = gtk4::Label::builder()
            .label("图片加载失败")
            .css_classes(["osd"])
            .visible(false)
            .build();
        let status = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();
        status.append(&spinner);
        status.append(&status_label);

        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.add_named(&canvas, Some("canvas"));
        stack.add_named(&status, Some("status"));

        let prev = osd_button(crate::icons::CHEVRON_LEFT, "上一张");
        prev.set_halign(gtk4::Align::Start);
        prev.set_valign(gtk4::Align::Center);
        prev.set_margin_start(16);
        let next = osd_button(crate::icons::CHEVRON_RIGHT, "下一张");
        next.set_halign(gtk4::Align::End);
        next.set_valign(gtk4::Align::Center);
        next.set_margin_end(16);
        let close_btn = osd_button(crate::icons::CLOSE, "关闭");
        close_btn.set_halign(gtk4::Align::End);
        close_btn.set_valign(gtk4::Align::Start);
        close_btn.set_margin_top(12);
        close_btn.set_margin_end(12);

        let counter = gtk4::Label::builder().margin_start(6).margin_end(4).build();
        let zoom_out_btn = flat_icon_button(crate::icons::ZOOM_OUT, "缩小 (-)");
        let zoom_reset_btn = gtk4::Button::builder()
            .label("100%")
            .tooltip_text("适应视口 (0)")
            .css_classes(["flat", "numeric"])
            .build();
        let zoom_in_btn = flat_icon_button(crate::icons::ZOOM_IN, "放大 (+)");
        let save_btn = flat_icon_button(crate::icons::DOWNLOAD, "保存原图 (Ctrl+S)");

        let toolbar = gtk4::Box::builder()
            .css_classes(["osd", "toolbar"])
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::End)
            .margin_bottom(16)
            .margin_start(8)
            .margin_end(8)
            .spacing(2)
            .build();
        toolbar.append(&counter);
        toolbar.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
        toolbar.append(&zoom_out_btn);
        toolbar.append(&zoom_reset_btn);
        toolbar.append(&zoom_in_btn);
        toolbar.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
        toolbar.append(&save_btn);

        let root = gtk4::Overlay::builder()
            .css_classes([crate::theme::IMAGE_VIEWER])
            .visible(false)
            .child(&stack)
            .build();
        root.add_overlay(&prev);
        root.add_overlay(&next);
        root.add_overlay(&close_btn);
        root.add_overlay(&toolbar);

        let this = Rc::new(Self {
            root,
            stack,
            canvas,
            spinner,
            status_label,
            prev,
            next,
            close_btn,
            counter,
            zoom_out_btn,
            zoom_reset_btn,
            zoom_in_btn,
            save_btn,
            client,
            pics: RefCell::new(Rc::from(Vec::new())),
            index: Cell::new(0),
            textures: RefCell::new(HashMap::new()),
            pending: RefCell::new(HashMap::new()),
            generation: Cell::new(0),
            save_dialog_open: Cell::new(false),
            saving: Cell::new(false),
            save_toast: RefCell::new(None),
            nav: RefCell::new(None),
            return_focus: RefCell::new(None),
        });
        {
            let weak = Rc::downgrade(&this);
            this.prev.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.step(-1);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.next.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.step(1);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.close_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.close();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.zoom_out_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.canvas.zoom_step(1.0 / ZOOM_STEP);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.zoom_reset_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.canvas.reset_zoom();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.zoom_in_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.canvas.zoom_step(ZOOM_STEP);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.save_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.save_current();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.canvas.set_on_state_change(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sync_toolbar();
                    this.maybe_upgrade_current();
                }
            });
        }
        this.sync_toolbar();
        this
    }

    /// The overlay child to stack above the page content.
    pub fn widget(&self) -> &gtk4::Overlay {
        &self.root
    }

    pub fn is_open(&self) -> bool {
        self.root.is_visible()
    }

    pub fn open(self: &Rc<Self>, pics: Rc<[DynPic]>, index: usize) {
        if pics.is_empty() {
            return;
        }
        self.close();
        self.generation.set(self.generation.get().wrapping_add(1));
        let index = index.min(pics.len() - 1);
        *self.pics.borrow_mut() = pics;
        *self.return_focus.borrow_mut() = self.window_focus().map(|w| w.downgrade());
        self.root.set_visible(true);
        OPEN_VIEWERS.with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|w| {
                w.upgrade()
                    .is_some_and(|r| r != self.root && r.is_visible())
            });
            list.push(self.root.downgrade());
        });
        // Esc closes the viewer, not the page underneath.
        if let Some(nav) = self
            .root
            .ancestor(adw::NavigationView::static_type())
            .and_downcast::<adw::NavigationView>()
        {
            nav.set_pop_on_escape(false);
            *self.nav.borrow_mut() = Some(nav.downgrade());
        }
        self.show(index);
        self.close_btn.grab_focus();
    }

    /// Hide and drop every texture; in-flight display fetches are discarded.
    /// Already-confirmed save operations continue in the background.
    /// Idempotent (page teardown calls it unconditionally).
    pub fn close(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(nav) = self.nav.borrow_mut().take().and_then(|w| w.upgrade()) {
            nav.set_pop_on_escape(true);
        }
        let had_focus = self.window_focus().is_some_and(|f| {
            f == *self.root.upcast_ref::<gtk4::Widget>() || f.is_ancestor(&self.root)
        });
        let return_focus = self
            .return_focus
            .borrow_mut()
            .take()
            .and_then(|w| w.upgrade());
        self.root.set_visible(false);
        OPEN_VIEWERS.with(|list| {
            list.borrow_mut().retain(|w| {
                w.upgrade()
                    .is_some_and(|r| r != self.root && r.is_visible())
            });
        });
        // Hiding the focused close button leaves the window without focus,
        // and the next Esc would reach the window handlers (player back).
        // Only when the viewer held focus: a programmatic close elsewhere
        // must not move it.
        if had_focus {
            let restored = return_focus
                .filter(|w| w.is_mapped() && !w.is_ancestor(&self.root))
                .is_some_and(|w| w.grab_focus());
            if !restored && let Some(parent) = self.root.parent() {
                parent.child_focus(gtk4::DirectionType::TabForward);
            }
        }
        self.spinner.set_spinning(false);
        self.canvas.clear();
        self.textures.borrow_mut().clear();
        self.pending.borrow_mut().clear();
        *self.pics.borrow_mut() = Rc::from(Vec::new());
        self.sync_toolbar();
    }

    /// The focus widget of the viewer's window, if any.
    fn window_focus(&self) -> Option<gtk4::Widget> {
        self.root.root().and_then(|r| r.focus())
    }

    /// Park focus on the close button before disabling a button that
    /// currently holds window focus so `Esc` never leaks to the page below.
    fn set_button_sensitive(&self, btn: &gtk4::Button, sensitive: bool) {
        if !sensitive {
            let focused = btn.has_focus()
                || self
                    .window_focus()
                    .is_some_and(|f| f == *btn.upcast_ref::<gtk4::Widget>());
            if focused {
                self.close_btn.grab_focus();
            }
        }
        btn.set_sensitive(sensitive);
    }

    /// Page-level key handling while open (capture phase on the page).
    pub fn on_key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        if !self.is_open() {
            return glib::Propagation::Proceed;
        }
        let mods = state
            & (gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK);
        match key {
            gdk::Key::Escape => self.close(),
            gdk::Key::Left | gdk::Key::KP_Left if mods.is_empty() => self.step(-1),
            gdk::Key::Right | gdk::Key::KP_Right if mods.is_empty() => self.step(1),
            gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add
                if mods.is_empty() || mods == gdk::ModifierType::CONTROL_MASK =>
            {
                self.canvas.zoom_step(ZOOM_STEP);
            }
            gdk::Key::minus | gdk::Key::underscore | gdk::Key::KP_Subtract
                if mods.is_empty() || mods == gdk::ModifierType::CONTROL_MASK =>
            {
                self.canvas.zoom_step(1.0 / ZOOM_STEP);
            }
            gdk::Key::_0 | gdk::Key::KP_0
                if mods.is_empty() || mods == gdk::ModifierType::CONTROL_MASK =>
            {
                self.canvas.reset_zoom();
            }
            gdk::Key::s | gdk::Key::S if mods == gdk::ModifierType::CONTROL_MASK => {
                self.save_current();
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn step(self: &Rc<Self>, delta: isize) {
        let len = self.pics.borrow().len();
        let Some(target) = self.index.get().checked_add_signed(delta) else {
            return;
        };
        if target >= len {
            return;
        }
        self.show(target);
    }

    fn show(self: &Rc<Self>, index: usize) {
        let len = self.pics.borrow().len();
        self.index.set(index);
        self.counter
            .set_label(&format!("第 {} / 共 {} 张", index + 1, len));
        self.prev.set_visible(len > 1);
        self.next.set_visible(len > 1);
        self.set_button_sensitive(&self.prev, index > 0);
        self.set_button_sensitive(&self.next, index + 1 < len);
        let keep = keep_range(index, len);
        self.textures.borrow_mut().retain(|i, _| keep.contains(i));
        self.display_current();
        for i in keep {
            self.fetch(i);
        }
    }

    fn sync_toolbar(&self) {
        let index = self.index.get();
        let has_tex = self.textures.borrow().contains_key(&index);
        let has_pic = self.pics.borrow().get(index).is_some();
        let zoom = self.canvas.zoom();
        self.zoom_reset_btn
            .set_label(&format!("{}%", self.canvas.zoom_percent()));
        self.set_button_sensitive(&self.zoom_out_btn, has_tex && zoom > MIN_ZOOM + 1e-4);
        self.set_button_sensitive(&self.zoom_in_btn, has_tex && zoom < MAX_ZOOM - 1e-4);
        self.set_button_sensitive(&self.zoom_reset_btn, has_tex && self.canvas.is_zoomed());
        self.set_button_sensitive(
            &self.save_btn,
            has_pic && !self.save_dialog_open.get() && !self.saving.get(),
        );
    }

    fn display_current(&self) {
        let index = self.index.get();
        let loaded = self.textures.borrow().get(&index).cloned();
        let Some(loaded) = loaded else {
            self.canvas.clear();
            self.status_label.set_visible(false);
            self.spinner.set_visible(true);
            self.spinner.set_spinning(true);
            self.stack.set_visible_child_name("status");
            self.sync_toolbar();
            return;
        };
        self.spinner.set_spinning(false);
        let (w, h) = {
            let pics = self.pics.borrow();
            match pics.get(index) {
                Some(p) if p.width > 0 && p.height > 0 => (p.width, p.height),
                _ => (loaded.image.width(), loaded.image.height()),
            }
        };
        self.canvas
            .set_decoded_image(loaded.image, w, h, is_long(w, h));
        self.stack.set_visible_child_name("canvas");
        self.sync_toolbar();
    }

    fn show_failed(&self) {
        self.spinner.set_spinning(false);
        self.spinner.set_visible(false);
        self.status_label.set_visible(true);
        self.stack.set_visible_child_name("status");
        self.sync_toolbar();
    }

    fn fetch(self: &Rc<Self>, index: usize) {
        let Some(pic) = self.pics.borrow().get(index).cloned() else {
            return;
        };
        if self.textures.borrow().contains_key(&index) || self.pending.borrow().contains_key(&index)
        {
            return;
        }
        if bili_api::is_gif_url(&pic.url) {
            self.fetch_at(index, pic, u32::MAX, false, true);
            return;
        }
        let (view_w, view_h) = self.view_size();
        let scale = self.display_scale();
        let width = request_width(view_w, view_h, scale, pic.width, pic.height);
        self.fetch_at(index, pic, width, false, false);
    }

    fn maybe_upgrade_current(self: &Rc<Self>) {
        if !self.is_open() {
            return;
        }
        let index = self.index.get();
        let Some(loaded_w) = self
            .textures
            .borrow()
            .get(&index)
            .map(|t| t.requested_width)
        else {
            return;
        };
        if loaded_w == u32::MAX || self.pending.borrow().contains_key(&index) {
            return;
        }
        let Some(pic) = self.pics.borrow().get(index).cloned() else {
            return;
        };
        if bili_api::is_gif_url(&pic.url) {
            return;
        }
        let (view_w, view_h) = self.view_size();
        let scale = self.display_scale();
        let zoom = self.canvas.zoom();
        let target_w = request_width_for_zoom(view_w, view_h, scale, pic.width, pic.height, zoom);
        let max_w = max_request_width(pic.width, pic.height);
        if should_upgrade(loaded_w, target_w, max_w) {
            self.fetch_at(index, pic, target_w, true, false);
        }
    }

    fn fetch_at(
        self: &Rc<Self>,
        index: usize,
        pic: DynPic,
        width: u32,
        upgrade: bool,
        is_gif: bool,
    ) {
        self.pending.borrow_mut().insert(index, width);
        let url = if is_gif {
            tracing::debug!(index, "image viewer fetch gif original");
            bili_api::image_url_width(&pic.url, 0)
        } else {
            // CDN picture paths carry no credentials; log only the scale suffix.
            tracing::debug!(index, upgrade, "image viewer fetch @{width}w.jpg");
            bili_api::image_url_width(&pic.url, width)
        };
        let client = self.client.clone();
        let generation = self.generation.get();
        let weak: Weak<Self> = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let bytes = runtime::spawn(async move { client.fetch_image(&url).await }).await;
            let image = if is_gif {
                decode_gif_cover(bytes, VIEWER_GIF_MAX_BYTES).await
            } else {
                decode_cover(bytes).await.map(DecodedImage::Static)
            };
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.generation.get() != generation {
                return;
            }
            this.pending.borrow_mut().remove(&index);
            let current = this.index.get();
            match image {
                Ok(image) => {
                    let len = this.pics.borrow().len();
                    if !keep_range(current, len).contains(&index) {
                        return; // moved on while it downloaded
                    }
                    let had_tex = this.textures.borrow().contains_key(&index);
                    let updated = {
                        let mut map = this.textures.borrow_mut();
                        match map.get(&index) {
                            Some(existing) if existing.requested_width >= width => false,
                            _ => {
                                map.insert(
                                    index,
                                    LoadedImage {
                                        image: image.clone(),
                                        requested_width: width,
                                    },
                                );
                                true
                            }
                        }
                    };
                    if updated && index == current {
                        if had_tex && this.stack.visible_child_name().as_deref() == Some("canvas") {
                            this.canvas.replace_image(image);
                            this.sync_toolbar();
                        } else {
                            this.display_current();
                        }
                        this.maybe_upgrade_current();
                    }
                }
                Err(error) => {
                    tracing::debug!(
                        index,
                        upgrade,
                        is_gif,
                        width,
                        %error,
                        "image viewer fetch failed"
                    );
                    if index == current && !this.textures.borrow().contains_key(&index) {
                        this.show_failed();
                    }
                }
            }
        });
    }

    fn save_current(self: &Rc<Self>) {
        if self.save_dialog_open.get() || self.saving.get() {
            return;
        }
        let index = self.index.get();
        let Some(pic) = self.pics.borrow().get(index).cloned() else {
            return;
        };
        self.save_dialog_open.set(true);
        self.sync_toolbar();

        let dialog_builder = gtk4::FileDialog::builder()
            .title("保存图片")
            .modal(true)
            .initial_name(default_save_name(&pic.url));
        let dialog = match glib::user_special_dir(glib::UserDirectory::Pictures)
            .filter(|dir| dir.is_dir())
        {
            Some(dir) => dialog_builder
                .initial_folder(&gio::File::for_path(dir))
                .build(),
            None => dialog_builder.build(),
        };
        let parent = self.root.root().and_downcast::<gtk4::Window>();
        let toast_overlay = toasts::overlay_for(&self.root).map(|o| o.downgrade());
        let client = self.client.clone();
        let raw_url = bili_api::image_url_width(&pic.url, 0);
        let weak = Rc::downgrade(self);
        tracing::debug!(
            index,
            parent = parent.is_some(),
            "image viewer save dialog open"
        );

        glib::spawn_future_local(async move {
            let file = match dialog.save_future(parent.as_ref()).await {
                Ok(file) => file,
                Err(e) => {
                    let kind = e.kind::<gtk4::DialogError>();
                    tracing::debug!(?kind, "image viewer save dialog closed");
                    if let Some(this) = weak.upgrade() {
                        this.save_dialog_open.set(false);
                        this.sync_toolbar();
                    }
                    return;
                }
            };
            if let Some(this) = weak.upgrade() {
                this.save_dialog_open.set(false);
                this.saving.set(true);
                this.sync_toolbar();
            }

            tracing::debug!(index, "image viewer save fetch original");
            let fetched = runtime::spawn(async move { client.fetch_image(&raw_url).await }).await;
            let bytes = match fetched {
                Ok(Ok(bytes)) if !bytes.is_empty() => bytes,
                Ok(Ok(_)) => {
                    tracing::warn!(index, "image viewer save original empty body");
                    finish_save(&weak, &toast_overlay, "保存失败：图片下载失败");
                    return;
                }
                Ok(Err(e)) => {
                    tracing::warn!(index, error = %e, "image viewer save download failed");
                    finish_save(&weak, &toast_overlay, "保存失败：图片下载失败");
                    return;
                }
                Err(e) => {
                    tracing::warn!(index, error = %e, "image viewer save join failed");
                    finish_save(&weak, &toast_overlay, "保存失败：图片下载失败");
                    return;
                }
            };

            let len = bytes.len();
            match file
                .replace_contents_future(bytes, None, false, gio::FileCreateFlags::NONE)
                .await
            {
                Ok(_) => {
                    tracing::debug!(index, bytes = len, "image viewer saved");
                    finish_save(&weak, &toast_overlay, "已保存");
                }
                Err((_, e)) => {
                    let kind = e.kind::<gio::IOErrorEnum>();
                    tracing::warn!(index, ?kind, "image viewer save write failed");
                    finish_save(&weak, &toast_overlay, "保存失败：无法写入文件");
                }
            }
        });
    }

    fn display_scale(&self) -> f64 {
        self.root
            .native()
            .and_then(|n| n.surface())
            .map_or(1.0, |s| s.scale())
    }

    /// Logical size of the area the viewer covers (its parent overlay; the
    /// viewer itself may not have been allocated yet on first open).
    fn view_size(&self) -> (f64, f64) {
        let own = (self.root.width(), self.root.height());
        let (w, h) = if own.0 > 0 && own.1 > 0 {
            own
        } else {
            self.root
                .parent()
                .map_or((0, 0), |p| (p.width(), p.height()))
        };
        if w > 0 && h > 0 {
            (f64::from(w), f64::from(h))
        } else {
            FALLBACK_VIEW
        }
    }

    #[cfg(test)]
    pub(crate) fn seed_test_images(&self, images: Vec<(usize, DecodedImage, u32)>) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.pending.borrow_mut().clear();
        {
            let mut map = self.textures.borrow_mut();
            for (idx, image, requested_width) in images {
                map.insert(
                    idx,
                    LoadedImage {
                        image,
                        requested_width,
                    },
                );
            }
        }
        self.display_current();
    }

    #[cfg(test)]
    pub(crate) fn test_zoom_in(&self) {
        self.zoom_in_btn.emit_clicked();
    }

    #[cfg(test)]
    pub(crate) fn test_step(self: &Rc<Self>, delta: isize) {
        self.step(delta);
    }

    #[cfg(test)]
    pub(crate) fn test_gif_state(&self) -> (bool, u64, u32, bool) {
        (
            self.canvas.is_gif_playing(),
            self.canvas.gif_frame_ticks(),
            self.canvas.zoom_percent(),
            !self.pending.borrow().is_empty(),
        )
    }
}

fn finish_save(
    weak: &Weak<ImageViewer>,
    toast_overlay: &Option<glib::WeakRef<adw::ToastOverlay>>,
    message: &str,
) {
    if let Some(this) = weak.upgrade() {
        this.saving.set(false);
        this.sync_toolbar();
        if let Some(overlay) = toast_overlay.as_ref().and_then(|o| o.upgrade()) {
            toasts::show_replacing(&overlay, message, &this.save_toast);
        }
    } else if let Some(overlay) = toast_overlay.as_ref().and_then(|o| o.upgrade()) {
        toasts::show(&overlay, message);
    }
}

fn osd_button(icon: &str, tooltip: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .css_classes(["osd", "circular"])
        .build()
}

fn flat_icon_button(icon: &str, tooltip: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .css_classes(["flat"])
        .build()
}

/// Indices whose textures stay alive: the current one and its neighbours.
fn keep_range(index: usize, len: usize) -> std::ops::RangeInclusive<usize> {
    let start = index.saturating_sub(1);
    let end = (index + 1).min(len.saturating_sub(1));
    start..=end
}

fn max_request_width(pic_w: u32, pic_h: u32) -> u32 {
    let mut cap = if pic_w > 0 { pic_w } else { UNKNOWN_WIDTH_CAP };
    if pic_w > 0 && pic_h > 0 {
        let by_height = MAX_HEIGHT * u64::from(pic_w) / u64::from(pic_h);
        cap = cap.min(u32::try_from(by_height).unwrap_or(u32::MAX).max(1));
    }
    cap
}

/// Device-pixel width to request at 1× zoom.
fn request_width(view_w: f64, view_h: f64, scale: f64, pic_w: u32, pic_h: u32) -> u32 {
    request_width_for_zoom(view_w, view_h, scale, pic_w, pic_h, 1.0)
}

/// Device-pixel width to request for a picture of `pic_w`×`pic_h` (0 =
/// unknown) in a `view_w`×`view_h` logical view at `scale` and `zoom`. Long
/// pictures fill the view width; others are fitted at 1×, so a tall one only
/// needs the width it is drawn at. Rounded up to [`WIDTH_STEP`], never above
/// the original width (or [`UNKNOWN_WIDTH_CAP`]) nor the width at which the
/// height would pass [`MAX_HEIGHT`].
fn request_width_for_zoom(
    view_w: f64,
    view_h: f64,
    scale: f64,
    pic_w: u32,
    pic_h: u32,
    zoom: f64,
) -> u32 {
    let mut logical = view_w;
    if pic_w > 0 && pic_h > 0 && !is_long(pic_w, pic_h) && view_h > 0.0 {
        logical = logical.min(view_h * f64::from(pic_w) / f64::from(pic_h));
    }
    let px = (logical * zoom.max(1.0) * scale.max(1.0)).ceil().max(1.0) as u32;
    let rounded = px.div_ceil(WIDTH_STEP).saturating_mul(WIDTH_STEP);
    rounded.min(max_request_width(pic_w, pic_h))
}

fn should_upgrade(loaded_w: u32, target_w: u32, max_w: u32) -> bool {
    target_w > loaded_w && (u64::from(target_w) * 4 >= u64::from(loaded_w) * 5 || target_w >= max_w)
}

/// Suggest a safe local filename from an image URL, preserving its original
/// extension (after stripping any `@...` resize suffix, query, and fragment).
fn default_save_name(url: &str) -> String {
    let raw = bili_api::image_url_width(url, 0);
    let without_query = raw.split(['?', '#']).next().unwrap_or("");
    let path = if let Some((_, rest)) = without_query.split_once("://") {
        rest.split_once('/').map_or("", |(_, p)| p)
    } else if let Some(rest) = without_query.strip_prefix("//") {
        rest.split_once('/').map_or("", |(_, p)| p)
    } else {
        without_query
    };
    let seg = path.rsplit('/').next().unwrap_or("").trim();
    if seg.is_empty()
        || seg == "."
        || seg == ".."
        || seg.contains('\\')
        || seg.chars().any(char::is_control)
    {
        return "image.jpg".to_owned();
    }
    if let Some((stem, ext)) = seg.rsplit_once('.')
        && !stem.is_empty()
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif"
        )
    {
        return seg.to_owned();
    }
    format!("{seg}.jpg")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_threshold() {
        assert!(!is_long(1000, 2500));
        assert!(is_long(1000, 2501));
        assert!(!is_long(0, 1000), "unknown width is not long");
    }

    #[test]
    fn keep_range_is_current_and_neighbours() {
        assert_eq!(keep_range(0, 1), 0..=0);
        assert_eq!(keep_range(0, 9), 0..=1);
        assert_eq!(keep_range(4, 9), 3..=5);
        assert_eq!(keep_range(8, 9), 7..=8);
    }

    #[test]
    fn landscape_requests_view_width() {
        // 1280×720 view, 16:9 picture: drawn 1280 wide.
        assert_eq!(request_width(1280.0, 720.0, 1.0, 4000, 2250), 1280);
        assert_eq!(request_width(1280.0, 720.0, 1.5, 4000, 2250), 1920);
    }

    #[test]
    fn fitted_portrait_requests_drawn_width() {
        // 1:2 picture in a 720-high view is drawn 360 wide.
        assert_eq!(request_width(1280.0, 720.0, 1.0, 2000, 4000), 480);
        assert_eq!(request_width(1280.0, 720.0, 2.0, 2000, 4000), 800);
    }

    #[test]
    fn long_picture_requests_full_view_width() {
        assert_eq!(request_width(1280.0, 720.0, 1.0, 1080, 10000), 1080);
        assert_eq!(request_width(1000.0, 720.0, 1.0, 2000, 20000), 1120);
    }

    #[test]
    fn long_picture_stays_under_height_cap() {
        // 1080×40000: full 1080 would be 40000 high; 16000 high is 432 wide.
        assert_eq!(request_width(1280.0, 720.0, 1.0, 1080, 40000), 432);
        assert_eq!(request_width(1280.0, 720.0, 2.0, 2000, 20000), 1600);
    }

    #[test]
    fn capped_at_original_or_unknown_cap() {
        assert_eq!(request_width(1280.0, 720.0, 2.0, 800, 450), 800);
        assert_eq!(request_width(3000.0, 2000.0, 1.0, 0, 0), UNKNOWN_WIDTH_CAP);
        assert_eq!(request_width(1281.0, 720.0, 1.0, 0, 0), 1440);
    }

    #[test]
    fn zoom_upgrade_requests_higher_width_within_caps() {
        // At 1x in 1280x720, 4000x2250 asks for 1280; at 2x asks for 2560; at 4x capped at 4000.
        assert_eq!(
            request_width_for_zoom(1280.0, 720.0, 1.0, 4000, 2250, 1.0),
            1280
        );
        assert_eq!(
            request_width_for_zoom(1280.0, 720.0, 1.0, 4000, 2250, 2.0),
            2560
        );
        assert_eq!(
            request_width_for_zoom(1280.0, 720.0, 1.0, 4000, 2250, 4.0),
            4000
        );
        // Height-capped long picture never exceeds MAX_HEIGHT cap even when zoomed.
        assert_eq!(
            request_width_for_zoom(1280.0, 720.0, 1.0, 1080, 40000, 4.0),
            432
        );
        // Upgrade threshold: +25% or hitting max.
        assert!(!should_upgrade(1280, 1440, 4000));
        assert!(should_upgrade(1280, 1600, 4000));
        assert!(should_upgrade(1280, 1440, 1440));
    }

    #[test]
    fn default_save_name_extracts_safe_filename() {
        assert_eq!(
            default_save_name("https://i0.hdslb.com/bfs/new_dyn/abc123.png@960w.jpg"),
            "abc123.png"
        );
        assert_eq!(
            default_save_name("https://i0.hdslb.com/bfs/new_dyn/pic.GIF?x=1#frag"),
            "pic.GIF"
        );
        assert_eq!(
            default_save_name("https://i0.hdslb.com/bfs/new_dyn/noext"),
            "noext.jpg"
        );
        assert_eq!(default_save_name("https://i0.hdslb.com"), "image.jpg");
        assert_eq!(default_save_name("https://i0.hdslb.com/.."), "image.jpg");
        assert_eq!(default_save_name(""), "image.jpg");
    }

    // One test: GTK may only be initialised from one thread per process.
    // GDK_BACKEND=x11 xvfb-run -a cargo test -p bilinux image_viewer -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn image_viewer_widget_checks() {
        use std::cell::Cell as StdCell;
        use std::time::{Duration, Instant};

        gtk4::init().expect("display");
        adw::init().expect("adw");
        crate::theme::install();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let viewer = ImageViewer::new(client);

        let overlay = gtk4::Overlay::new();
        let bg_btn = gtk4::Button::with_label("bg");
        overlay.set_child(Some(&bg_btn));
        overlay.add_overlay(viewer.widget());
        let win = gtk4::Window::builder()
            .default_width(360)
            .default_height(600)
            .child(&overlay)
            .build();
        win.present();
        let ctx = glib::MainContext::default();
        let run = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                glib::timeout_add_local_once(Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        run(100);

        let make_tex = |w: i32, h: i32| {
            let bytes = vec![200u8; (w * h * 4) as usize];
            gdk::MemoryTexture::new(
                w,
                h,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(bytes),
                (w * 4) as usize,
            )
            .upcast::<gdk::Texture>()
        };
        let pics: Rc<[DynPic]> = Rc::from(vec![
            DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/one.png".to_owned(),
                width: 800,
                height: 600,
            },
            DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/two.jpg".to_owned(),
                width: 800,
                height: 600,
            },
        ]);

        viewer.open(pics, 0);
        viewer.textures.borrow_mut().insert(
            0,
            LoadedImage {
                image: DecodedImage::Static(make_tex(800, 600)),
                requested_width: 480,
            },
        );
        viewer.textures.borrow_mut().insert(
            1,
            LoadedImage {
                image: DecodedImage::Static(make_tex(800, 600)),
                requested_width: 480,
            },
        );
        viewer.display_current();
        run(100);
        assert!(viewer.canvas.width() > 0);

        // Narrow 360px host: toolbar must fit without overflowing.
        let toolbar_w = viewer.counter.parent().expect("toolbar").width();
        assert!(toolbar_w <= 360, "toolbar width {toolbar_w} exceeds 360",);
        assert_eq!(viewer.zoom_reset_btn.label().as_deref(), Some("100%"));
        assert!(!viewer.zoom_out_btn.is_sensitive());
        assert!(!viewer.zoom_reset_btn.is_sensitive());
        assert!(viewer.zoom_in_btn.is_sensitive());

        // Zoom via button, double-click, keyboard, and focus-parking check.
        viewer.zoom_in_btn.emit_clicked();
        assert_eq!(viewer.zoom_reset_btn.label().as_deref(), Some("125%"));
        assert!(viewer.zoom_out_btn.is_sensitive());
        assert!(viewer.zoom_reset_btn.is_sensitive());
        assert!(viewer.canvas.can_pan());

        // Focus zoom_out_btn and click back to 100%: focus must park on close_btn,
        // never dropping to None (so Esc closes viewer instead of leaking).
        viewer.zoom_out_btn.grab_focus();
        viewer.zoom_out_btn.emit_clicked();
        assert!(!viewer.zoom_out_btn.is_sensitive());
        assert_eq!(
            gtk4::prelude::GtkWindowExt::focus(&win).as_ref(),
            Some(viewer.close_btn.upcast_ref::<gtk4::Widget>())
        );

        // Keyboard + / - / 0 and switch reset.
        assert_eq!(
            viewer.on_key(gdk::Key::equal, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        assert_eq!(viewer.zoom_reset_btn.label().as_deref(), Some("125%"));
        viewer.step(1);
        assert_eq!(viewer.zoom_reset_btn.label().as_deref(), Some("100%"));

        // Double click toggles 200% -> 100%.
        assert!(viewer.canvas.toggle_double_click_at(180.0, 300.0));
        assert_eq!(viewer.zoom_reset_btn.label().as_deref(), Some("200%"));
        assert_eq!(
            viewer.on_key(gdk::Key::_0, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Stop
        );
        assert_eq!(viewer.zoom_reset_btn.label().as_deref(), Some("100%"));

        // Idle zero paints check after CSS transitions (200 ms) settle.
        run(400);
        let clock = win.frame_clock().expect("frame clock");
        let paints = Rc::new(StdCell::new(0u32));
        let paints_c = Rc::clone(&paints);
        let id = clock.connect_after_paint(move |_| {
            paints_c.set(paints_c.get() + 1);
        });
        run(1000);
        clock.disconnect(id);
        assert_eq!(paints.get(), 0, "image viewer must paint 0 frames at rest");

        // Escape closes viewer.
        assert_eq!(
            viewer.on_key(gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        assert!(!viewer.is_open());
        win.close();
    }
}
