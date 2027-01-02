//! Recycled message row for the private-message (whisper) conversation view.
//!
//! Renders centered time dividers, system tips, recalled notices, and left/right
//! bubbles for text + inline emotes (`ReplyText`), static/GIF images
//! (`WhisperPic` + `GifPlayer`), clickable share cards (`LinkFn`), structured
//! notification cards, and unsupported-type fallbacks.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use bili_api::{
    ReplySpan, RichTarget, WhisperBody, WhisperMsg, WhisperNotifyCard, WhisperShareCard,
    WhisperShareKind, WhisperTipSpan,
};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib, graphene, gsk};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::gif_decode::DecodedImage;
use crate::icons;
use crate::link_open::{LinkFn, RichLink};
use crate::theme;
use crate::whisper_model::WhisperChatModel;
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::gif_player::GifPlayer;
use crate::widgets::image_fade::ImageFade;
use crate::widgets::reply_text::{ReplyText, emote_url};

const PEER_AVATAR_SIZE: i32 = 32;
const IMAGE_RADIUS: f32 = 10.0;
const BUBBLE_INSET: i32 = 56;
const BUBBLE_MAX_WIDTH: i32 = 640;

/// Callbacks supplied when binding a [`WhisperMsgRow`].
#[derive(Clone, Default)]
pub struct WhisperMsgCallbacks {
    pub on_open_space: Option<Rc<dyn Fn(i64, String)>>,
    pub on_link: Option<LinkFn>,
    pub on_open_image: Option<Rc<dyn Fn(u64, u64)>>,
    pub on_withdraw: Option<Rc<dyn Fn(u64)>>,
}

/// Immutable payload stored inside [`WhisperMsgObject`].
#[derive(Debug, Clone)]
pub struct WhisperMsgRowData {
    pub msg: WhisperMsg,
    pub is_self: bool,
    pub show_time_divider: bool,
    pub time_label: String,
    pub peer_name: String,
    pub peer_avatar: String,
    pub peer_mid: Option<i64>,
}

glib::wrapper! {
    /// Immutable list-store item for one conversation message.
    pub struct WhisperMsgObject(ObjectSubclass<obj_imp::WhisperMsgObjectImp>);
}

mod obj_imp {
    use super::*;

    #[derive(Default)]
    pub struct WhisperMsgObjectImp {
        pub(super) data: OnceCell<WhisperMsgRowData>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WhisperMsgObjectImp {
        type ParentType = glib::Object;
        type Type = super::WhisperMsgObject;
        const NAME: &'static str = "BilinuxWhisperMsgObject";
    }

    impl ObjectImpl for WhisperMsgObjectImp {}
}

impl WhisperMsgObject {
    pub fn new(data: WhisperMsgRowData) -> Self {
        let this: Self = glib::Object::new();
        this.imp().data.set(data).expect("new whisper msg object");
        this
    }

    /// Return a distinct object with updated peer profile info.
    pub fn with_peer_profile(
        &self,
        peer_name: String,
        peer_avatar: String,
        peer_mid: Option<i64>,
    ) -> Self {
        let mut d = self.data().clone();
        d.peer_name = peer_name;
        d.peer_avatar = peer_avatar;
        d.peer_mid = peer_mid;
        Self::new(d)
    }

    /// Return a distinct object with updated time-divider visibility/label.
    pub fn with_time_divider(&self, show_time_divider: bool, time_label: String) -> Self {
        let mut d = self.data().clone();
        d.show_time_divider = show_time_divider;
        d.time_label = time_label;
        Self::new(d)
    }

    /// Return a distinct object with an updated message payload (e.g. recalled).
    pub fn with_msg(&self, msg: WhisperMsg) -> Self {
        let mut d = self.data().clone();
        d.msg = msg;
        Self::new(d)
    }

    pub fn data(&self) -> &WhisperMsgRowData {
        self.imp()
            .data
            .get()
            .expect("whisper msg set in constructor")
    }

    pub fn msg(&self) -> &WhisperMsg {
        &self.data().msg
    }
}

/// Compute logical `(width, height)` for a whisper image/sticker bubble.
///
/// Normal images cap at 260×260 (unknown -> 180×140); stickers cap at 128×128
/// (unknown -> 120×120). Aspect ratio is preserved with a 48 px floor.
pub fn image_display_size(width: u32, height: u32, is_sticker: bool) -> (i32, i32) {
    let max_side = if is_sticker { 128.0 } else { 260.0 };
    let min_side = 48.0;
    if width == 0 || height == 0 {
        return if is_sticker { (120, 120) } else { (180, 140) };
    }
    let w = f64::from(width);
    let h = f64::from(height);
    let scale = (max_side / w).min(max_side / h).min(1.0);
    let dw = (w * scale).round().clamp(min_side, max_side) as i32;
    let dh = (h * scale).round().clamp(min_side, max_side) as i32;
    (dw, dh)
}

/// Format video duration in seconds as `m:ss` or `h:mm:ss`.
fn format_duration(secs: u32) -> String {
    if secs == 0 {
        return String::new();
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn share_kind_icon(kind: WhisperShareKind) -> &'static str {
    match kind {
        WhisperShareKind::Video | WhisperShareKind::Bangumi => icons::VIDEO,
        WhisperShareKind::Article => icons::ARTICLE,
        WhisperShareKind::Live => icons::LIVE_TV,
        WhisperShareKind::Dynamic => icons::DYNAMICS,
        WhisperShareKind::Picture => icons::IMAGE,
        WhisperShareKind::Other => icons::SHARE,
    }
}

fn share_kind_fallback_label(kind: WhisperShareKind) -> &'static str {
    match kind {
        WhisperShareKind::Video => "视频",
        WhisperShareKind::Article => "专栏",
        WhisperShareKind::Dynamic => "动态",
        WhisperShareKind::Bangumi => "番剧",
        WhisperShareKind::Live => "直播",
        WhisperShareKind::Picture => "图片",
        WhisperShareKind::Other => "分享",
    }
}

/// Fixed-size rounded image/GIF widget with four-layer visibility-gated
/// [`GifPlayer`] and explicit `clear()` for recycled `ListView` rows.
mod pic_imp {
    use super::*;

    pub(super) struct WhisperPic {
        pub(super) size: Cell<(i32, i32)>,
        pub(super) fade: ImageFade,
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        pub(super) player: GifPlayer,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WhisperPic {
        type ParentType = gtk4::Widget;
        type Type = super::WhisperPic;
        const NAME: &'static str = "BilinuxWhisperPic";

        fn new() -> Self {
            Self {
                size: Cell::new((180, 140)),
                fade: ImageFade::default(),
                texture: RefCell::new(None),
                player: GifPlayer::new(true),
            }
        }
    }

    impl ObjectImpl for WhisperPic {
        fn dispose(&self) {
            self.player.dispose();
        }
    }

    impl WidgetImpl for WhisperPic {
        fn map(&self) {
            self.parent_map();
            self.player.on_map(&*self.obj());
        }

        fn unmap(&self) {
            self.player.on_unmap();
            self.parent_unmap();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.player.on_allocated(&*self.obj());
        }

        fn request_mode(&self) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let (w, h) = self.size.get();
            if orientation == gtk4::Orientation::Horizontal {
                // Keep the opposite inset even on the narrowest chat pane.
                (w.min(48), w, -1, -1)
            } else {
                (h, h, -1, -1)
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let texture = self
                .player
                .current_frame()
                .or_else(|| self.texture.borrow().clone());
            let Some(texture) = texture else {
                return;
            };
            let w = self.obj().width() as f32;
            let h = self.obj().height() as f32;
            let (tw, th) = (texture.width() as f32, texture.height() as f32);
            if w <= 0.0 || h <= 0.0 || tw <= 0.0 || th <= 0.0 {
                return;
            }
            let scale = (w / tw).min(h / th);
            let dw = tw * scale;
            let dh = th * scale;
            let bounds = graphene::Rect::new(0.0, 0.0, w, h);
            let rounded = w >= 2.0 * IMAGE_RADIUS && h >= 2.0 * IMAGE_RADIUS;
            if rounded {
                snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, IMAGE_RADIUS));
            }
            self.fade.append_texture(
                self.obj().upcast_ref(),
                snapshot,
                &texture,
                &graphene::Rect::new((w - dw) / 2.0, (h - dh) / 2.0, dw, dh),
            );
            if rounded {
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    struct WhisperPic(ObjectSubclass<pic_imp::WhisperPic>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl WhisperPic {
    fn new() -> Self {
        let pic: Self = glib::Object::new();
        pic.set_overflow(gtk4::Overflow::Hidden);
        pic.add_css_class(theme::WHISPER_IMAGE_BOX);
        pic
    }

    fn set_fixed_size(&self, w: i32, h: i32) {
        if self.imp().size.replace((w, h)) != (w, h) {
            self.queue_resize();
        }
    }

    fn set_texture(&self, texture: &gdk::Texture) {
        self.imp().player.clear();
        *self.imp().texture.borrow_mut() = Some(texture.clone());
        self.queue_draw();
    }

    fn set_image(&self, image: DecodedImage) {
        match image {
            DecodedImage::Static(texture) => self.set_texture(&texture),
            DecodedImage::Animated(anim) => {
                *self.imp().texture.borrow_mut() = None;
                self.imp().player.set_animation(self, Some(anim));
                self.queue_draw();
            }
        }
    }

    fn clear(&self) {
        self.imp().fade.reset();
        self.imp().player.clear();
        *self.imp().texture.borrow_mut() = None;
        self.queue_draw();
    }
}

mod row_imp {
    use super::*;

    pub struct WhisperMsgRow {
        pub(super) time_divider: gtk4::Label,
        pub(super) centered_label: gtk4::Label,
        pub(super) centered_rich: ReplyText,
        pub(super) bubble_line: gtk4::Box,
        pub(super) peer_avatar_wrap: gtk4::Box,
        pub(super) peer_avatar: adw::Avatar,
        pub(super) content_slot: adw::Clamp,
        pub(super) text_bubble: gtk4::Box,
        pub(super) text_view: ReplyText,
        pub(super) image_pic: WhisperPic,
        pub(super) image_expired: gtk4::Label,
        pub(super) share_card: gtk4::Box,
        pub(super) share_cover: CoverPicture,
        pub(super) share_kind_icon: gtk4::Image,
        pub(super) share_badge: gtk4::Label,
        pub(super) share_dur: gtk4::Label,
        pub(super) share_title: gtk4::Label,
        pub(super) share_sub: gtk4::Label,
        pub(super) share_attach: gtk4::Label,
        pub(super) notify_card: gtk4::Box,
        pub(super) notify_title: gtk4::Label,
        pub(super) notify_body: ReplyText,
        pub(super) notify_modules: gtk4::Box,
        pub(super) notify_links: gtk4::Box,
        pub(super) unsupported_bubble: gtk4::Box,
        pub(super) unsupported_label: gtk4::Label,
        pub(super) context_menu: gio::Menu,
        pub(super) popover: gtk4::PopoverMenu,
        pub(super) bound_data: RefCell<Option<WhisperMsgRowData>>,
        pub(super) avatar_url: RefCell<Option<String>>,
        pub(super) image_url: RefCell<Option<String>>,
        pub(super) cover_url: RefCell<Option<String>>,
        pub(super) peer_space: RefCell<Option<(i64, String)>>,
        pub(super) share_target: RefCell<Option<RichTarget>>,
        pub(super) image_msg_id: Cell<Option<(u64, u64)>>,
        pub(super) callbacks: RefCell<WhisperMsgCallbacks>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WhisperMsgRow {
        type ParentType = gtk4::Box;
        type Type = super::WhisperMsgRow;
        const NAME: &'static str = "BilinuxWhisperMsgRow";

        fn new() -> Self {
            let time_divider = gtk4::Label::builder()
                .halign(gtk4::Align::Center)
                .css_classes([theme::WHISPER_TIME_DIVIDER, "dim-label"])
                .visible(false)
                .build();
            let centered_label = gtk4::Label::builder()
                .halign(gtk4::Align::Center)
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .justify(gtk4::Justification::Center)
                .css_classes([theme::WHISPER_SYSTEM_TIP, "dim-label"])
                .visible(false)
                .build();
            let centered_rich = ReplyText::new();
            centered_rich.set_halign(gtk4::Align::Center);
            centered_rich.set_max_lines(None);
            centered_rich.add_css_class(theme::WHISPER_SYSTEM_TIP);
            centered_rich.set_visible(false);

            let peer_avatar = adw::Avatar::new(PEER_AVATAR_SIZE, None, true);
            let peer_avatar_wrap = gtk4::Box::builder()
                .valign(gtk4::Align::Start)
                .css_classes([theme::MSG_AVATAR])
                .build();
            peer_avatar_wrap.append(&peer_avatar);

            let text_view = ReplyText::new();
            text_view.add_css_class(theme::WHISPER_BUBBLE_TEXT);
            text_view.set_line_height(Some(22));
            text_view.set_max_lines(None);
            text_view.set_cursor_from_name(Some("text"));
            let text_bubble = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .css_classes([theme::WHISPER_BUBBLE])
                .visible(false)
                .build();
            text_bubble.append(&text_view);

            let image_pic = WhisperPic::new();
            image_pic.set_cursor_from_name(Some("pointer"));
            image_pic.set_visible(false);

            let image_expired = gtk4::Label::builder()
                .label("图片已失效")
                .css_classes([theme::WHISPER_IMAGE_EXPIRED, "dim-label"])
                .visible(false)
                .build();

            let share_cover = CoverPicture::new();
            share_cover.set_fixed_size(80, 50);
            share_cover.set_radius(8.0);
            share_cover.set_valign(gtk4::Align::Start);
            let share_kind_icon = gtk4::Image::builder()
                .pixel_size(14)
                .css_classes(["dim-label"])
                .build();
            let share_badge = gtk4::Label::builder()
                .css_classes([theme::WHISPER_SHARE_BADGE])
                .build();
            let share_dur = gtk4::Label::builder()
                .css_classes(["caption", "dim-label"])
                .visible(false)
                .build();
            let share_title = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .max_width_chars(34)
                .xalign(0.0)
                .css_classes([theme::WHISPER_SHARE_TITLE])
                .build();
            let share_sub = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .single_line_mode(true)
                .max_width_chars(34)
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .visible(false)
                .build();
            let share_attach = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .max_width_chars(40)
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .visible(false)
                .build();
            let share_card = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(6)
                .css_classes([theme::WHISPER_SHARE_CARD])
                .visible(false)
                .build();

            let notify_title = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .max_width_chars(44)
                .xalign(0.0)
                .css_classes([theme::WHISPER_NOTIFY_TITLE])
                .visible(false)
                .build();
            let notify_body = ReplyText::new();
            notify_body.add_css_class(theme::WHISPER_BUBBLE_TEXT);
            notify_body.set_line_height(Some(22));
            notify_body.set_max_lines(None);
            notify_body.set_cursor_from_name(Some("text"));
            notify_body.set_visible(false);
            let notify_modules = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .visible(false)
                .build();
            let notify_links = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .visible(false)
                .build();
            let notify_card = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(6)
                .css_classes([theme::WHISPER_NOTIFY_CARD])
                .visible(false)
                .build();

            let unsupported_label = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .build();
            let unsupported_bubble = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .css_classes([theme::WHISPER_BUBBLE])
                .visible(false)
                .build();
            unsupported_bubble.append(&unsupported_label);

            // Align the clamp itself to the sender's edge, never the whole stream.
            let content_slot = adw::Clamp::builder()
                .unit(adw::LengthUnit::Px)
                .maximum_size(BUBBLE_MAX_WIDTH)
                .tightening_threshold(BUBBLE_MAX_WIDTH)
                .hexpand(true)
                .build();
            let bubble_line = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(8)
                .hexpand(true)
                .visible(false)
                .build();

            let context_menu = gio::Menu::new();
            let popover = gtk4::PopoverMenu::from_model(Some(&context_menu));
            popover.set_has_arrow(false);
            popover.set_halign(gtk4::Align::Start);

            Self {
                time_divider,
                centered_label,
                centered_rich,
                bubble_line,
                peer_avatar_wrap,
                peer_avatar,
                content_slot,
                text_bubble,
                text_view,
                image_pic,
                image_expired,
                share_card,
                share_cover,
                share_kind_icon,
                share_badge,
                share_dur,
                share_title,
                share_sub,
                share_attach,
                notify_card,
                notify_title,
                notify_body,
                notify_modules,
                notify_links,
                unsupported_bubble,
                unsupported_label,
                context_menu,
                popover,
                bound_data: RefCell::new(None),
                avatar_url: RefCell::new(None),
                image_url: RefCell::new(None),
                cover_url: RefCell::new(None),
                peer_space: RefCell::new(None),
                share_target: RefCell::new(None),
                image_msg_id: Cell::new(None),
                callbacks: RefCell::new(WhisperMsgCallbacks::default()),
            }
        }
    }

    impl ObjectImpl for WhisperMsgRow {
        fn constructed(&self) {
            self.parent_constructed();
            theme::install();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Vertical);
            obj.set_spacing(4);
            obj.add_css_class(theme::WHISPER_MSG_ROW);

            // Build share card inner tree.
            let share_meta = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .build();
            share_meta.append(&self.share_kind_icon);
            share_meta.append(&self.share_badge);
            share_meta.append(&self.share_dur);
            let share_info = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .hexpand(true)
                .build();
            share_info.append(&share_meta);
            share_info.append(&self.share_title);
            share_info.append(&self.share_sub);
            let share_main = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(10)
                .build();
            share_main.append(&self.share_cover);
            share_main.append(&share_info);
            self.share_card.append(&share_main);
            self.share_card.append(&self.share_attach);

            // Build notify card inner tree.
            self.notify_card.append(&self.notify_title);
            self.notify_card.append(&self.notify_body);
            self.notify_card.append(&self.notify_modules);
            self.notify_card.append(&self.notify_links);

            let variants = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            variants.append(&self.text_bubble);
            variants.append(&self.image_pic);
            variants.append(&self.image_expired);
            variants.append(&self.share_card);
            variants.append(&self.notify_card);
            variants.append(&self.unsupported_bubble);

            self.content_slot.set_child(Some(&variants));
            self.bubble_line.append(&self.peer_avatar_wrap);
            self.bubble_line.append(&self.content_slot);

            obj.append(&self.time_divider);
            obj.append(&self.centered_label);
            obj.append(&self.centered_rich);
            obj.append(&self.bubble_line);
            self.popover.set_parent(&*obj);
            obj.hook_context_menu();

            // Peer avatar click -> open_space.
            {
                let click = gtk4::GestureClick::new();
                click.set_button(1);
                let weak = obj.downgrade();
                click.connect_released(move |gesture, _, _, _| {
                    let Some(row) = weak.upgrade() else { return };
                    let target = row.imp().peer_space.borrow().clone();
                    let handler = row.imp().callbacks.borrow().on_open_space.clone();
                    if let (Some((mid, name)), Some(open)) = (target, handler) {
                        gesture.set_state(gtk4::EventSequenceState::Claimed);
                        open(mid, name);
                    }
                });
                self.peer_avatar_wrap.add_controller(click);
            }

            // Image click -> open ImageViewer.
            {
                let click = gtk4::GestureClick::new();
                click.set_button(1);
                let weak = obj.downgrade();
                click.connect_released(move |gesture, _, _, _| {
                    let Some(row) = weak.upgrade() else { return };
                    let id = row.imp().image_msg_id.get();
                    let handler = row.imp().callbacks.borrow().on_open_image.clone();
                    if let (Some((key, seq)), Some(open)) = (id, handler) {
                        gesture.set_state(gtk4::EventSequenceState::Claimed);
                        open(key, seq);
                    }
                });
                self.image_pic.add_controller(click);
            }

            // Share card click -> open link.
            {
                let click = gtk4::GestureClick::new();
                click.set_button(1);
                let weak = obj.downgrade();
                click.connect_released(move |gesture, _, _, _| {
                    let Some(row) = weak.upgrade() else { return };
                    let target = row.imp().share_target.borrow().clone();
                    let handler = row.imp().callbacks.borrow().on_link.clone();
                    if let (Some(target), Some(open)) = (target, handler) {
                        gesture.set_state(gtk4::EventSequenceState::Claimed);
                        open(&RichLink::Open(target));
                    }
                });
                self.share_card.add_controller(click);
            }
        }

        fn dispose(&self) {
            self.obj().unbind();
            self.popover.unparent();
        }
    }

    impl WidgetImpl for WhisperMsgRow {
        fn unmap(&self) {
            self.popover.popdown();
            self.parent_unmap();
        }
    }
    impl BoxImpl for WhisperMsgRow {}
}

glib::wrapper! {
    /// Recycled conversation message row widget.
    pub struct WhisperMsgRow(ObjectSubclass<row_imp::WhisperMsgRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl WhisperMsgRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn bind(
        &self,
        obj: &WhisperMsgObject,
        cache: &Rc<CoverCache>,
        callbacks: WhisperMsgCallbacks,
    ) {
        self.reset_content();
        let imp = self.imp();
        let data = obj.data();
        let msg = &data.msg;
        *imp.bound_data.borrow_mut() = Some(data.clone());
        *imp.callbacks.borrow_mut() = callbacks.clone();

        let show_time = data.show_time_divider && !data.time_label.is_empty();
        super::set_label_if_changed(&imp.time_divider, &data.time_label);
        imp.time_divider.set_visible(show_time);

        match &msg.body {
            WhisperBody::SystemTip(spans) => {
                self.bind_system_tip(spans, callbacks.on_link);
                return;
            }
            WhisperBody::Recalled => {
                let text = if data.is_self {
                    "你撤回了一条消息"
                } else {
                    "对方撤回了一条消息"
                };
                super::set_label_if_changed(&imp.centered_label, text);
                imp.centered_label.set_visible(true);
                return;
            }
            _ => {}
        }

        // Directional row (self right-aligned, peer left-aligned with avatar).
        imp.bubble_line.set_visible(true);
        let align = if data.is_self {
            gtk4::Align::End
        } else {
            gtk4::Align::Start
        };
        imp.content_slot.set_halign(align);
        imp.bubble_line
            .set_margin_start(if data.is_self { BUBBLE_INSET } else { 0 });
        imp.bubble_line
            .set_margin_end(if data.is_self { 0 } else { BUBBLE_INSET });

        imp.peer_avatar_wrap.set_visible(!data.is_self);
        if !data.is_self {
            self.bind_peer_avatar(data, cache);
        }

        let side_class = if data.is_self {
            theme::WHISPER_BUBBLE_SELF
        } else {
            theme::WHISPER_BUBBLE_PEER
        };

        match &msg.body {
            WhisperBody::Text { text, spans } => {
                imp.text_bubble.add_css_class(side_class);
                imp.text_bubble.set_halign(align);
                imp.text_bubble.set_visible(true);
                imp.text_view.set_cache(cache);
                imp.text_view.set_on_link(callbacks.on_link);
                imp.text_view.set_spans(spans, text);
            }
            WhisperBody::Image {
                url,
                width,
                height,
                is_sticker,
                expired,
            } => {
                if *expired || url.is_empty() {
                    imp.image_expired.set_halign(align);
                    imp.image_expired.set_visible(true);
                } else {
                    let (dw, dh) = image_display_size(*width, *height, *is_sticker);
                    imp.image_pic.set_fixed_size(dw, dh);
                    imp.image_pic.set_halign(align);
                    imp.image_pic.set_visible(true);
                    imp.image_msg_id.set(Some((msg.msg_key, msg.msg_seqno)));
                    self.load_image(url, dw, dh, *is_sticker, cache);
                }
            }
            WhisperBody::ShareCard(card) => {
                self.bind_share_card(card, align, cache);
            }
            WhisperBody::NotifyCard(card) => {
                self.bind_notify_card(card, align, cache, callbacks.on_link);
            }
            WhisperBody::Unsupported { hint, .. } => {
                imp.unsupported_bubble.add_css_class(side_class);
                imp.unsupported_bubble.set_halign(align);
                super::set_label_if_changed(&imp.unsupported_label, hint);
                imp.unsupported_bubble.set_visible(true);
            }
            WhisperBody::SystemTip(_) | WhisperBody::Recalled => unreachable!(),
        }
    }

    fn bind_system_tip(&self, spans: &[WhisperTipSpan], on_link: Option<LinkFn>) {
        let imp = self.imp();
        let has_link = spans.iter().any(|s| s.target.is_some());
        if has_link {
            let reply_spans: Vec<ReplySpan> = spans
                .iter()
                .map(|s| match &s.target {
                    Some(target) => ReplySpan::Link {
                        text: s.text.clone(),
                        target: Some(target.clone()),
                    },
                    None => ReplySpan::Text(s.text.clone()),
                })
                .collect();
            let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
            imp.centered_rich.set_on_link(on_link);
            imp.centered_rich.set_spans(&reply_spans, &plain);
            imp.centered_rich.set_visible(true);
        } else {
            let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
            super::set_label_if_changed(&imp.centered_label, plain.trim());
            imp.centered_label.set_visible(!plain.trim().is_empty());
        }
    }

    fn bind_peer_avatar(&self, data: &WhisperMsgRowData, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.peer_avatar.set_text(Some(data.peer_name.as_str()));
        if let Some(mid) = data.peer_mid.filter(|&m| m > 0) {
            *imp.peer_space.borrow_mut() = Some((mid, data.peer_name.clone()));
            imp.peer_avatar_wrap.set_cursor_from_name(Some("pointer"));
        } else {
            imp.peer_avatar_wrap.set_cursor_from_name(None);
        }
        if !data.peer_avatar.is_empty() {
            let url = crate::cover_cache::avatar_url(&data.peer_avatar);
            *imp.avatar_url.borrow_mut() = Some(url.clone());
            let alive_weak = self.downgrade();
            let alive_guard = url.clone();
            let weak = self.downgrade();
            let guard = url.clone();
            cache.request_while(
                &url,
                move || {
                    alive_weak.upgrade().is_some_and(|row| {
                        row.imp().avatar_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(row) = weak.upgrade()
                        && row.imp().avatar_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        crate::cover_cache::set_avatar_image(&row.imp().peer_avatar, texture);
                    }
                },
            );
        }
    }

    fn load_image(&self, url: &str, dw: i32, dh: i32, is_sticker: bool, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let scale = crate::cover_cache::widget_scale(self);
        if bili_api::is_gif_url(url) || (is_sticker && bili_api::is_webp_url(url)) {
            let req = bili_api::image_url_width(url, 0);
            *imp.image_url.borrow_mut() = Some(req.clone());
            let alive_weak = self.downgrade();
            let alive_guard = req.clone();
            let weak = self.downgrade();
            let guard = req.clone();
            let cb = move |image: Option<crate::gif_decode::DecodedImage>| {
                if let Some(row) = weak.upgrade()
                    && row.imp().image_url.borrow().as_deref() == Some(guard.as_str())
                    && let Some(image) = image
                {
                    row.imp().image_pic.set_image(image);
                }
            };
            let is_alive = move || {
                alive_weak.upgrade().is_some_and(|row| {
                    row.imp().image_url.borrow().as_deref() == Some(alive_guard.as_str())
                })
            };
            if is_sticker {
                cache.request_animated_emote_while(&req, is_alive, cb);
            } else {
                cache.request_animated_while(&req, is_alive, cb);
            }
        } else {
            let req = if is_sticker {
                let px = crate::widgets::reply_text::emote_fetch_px(dw.max(dh), scale);
                emote_url(url, px)
            } else {
                let target = (f64::from(dw.max(dh)) * scale * 1.5).ceil() as u32;
                let px = if target <= 480 {
                    480
                } else if target <= 720 {
                    720
                } else if target <= 960 {
                    960
                } else {
                    1280
                };
                bili_api::image_url_width(url, px)
            };
            *imp.image_url.borrow_mut() = Some(req.clone());
            let alive_weak = self.downgrade();
            let alive_guard = req.clone();
            let weak = self.downgrade();
            let guard = req.clone();
            cache.request_while(
                &req,
                move || {
                    alive_weak.upgrade().is_some_and(|row| {
                        row.imp().image_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(row) = weak.upgrade()
                        && row.imp().image_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        row.imp().image_pic.set_texture(texture);
                    }
                },
            );
        }
    }

    fn bind_share_card(&self, card: &WhisperShareCard, align: gtk4::Align, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.share_card.set_halign(align);
        imp.share_card.set_visible(true);
        imp.share_kind_icon
            .set_icon_name(Some(share_kind_icon(card.kind)));
        let badge = if card.source_label.trim().is_empty() {
            share_kind_fallback_label(card.kind)
        } else {
            card.source_label.trim()
        };
        super::set_label_if_changed(&imp.share_badge, badge);

        let dur = format_duration(card.duration);
        super::set_label_if_changed(&imp.share_dur, &dur);
        imp.share_dur.set_visible(!dur.is_empty());

        let title = if card.title.trim().is_empty() {
            badge
        } else {
            card.title.trim()
        };
        super::set_label_if_changed(&imp.share_title, title);

        let sub = if !card.author.trim().is_empty() {
            card.author.trim()
        } else {
            card.summary.trim()
        };
        super::set_label_if_changed(&imp.share_sub, sub);
        imp.share_sub.set_visible(!sub.is_empty());

        let attach = card.attach_text.trim();
        super::set_label_if_changed(&imp.share_attach, attach);
        imp.share_attach.set_visible(!attach.is_empty());

        *imp.share_target.borrow_mut() = card.target.clone();
        imp.share_card
            .set_cursor_from_name(card.target.is_some().then_some("pointer"));

        let has_cover = !card.cover.is_empty();
        imp.share_cover.set_visible(has_cover);
        if has_cover {
            let (cw, ch) = match card.kind {
                WhisperShareKind::Video | WhisperShareKind::Live | WhisperShareKind::Bangumi => {
                    (96, 60)
                }
                _ => (64, 64),
            };
            imp.share_cover.set_fixed_size(cw, ch);
            let url = bili_api::cover_url(&card.cover, (cw * 2) as u32, (ch * 2) as u32);
            *imp.cover_url.borrow_mut() = Some(url.clone());
            let alive_weak = self.downgrade();
            let alive_guard = url.clone();
            let weak = self.downgrade();
            let guard = url.clone();
            cache.request_while(
                &url,
                move || {
                    alive_weak.upgrade().is_some_and(|row| {
                        row.imp().cover_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(row) = weak.upgrade()
                        && row.imp().cover_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        row.imp().share_cover.set_texture(Some(texture));
                    }
                },
            );
        }
    }

    fn bind_notify_card(
        &self,
        card: &WhisperNotifyCard,
        align: gtk4::Align,
        cache: &Rc<CoverCache>,
        on_link: Option<LinkFn>,
    ) {
        let imp = self.imp();
        imp.notify_card.set_halign(align);
        imp.notify_card.set_visible(true);

        let title = card.title.trim();
        super::set_label_if_changed(&imp.notify_title, title);
        imp.notify_title.set_visible(!title.is_empty());

        let has_body = !card.text_spans.is_empty() || !card.text.trim().is_empty();
        imp.notify_body.set_cache(cache);
        imp.notify_body.set_on_link(on_link.clone());
        imp.notify_body.set_spans(&card.text_spans, &card.text);
        imp.notify_body.set_visible(has_body);

        for m in &card.modules {
            let line = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(6)
                .build();
            if !m.title.trim().is_empty() {
                let k = gtk4::Label::builder()
                    .label(m.title.trim())
                    .xalign(0.0)
                    .valign(gtk4::Align::Start)
                    .css_classes(["caption", "dim-label"])
                    .build();
                line.append(&k);
            }
            if !m.detail.trim().is_empty() {
                let v = gtk4::Label::builder()
                    .label(m.detail.trim())
                    .wrap(true)
                    .wrap_mode(gtk4::pango::WrapMode::WordChar)
                    .max_width_chars(38)
                    .xalign(0.0)
                    .hexpand(true)
                    .css_classes(["caption"])
                    .build();
                line.append(&v);
            }
            imp.notify_modules.append(&line);
        }
        imp.notify_modules.set_visible(!card.modules.is_empty());

        for link in &card.links {
            let label = if link.text.trim().is_empty() {
                "查看详情"
            } else {
                link.text.trim()
            };
            let btn_label = gtk4::Label::builder()
                .label(label)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .single_line_mode(true)
                .max_width_chars(36)
                .xalign(0.0)
                .build();
            let btn = gtk4::Button::builder()
                .child(&btn_label)
                .halign(gtk4::Align::Start)
                .css_classes(["flat", theme::WHISPER_NOTIFY_LINK])
                .build();
            let target = link.target.clone();
            let on_link = on_link.clone();
            btn.connect_clicked(move |_| {
                if let Some(open) = &on_link {
                    open(&RichLink::Open(target.clone()));
                }
            });
            imp.notify_links.append(&btn);
        }
        imp.notify_links.set_visible(!card.links.is_empty());
    }

    pub fn unbind(&self) {
        self.reset_content();
        let imp = self.imp();
        super::set_label_if_changed(&imp.time_divider, "");
        super::set_label_if_changed(&imp.centered_label, "");
        super::set_label_if_changed(&imp.unsupported_label, "");
    }

    fn reset_content(&self) {
        let imp = self.imp();
        imp.popover.popdown();
        imp.context_menu.remove_all();
        *imp.bound_data.borrow_mut() = None;
        *imp.avatar_url.borrow_mut() = None;
        *imp.image_url.borrow_mut() = None;
        *imp.cover_url.borrow_mut() = None;
        *imp.peer_space.borrow_mut() = None;
        *imp.share_target.borrow_mut() = None;
        imp.image_msg_id.set(None);
        *imp.callbacks.borrow_mut() = WhisperMsgCallbacks::default();

        imp.time_divider.set_visible(false);
        imp.centered_label.set_visible(false);
        imp.centered_rich.set_on_link(None);
        imp.centered_rich.clear();
        imp.centered_rich.set_visible(false);

        imp.bubble_line.set_visible(false);
        imp.peer_avatar_wrap.set_visible(false);
        imp.peer_avatar_wrap.set_cursor_from_name(None);
        imp.peer_avatar.set_custom_image(None::<&gdk::Paintable>);
        imp.peer_avatar.set_text(None);

        imp.text_bubble.remove_css_class(theme::WHISPER_BUBBLE_SELF);
        imp.text_bubble.remove_css_class(theme::WHISPER_BUBBLE_PEER);
        imp.text_bubble.set_visible(false);
        imp.text_view.set_on_link(None);
        imp.text_view.clear();

        imp.image_pic.clear();
        imp.image_pic.set_visible(false);
        imp.image_expired.set_visible(false);

        imp.share_cover.set_texture(None);
        imp.share_card.set_cursor_from_name(None);
        imp.share_card.set_visible(false);

        imp.notify_body.set_on_link(None);
        imp.notify_body.clear();
        clear_box(&imp.notify_modules);
        clear_box(&imp.notify_links);
        imp.notify_modules.set_visible(false);
        imp.notify_links.set_visible(false);
        imp.notify_card.set_visible(false);

        imp.unsupported_bubble
            .remove_css_class(theme::WHISPER_BUBBLE_SELF);
        imp.unsupported_bubble
            .remove_css_class(theme::WHISPER_BUBBLE_PEER);
        imp.unsupported_bubble.set_visible(false);
    }

    fn hook_context_menu(&self) {
        let group = gio::SimpleActionGroup::new();

        let copy_sel = gio::SimpleAction::new("copy-selection", None);
        {
            let weak = self.downgrade();
            copy_sel.connect_activate(move |_, _| {
                if let Some(row) = weak.upgrade()
                    && let Some(text) = row.imp().text_view.selected_text()
                {
                    row.clipboard().set_text(&text);
                }
            });
        }
        group.add_action(&copy_sel);

        let copy_all = gio::SimpleAction::new("copy-all", None);
        {
            let weak = self.downgrade();
            copy_all.connect_activate(move |_, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let full = row
                    .imp()
                    .bound_data
                    .borrow()
                    .as_ref()
                    .and_then(|d| match &d.msg.body {
                        WhisperBody::Text { text, .. } => Some(text.clone()),
                        _ => None,
                    });
                if let Some(text) = full {
                    row.clipboard().set_text(&text);
                }
            });
        }
        group.add_action(&copy_all);

        let withdraw = gio::SimpleAction::new("withdraw", None);
        {
            let weak = self.downgrade();
            withdraw.connect_activate(move |_, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let msg_key = row
                    .imp()
                    .bound_data
                    .borrow()
                    .as_ref()
                    .filter(|d| {
                        d.is_self
                            && d.msg.msg_status == 0
                            && d.msg.msg_key > 0
                            && matches!(
                                d.msg.body,
                                WhisperBody::Text { .. } | WhisperBody::Image { .. }
                            )
                    })
                    .map(|d| d.msg.msg_key);
                let handler = row.imp().callbacks.borrow().on_withdraw.clone();
                if let (Some(key), Some(cb)) = (msg_key, handler) {
                    cb(key);
                }
            });
        }
        group.add_action(&withdraw);
        self.insert_action_group("whisper-msg", Some(&group));

        let right = gtk4::GestureClick::new();
        right.set_button(gdk::BUTTON_SECONDARY);
        {
            let weak = self.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                if let Some(row) = weak.upgrade()
                    && row.popup_context_menu(x, y)
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            });
        }
        self.add_controller(right);
    }

    fn rebuild_context_menu(&self, now_secs: i64) -> bool {
        let imp = self.imp();
        imp.context_menu.remove_all();
        let data = imp.bound_data.borrow().clone();
        let Some(data) = data else {
            return false;
        };

        if matches!(data.msg.body, WhisperBody::Text { .. }) {
            let copy_sec = gio::Menu::new();
            if imp.text_view.has_selection() {
                copy_sec.append(Some("复制选中"), Some("whisper-msg.copy-selection"));
            }
            copy_sec.append(Some("复制全文"), Some("whisper-msg.copy-all"));
            imp.context_menu.append_section(None, &copy_sec);
        }

        if data.is_self
            && WhisperChatModel::can_withdraw_msg(&data.msg, Some(data.msg.sender_uid), now_secs)
        {
            let action_sec = gio::Menu::new();
            action_sec.append(Some("撤回"), Some("whisper-msg.withdraw"));
            imp.context_menu.append_section(None, &action_sec);
        }

        imp.context_menu.n_items() > 0
    }

    pub(super) fn popup_context_menu(&self, x: f64, y: f64) -> bool {
        if !self.rebuild_context_menu(unix_now()) {
            return false;
        }
        let popover = &self.imp().popover;
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.popup();
        popover.present();
        true
    }

    #[cfg(test)]
    pub(crate) fn bound_msg_key(&self) -> Option<u64> {
        self.imp()
            .bound_data
            .borrow()
            .as_ref()
            .map(|d| d.msg.msg_key)
    }

    #[cfg(test)]
    pub(crate) fn centered_text(&self) -> String {
        self.imp().centered_label.label().to_string()
    }

    #[cfg(test)]
    pub(crate) fn context_menu_labels_at(&self, now_secs: i64) -> Vec<String> {
        if !self.rebuild_context_menu(now_secs) {
            return Vec::new();
        }
        collect_menu_labels(self.imp().context_menu.upcast_ref())
    }
}

impl Default for WhisperMsgRow {
    fn default() -> Self {
        Self::new()
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
fn collect_menu_labels(menu: &gio::MenuModel) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..menu.n_items() {
        if let Some(label) = menu
            .item_attribute_value(i, "label", Some(glib::VariantTy::STRING))
            .and_then(|v| v.str().map(str::to_owned))
        {
            out.push(label);
        }
        if let Some(sub) = menu.item_link(i, "section") {
            out.extend(collect_menu_labels(&sub));
        }
    }
    out
}

fn clear_box(container: &gtk4::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_display_size_scales_and_clamps() {
        assert_eq!(image_display_size(0, 0, false), (180, 140));
        assert_eq!(image_display_size(0, 0, true), (120, 120));
        assert_eq!(image_display_size(1000, 500, false), (260, 130));
        assert_eq!(image_display_size(500, 1000, false), (130, 260));
        assert_eq!(image_display_size(400, 400, true), (128, 128));
        assert_eq!(image_display_size(120, 80, false), (120, 80));
        assert_eq!(image_display_size(10, 10, false), (48, 48));
        assert_eq!(image_display_size(2000, 100, false), (260, 48));
    }

    #[test]
    fn format_duration_handles_minutes_and_hours() {
        assert_eq!(format_duration(0), "");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(3661), "1:01:01");
    }

    fn text_row_data() -> WhisperMsgRowData {
        WhisperMsgRowData {
            msg: WhisperMsg {
                msg_key: 1,
                msg_seqno: 1,
                sender_uid: 10,
                receiver_id: 20,
                receiver_type: 1,
                msg_type: 1,
                msg_status: 0,
                timestamp: 1000,
                msg_source: 0,
                body: WhisperBody::Text {
                    text: "hi".into(),
                    spans: vec![],
                },
            },
            is_self: false,
            show_time_divider: true,
            time_label: "10:00".into(),
            peer_name: "用户 10".into(),
            peer_avatar: String::new(),
            peer_mid: None,
        }
    }

    #[test]
    #[ignore = "requires a display"]
    fn whisper_bubble_widget_checks() {
        adw::init().unwrap();
        let client = bili_api::Client::new(bili_api::ClientConfig {
            persist_session: false,
            ..Default::default()
        })
        .unwrap();
        let cache = CoverCache::new(client);
        let row = WhisperMsgRow::new();
        let imp = row.imp();
        for width in [1600, 328] {
            for is_self in [false, true] {
                let mut data = text_row_data();
                data.is_self = is_self;
                let text = "很长的消息".repeat(60);
                data.msg.body = WhisperBody::Text {
                    spans: vec![ReplySpan::Text(text.clone())],
                    text,
                };
                row.bind(
                    &WhisperMsgObject::new(data),
                    &cache,
                    WhisperMsgCallbacks::default(),
                );
                let height = row.measure(gtk4::Orientation::Vertical, width).1;
                row.allocate(width, height, -1, None);
                let bubble = imp.text_bubble.compute_bounds(&row).unwrap();
                assert_eq!(imp.peer_avatar_wrap.get_visible(), !is_self);
                assert!(
                    bubble.width() <= BUBBLE_MAX_WIDTH as f32 && bubble.width() > 160.0,
                    "{bubble:?}"
                );
                if is_self {
                    assert_eq!(bubble.x() + bubble.width(), width as f32);
                    assert!(bubble.x() >= BUBBLE_INSET as f32);
                } else {
                    let avatar = imp.peer_avatar_wrap.compute_bounds(&row).unwrap();
                    assert_eq!(avatar.x(), 0.0);
                    assert_eq!(bubble.x(), avatar.width() + 8.0);
                    assert!(bubble.x() + bubble.width() <= (width - BUBBLE_INSET) as f32);
                }
            }
        }
    }

    #[test]
    fn msg_object_updates_return_distinct_immutable_instances() {
        let obj = WhisperMsgObject::new(text_row_data());
        let updated = obj.with_peer_profile("小明".into(), "https://a/b.jpg".into(), Some(10));
        assert_ne!(obj, updated);
        assert_eq!(obj.data().peer_name, "用户 10");
        assert_eq!(updated.data().peer_name, "小明");
        assert_eq!(updated.data().peer_mid, Some(10));

        let no_div = updated.with_time_divider(false, String::new());
        assert_ne!(updated, no_div);
        assert!(updated.data().show_time_divider);
        assert!(!no_div.data().show_time_divider);
    }
}
