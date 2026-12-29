//! Cardless UP space page header (`11-26-space-header-dyn`): rounded banner,
//! 72px avatar overlapping the banner bottom edge, 17/700 UP name, LV and
//! VIP badges, verification line, 2-line expandable signature, UID, three
//! stat columns and the follow button. Switches between wide and narrow
//! layouts via [`SpaceHeader::set_narrow`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::SpaceCard;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::format_views;
use crate::theme;
use crate::widgets::bili_badge::{LevelBadge, OfficialBadge};
use crate::widgets::cover_picture::CoverPicture;

/// Avatar size in logical pixels.
pub const SPACE_AVATAR_SIZE: i32 = 72;

const BANNER_ASPECT_RATIO: f64 = 6.4;
const BANNER_MIN_HEIGHT: i32 = 96;
const BANNER_MAX_HEIGHT: i32 = 360;
const BANNER_RADIUS: f32 = 14.0;
const SIGN_MAX_LINES: i32 = 2;
const STAT_PLACEHOLDER: &str = "…";

pub struct SpaceHeader {
    root: gtk4::Box,
    banner: CoverPicture,
    banner_revealer: gtk4::Revealer,
    overlay: gtk4::Overlay,
    banner_slot: Rc<RefCell<Option<String>>>,
    avatar_ring: gtk4::Box,
    avatar: adw::Avatar,
    narrow_action_row: gtk4::Box,
    body_row: gtk4::Box,
    info_box: gtk4::Box,
    right_col: gtk4::Box,
    stats_box: gtk4::Box,
    name_row: gtk4::Box,
    name: gtk4::Label,
    badges_box: gtk4::Box,
    lv_badge: LevelBadge,
    avatar_badge: OfficialBadge,
    vip_badge: gtk4::Label,
    official_row: gtk4::Box,
    official_icon: OfficialBadge,
    official_label: gtk4::Label,
    sign_box: gtk4::Box,
    sign_label: gtk4::Label,
    sign_layout: SignLayout,
    sign_dirty: Cell<bool>,
    sign_check_pending: Cell<bool>,
    expand_btn: gtk4::Button,
    sign_expanded: Cell<bool>,
    followers: gtk4::Label,
    uploads: gtk4::Label,
    likes: gtk4::Label,
    wide_action_box: gtk4::Box,
    follow_btn: gtk4::Button,
    follow_content: adw::ButtonContent,
    whisper_btn: gtk4::Button,
    narrow: Cell<bool>,
}

impl SpaceHeader {
    pub fn new(mid: i64, owner_name: &str) -> Rc<Self> {
        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .css_classes([theme::SPACE_HEADER])
            .build();

        let banner = CoverPicture::new();
        banner.set_hexpand(true);
        banner.set_radius(BANNER_RADIUS);
        banner.set_aspect_ratio(BANNER_ASPECT_RATIO);
        banner.set_height_bounds(BANNER_MIN_HEIGHT, BANNER_MAX_HEIGHT);
        banner.set_css_classes(&["bilinux-cover", theme::SPACE_BANNER]);
        let banner_revealer = gtk4::Revealer::builder()
            .transition_type(gtk4::RevealerTransitionType::SlideUp)
            .transition_duration(200)
            .reveal_child(true)
            .child(&banner)
            .build();

        let narrow_action_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk4::Align::End)
            .margin_top(8)
            .height_request(36)
            .visible(false)
            .build();

        let avatar = adw::Avatar::new(SPACE_AVATAR_SIZE, Some(owner_name), true);
        let avatar_ring = gtk4::Box::builder()
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .css_classes([theme::SPACE_AVATAR_RING])
            .build();
        let avatar_badge = OfficialBadge::avatar(22);
        avatar_ring.append(&avatar_badge.overlay(&avatar));

        let name = gtk4::Label::builder()
            .label(owner_name)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .xalign(0.0)
            .css_classes([theme::SPACE_NAME])
            .build();

        let lv_badge = LevelBadge::new(16);
        lv_badge.set_visible(false);
        let vip_badge = gtk4::Label::builder()
            .visible(false)
            .css_classes([theme::SPACE_BADGE, theme::SPACE_VIP])
            .build();
        let badges_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        badges_box.append(&lv_badge);
        badges_box.append(&vip_badge);

        let name_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .valign(gtk4::Align::Center)
            .build();
        name_row.append(&name);
        name_row.append(&badges_box);

        let official_icon = OfficialBadge::inline(15);
        let official_label = gtk4::Label::builder()
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .xalign(0.0)
            .css_classes(["bilinux-feed-caption", "dim-label"])
            .build();
        let official_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .visible(false)
            .build();
        official_row.append(&official_icon);
        official_row.append(&official_label);

        let sign_label = gtk4::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .lines(SIGN_MAX_LINES)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["bilinux-feed-caption"])
            .build();
        let expand_btn = gtk4::Button::builder()
            .label("展开")
            .halign(gtk4::Align::Start)
            .visible(false)
            .css_classes(["flat", theme::SPACE_SIGN_TOGGLE])
            .build();
        let sign_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .margin_top(2)
            .visible(false)
            .build();
        let sign_layout: SignLayout = glib::Object::new();
        let sign_bin = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        sign_bin.set_layout_manager(Some(sign_layout.clone()));
        sign_bin.append(&sign_label);
        sign_box.append(&sign_bin);
        sign_box.append(&expand_btn);

        let uid_label = gtk4::Label::builder()
            .label(format!("UID: {mid}"))
            .xalign(0.0)
            .css_classes(["bilinux-feed-caption", "dim-label"])
            .build();

        let info_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .margin_start(112)
            .build();
        info_box.append(&name_row);
        info_box.append(&official_row);
        info_box.append(&sign_box);
        info_box.append(&uid_label);

        let stat = || {
            gtk4::Label::builder()
                .label(STAT_PLACEHOLDER)
                .xalign(0.0)
                .css_classes(["bilinux-stat-num"])
                .build()
        };
        let followers = stat();
        let uploads = stat();
        let likes = stat();
        let stats_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(16)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Start)
            .build();
        for (index, (num, caption)) in [(&followers, "粉丝"), (&uploads, "投稿"), (&likes, "获赞")]
            .into_iter()
            .enumerate()
        {
            if index > 0 {
                let sep = gtk4::Separator::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .valign(gtk4::Align::Center)
                    .css_classes([theme::SPACE_STAT_SEP])
                    .build();
                stats_box.append(&sep);
            }
            let col = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            col.append(num);
            col.append(
                &gtk4::Label::builder()
                    .label(caption)
                    .xalign(0.0)
                    .css_classes(["bilinux-feed-caption", "dim-label"])
                    .build(),
            );
            stats_box.append(&col);
        }

        let follow_content = adw::ButtonContent::builder().label("关注").build();
        let follow_btn = gtk4::Button::builder()
            .child(&follow_content)
            .valign(gtk4::Align::Center)
            .css_classes([theme::SPACE_FOLLOW])
            .build();
        let whisper_btn = gtk4::Button::builder()
            .icon_name(crate::icons::MESSAGES)
            .tooltip_text("发私信")
            .valign(gtk4::Align::Center)
            .visible(false)
            .css_classes([theme::SPACE_WHISPER])
            .build();
        whisper_btn.update_property(&[gtk4::accessible::Property::Label("发私信")]);
        let wide_action_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Center)
            .build();
        wide_action_box.append(&whisper_btn);
        wide_action_box.append(&follow_btn);

        let right_col = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Start)
            .build();
        right_col.append(&wide_action_box);
        right_col.append(&stats_box);

        let body_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(24)
            .margin_top(12)
            .build();
        body_row.append(&info_box);
        body_row.append(&right_col);

        let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        inner.append(&banner_revealer);
        inner.append(&narrow_action_row);
        inner.append(&body_row);

        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&inner));
        overlay.add_overlay(&avatar_ring);
        root.append(&overlay);

        let this = Rc::new(Self {
            root,
            banner,
            banner_revealer,
            overlay,
            banner_slot: Rc::new(RefCell::new(None)),
            avatar_ring,
            avatar,
            narrow_action_row,
            body_row,
            info_box,
            right_col,
            stats_box,
            name_row,
            name,
            badges_box,
            lv_badge,
            avatar_badge,
            vip_badge,
            official_row,
            official_icon,
            official_label,
            sign_box,
            sign_label,
            sign_layout,
            sign_dirty: Cell::new(true),
            sign_check_pending: Cell::new(false),
            expand_btn,
            sign_expanded: Cell::new(false),
            followers,
            uploads,
            likes,
            wide_action_box,
            follow_btn,
            follow_content,
            whisper_btn,
            narrow: Cell::new(false),
        });

        {
            let weak = Rc::downgrade(&this);
            this.overlay
                .connect_get_child_position(move |overlay, child| {
                    let this = weak.upgrade()?;
                    if child != this.avatar_ring.upcast_ref::<gtk4::Widget>() {
                        return None;
                    }
                    let x = if this.narrow.get() { 12 } else { 20 };
                    // SlideUp keeps the banner fully allocated while its
                    // revealer shrinks. Follow the visible edge instead.
                    let revealer = &this.banner_revealer;
                    let banner_h = if !revealer.reveals_child() && !revealer.is_child_revealed() {
                        0
                    } else if revealer.height() > 0 {
                        revealer.height()
                    } else if revealer.reveals_child() {
                        this.banner
                            .measure(gtk4::Orientation::Vertical, overlay.width().max(1))
                            .1
                    } else {
                        0
                    };
                    let (_, nat) = child.preferred_size();
                    Some(gdk::Rectangle::new(
                        x,
                        (banner_h - 36).max(0),
                        nat.width(),
                        nat.height(),
                    ))
                });
        }
        {
            let weak = Rc::downgrade(&this);
            *this.sign_layout.imp().on_width.borrow_mut() = Some(Box::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.schedule_sign_overflow_check();
                }
            }));
        }
        {
            let weak = Rc::downgrade(&this);
            this.expand_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.toggle_sign_expand();
                }
            });
        }
        this
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn set_banner_revealed(&self, revealed: bool) {
        if self.banner_revealed() == revealed {
            return;
        }
        self.banner_revealer.set_reveal_child(revealed);
        self.sync_banner_spacing();
        self.overlay.queue_allocate();
    }

    pub fn banner_revealed(&self) -> bool {
        self.banner_revealer.reveals_child()
    }

    /// Expanded banner height, including while SlideUp hides its allocation.
    pub fn banner_height(&self) -> f64 {
        let height = if self.banner_revealed() && self.banner.height() > 0 {
            self.banner.height()
        } else {
            self.banner
                .measure(gtk4::Orientation::Vertical, self.overlay.width().max(1))
                .1
        };
        f64::from(height.max(BANNER_MIN_HEIGHT))
    }

    fn sync_banner_spacing(&self) {
        let collapsed = !self.banner_revealed();
        let narrow = self.narrow.get();
        // The 72px avatar plus its ring occupies 80px at y=0 when hidden.
        // Reserve that space without increasing the expanded layout.
        self.body_row
            .set_margin_top(if collapsed && !narrow { 0 } else { 12 });
        self.body_row.set_height_request(if collapsed && !narrow {
            SPACE_AVATAR_SIZE + 8
        } else {
            -1
        });
        self.narrow_action_row
            .set_margin_top(if collapsed && narrow { 0 } else { 8 });
        self.narrow_action_row
            .set_height_request(if collapsed && narrow {
                SPACE_AVATAR_SIZE + 8
            } else {
                36
            });
    }

    pub fn follow_button(&self) -> &gtk4::Button {
        &self.follow_btn
    }

    pub fn follow_content(&self) -> &adw::ButtonContent {
        &self.follow_content
    }

    pub fn whisper_button(&self) -> &gtk4::Button {
        &self.whisper_btn
    }

    pub fn set_action_visibility(&self, show_follow: bool, show_whisper: bool) {
        self.follow_btn.set_visible(show_follow);
        self.whisper_btn.set_visible(show_whisper);
        self.sync_wide_action_box();
    }

    fn sync_wide_action_box(&self) {
        // Read each action's own flag: the wide container is still hidden
        // while moving actions back from the narrow row.
        self.wide_action_box.set_visible(
            !self.narrow.get() && (self.follow_btn.get_visible() || self.whisper_btn.get_visible()),
        );
    }

    pub fn set_narrow(self: &Rc<Self>, narrow: bool) {
        if self.narrow.replace(narrow) == narrow {
            return;
        }
        if narrow {
            self.root.add_css_class(theme::SPACE_HEADER_NARROW);
            move_child(&self.whisper_btn, &self.narrow_action_row);
            move_child(&self.follow_btn, &self.narrow_action_row);
            self.narrow_action_row.set_visible(true);
            self.wide_action_box.set_visible(false);
            self.right_col.set_halign(gtk4::Align::Start);
            self.stats_box.set_halign(gtk4::Align::Start);
            self.body_row.set_orientation(gtk4::Orientation::Vertical);
            self.body_row.set_spacing(12);
            self.name_row.set_orientation(gtk4::Orientation::Vertical);
            self.name_row.set_spacing(4);
            self.name_row.set_halign(gtk4::Align::Start);
            self.info_box.set_margin_start(0);
        } else {
            self.root.remove_css_class(theme::SPACE_HEADER_NARROW);
            move_child(&self.whisper_btn, &self.wide_action_box);
            move_child(&self.follow_btn, &self.wide_action_box);
            self.narrow_action_row.set_visible(false);
            self.sync_wide_action_box();
            self.right_col.set_halign(gtk4::Align::End);
            self.stats_box.set_halign(gtk4::Align::End);
            self.body_row.set_orientation(gtk4::Orientation::Horizontal);
            self.body_row.set_spacing(24);
            self.name_row.set_orientation(gtk4::Orientation::Horizontal);
            self.name_row.set_spacing(8);
            self.name_row.set_halign(gtk4::Align::Fill);
            self.info_box.set_margin_start(112);
        }
        self.sync_banner_spacing();
        self.overlay.queue_allocate();
    }

    pub fn set_card(self: &Rc<Self>, card: &SpaceCard, cache: &Rc<CoverCache>) {
        self.set_card_profile(card, cache);
        self.set_banner(&card.banner, cache);
    }

    pub fn set_card_profile(self: &Rc<Self>, card: &SpaceCard, cache: &Rc<CoverCache>) {
        self.name.set_label(&card.name);
        self.avatar.set_text(Some(&card.name));
        self.followers.set_label(&format_views(card.follower));
        self.uploads.set_label(&format_views(card.archive_count));
        self.likes.set_label(&format_views(card.like_num));

        self.apply_badges(card);
        self.apply_official(card);
        self.apply_sign(&card.sign);
        self.load_avatar(&card.face, cache);
    }

    pub fn set_banner(&self, banner_url: &str, cache: &Rc<CoverCache>) {
        self.load_banner(banner_url, cache);
    }

    fn apply_badges(&self, card: &SpaceCard) {
        let show_lv = card.level > 0;
        self.lv_badge.set_level(card.level, card.is_senior_member);
        self.lv_badge.set_visible(show_lv);

        let show_vip = match &card.vip_label {
            Some(label) if !label.is_empty() => {
                self.vip_badge.set_label(label);
                true
            }
            _ => false,
        };
        self.vip_badge.set_visible(show_vip);
        self.badges_box.set_visible(show_lv || show_vip);
    }

    fn apply_official(&self, card: &SpaceCard) {
        let kind = card.official.as_ref().map(|info| info.kind);
        self.avatar_badge.set_kind(kind);
        self.official_icon.set_kind(kind);
        self.official_row.set_visible(kind.is_some());
        if let Some(info) = &card.official {
            self.official_label.set_label(&info.text);
        }
    }

    fn apply_sign(self: &Rc<Self>, raw: &str) {
        let sign = raw.trim();
        self.sign_expanded.set(false);
        self.sign_label.set_lines(SIGN_MAX_LINES);
        self.sign_label
            .set_ellipsize(gtk4::pango::EllipsizeMode::End);
        self.expand_btn.set_label("展开");
        if sign.is_empty() {
            self.sign_label.set_label("");
            self.sign_box.set_visible(false);
            self.expand_btn.set_visible(false);
            return;
        }
        self.sign_label.set_label(sign);
        self.sign_box.set_visible(true);
        self.sign_dirty.set(true);
        self.sign_layout.imp().dirty.set(true);
        if self.sign_label.width() > 0 {
            self.sync_sign_overflow();
        } else {
            self.expand_btn
                .set_visible(sign.lines().count() > SIGN_MAX_LINES as usize);
        }
        self.sign_label.queue_allocate();
    }

    fn schedule_sign_overflow_check(self: &Rc<Self>) {
        if self.sign_check_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(this) = weak.upgrade() {
                this.sign_check_pending.set(false);
                this.sync_sign_overflow();
            }
        });
    }

    fn sync_sign_overflow(&self) {
        let width = self.sign_label.width();
        if width <= 0 || !self.sign_box.is_visible() {
            return;
        }
        self.sign_dirty.set(false);
        let overflows = text_overflows_lines(&self.sign_label, width, SIGN_MAX_LINES);
        if !overflows && self.sign_expanded.get() {
            self.toggle_sign_expand();
        }
        self.expand_btn.set_visible(overflows);
    }

    pub(crate) fn toggle_sign_expand(&self) {
        let next = !self.sign_expanded.get();
        self.sign_expanded.set(next);
        if next {
            self.sign_label.set_lines(0);
            self.sign_label
                .set_ellipsize(gtk4::pango::EllipsizeMode::None);
            self.expand_btn.set_label("收起");
        } else {
            self.sign_label.set_lines(SIGN_MAX_LINES);
            self.sign_label
                .set_ellipsize(gtk4::pango::EllipsizeMode::End);
            self.expand_btn.set_label("展开");
        }
    }

    fn load_avatar(&self, face: &str, cache: &Rc<CoverCache>) {
        if face.is_empty() {
            return;
        }
        let url = bili_api::cover_url(face, 160, 160);
        let avatar = self.avatar.downgrade();
        cache.request_once(&url, move |texture| {
            if let (Some(avatar), Some(texture)) = (avatar.upgrade(), texture) {
                crate::cover_cache::set_avatar_image(&avatar, texture);
            }
        });
    }

    fn load_banner(&self, banner_url: &str, cache: &Rc<CoverCache>) {
        if banner_url.is_empty() {
            *self.banner_slot.borrow_mut() = None;
            self.banner.set_texture(None);
            return;
        }
        cache.request_original_image(&self.banner, &self.banner_slot, banner_url);
    }

    #[cfg(test)]
    pub(crate) fn test_avatar_ring(&self) -> &gtk4::Box {
        &self.avatar_ring
    }

    #[cfg(test)]
    pub(crate) fn test_banner_revealer(&self) -> &gtk4::Revealer {
        &self.banner_revealer
    }

    #[cfg(test)]
    pub(crate) fn test_layout(&self) -> (&gtk4::Box, &gtk4::Box, &gtk4::Box, &gtk4::Box) {
        (
            &self.body_row,
            &self.info_box,
            &self.right_col,
            &self.stats_box,
        )
    }

    #[cfg(test)]
    pub(crate) fn action_containers(&self) -> (&gtk4::Box, &gtk4::Box) {
        (&self.wide_action_box, &self.narrow_action_row)
    }

    #[cfg(test)]
    pub(crate) fn test_official_badges(&self) -> (&OfficialBadge, &OfficialBadge) {
        (&self.avatar_badge, &self.official_icon)
    }

    #[cfg(test)]
    pub(crate) fn test_parts(
        &self,
    ) -> (
        &gtk4::Box,
        &LevelBadge,
        &gtk4::Label,
        &gtk4::Box,
        &gtk4::Label,
        &gtk4::Button,
        &CoverPicture,
    ) {
        (
            &self.root,
            &self.lv_badge,
            &self.vip_badge,
            &self.official_row,
            &self.sign_label,
            &self.expand_btn,
            &self.banner,
        )
    }
}

fn move_child(child: &impl IsA<gtk4::Widget>, target: &gtk4::Box) {
    if let Some(parent) = child.parent().and_downcast::<gtk4::Box>() {
        if &parent == target {
            return;
        }
        parent.remove(child);
    }
    target.append(child);
}

fn text_overflows_lines(label: &gtk4::Label, width_px: i32, max_lines: i32) -> bool {
    let layout = label.create_pango_layout(Some(&label.label()));
    layout.set_wrap(gtk4::pango::WrapMode::WordChar);
    layout.set_width(width_px.saturating_mul(gtk4::pango::SCALE));
    layout.line_count() > max_lines
}

type WidthObserver = Box<dyn Fn()>;

mod sign_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct SignLayout {
        pub(super) width: Cell<i32>,
        pub(super) dirty: Cell<bool>,
        pub(super) on_width: RefCell<Option<WidthObserver>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SignLayout {
        const NAME: &'static str = "BilinuxSpaceSignLayout";
        type Type = super::SignLayout;
        type ParentType = gtk4::LayoutManager;
    }

    impl ObjectImpl for SignLayout {}

    impl LayoutManagerImpl for SignLayout {
        fn request_mode(&self, _widget: &gtk4::Widget) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk4::Widget,
            orientation: gtk4::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            widget
                .first_child()
                .filter(|child| child.should_layout())
                .map_or((0, 0, -1, -1), |child| child.measure(orientation, for_size))
        }

        fn allocate(&self, widget: &gtk4::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(child) = widget.first_child().filter(|child| child.should_layout()) {
                child.allocate(width, height, baseline, None);
            }
            if width > 0
                && (self.width.replace(width) != width || self.dirty.replace(false))
                && let Some(on_width) = self.on_width.borrow().as_ref()
            {
                on_width();
            }
        }
    }
}

glib::wrapper! {
    pub struct SignLayout(ObjectSubclass<sign_layout_imp::SignLayout>) @extends gtk4::LayoutManager;
}
