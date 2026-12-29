//! Cardless UP space page header (`11-26-space-header-dyn`): rounded banner,
//! 72px avatar overlapping the banner bottom edge, 17/700 UP name, LV and
//! VIP badges, verification line, 2-line expandable signature, UID, three
//! stat columns and the follow button. Switches between wide and narrow
//! layouts via [`SpaceHeader::set_narrow`].

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::SpaceCard;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene, gsk};
use libadwaita as adw;
use libadwaita::prelude::AnimationExt;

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
const BANNER_FADE_END: f64 = 0.16;
const BANNER_SPRING_DAMPING_RATIO: f64 = 1.0;
const BANNER_SPRING_MASS: f64 = 1.0;
const BANNER_SPRING_STIFFNESS: f64 = 380.0;
const BANNER_SPRING_EPSILON: f64 = 0.003;
const BANNER_PROGRESS_EPS: f64 = 1e-4;
const AVATAR_RING_SIZE: i32 = SPACE_AVATAR_SIZE + 8;
const AVATAR_OVERLAP: i32 = 36;
const SIGN_MAX_LINES: i32 = 2;
const STAT_PLACEHOLDER: &str = "…";

pub struct SpaceHeader {
    root: gtk4::Box,
    banner: CoverPicture,
    banner_slot_view: BannerSlot,
    overlay: gtk4::Overlay,
    banner_slot: Rc<RefCell<Option<String>>>,
    banner_revealed: Cell<bool>,
    banner_progress: Cell<f64>,
    banner_anim_gen: Cell<u32>,
    banner_anim: RefCell<Option<adw::SpringAnimation>>,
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
    sign_bin: gtk4::Box,
    sign_label: gtk4::Label,
    full_sign: RefCell<String>,
    sign_layout: SignLayout,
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
    me: OnceCell<Weak<Self>>,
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
        let banner_slot_view = BannerSlot::new(&banner, BANNER_RADIUS);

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
        inner.append(&banner_slot_view);
        inner.append(&narrow_action_row);
        inner.append(&body_row);

        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&inner));
        overlay.add_overlay(&avatar_ring);
        root.append(&overlay);

        let this = Rc::new(Self {
            root,
            banner,
            banner_slot_view,
            overlay,
            banner_slot: Rc::new(RefCell::new(None)),
            banner_revealed: Cell::new(true),
            banner_progress: Cell::new(1.0),
            banner_anim_gen: Cell::new(0),
            banner_anim: RefCell::new(None),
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
            sign_bin,
            sign_label,
            full_sign: RefCell::new(String::new()),
            sign_layout,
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
            me: OnceCell::new(),
        });
        let _ = this.me.set(Rc::downgrade(&this));

        {
            let weak = Rc::downgrade(&this);
            this.root.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.snap_banner_to_target();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.overlay
                .connect_get_child_position(move |overlay, child| {
                    let this = weak.upgrade()?;
                    if child != this.avatar_ring.upcast_ref::<gtk4::Widget>() {
                        return None;
                    }
                    let x = if this.narrow.get() { 12 } else { 20 };
                    // Follow the collapsible slot's live height so the avatar
                    // stays anchored to the banner bottom during the spring
                    // transition and rests cleanly at y=0 once collapsed.
                    let progress = this.banner_progress.get().clamp(0.0, 1.0);
                    let banner_h = if progress <= 0.0 {
                        0
                    } else if this.banner_slot_view.is_mapped() {
                        this.banner_slot_view.height()
                    } else {
                        let full = this
                            .banner
                            .measure(gtk4::Orientation::Vertical, overlay.width().max(1))
                            .1;
                        (f64::from(full) * progress).round() as i32
                    };
                    let (_, nat) = child.preferred_size();
                    Some(gdk::Rectangle::new(
                        x,
                        (banner_h - AVATAR_OVERLAP).max(0),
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
        if self.banner_revealed.replace(revealed) == revealed {
            return;
        }
        let target = if revealed { 1.0 } else { 0.0 };
        if !self.root.is_mapped() {
            self.stop_banner_animation_and_snap(target);
            return;
        }

        let generation = self.banner_anim_gen.get().wrapping_add(1);
        self.banner_anim_gen.set(generation);
        let initial_velocity = self.banner_anim.borrow_mut().take().map_or(0.0, |old| {
            let v = old.velocity();
            old.pause();
            v
        });

        let from = self.banner_progress.get();
        if (from - target).abs() <= BANNER_PROGRESS_EPS {
            self.apply_banner_progress(target);
            return;
        }

        let Some(weak) = self.me.get().cloned() else {
            self.apply_banner_progress(target);
            return;
        };
        let weak_target = weak.clone();
        let cb_target = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(this) = weak_target.upgrade()
                && this.banner_anim_gen.get() == generation
            {
                this.apply_banner_progress(value);
            }
        });
        let anim = adw::SpringAnimation::new(
            &self.banner_slot_view,
            from,
            target,
            adw::SpringParams::new(
                BANNER_SPRING_DAMPING_RATIO,
                BANNER_SPRING_MASS,
                BANNER_SPRING_STIFFNESS,
            ),
            cb_target,
        );
        anim.set_initial_velocity(initial_velocity);
        anim.set_epsilon(BANNER_SPRING_EPSILON);
        anim.set_clamp(true);

        let weak_done = weak;
        anim.connect_done(move |_| {
            if let Some(this) = weak_done.upgrade()
                && this.banner_anim_gen.get() == generation
            {
                *this.banner_anim.borrow_mut() = None;
                this.apply_banner_progress(target);
            }
        });

        // Store before `play()` and hold no RefCell borrow across `play()`
        // because libadwaita completes synchronously when animations are off.
        *self.banner_anim.borrow_mut() = Some(anim.clone());
        anim.play();
    }

    pub fn banner_revealed(&self) -> bool {
        self.banner_revealed.get()
    }

    /// Expanded banner height, even while collapsed or mid-transition.
    pub fn banner_height(&self) -> f64 {
        let height = if self.banner.height() > 0 && self.overlay.width() > 0 {
            self.banner.height()
        } else {
            self.banner
                .measure(gtk4::Orientation::Vertical, self.overlay.width().max(1))
                .1
        };
        f64::from(height.max(BANNER_MIN_HEIGHT))
    }

    fn snap_banner_to_target(&self) {
        let target = if self.banner_revealed.get() { 1.0 } else { 0.0 };
        self.stop_banner_animation_and_snap(target);
    }

    fn stop_banner_animation_and_snap(&self, target: f64) {
        self.banner_anim_gen
            .set(self.banner_anim_gen.get().wrapping_add(1));
        if let Some(old) = self.banner_anim.borrow_mut().take() {
            old.pause();
        }
        self.apply_banner_progress(target);
    }

    fn apply_banner_progress(&self, progress: f64) {
        let p = progress.clamp(0.0, 1.0);
        self.banner_progress.set(p);
        self.banner_slot_view.set_progress(p);
        self.sync_banner_spacing(p);
        self.overlay.queue_allocate();
    }

    fn sync_banner_spacing(&self, progress: f64) {
        let p = progress.clamp(0.0, 1.0);
        let narrow = self.narrow.get();
        let vis_h = if p <= 0.0 {
            0
        } else {
            (self.banner_height() * p).round() as i32
        };
        let avatar_bottom = (vis_h - AVATAR_OVERLAP).max(0) + AVATAR_RING_SIZE;

        // Smoothly interpolate spacing with the spring progress so neither
        // wide nor narrow layout snaps on frame 0 and the 80 px overlay
        // avatar never overlaps body_row or overflows the header bottom.
        let body_margin = if narrow {
            12
        } else {
            (12.0 * p).round() as i32
        };
        let body_min_h = if narrow || p >= 1.0 {
            -1
        } else {
            let needed = (avatar_bottom - vis_h - body_margin).max(0);
            if needed > 0 { needed } else { -1 }
        };
        if self.body_row.margin_top() != body_margin {
            self.body_row.set_margin_top(body_margin);
        }
        if self.body_row.height_request() != body_min_h {
            self.body_row.set_height_request(body_min_h);
        }

        let (narrow_margin, narrow_height) = if !narrow || vis_h >= AVATAR_OVERLAP {
            (8, 36)
        } else {
            let frac = (f64::from(vis_h) / f64::from(AVATAR_OVERLAP)).clamp(0.0, 1.0);
            let margin = (8.0 * frac).round() as i32;
            let height = (avatar_bottom - vis_h - margin).max(36);
            (margin, height)
        };
        if self.narrow_action_row.margin_top() != narrow_margin {
            self.narrow_action_row.set_margin_top(narrow_margin);
        }
        if self.narrow_action_row.height_request() != narrow_height {
            self.narrow_action_row.set_height_request(narrow_height);
        }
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
        self.sync_banner_spacing(self.banner_progress.get());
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
        *self.full_sign.borrow_mut() = sign.to_owned();
        self.sign_expanded.set(false);
        self.sign_label.set_lines(SIGN_MAX_LINES);
        self.sign_label
            .set_ellipsize(gtk4::pango::EllipsizeMode::End);
        self.expand_btn.set_label("展开");
        if sign.is_empty() {
            if !self.sign_label.label().is_empty() {
                self.sign_label.set_label("");
            }
            self.sign_box.set_visible(false);
            self.expand_btn.set_visible(false);
            return;
        }
        if self.sign_label.label().as_str() != sign {
            self.sign_label.set_label(sign);
        }
        self.sign_box.set_visible(true);
        self.sign_layout.imp().dirty.set(true);
        if self.sign_label.width() > 0 {
            self.sync_sign_overflow();
        } else {
            self.expand_btn
                .set_visible(sign.lines().count() > SIGN_MAX_LINES as usize);
        }
        self.sign_bin.queue_allocate();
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
        let full = self.full_sign.borrow();
        let collapsed = collapse_to_lines(&self.sign_label, &full, width, SIGN_MAX_LINES);
        let overflows = collapsed.is_some();
        if !overflows && self.sign_expanded.get() {
            self.sign_expanded.set(false);
            self.sign_label.set_lines(SIGN_MAX_LINES);
            self.sign_label
                .set_ellipsize(gtk4::pango::EllipsizeMode::End);
            self.expand_btn.set_label("展开");
        }
        let target = if self.sign_expanded.get() {
            full.as_str()
        } else {
            collapsed.as_deref().unwrap_or(full.as_str())
        };
        if self.sign_label.label().as_str() != target {
            self.sign_label.set_label(target);
        }
        self.expand_btn.set_visible(overflows);
    }

    pub(crate) fn toggle_sign_expand(&self) {
        let next = !self.sign_expanded.get();
        self.sign_expanded.set(next);
        let full = self.full_sign.borrow();
        if next {
            self.sign_label.set_lines(0);
            self.sign_label
                .set_ellipsize(gtk4::pango::EllipsizeMode::None);
            if self.sign_label.label().as_str() != full.as_str() {
                self.sign_label.set_label(&full);
            }
            self.expand_btn.set_label("收起");
        } else {
            self.sign_label.set_lines(SIGN_MAX_LINES);
            self.sign_label
                .set_ellipsize(gtk4::pango::EllipsizeMode::End);
            let width = self.sign_label.width();
            let collapsed = if width > 0 {
                collapse_to_lines(&self.sign_label, &full, width, SIGN_MAX_LINES)
            } else {
                None
            };
            let target = collapsed.as_deref().unwrap_or(full.as_str());
            if self.sign_label.label().as_str() != target {
                self.sign_label.set_label(target);
            }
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
    pub(crate) fn test_banner_slot(&self) -> &BannerSlot {
        &self.banner_slot_view
    }

    #[cfg(test)]
    pub(crate) fn test_set_banner_progress(&self, progress: f64) {
        self.stop_banner_animation_and_snap(progress);
    }

    #[cfg(test)]
    pub(crate) fn test_banner_progress(&self) -> f64 {
        self.banner_progress.get()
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

/// Collapse `full_text` to at most `max_lines` total visual lines at `width_px`.
///
/// GTK4's `GtkLabel::lines` sets Pango's negative height (`-N`), which caps
/// lines *per paragraph* rather than total lines across `\n` breaks. As a
/// result, multi-line bios/descriptions with short newline-separated lines
/// render completely uncollapsed while still exceeding `max_lines` total lines.
///
/// Returns `None` when `full_text` fits completely in `<= max_lines` visual
/// lines, or `Some(truncated)` ending in `…` that fits strictly in
/// `<= max_lines` visual lines.
pub(crate) fn collapse_to_lines(
    label: &gtk4::Label,
    full_text: &str,
    width_px: i32,
    max_lines: i32,
) -> Option<String> {
    if full_text.is_empty() || width_px <= 0 || max_lines <= 0 {
        return None;
    }
    let width_pango = width_px.saturating_mul(gtk4::pango::SCALE);
    let make_layout = |text: &str| {
        let layout = label.create_pango_layout(Some(text));
        layout.set_wrap(gtk4::pango::WrapMode::WordChar);
        layout.set_width(width_pango);
        layout
    };
    let layout = make_layout(full_text);
    if layout.line_count() <= max_lines {
        return None;
    }
    let last_line = layout.line(max_lines - 1)?;
    let start = usize::try_from(last_line.start_index()).ok()?;
    let len = usize::try_from(last_line.length()).ok()?;
    let end = start.saturating_add(len).min(full_text.len());
    if !full_text.is_char_boundary(start) || !full_text.is_char_boundary(end) {
        return None;
    }

    let raw_prefix = &full_text[..start];
    let raw_tail = full_text[start..end].trim_end_matches(['\r', '\n', ' ', '\t']);
    // Avoid leaving an orphaned "…" alone on a blank line when the cutoff
    // falls on an empty paragraph.
    let (prefix, mut tail) = if raw_tail.is_empty() {
        ("", raw_prefix.trim_end_matches(['\r', '\n', ' ', '\t']))
    } else {
        (raw_prefix, raw_tail)
    };

    loop {
        let candidate = format!("{prefix}{tail}…");
        if make_layout(&candidate).line_count() <= max_lines {
            return Some(candidate);
        }
        let Some((prev_idx, _)) = tail.char_indices().next_back() else {
            return Some(format!("{prefix}…"));
        };
        tail = tail[..prev_idx].trim_end_matches([' ', '\t']);
    }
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
            let width_changed = self.width.replace(width) != width;
            let dirty = self.dirty.replace(false);
            if width > 0
                && (width_changed || dirty)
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

mod banner_slot_imp {
    use super::*;

    pub struct BannerSlot {
        pub(super) child: RefCell<Option<CoverPicture>>,
        pub(super) progress: Cell<f64>,
        pub(super) radius: Cell<f32>,
        pub(super) last_height: Cell<i32>,
    }

    impl Default for BannerSlot {
        fn default() -> Self {
            Self {
                child: RefCell::new(None),
                progress: Cell::new(1.0),
                radius: Cell::new(BANNER_RADIUS),
                last_height: Cell::new(-1),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for BannerSlot {
        const NAME: &'static str = "BilinuxSpaceBannerSlot";
        type Type = super::BannerSlot;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for BannerSlot {
        fn dispose(&self) {
            if let Some(child) = self.child.borrow_mut().take() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for BannerSlot {
        fn request_mode(&self) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let Some(child) = self.child.borrow().clone() else {
                return (0, 0, -1, -1);
            };
            if orientation == gtk4::Orientation::Horizontal {
                // The child always keeps its full expanded height inside the
                // clipped slot, so never forward a shrunk height as `for_size`.
                return child.measure(orientation, -1);
            }
            let p = self.progress.get().clamp(0.0, 1.0);
            if p <= 0.0 {
                return (0, 0, -1, -1);
            }
            let (min_h, nat_h, _, _) = child.measure(orientation, for_size);
            if p >= 1.0 {
                return (min_h, nat_h, -1, -1);
            }
            let vis_nat = (f64::from(nat_h) * p).round() as i32;
            let vis_min = (f64::from(min_h) * p).round().min(f64::from(vis_nat)) as i32;
            (vis_min, vis_nat, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let Some(child) = self.child.borrow().clone() else {
                return;
            };
            if width <= 0 {
                return;
            }
            let full_h = child
                .measure(gtk4::Orientation::Vertical, width)
                .1
                .max(BANNER_MIN_HEIGHT);
            let y_offset = -((full_h - height).max(0)) as f32;
            let transform = if y_offset != 0.0 {
                Some(gsk::Transform::new().translate(&graphene::Point::new(0.0, y_offset)))
            } else {
                None
            };
            child.allocate(width, full_h, baseline, transform);
            self.last_height.set(height);
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let p = self.progress.get().clamp(0.0, 1.0);
            let w = self.obj().width() as f32;
            let h = self.obj().height() as f32;
            if p <= 0.0 || w <= 0.0 || h <= 0.0 {
                return;
            }
            let Some(child) = self.child.borrow().clone() else {
                return;
            };
            let clip = p < 1.0;
            if clip {
                let r = self.radius.get().min(w * 0.5).min(h * 0.5);
                let bounds = graphene::Rect::new(0.0, 0.0, w, h);
                snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, r));
            }
            let alpha = if p < BANNER_FADE_END {
                (p / BANNER_FADE_END).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if alpha < 1.0 {
                snapshot.push_opacity(alpha);
            }
            self.obj().snapshot_child(&child, snapshot);
            if alpha < 1.0 {
                snapshot.pop();
            }
            if clip {
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    /// Collapsible banner wrapper that preserves all four rounded corners
    /// while sliding the full-height [`CoverPicture`] upward without
    /// rescaling its texture.
    pub struct BannerSlot(ObjectSubclass<banner_slot_imp::BannerSlot>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl BannerSlot {
    pub(crate) fn new(banner: &CoverPicture, radius: f32) -> Self {
        let slot: Self = glib::Object::builder().property("hexpand", true).build();
        slot.imp().radius.set(radius);
        banner.set_parent(&slot);
        *slot.imp().child.borrow_mut() = Some(banner.clone());
        slot
    }

    pub(crate) fn set_progress(&self, progress: f64) {
        let p = progress.clamp(0.0, 1.0);
        let imp = self.imp();
        let prev = imp.progress.replace(p);
        if (prev - p).abs() <= f64::EPSILON {
            return;
        }
        let target_h = if p <= 0.0 {
            0
        } else {
            let full_h = imp.child.borrow().as_ref().map_or(0, |child| {
                child
                    .measure(gtk4::Orientation::Vertical, self.width().max(1))
                    .1
            });
            (f64::from(full_h) * p).round() as i32
        };
        let endpoint_changed = (prev <= 0.0) != (p <= 0.0) || (prev >= 1.0) != (p >= 1.0);
        if endpoint_changed || imp.last_height.get() != target_h {
            self.queue_resize();
        } else {
            self.queue_draw();
        }
    }

    #[cfg(test)]
    pub(crate) fn snapshot_for_test(&self, snapshot: &gtk4::Snapshot) {
        self.imp().snapshot(snapshot);
    }
}
