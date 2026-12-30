//! Private-message (whisper) composer mounted at the bottom of the right chat
//! column: multi-line text input (`Enter` sends, `Shift+Enter` inserts newline,
//! Bubble-phase key handling so IME preedit commit is preserved), 2000-byte
//! JSON payload guard, JPG/PNG/GIF attachment strip (file dialog, drag-and-drop,
//! `Ctrl+V` clipboard paste) backed by `client.upload_im_image`, sequential
//! text-then-image delivery with failure preservation, and read-only banner for
//! system notification sessions.
//!
//! Zero background timers; spinners run strictly while mapped and uploading or
//! sending. Never logs message content, local filenames/paths, image URLs,
//! `msg_key`, `talker_id`, or `key_hit_toast`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::{
    Client, IM_GIF_MAX_BYTES, IM_IMAGE_MAX_BYTES, UploadedPic, WHISPER_CONTENT_MAX_BYTES,
    WhisperBody, WhisperMsg,
};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;

use crate::icons;
use crate::runtime;
use crate::theme;
use crate::whisper_model::whisper_write_error_text;
use crate::widgets::reply_pictures::{self, CellState, MAX_PICTURES, MIN_SIDE, ReplyPictures};

/// Byte threshold above which the serialized payload counter is shown.
pub const WHISPER_BYTE_WARN_THRESHOLD: usize = 1600;
/// Minimum content height (px) for the input scroll area.
const INPUT_MIN_HEIGHT: i32 = 38;
/// Maximum content height (px) for the input scroll area before scrolling.
const INPUT_MAX_HEIGHT: i32 = 120;
const PLACEHOLDER_TEXT: &str = "发私信…（Enter 发送，Shift+Enter 换行）";
const DEFAULT_READONLY_TEXT: &str = "官方系统通知不支持回复";
const READ_FAILED: &str = "图片读取失败";

/// Exact UTF-8 byte length of the serialized `{"content": text}` payload sent
/// as `msg[content]` to `web_im/v1/web_im/send_msg`.
pub fn whisper_text_payload_bytes(text: &str) -> usize {
    serde_json::json!({ "content": text }).to_string().len()
}

/// Pure gate deciding whether the composer can currently submit.
pub fn can_send_whisper(
    talker_id: Option<u64>,
    readonly: bool,
    sending: bool,
    text: &str,
    total_pics: usize,
    all_pics_done: bool,
) -> bool {
    let has_talker = talker_id.is_some_and(|id| id > 0);
    let has_text = !text.trim().is_empty();
    let text_within_limit =
        !has_text || whisper_text_payload_bytes(text) <= WHISPER_CONTENT_MAX_BYTES;
    has_talker
        && !readonly
        && !sending
        && (has_text || total_pics > 0)
        && (total_pics == 0 || all_pics_done)
        && text_within_limit
}

/// Why a candidate whisper image was rejected locally before upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImPicReject {
    /// Not JPEG / PNG / GIF by magic bytes (or undecodable).
    Format,
    /// JPEG / PNG exceeds [`IM_IMAGE_MAX_BYTES`] (20 MiB).
    TooLarge,
    /// GIF exceeds [`IM_GIF_MAX_BYTES`] (1 MiB).
    GifTooLarge,
    /// Width or height smaller than [`MIN_SIDE`] (10 px).
    TooSmall,
    /// Strip already holds [`MAX_PICTURES`] (9) images.
    Full,
}

impl ImPicReject {
    pub fn text(self) -> &'static str {
        match self {
            Self::Format => "只支持 JPG / PNG / GIF 图片",
            Self::TooLarge => "图片不能超过 20MB",
            Self::GifTooLarge => "GIF 图片不能超过 1MB",
            Self::TooSmall => "图片太小",
            Self::Full => "最多 9 张图片",
        }
    }
}

/// Sniff `image/jpeg`, `image/png`, or `image/gif` strictly from magic bytes
/// (file extensions are ignored).
pub fn sniff_im_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}

/// Square thumbnail pixel rows produced off the main thread (`Send`).
struct Thumb {
    side: i32,
    stride: usize,
    alpha: bool,
    pixels: glib::Bytes,
}

/// Validated whisper image and its decoded square thumbnail.
pub struct PreparedImImage {
    pub mime: &'static str,
    pub width: i32,
    pub height: i32,
    thumb: Thumb,
}

impl PreparedImImage {
    /// Build a `gdk::Texture` from the decoded thumbnail rows on the main thread.
    pub fn texture(&self) -> gdk::Texture {
        let t = &self.thumb;
        let format = if t.alpha {
            gdk::MemoryFormat::R8g8b8a8
        } else {
            gdk::MemoryFormat::R8g8b8
        };
        gdk::MemoryTexture::new(t.side, t.side, format, &t.pixels, t.stride).upcast()
    }
}

/// Validate magic bytes, format-specific size limits (GIF ≤ 1 MiB, JPEG/PNG ≤ 20 MiB),
/// minimum dimensions (≥ 10 px), and decode a square thumbnail via `PixbufLoader`
/// using [`reply_pictures::decode_size`]. Blocking: run on the blocking pool.
pub fn prepare_im_image(bytes: &[u8]) -> Result<PreparedImImage, ImPicReject> {
    use gtk4::gdk_pixbuf::{self, prelude::*};

    let mime = sniff_im_mime(bytes).ok_or(ImPicReject::Format)?;
    if mime == "image/gif" {
        if bytes.len() > IM_GIF_MAX_BYTES {
            return Err(ImPicReject::GifTooLarge);
        }
    } else if bytes.len() > IM_IMAGE_MAX_BYTES {
        return Err(ImPicReject::TooLarge);
    }

    let loader = gdk_pixbuf::PixbufLoader::with_mime_type(mime).map_err(|_| ImPicReject::Format)?;
    let original = Rc::new(Cell::new((0, 0)));
    {
        let original = Rc::clone(&original);
        loader.connect_size_prepared(move |loader, w, h| {
            original.set((w, h));
            let (dw, dh) = reply_pictures::decode_size(w, h);
            loader.set_size(dw, dh);
        });
    }
    let written = loader.write(bytes).and_then(|()| loader.close());
    let (width, height) = original.get();
    if width > 0 && height > 0 && (width < MIN_SIDE || height < MIN_SIDE) {
        return Err(ImPicReject::TooSmall);
    }
    let pixbuf = written
        .ok()
        .and_then(|()| {
            loader
                .pixbuf()
                .or_else(|| loader.animation().and_then(|a| a.static_image()))
        })
        .ok_or(ImPicReject::Format)?;
    let (width, height) = if width > 0 && height > 0 {
        (width, height)
    } else {
        (pixbuf.width(), pixbuf.height())
    };
    if width < MIN_SIDE || height < MIN_SIDE {
        return Err(ImPicReject::TooSmall);
    }
    let pixbuf = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    let side = pixbuf.width().min(pixbuf.height());
    if side <= 0 {
        return Err(ImPicReject::Format);
    }
    let square = pixbuf
        .new_subpixbuf(
            (pixbuf.width() - side) / 2,
            (pixbuf.height() - side) / 2,
            side,
            side,
        )
        .copy()
        .ok_or(ImPicReject::Format)?;
    let thumb = Thumb {
        side,
        stride: usize::try_from(square.rowstride()).unwrap_or(0),
        alpha: square.has_alpha(),
        pixels: square.read_pixel_bytes(),
    };
    Ok(PreparedImImage {
        mime,
        width,
        height,
        thumb,
    })
}

#[derive(Debug, Clone)]
enum PicState {
    Uploading,
    Done(UploadedPic),
    Failed,
}

struct PicEntry {
    id: u64,
    state: PicState,
    bytes: glib::Bytes,
    mime: &'static str,
}

type SentFn = Rc<dyn Fn(u64, WhisperMsg)>;

pub struct WhisperComposer {
    client: Client,
    toasts: adw::ToastOverlay,
    widget: gtk4::Box,
    readonly_bar: gtk4::Box,
    readonly_label: gtk4::Label,
    editor_box: gtk4::Box,
    pictures: Rc<ReplyPictures>,
    input_overlay: gtk4::Overlay,
    scroll: gtk4::ScrolledWindow,
    view: gtk4::TextView,
    placeholder: gtk4::Label,
    pic_btn: gtk4::Button,
    byte_label: gtk4::Label,
    send_btn: gtk4::Button,
    send_spinner: gtk4::Spinner,

    talker_id: Cell<Option<u64>>,
    readonly: Cell<bool>,
    sending: Cell<bool>,
    preedit: Cell<bool>,
    vscroll_sync_pending: Cell<bool>,
    pics: RefCell<Vec<PicEntry>>,
    next_pic_id: Cell<u64>,
    /// Bumped on clear / talker change / stop_activity so late decodes and
    /// uploads are discarded cleanly.
    pic_epoch: Cell<u32>,
    /// Bumped on talker change / stop_activity / new send so stale sends drop.
    send_gen: Cell<u32>,
    on_sent: RefCell<Option<SentFn>>,
}

impl WhisperComposer {
    pub fn new(client: Client, toasts: adw::ToastOverlay) -> Rc<Self> {
        let readonly_icon = gtk4::Image::builder()
            .icon_name(icons::INFO)
            .pixel_size(14)
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label"])
            .build();
        let readonly_label = gtk4::Label::builder()
            .label(DEFAULT_READONLY_TEXT)
            .xalign(0.0)
            .hexpand(true)
            .wrap(true)
            .css_classes(["dim-label"])
            .build();
        let readonly_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .visible(false)
            .css_classes([theme::WHISPER_COMPOSER_READONLY])
            .build();
        readonly_bar.append(&readonly_icon);
        readonly_bar.append(&readonly_label);

        let pictures = ReplyPictures::new();

        let view = gtk4::TextView::builder()
            .wrap_mode(gtk4::WrapMode::WordChar)
            .accepts_tab(false)
            .hexpand(true)
            .build();
        view.update_property(&[gtk4::accessible::Property::Label("私信内容")]);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::External)
            .propagate_natural_height(true)
            .min_content_height(INPUT_MIN_HEIGHT)
            .max_content_height(INPUT_MAX_HEIGHT)
            .child(&view)
            .build();
        let placeholder = gtk4::Label::builder()
            .label(PLACEHOLDER_TEXT)
            .xalign(0.0)
            .valign(gtk4::Align::Start)
            .halign(gtk4::Align::Fill)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .can_target(false)
            .css_classes(["dim-label", theme::WHISPER_COMPOSER_PLACEHOLDER])
            .build();
        let input_overlay = gtk4::Overlay::builder()
            .child(&scroll)
            .hexpand(true)
            .css_classes([theme::WHISPER_COMPOSER_INPUT])
            .build();
        input_overlay.add_overlay(&placeholder);

        let pic_btn = gtk4::Button::builder()
            .icon_name(icons::ADD_PHOTO)
            .tooltip_text("发送图片（JPG / PNG / GIF）")
            .focus_on_click(false)
            .css_classes(["flat", theme::ICON_BTN])
            .build();
        let byte_label = gtk4::Label::builder()
            .xalign(1.0)
            .valign(gtk4::Align::Center)
            .visible(false)
            .css_classes(["caption", theme::WHISPER_BYTE_COUNT])
            .build();
        let send_spinner = gtk4::Spinner::builder()
            .width_request(14)
            .height_request(14)
            .visible(false)
            .build();
        let send_label = gtk4::Label::new(Some("发送"));
        let send_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();
        send_box.append(&send_spinner);
        send_box.append(&send_label);
        let send_btn = gtk4::Button::builder()
            .child(&send_box)
            .sensitive(false)
            .css_classes(["suggested-action", "pill", theme::REPLY_SEND])
            .build();

        let footer = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Center)
            .build();
        footer.append(&byte_label);
        footer.append(&pic_btn);
        footer.append(&send_btn);

        let editor_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(6)
            .build();
        editor_box.append(pictures.widget());
        editor_box.append(&input_overlay);
        editor_box.append(&footer);

        let widget = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(6)
            .css_classes([theme::WHISPER_COMPOSER])
            .build();
        widget.append(&readonly_bar);
        widget.append(&editor_box);

        let this = Rc::new(Self {
            client,
            toasts,
            widget,
            readonly_bar,
            readonly_label,
            editor_box,
            pictures,
            input_overlay,
            scroll,
            view,
            placeholder,
            pic_btn,
            byte_label,
            send_btn,
            send_spinner,
            talker_id: Cell::new(None),
            readonly: Cell::new(false),
            sending: Cell::new(false),
            preedit: Cell::new(false),
            vscroll_sync_pending: Cell::new(false),
            pics: RefCell::new(Vec::new()),
            next_pic_id: Cell::new(1),
            pic_epoch: Cell::new(0),
            send_gen: Cell::new(0),
            on_sent: RefCell::new(None),
        });
        this.connect();
        this.refresh_controls();
        this
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.widget
    }

    /// Invoked after a send batch delivers at least one message (text or image)
    /// with `(talker_id, last_sent_msg_preview_hint)`.
    pub fn set_on_sent(&self, f: impl Fn(u64, WhisperMsg) + 'static) {
        *self.on_sent.borrow_mut() = Some(Rc::new(f));
    }

    /// Switch the composer to `talker_id` (`None` when no conversation is open)
    /// and apply read-only state (e.g. `system_msg_type == 5`).
    pub fn set_talker(&self, talker_id: Option<u64>, readonly: bool) {
        if self.talker_id.get() != talker_id {
            self.send_gen.set(self.send_gen.get().wrapping_add(1));
            self.sending.set(false);
            self.preedit.set(false);
            self.set_drop_active(false);
            self.clear_pictures();
            self.view.buffer().set_text("");
            self.talker_id.set(talker_id);
        }
        self.set_readonly(readonly, None);
        self.sync_spinners();
    }

    /// Toggle read-only mode (hides editor and shows a subtle notice banner).
    pub fn set_readonly(&self, readonly: bool, message: Option<&str>) {
        self.readonly.set(readonly);
        self.readonly_label
            .set_label(message.unwrap_or(DEFAULT_READONLY_TEXT));
        self.readonly_bar.set_visible(readonly);
        self.editor_box.set_visible(!readonly);
        if readonly {
            self.set_drop_active(false);
        }
        self.refresh_controls();
    }

    /// Stop all spinners, clear drag highlight, and invalidate in-flight upload
    /// / send continuations (tab switch, unmap, destination leave).
    pub fn stop_activity(&self) {
        self.send_spinner.set_spinning(false);
        self.send_spinner.set_visible(false);
        self.set_drop_active(false);
        self.pic_epoch.set(self.pic_epoch.get().wrapping_add(1));
        self.send_gen.set(self.send_gen.get().wrapping_add(1));
        if self.sending.replace(false) {
            self.refresh_controls();
        }
        // Any picture still uploading had its epoch invalidated above: move it
        // to Failed so its cell spinner stops immediately and the user can retry.
        let mut stopped_ids = Vec::new();
        {
            let mut pics = self.pics.borrow_mut();
            for entry in pics.iter_mut() {
                if matches!(entry.state, PicState::Uploading) {
                    entry.state = PicState::Failed;
                    stopped_ids.push(entry.id);
                }
            }
        }
        for id in stopped_ids {
            self.pictures.set_state(id, CellState::Failed);
        }
        self.refresh_controls();
    }

    /// Full reset on logout / account switch.
    pub fn clear_all(&self) {
        self.stop_activity();
        self.talker_id.set(None);
        self.preedit.set(false);
        self.clear_pictures();
        self.view.buffer().set_text("");
        self.set_readonly(false, None);
        self.refresh_controls();
    }

    /// Sync spinner state strictly with `mapped && sending`.
    pub fn sync_spinners(&self) {
        let active = self.widget.is_mapped() && self.sending.get();
        self.send_spinner.set_visible(active);
        self.send_spinner.set_spinning(active);
    }

    pub fn blocks_refresh(&self) -> bool {
        self.sending.get()
            || self.preedit.get()
            || self.view.has_focus()
            || self.view.buffer().char_count() > 0
            || !self.pics.borrow().is_empty()
    }

    /// Current untrimmed input text.
    pub fn text(&self) -> String {
        let buffer = self.view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    #[cfg(test)]
    pub(crate) fn set_text_for_test(&self, text: &str) {
        self.view.buffer().set_text(text);
    }

    #[cfg(test)]
    pub(crate) fn is_readonly(&self) -> bool {
        self.readonly.get()
    }

    #[cfg(test)]
    pub(crate) fn editor_visible(&self) -> bool {
        self.editor_box.is_visible()
    }

    #[cfg(test)]
    pub(crate) fn readonly_bar_visible(&self) -> bool {
        self.readonly_bar.is_visible()
    }

    #[cfg(test)]
    pub(crate) fn send_sensitive(&self) -> bool {
        self.send_btn.is_sensitive()
    }

    #[cfg(test)]
    pub(crate) fn spinners_spinning(&self) -> bool {
        self.send_spinner.is_spinning() || self.pictures.spinning()
    }

    #[cfg(test)]
    pub(crate) fn footer_widgets_for_test(
        &self,
    ) -> (&gtk4::Overlay, &gtk4::Label, &gtk4::Button, &gtk4::Button) {
        (
            &self.input_overlay,
            &self.byte_label,
            &self.pic_btn,
            &self.send_btn,
        )
    }

    fn usable(&self) -> bool {
        self.talker_id.get().is_some_and(|id| id > 0) && !self.readonly.get() && !self.sending.get()
    }

    fn pictures_allowed(&self) -> bool {
        self.usable()
    }

    fn has_room(&self) -> bool {
        self.pics.borrow().len() < MAX_PICTURES
    }

    fn can_send(&self) -> bool {
        let pics = self.pics.borrow();
        let total = pics.len();
        let all_done = pics.iter().all(|p| matches!(p.state, PicState::Done(_)));
        drop(pics);
        can_send_whisper(
            self.talker_id.get(),
            self.readonly.get(),
            self.sending.get(),
            &self.text(),
            total,
            all_done,
        )
    }

    fn connect(self: &Rc<Self>) {
        {
            let weak = Rc::downgrade(self);
            self.view.buffer().connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.refresh_controls();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.view.connect_preedit_changed(move |_, preedit| {
                if let Some(this) = weak.upgrade() {
                    this.preedit.set(!preedit.is_empty());
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.view.connect_has_focus_notify(move |view| {
                if !view.has_focus()
                    && let Some(this) = weak.upgrade()
                {
                    this.preedit.set(false);
                }
            });
        }
        {
            // Default Bubble phase on `TextView`: preserves IME preedit commit
            // Enter (and guards on `self.preedit`). Plain Enter submits;
            // Shift+Enter inserts a newline normally.
            let keys = gtk4::EventControllerKey::new();
            let weak = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, mods| match weak.upgrade() {
                Some(this) => this.on_key_pressed(key, mods),
                None => glib::Propagation::Proceed,
            });
            self.view.add_controller(keys);
        }
        {
            let weak = Rc::downgrade(self);
            self.send_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.send_now();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.pic_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.pick_files();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.pictures.set_on_remove(move |id| {
                if let Some(this) = weak.upgrade() {
                    this.remove_picture(id);
                }
            });
            let weak = Rc::downgrade(self);
            self.pictures.set_on_retry(move |id| {
                if let Some(this) = weak.upgrade() {
                    this.retry_picture(id);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.view.connect_paste_clipboard(move |view| {
                if let Some(this) = weak.upgrade()
                    && this.paste_picture()
                {
                    view.stop_signal_emission_by_name("paste-clipboard");
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.scroll.vadjustment().connect_upper_notify(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule_vscrollbar_sync();
                }
            });
            let weak = Rc::downgrade(self);
            self.scroll
                .vadjustment()
                .connect_page_size_notify(move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.schedule_vscrollbar_sync();
                    }
                });
        }
        {
            let weak = Rc::downgrade(self);
            self.widget.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sync_spinners();
                }
            });
            let weak = Rc::downgrade(self);
            self.widget.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.stop_activity();
                }
            });
        }
        {
            // Capture-phase file drop target: intercepts dragged image files
            // before TextView can paste `file://` text, while letting plain
            // text drags through.
            let drop = gtk4::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
            drop.set_types(&[gdk::FileList::static_type(), gio::File::static_type()]);
            drop.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            drop.connect_enter(move |_, _, _| match weak.upgrade() {
                Some(this) => this.on_drop_hover(),
                None => gdk::DragAction::empty(),
            });
            let weak = Rc::downgrade(self);
            drop.connect_motion(move |_, _, _| match weak.upgrade() {
                Some(this) => this.on_drop_hover(),
                None => gdk::DragAction::empty(),
            });
            let weak = Rc::downgrade(self);
            drop.connect_leave(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.set_drop_active(false);
                }
            });
            let weak = Rc::downgrade(self);
            drop.connect_drop(move |_, value, _, _| match weak.upgrade() {
                Some(this) => this.on_drop_value(value),
                None => false,
            });
            self.widget.add_controller(drop);

            // Prevent `TextView`'s built-in `DropTarget` from accepting file
            // drops (which also advertise `text/plain` with `file://` URIs)
            // when `!pictures_allowed()`.
            let controllers = self.view.observe_controllers();
            for i in 0..controllers.n_items() {
                if let Some(target) = controllers.item(i).and_downcast::<gtk4::DropTarget>() {
                    target.connect_accept(text_view_accepts_drop);
                }
            }
        }
    }

    fn on_key_pressed(
        self: &Rc<Self>,
        key: gdk::Key,
        mods: gdk::ModifierType,
    ) -> glib::Propagation {
        use gdk::Key;
        let enter = matches!(key, Key::Return | Key::KP_Enter | Key::ISO_Enter);
        if !enter || self.preedit.get() {
            return glib::Propagation::Proceed;
        }
        let has_mods = mods.intersects(
            gdk::ModifierType::SHIFT_MASK
                | gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK,
        );
        if has_mods {
            return glib::Propagation::Proceed;
        }
        if self.can_send() {
            self.send_now();
            return glib::Propagation::Stop;
        }
        let text = self.text();
        if !text.trim().is_empty() && whisper_text_payload_bytes(&text) > WHISPER_CONTENT_MAX_BYTES
        {
            crate::toasts::show(&self.toasts, "消息内容过长，请精简后再试");
            return glib::Propagation::Stop;
        }
        glib::Propagation::Stop
    }

    fn refresh_controls(&self) {
        let has_talker = self.talker_id.get().is_some_and(|id| id > 0);
        let ready = has_talker && !self.readonly.get();
        let sending = self.sending.get();
        let editable = ready && !sending;

        let text = self.text();
        self.view.set_sensitive(ready);
        self.view.set_editable(editable);
        self.view.set_cursor_visible(editable);
        self.placeholder.set_visible(text.is_empty());

        let payload_bytes = if text.is_empty() {
            0
        } else {
            whisper_text_payload_bytes(&text)
        };
        let show_counter = payload_bytes > WHISPER_BYTE_WARN_THRESHOLD;
        self.byte_label.set_visible(show_counter);
        if show_counter {
            self.byte_label
                .set_label(&format!("{payload_bytes}/{WHISPER_CONTENT_MAX_BYTES}"));
        }
        let over_limit = payload_bytes > WHISPER_CONTENT_MAX_BYTES;
        if over_limit {
            if !self.byte_label.has_css_class(theme::WHISPER_BYTE_OVER) {
                self.byte_label.add_css_class(theme::WHISPER_BYTE_OVER);
            }
        } else if self.byte_label.has_css_class(theme::WHISPER_BYTE_OVER) {
            self.byte_label.remove_css_class(theme::WHISPER_BYTE_OVER);
        }

        let total_pics = self.pics.borrow().len();
        self.pic_btn
            .set_sensitive(editable && total_pics < MAX_PICTURES);
        self.pictures.widget().set_sensitive(editable);
        self.send_btn.set_sensitive(self.can_send());
        if !editable {
            self.set_drop_active(false);
        }
    }

    fn desired_vscrollbar_policy(&self) -> gtk4::PolicyType {
        let vadj = self.scroll.vadjustment();
        let upper = vadj.upper();
        let page_size = vadj.page_size();
        if page_size > 0.0 && upper > f64::from(INPUT_MAX_HEIGHT) + 1.0 && upper > page_size + 1.0 {
            gtk4::PolicyType::Automatic
        } else {
            gtk4::PolicyType::External
        }
    }

    fn schedule_vscrollbar_sync(self: &Rc<Self>) {
        if self.desired_vscrollbar_policy() == self.scroll.vscrollbar_policy()
            || self.vscroll_sync_pending.replace(true)
        {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.vscroll_sync_pending.set(false);
            let want = this.desired_vscrollbar_policy();
            if this.scroll.vscrollbar_policy() != want {
                this.scroll.set_vscrollbar_policy(want);
            }
        });
    }

    fn clear_pictures(&self) {
        self.pic_epoch.set(self.pic_epoch.get().wrapping_add(1));
        let had = !self.pics.borrow().is_empty();
        self.pics.borrow_mut().clear();
        self.pictures.clear();
        if had {
            self.refresh_controls();
        }
    }

    fn remove_picture(&self, id: u64) {
        if self.sending.get() {
            return;
        }
        self.pics.borrow_mut().retain(|p| p.id != id);
        self.pictures.remove(id);
        self.refresh_controls();
    }

    fn retry_picture(self: &Rc<Self>, id: u64) {
        if !self.pictures_allowed() {
            return;
        }
        let again = {
            let mut pics = self.pics.borrow_mut();
            pics.iter_mut()
                .find(|p| p.id == id && matches!(p.state, PicState::Failed))
                .map(|entry| {
                    entry.state = PicState::Uploading;
                    (entry.bytes.clone(), entry.mime)
                })
        };
        let Some((bytes, mime)) = again else {
            return;
        };
        self.pictures.set_state(id, CellState::Uploading);
        self.refresh_controls();
        self.start_upload(id, self.pic_epoch.get(), bytes, mime);
    }

    fn start_upload(self: &Rc<Self>, id: u64, epoch: u32, bytes: glib::Bytes, mime: &'static str) {
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let raw = bytes.to_vec();
            let result =
                runtime::spawn(async move { client.upload_im_image(raw, mime).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.pic_epoch.get() != epoch {
                return;
            }
            let (cell_state, err_toast) = {
                let mut pics = this.pics.borrow_mut();
                let Some(entry) = pics.iter_mut().find(|p| p.id == id) else {
                    return;
                };
                match result {
                    Ok(Ok(pic)) => {
                        entry.state = PicState::Done(pic);
                        (CellState::Done, None)
                    }
                    Ok(Err(err)) => {
                        entry.state = PicState::Failed;
                        let msg = if err.is_timeout() {
                            "图片上传超时，请点击重试".to_owned()
                        } else {
                            whisper_write_error_text(&err)
                        };
                        (CellState::Failed, Some(msg))
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "whisper image upload join failed");
                        entry.state = PicState::Failed;
                        (
                            CellState::Failed,
                            Some("图片上传失败，请点击重试".to_owned()),
                        )
                    }
                }
            };
            this.pictures.set_state(id, cell_state);
            this.refresh_controls();
            if let Some(msg) = err_toast {
                crate::toasts::show(&this.toasts, &msg);
            }
        });
    }

    fn add_prepared(
        self: &Rc<Self>,
        epoch: u32,
        bytes: glib::Bytes,
        prepared: &PreparedImImage,
    ) -> Result<(), ImPicReject> {
        if self.pic_epoch.get() != epoch || !self.pictures_allowed() {
            return Ok(());
        }
        if !self.has_room() {
            return Err(ImPicReject::Full);
        }
        let id = self.next_pic_id.get();
        self.next_pic_id.set(id + 1);
        tracing::debug!(
            bytes = bytes.len(),
            width = prepared.width,
            height = prepared.height,
            mime = prepared.mime,
            "whisper picture added"
        );
        self.pics.borrow_mut().push(PicEntry {
            id,
            state: PicState::Uploading,
            bytes: bytes.clone(),
            mime: prepared.mime,
        });
        self.pictures.add(id, &prepared.texture());
        self.refresh_controls();
        self.start_upload(id, epoch, bytes, prepared.mime);
        Ok(())
    }

    async fn add_bytes(
        this: &Weak<Self>,
        epoch: u32,
        bytes: glib::Bytes,
    ) -> Result<(), &'static str> {
        let job = bytes.clone();
        let prepared = runtime::spawn_blocking(move || prepare_im_image(&job))
            .await
            .map_err(|_| READ_FAILED)?;
        let prepared = match prepared {
            Ok(p) => p,
            Err(reject) => {
                tracing::debug!(bytes = bytes.len(), ?reject, "whisper picture rejected");
                return Err(reject.text());
            }
        };
        let Some(this) = this.upgrade() else {
            return Ok(());
        };
        this.add_prepared(epoch, bytes, &prepared)
            .map_err(ImPicReject::text)
    }

    fn set_drop_active(&self, active: bool) {
        if active {
            if !self.input_overlay.has_css_class(theme::WHISPER_DROP_ACTIVE) {
                self.input_overlay.add_css_class(theme::WHISPER_DROP_ACTIVE);
            }
        } else if self.input_overlay.has_css_class(theme::WHISPER_DROP_ACTIVE) {
            self.input_overlay
                .remove_css_class(theme::WHISPER_DROP_ACTIVE);
        }
    }

    fn on_drop_hover(&self) -> gdk::DragAction {
        if self.pictures_allowed() {
            self.set_drop_active(true);
            gdk::DragAction::COPY
        } else {
            self.set_drop_active(false);
            gdk::DragAction::empty()
        }
    }

    fn on_drop_value(self: &Rc<Self>, value: &glib::Value) -> bool {
        self.set_drop_active(false);
        if !self.pictures_allowed() {
            return false;
        }
        let files = extract_dropped_files(value);
        if files.is_empty() {
            return false;
        }
        tracing::debug!(files = files.len(), "whisper pictures dropped");
        self.add_files(files);
        true
    }

    fn add_files(self: &Rc<Self>, files: Vec<gio::File>) {
        let epoch = self.pic_epoch.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            Self::add_files_async(weak, epoch, files).await;
        });
    }

    async fn add_files_async(weak: Weak<Self>, epoch: u32, files: Vec<gio::File>) {
        let mut notices: Vec<&'static str> = Vec::new();
        for file in files {
            let Some(this) = weak
                .upgrade()
                .filter(|t| t.pic_epoch.get() == epoch && t.pictures_allowed())
            else {
                return;
            };
            if !this.has_room() {
                notices.push(ImPicReject::Full.text());
                break;
            }
            drop(this);
            let result = match read_im_file(&file).await {
                Ok(bytes) => Self::add_bytes(&weak, epoch, bytes).await,
                Err(text) => Err(text),
            };
            if let Err(text) = result {
                notices.push(text);
            }
        }
        let Some(this) = weak
            .upgrade()
            .filter(|t| t.pic_epoch.get() == epoch && t.pictures_allowed())
        else {
            return;
        };
        let mut shown: Vec<&str> = Vec::new();
        for text in notices {
            if !shown.contains(&text) {
                crate::toasts::show(&this.toasts, text);
                shown.push(text);
            }
        }
    }

    fn pick_files(self: &Rc<Self>) {
        if !self.pictures_allowed() {
            return;
        }
        let filter = gtk4::FileFilter::new();
        filter.set_name(Some("图片（JPG / PNG / GIF）"));
        for mime in ["image/jpeg", "image/png", "image/gif"] {
            filter.add_mime_type(mime);
        }
        for suffix in ["jpg", "jpeg", "png", "gif"] {
            filter.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        let dialog = gtk4::FileDialog::builder()
            .title("选择图片")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let parent = self.widget.root().and_downcast::<gtk4::Window>();
        let epoch = self.pic_epoch.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let list = match dialog.open_multiple_future(parent.as_ref()).await {
                Ok(list) => list,
                Err(e) => {
                    let kind = e.kind::<gtk4::DialogError>();
                    tracing::debug!(?kind, "whisper picture dialog closed");
                    return;
                }
            };
            let files: Vec<gio::File> = (0..list.n_items())
                .filter_map(|i| list.item(i).and_downcast::<gio::File>())
                .collect();
            tracing::debug!(files = files.len(), "whisper pictures picked");
            Self::add_files_async(weak, epoch, files).await;
        });
    }

    fn paste_picture(self: &Rc<Self>) -> bool {
        if !self.pictures_allowed() {
            return false;
        }
        let clipboard = self.view.clipboard();
        let formats = clipboard.formats();
        tracing::debug!(formats = %formats.to_str(), "whisper picture paste");
        let has_text = formats.contain_mime_type("text/plain")
            || formats.contain_mime_type("text/plain;charset=utf-8")
            || formats.contains_type(glib::Type::STRING);
        if has_text
            || !formats
                .union_deserialize_types()
                .contains_type(gdk::Texture::static_type())
        {
            return false;
        }
        if !self.has_room() {
            crate::toasts::show(&self.toasts, ImPicReject::Full.text());
            return true;
        }
        let epoch = self.pic_epoch.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let texture = match clipboard.read_texture_future().await {
                Ok(Some(t)) => t,
                Ok(None) | Err(_) => {
                    tracing::debug!("whisper picture paste: no texture");
                    return;
                }
            };
            let png = runtime::spawn_blocking(move || texture.save_to_png_bytes()).await;
            let result = match png {
                Ok(bytes) => Self::add_bytes(&weak, epoch, bytes).await,
                Err(_) => Err(READ_FAILED),
            };
            if let (Err(text), Some(this)) = (result, weak.upgrade())
                && this.pic_epoch.get() == epoch
                && this.pictures_allowed()
            {
                crate::toasts::show(&this.toasts, text);
            }
        });
        true
    }

    /// Sequentially send text (if non-empty) followed by each uploaded image.
    /// Text failure aborts before images, preserving both text and images;
    /// an image failure keeps remaining unsent images while still notifying
    /// `on_sent` if an earlier item succeeded.
    pub fn send_now(self: &Rc<Self>) {
        if !self.can_send() {
            return;
        }
        let Some(talker_id) = self.talker_id.get().filter(|&id| id > 0) else {
            return;
        };
        let text = self.text();
        let has_text = !text.trim().is_empty();
        let images: Vec<(u64, UploadedPic, &'static str)> = self
            .pics
            .borrow()
            .iter()
            .filter_map(|entry| match &entry.state {
                PicState::Done(pic) => Some((entry.id, pic.clone(), entry.mime)),
                _ => None,
            })
            .collect();

        let send_gen = self.send_gen.get().wrapping_add(1);
        self.send_gen.set(send_gen);
        self.sending.set(true);
        self.refresh_controls();
        self.sync_spinners();

        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let mut last_sent: Option<WhisperMsg> = None;

            if has_text {
                let text_to_send = text.clone();
                let client_text = client.clone();
                let res = runtime::spawn(async move {
                    client_text
                        .whisper_send_text(talker_id, &text_to_send)
                        .await
                })
                .await;
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.send_gen.get() != send_gen || this.talker_id.get() != Some(talker_id) {
                    return;
                }
                match res {
                    Ok(Ok(receipt)) => {
                        this.view.buffer().set_text("");
                        if let Some(hit) = receipt
                            .key_hit_toast
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                        {
                            crate::toasts::show(&this.toasts, hit);
                        }
                        last_sent = Some(WhisperMsg {
                            msg_key: receipt.msg_key,
                            msg_seqno: 0,
                            sender_uid: this.client.self_uid().unwrap_or(0),
                            receiver_id: talker_id,
                            receiver_type: 1,
                            msg_type: 1,
                            msg_status: 0,
                            timestamp: unix_now(),
                            msg_source: 0,
                            body: WhisperBody::Text {
                                text,
                                spans: Vec::new(),
                            },
                        });
                    }
                    Ok(Err(err)) => {
                        crate::toasts::show(&this.toasts, &whisper_write_error_text(&err));
                        this.sending.set(false);
                        this.refresh_controls();
                        this.sync_spinners();
                        return;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "whisper send text join failed");
                        crate::toasts::show(&this.toasts, "操作失败，请稍后重试");
                        this.sending.set(false);
                        this.refresh_controls();
                        this.sync_spinners();
                        return;
                    }
                }
            }

            for (pic_id, uploaded, mime) in images {
                let client_img = client.clone();
                let pic_for_send = uploaded.clone();
                let res = runtime::spawn(async move {
                    client_img
                        .whisper_send_image(talker_id, &pic_for_send, mime)
                        .await
                })
                .await;
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.send_gen.get() != send_gen || this.talker_id.get() != Some(talker_id) {
                    return;
                }
                match res {
                    Ok(Ok(receipt)) => {
                        this.pics.borrow_mut().retain(|p| p.id != pic_id);
                        this.pictures.remove(pic_id);
                        if let Some(hit) = receipt
                            .key_hit_toast
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                        {
                            crate::toasts::show(&this.toasts, hit);
                        }
                        last_sent = Some(WhisperMsg {
                            msg_key: receipt.msg_key,
                            msg_seqno: 0,
                            sender_uid: this.client.self_uid().unwrap_or(0),
                            receiver_id: talker_id,
                            receiver_type: 1,
                            msg_type: 2,
                            msg_status: 0,
                            timestamp: unix_now(),
                            msg_source: 0,
                            body: WhisperBody::Image {
                                url: uploaded.url,
                                width: uploaded.width,
                                height: uploaded.height,
                                is_sticker: false,
                                expired: false,
                            },
                        });
                    }
                    Ok(Err(err)) => {
                        crate::toasts::show(&this.toasts, &whisper_write_error_text(&err));
                        break;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "whisper send image join failed");
                        crate::toasts::show(&this.toasts, "操作失败，请稍后重试");
                        break;
                    }
                }
            }

            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.send_gen.get() != send_gen || this.talker_id.get() != Some(talker_id) {
                return;
            }
            this.sending.set(false);
            this.refresh_controls();
            this.sync_spinners();

            if let Some(last_msg) = last_sent {
                let handler = this.on_sent.borrow().clone();
                if let Some(cb) = handler {
                    cb(talker_id, last_msg);
                }
            }
        });
    }
}

fn text_formats_accept(offered: gdk::ContentFormats, wanted: &gdk::ContentFormats) -> bool {
    let types = offered.union_deserialize_types();
    let has_files = types.contains_type(gdk::FileList::static_type())
        || types.contains_type(gio::File::static_type());
    !has_files && types.match_(wanted)
}

fn text_view_accepts_drop(target: &gtk4::DropTarget, drop: &gdk::Drop) -> bool {
    if (drop.actions() & target.actions()).is_empty() {
        return false;
    }
    target
        .formats()
        .is_some_and(|wanted| text_formats_accept(drop.formats(), &wanted))
}

fn extract_dropped_files(value: &glib::Value) -> Vec<gio::File> {
    if let Ok(list) = value.get::<gdk::FileList>() {
        return list.files();
    }
    if let Ok(file) = value.get::<gio::File>() {
        return vec![file];
    }
    Vec::new()
}

/// Read a picked/dropped image file after checking its size against the upper
/// bound ([`IM_IMAGE_MAX_BYTES`]); GIF ≤ 1 MiB is enforced right after magic-byte
/// sniffing in [`prepare_im_image`]. Never logs local paths or filenames.
async fn read_im_file(file: &gio::File) -> Result<glib::Bytes, &'static str> {
    let info = file
        .query_info_future(
            gio::FILE_ATTRIBUTE_STANDARD_SIZE,
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await;
    if let Ok(info) = info
        && usize::try_from(info.size()).unwrap_or(usize::MAX) > IM_IMAGE_MAX_BYTES
    {
        return Err(ImPicReject::TooLarge.text());
    }
    match file.load_contents_future().await {
        Ok((contents, _)) => Ok(glib::Bytes::from_owned(contents)),
        Err(e) => {
            let kind = e.kind::<gio::IOErrorEnum>();
            tracing::warn!(?kind, "whisper picture read failed");
            Err(READ_FAILED)
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_png(width: u32, height: u32) -> Vec<u8> {
        use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
        let pb = Pixbuf::new(Colorspace::Rgb, true, 8, width as i32, height as i32).expect("pb");
        pb.fill(0x3366_99ff);
        pb.save_to_bufferv("png", &[]).expect("png")
    }

    fn make_jpeg(width: u32, height: u32) -> Vec<u8> {
        use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
        let pb = Pixbuf::new(Colorspace::Rgb, false, 8, width as i32, height as i32).expect("pb");
        pb.fill(0x2244_66ff);
        pb.save_to_bufferv("jpeg", &[]).expect("jpeg")
    }

    /// Build a minimal valid GIF89a image of size `width × height` with 2-color
    /// global palette and 3-bit LZW codes (emitting Clear every 2 pixels so code
    /// width never grows past 3 bits).
    fn make_gif(width: u16, height: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GIF89a");
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.push(0x80); // Global color table flag (2 entries)
        out.push(0x00); // Background color index
        out.push(0x00); // Pixel aspect ratio
        out.extend_from_slice(&[0x33, 0x66, 0x99, 0xFF, 0xFF, 0xFF]); // 2-entry palette
        out.push(0x2C); // Image Descriptor
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.push(0x00); // Local flags
        out.push(0x02); // LZW minimum code size = 2 (clear=4, eoi=5)

        let mut packed = Vec::new();
        let mut bit_buf: u32 = 0;
        let mut bit_count: u32 = 0;
        let mut emit = |code: u32| {
            bit_buf |= code << bit_count;
            bit_count += 3;
            while bit_count >= 8 {
                packed.push((bit_buf & 0xFF) as u8);
                bit_buf >>= 8;
                bit_count -= 8;
            }
        };
        let pixels = usize::from(width) * usize::from(height);
        emit(4); // Clear
        for i in 0..pixels {
            emit(0);
            if i % 2 == 1 {
                emit(4); // Keep table below 8 entries so code size stays 3 bits
            }
        }
        emit(5); // EOI
        if bit_count > 0 {
            packed.push((bit_buf & 0xFF) as u8);
        }
        for chunk in packed.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0x00); // Block terminator
        out.push(0x3B); // GIF trailer
        out
    }

    #[test]
    fn sniff_im_mime_detects_jpeg_png_gif_only() {
        assert_eq!(sniff_im_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(
            sniff_im_mime(b"\x89PNG\r\n\x1a\n\x00\x00"),
            Some("image/png")
        );
        assert_eq!(sniff_im_mime(b"GIF87a..."), Some("image/gif"));
        assert_eq!(sniff_im_mime(b"GIF89a..."), Some("image/gif"));
        assert_eq!(sniff_im_mime(b"RIFF\0\0\0\0WEBP"), None);
        assert_eq!(sniff_im_mime(b"GIF88a"), None);
        assert_eq!(sniff_im_mime(&[]), None);
    }

    #[test]
    fn prepare_im_image_accepts_jpg_png_gif_and_enforces_limits() {
        let png_ok = prepare_im_image(&make_png(240, 160)).expect("png");
        assert_eq!(
            (png_ok.mime, png_ok.width, png_ok.height),
            ("image/png", 240, 160)
        );
        assert_eq!(png_ok.thumb.side, reply_pictures::THUMB_PX);

        let jpg_ok = prepare_im_image(&make_jpeg(64, 64)).expect("jpeg");
        assert_eq!(
            (jpg_ok.mime, jpg_ok.width, jpg_ok.height),
            ("image/jpeg", 64, 64)
        );
        assert_eq!(jpg_ok.thumb.side, 64);

        let gif_ok = prepare_im_image(&make_gif(24, 16)).expect("gif");
        assert_eq!(
            (gif_ok.mime, gif_ok.width, gif_ok.height),
            ("image/gif", 24, 16)
        );
        assert_eq!(gif_ok.thumb.side, 16);

        // Smaller than 10px rejected for both PNG and GIF.
        assert_eq!(
            prepare_im_image(&make_png(9, 100)).err(),
            Some(ImPicReject::TooSmall)
        );
        assert_eq!(
            prepare_im_image(&make_gif(8, 12)).err(),
            Some(ImPicReject::TooSmall)
        );

        // GIF > 1 MiB rejected with GifTooLarge.
        let mut big_gif = make_gif(16, 16);
        big_gif.resize(IM_GIF_MAX_BYTES + 1, 0);
        assert_eq!(
            prepare_im_image(&big_gif).err(),
            Some(ImPicReject::GifTooLarge)
        );

        // JPEG/PNG > 20 MiB rejected with TooLarge.
        let mut big_png = make_png(16, 16);
        big_png.resize(IM_IMAGE_MAX_BYTES + 1, 0);
        assert_eq!(
            prepare_im_image(&big_png).err(),
            Some(ImPicReject::TooLarge)
        );

        // Unsupported format or corrupt payload -> Format.
        assert_eq!(
            prepare_im_image(b"RIFF\0\0\0\0WEBP").err(),
            Some(ImPicReject::Format)
        );
        assert_eq!(
            prepare_im_image(b"\x89PNG\r\n\x1a\nnot-a-png").err(),
            Some(ImPicReject::Format)
        );

        assert_eq!(ImPicReject::Format.text(), "只支持 JPG / PNG / GIF 图片");
        assert_eq!(ImPicReject::TooLarge.text(), "图片不能超过 20MB");
        assert_eq!(ImPicReject::GifTooLarge.text(), "GIF 图片不能超过 1MB");
        assert_eq!(ImPicReject::TooSmall.text(), "图片太小");
        assert_eq!(ImPicReject::Full.text(), "最多 9 张图片");
    }

    #[test]
    fn whisper_text_payload_bytes_matches_json_serialization() {
        // {"content":""} = 14 bytes
        assert_eq!(whisper_text_payload_bytes(""), 14);
        // Quotes and newlines expand when JSON-escaped.
        assert_eq!(whisper_text_payload_bytes("a\"b\nc"), 14 + 7);
        // CJK chars are 3 UTF-8 bytes each.
        assert_eq!(whisper_text_payload_bytes("你好"), 14 + 6);
    }

    #[test]
    fn can_send_whisper_checks_talker_readonly_sending_pics_and_byte_limit() {
        assert!(can_send_whisper(Some(100), false, false, "你好", 0, true));
        assert!(!can_send_whisper(None, false, false, "你好", 0, true));
        assert!(!can_send_whisper(Some(0), false, false, "你好", 0, true));
        assert!(!can_send_whisper(Some(100), true, false, "你好", 0, true));
        assert!(!can_send_whisper(Some(100), false, true, "你好", 0, true));
        assert!(!can_send_whisper(
            Some(100),
            false,
            false,
            "  \n\t ",
            0,
            true
        ));

        // Images only: allowed only when all uploaded.
        assert!(can_send_whisper(Some(100), false, false, "", 1, true));
        assert!(!can_send_whisper(Some(100), false, false, "", 1, false));
        assert!(!can_send_whisper(Some(100), false, false, "hi", 2, false));

        // Exact 2000-byte JSON boundary.
        let exact = "a".repeat(WHISPER_CONTENT_MAX_BYTES - 14);
        assert_eq!(
            whisper_text_payload_bytes(&exact),
            WHISPER_CONTENT_MAX_BYTES
        );
        assert!(can_send_whisper(Some(100), false, false, &exact, 0, true));

        let over = format!("{exact}b");
        assert_eq!(
            whisper_text_payload_bytes(&over),
            WHISPER_CONTENT_MAX_BYTES + 1
        );
        assert!(!can_send_whisper(Some(100), false, false, &over, 0, true));
        // Over-limit text still blocks even if an image is attached.
        assert!(!can_send_whisper(Some(100), false, false, &over, 1, true));
    }
}
