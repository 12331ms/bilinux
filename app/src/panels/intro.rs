//! Intro panel: UP (with follow), stats, interaction row (plus watch-later
//! and share), tags, selectable description.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use crate::vod::VodContent;
use bili_api::VideoInfo;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::feed_model::format_views;
use crate::follow_button::FollowButton;
use crate::panels::{DetailCtx, Panel, format_pubdate, on_first_map};
use crate::pgc_follow::{PgcFollowEvent, follow_action_label, follow_summary_from_season};
use crate::runtime;
use crate::theme;
use crate::watch_later;
use crate::widgets::interact_bar::InteractBar;
use crate::widgets::space_header::collapse_to_lines;
use crate::widgets::stat_icon::{StatGlyph, StatIcon};
use crate::widgets::wrap_box::WrapBox;

const COLLAPSED_LINES: i32 = 3;
const STAT_ICON_PX: i32 = 18;
const NO_REPRINT_TEXT: &str = "未经作者授权，禁止转载";

fn declaration_item(icon_name: &str, text: &str) -> (gtk4::Box, gtk4::Label) {
    let item = gtk4::Box::builder()
        .spacing(4)
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    let icon = gtk4::Image::builder()
        .icon_name(icon_name)
        .pixel_size(STAT_ICON_PX)
        .valign(gtk4::Align::Center)
        .css_classes([theme::DETAIL_NOTICE_ICON])
        .build();
    let label = gtk4::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .build();
    item.append(&icon);
    item.append(&label);
    (item, label)
}

/// Watch-later toggle of the current archive. The initial state is
/// unknown (no cheap query), so every archive starts as `Idle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchLater {
    Idle,
    Added,
    /// A write is in flight; the pre-press state is kept.
    Busy {
        added: bool,
    },
}

pub struct IntroPanel {
    widget: gtk4::Widget,
    avatar: adw::Avatar,
    owner_name: gtk4::Label,
    owner_followers: gtk4::Label,
    card_gen: Cell<u32>,
    card_pending: Cell<bool>,
    owner_link: gtk4::Box,
    owner_mid: Cell<i64>,
    owner_group: gtk4::Box,
    meta_row: WrapBox,
    pgc_row: gtk4::Box,
    phase: gtk4::Label,
    pgc_follow_btn: gtk4::Button,
    pgc_season_id: Cell<u64>,
    pgc_channel: Cell<bili_api::PgcChannel>,
    share: gtk4::MenuButton,
    /// Follow button of the current UP (rebuilt only when the mid changes).
    follow_slot: gtk4::Box,
    follow: RefCell<Option<(i64, Rc<FollowButton>)>>,
    stats_col: gtk4::Box,
    copyright_notice: gtk4::Box,
    argue_notice: gtk4::Box,
    argue_label: gtk4::Label,
    bvid_label: gtk4::Label,
    stat_views_box: gtk4::Box,
    stat_danmaku_box: gtk4::Box,
    stat_watching_box: gtk4::Box,
    stat_watching: gtk4::Label,
    has_stats: Cell<bool>,
    stat_views: gtk4::Label,
    stat_danmaku: gtk4::Label,
    stat_date_box: gtk4::Box,
    stat_date: gtk4::Label,
    /// Like / coin / favourite buttons (state lives in `ctx.interactions`).
    /// Held only to keep its subscription alive.
    _actions: Rc<InteractBar>,
    watch_later: gtk4::Button,
    watch_state: Cell<WatchLater>,
    /// Last watch-later toast: a new outcome replaces it.
    watch_toast: watch_later::ToastSlot,
    /// Last 「已复制」 toast: copying again replaces it.
    copy_toast: RefCell<Option<adw::Toast>>,
    /// Bumped whenever the archive (bvid) changes and on teardown; late
    /// watch-later / tag answers compare against it.
    archive_gen: Cell<u32>,
    /// bvid the panel is bound to (part switches keep it).
    bvid: RefCell<String>,
    tags: WrapBox,
    /// bvid whose tags were last requested (only requested while mapped).
    tags_bvid: RefCell<String>,
    desc: gtk4::Label,
    full_desc: RefCell<String>,
    desc_bin: gtk4::Box,
    desc_layout: DescLayout,
    desc_check_pending: Cell<bool>,
    expand: gtk4::Button,
    expanded: Cell<bool>,
    mapped: Cell<bool>,
    request_url: Rc<RefCell<Option<String>>>,
    ctx: Rc<DetailCtx>,
    /// Self-weak for callbacks created from `&self` (`Panel` methods).
    me: OnceCell<Weak<Self>>,
}

impl IntroPanel {
    pub fn new(ctx: Rc<DetailCtx>) -> Rc<Self> {
        let avatar = adw::Avatar::new(48, None, true);
        let avatar_ring = gtk4::Box::builder()
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes([theme::AVATAR_RING])
            .build();
        avatar_ring.append(&avatar);
        let owner_name = gtk4::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(20)
            .css_classes([theme::DETAIL_OWNER_NAME])
            .build();
        let owner_followers = gtk4::Label::builder()
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .visible(false)
            .css_classes(["dim-label", theme::LIVE_META])
            .build();
        let owner_text = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        owner_text.set_valign(gtk4::Align::Center);
        owner_text.append(&owner_name);
        owner_text.append(&owner_followers);
        // Only avatar + owner text open the space; the follow button sits outside
        // that click target. Long names ellipsize before wrapping.
        let owner_link = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(12)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Center)
            .css_classes([theme::DETAIL_OWNER])
            .build();
        owner_link.append(&avatar_ring);
        owner_link.append(&owner_text);
        let follow_slot = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        let owner_group = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(16)
            .valign(gtk4::Align::Center)
            .build();
        owner_group.append(&owner_link);
        owner_group.append(&follow_slot);

        let stat_item = |glyph: StatGlyph| -> (gtk4::Box, gtk4::Label) {
            let icon = StatIcon::new(glyph);
            icon.set_size_request(STAT_ICON_PX, STAT_ICON_PX);
            let label = gtk4::Label::builder()
                .xalign(0.0)
                .valign(gtk4::Align::Center)
                .build();
            let item = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .valign(gtk4::Align::Center)
                .build();
            item.append(&icon);
            item.append(&label);
            (item, label)
        };
        let (views_box, stat_views) = stat_item(StatGlyph::Play);
        let (danmaku_box, stat_danmaku) = stat_item(StatGlyph::Danmaku);
        let (stat_date_box, stat_date) = stat_item(StatGlyph::Clock);
        let watching_icon = gtk4::Image::from_icon_name(crate::icons::GROUP);
        watching_icon.set_pixel_size(STAT_ICON_PX);
        let stat_watching = gtk4::Label::builder()
            .xalign(0.0)
            .valign(gtk4::Align::Center)
            .build();
        let stat_watching_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        stat_watching_box.append(&watching_icon);
        stat_watching_box.append(&stat_watching);
        let stats_row = WrapBox::new(4, 12);
        stats_row.set_valign(gtk4::Align::Center);
        stats_row.add_css_class(theme::DETAIL_STATS);
        stats_row.add_css_class("dim-label");
        stats_row.append(&views_box);
        stats_row.append(&danmaku_box);
        stats_row.append(&stat_date_box);
        stats_row.append(&stat_watching_box);
        let (copyright_notice, _) = declaration_item(crate::icons::BLOCK, NO_REPRINT_TEXT);
        let (argue_notice, argue_label) = declaration_item(crate::icons::WARNING, "");
        stats_row.append(&copyright_notice);
        stats_row.append(&argue_notice);

        let bvid_label = gtk4::Label::builder()
            .xalign(0.0)
            .halign(gtk4::Align::Start)
            .visible(false)
            .tooltip_text("点击复制 BV 号")
            .css_classes(["dim-label", theme::DETAIL_STATS])
            .build();
        bvid_label.set_cursor_from_name(Some("pointer"));
        let stats_col = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        stats_col.set_valign(gtk4::Align::Center);
        stats_col.set_halign(gtk4::Align::Start);
        stats_col.append(&stats_row);
        stats_col.append(&bvid_label);

        let meta_row = WrapBox::new(8, 12);
        meta_row.set_justify_between(true);
        meta_row.append(&stats_col);
        meta_row.append(&owner_group);

        let actions = InteractBar::new(&ctx.interactions);
        actions.widget().set_margin_top(16);
        let watch_later_btn = gtk4::Button::builder()
            .icon_name(crate::icons::WATCH_LATER)
            .css_classes(["flat", theme::INTERACT_BTN, theme::DETAIL_INTERACT_CIRCLE])
            .valign(gtk4::Align::Center)
            .build();
        watch_later_btn.update_property(&[gtk4::accessible::Property::Label("稍后再看")]);
        let share_menu = gio::Menu::new();
        share_menu.append(Some("复制链接"), Some("intro.copy-link"));
        share_menu.append(Some("复制当前时间链接"), Some("intro.copy-time-link"));
        let share = theme::menu_button(&share_menu);
        share.set_icon_name(crate::icons::SHARE);
        share.add_css_class("flat");
        share.add_css_class(theme::DETAIL_INTERACT_CIRCLE);
        share.set_valign(gtk4::Align::Center);
        share.set_tooltip_text(Some("分享"));
        share.update_property(&[gtk4::accessible::Property::Label("分享")]);
        actions.end().append(&watch_later_btn);
        actions.end().append(&share);

        let tags = WrapBox::new(8, 8);
        tags.set_margin_top(20);
        tags.set_visible(false);
        let desc = gtk4::Label::builder()
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .xalign(0.0)
            .selectable(true)
            .lines(COLLAPSED_LINES)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes([theme::DETAIL_DESC])
            .build();
        let desc_layout: DescLayout = glib::Object::new();
        let desc_bin = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .margin_top(16)
            .visible(false)
            .build();
        desc_bin.set_layout_manager(Some(desc_layout.clone()));
        desc_bin.append(&desc);
        let expand = gtk4::Button::builder()
            .label("展开")
            .css_classes(["flat", theme::DETAIL_EXPAND])
            .halign(gtk4::Align::Start)
            .margin_top(4)
            .build();
        let column = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .margin_start(16)
            .margin_end(16)
            .margin_top(16)
            .margin_bottom(16)
            .build();
        let phase = gtk4::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label", "caption"])
            .build();
        let pgc_follow_btn = gtk4::Button::builder()
            .label("追番")
            .valign(gtk4::Align::Center)
            .css_classes(["pill", theme::DETAIL_PGC_FOLLOW])
            .build();
        let pgc_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .margin_bottom(12)
            .visible(false)
            .build();
        pgc_row.append(&phase);
        pgc_row.append(&pgc_follow_btn);
        column.append(&pgc_row);
        column.append(&meta_row);
        column.append(actions.widget());
        column.append(&tags);
        column.append(&desc_bin);
        column.append(&expand);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&column)
            .build();
        crate::widgets::smooth_scroll::install(&scroll);
        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .css_classes([theme::PANEL_SURFACE])
            .build();
        root.append(&scroll);

        let this = Rc::new(Self {
            widget: root.upcast(),
            avatar,
            owner_name,
            owner_followers,
            card_gen: Cell::new(0),
            card_pending: Cell::new(false),
            owner_link: owner_link.clone(),
            owner_mid: Cell::new(0),
            owner_group,
            meta_row,
            pgc_row,
            phase,
            pgc_follow_btn,
            pgc_season_id: Cell::new(0),
            pgc_channel: Cell::new(bili_api::PgcChannel::Bangumi),
            share,
            follow_slot,
            follow: RefCell::new(None),
            stats_col,
            copyright_notice,
            argue_notice,
            argue_label,
            bvid_label,
            stat_views_box: views_box,
            stat_danmaku_box: danmaku_box,
            stat_watching_box,
            stat_watching,
            has_stats: Cell::new(false),
            stat_views,
            stat_danmaku,
            stat_date_box,
            stat_date,
            _actions: actions,
            watch_later: watch_later_btn,
            watch_state: Cell::new(WatchLater::Idle),
            watch_toast: Rc::default(),
            copy_toast: RefCell::new(None),
            archive_gen: Cell::new(0),
            bvid: RefCell::new(String::new()),
            tags,
            tags_bvid: RefCell::new(String::new()),
            desc,
            full_desc: RefCell::new(String::new()),
            desc_bin,
            desc_layout,
            desc_check_pending: Cell::new(false),
            expand,
            expanded: Cell::new(false),
            mapped: Cell::new(false),
            request_url: Rc::new(RefCell::new(None)),
            ctx,
            me: OnceCell::new(),
        });
        let _ = this.me.set(Rc::downgrade(&this));
        {
            let weak = Rc::downgrade(&this);
            *this.desc_layout.imp().on_width.borrow_mut() = Some(Box::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.schedule_desc_overflow_check();
                }
            }));
        }
        {
            let weak = Rc::downgrade(&this);
            on_first_map(&this.widget, move || {
                if let Some(this) = weak.upgrade() {
                    this.mapped.set(true);
                    if let Some(owner) = this.ctx.content.borrow().owner() {
                        this.load_avatar(&owner.name, &owner.face);
                    }
                    let bvid = this.bvid.borrow().clone();
                    this.load_tags(&bvid);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.widget.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.load_owner_card();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            let click = gtk4::GestureClick::new();
            click.connect_released(move |_, _, _, _| {
                if let Some(this) = weak.upgrade()
                    && !this.bvid.borrow().is_empty()
                {
                    this.widget.clipboard().set_text(&this.bvid.borrow());
                    crate::toasts::show_replacing(&this.ctx.toasts, "已复制", &this.copy_toast);
                }
            });
            this.bvid_label.add_controller(click);
        }
        {
            let weak = Rc::downgrade(&this);
            this.expand.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.toggle_expand();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            let click = gtk4::GestureClick::new();
            click.connect_released(move |_, _, _, _| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                let mid = this.owner_mid.get();
                if mid <= 0 {
                    return;
                }
                let name = this.owner_name.label().to_string();
                (this.ctx.open_space)(mid, name);
            });
            owner_link.add_controller(click);
        }
        {
            let weak = Rc::downgrade(&this);
            this.watch_later.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.on_watch_later();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.pgc_follow_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.on_pgc_follow_clicked();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.ctx.pgc_follow.subscribe_while(Box::new(move |ev| {
                let Some(this) = weak.upgrade() else {
                    return false;
                };
                let cur = this.pgc_season_id.get();
                let relevant = match ev {
                    PgcFollowEvent::IdentityReset => true,
                    PgcFollowEvent::Seeded { season_id }
                    | PgcFollowEvent::Changed { season_id, .. }
                    | PgcFollowEvent::BusyChanged { season_id } => cur > 0 && *season_id == cur,
                };
                if relevant {
                    this.sync_pgc_follow_button();
                }
                true
            }));
        }
        this.install_share_actions();
        this.bind_content(&this.ctx.content.borrow());
        this.sync_stats_visibility();
        this
    }

    fn on_pgc_follow_clicked(&self) {
        let (season_id, channel, summary) = {
            let content = self.ctx.content.borrow();
            let VodContent::Pgc { season, .. } = &*content else {
                return;
            };
            (
                season.season_id,
                bili_api::PgcChannel::from_season_type(season.season_type),
                follow_summary_from_season(season),
            )
        };
        self.ctx.pgc_follow.toggle(
            self.ctx.client.clone(),
            self.ctx.toasts.clone(),
            season_id,
            channel,
            Some(summary),
        );
    }

    fn sync_pgc_follow_button(&self) {
        let season_id = self.pgc_season_id.get();
        if season_id == 0 {
            return;
        }
        let channel = self.pgc_channel.get();
        let btn = &self.pgc_follow_btn;
        if !self.ctx.pgc_follow.logged_in() {
            btn.set_label(follow_action_label(channel, false));
            btn.set_sensitive(false);
            btn.set_tooltip_text(Some("请先登录"));
            btn.remove_css_class("suggested-action");
            return;
        }
        match self.ctx.pgc_follow.state_of(season_id) {
            Some(state) if state.known() => {
                let followed = state.followed();
                let busy = state.busy();
                btn.set_label(follow_action_label(channel, followed));
                btn.set_sensitive(!busy);
                btn.set_tooltip_text(None);
                if !followed && !busy {
                    btn.add_css_class("suggested-action");
                } else {
                    btn.remove_css_class("suggested-action");
                }
            }
            _ => {
                btn.set_label(follow_action_label(channel, false));
                btn.set_sensitive(false);
                btn.set_tooltip_text(Some("追番状态未知"));
                btn.remove_css_class("suggested-action");
            }
        }
    }

    /// `intro.copy-link` / `intro.copy-time-link` on the panel root.
    fn install_share_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        for (name, with_time) in [("copy-link", false), ("copy-time-link", true)] {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.copy_link(with_time);
                }
            });
            group.add_action(&action);
        }
        self.widget.insert_action_group("intro", Some(&group));
    }

    /// Copy the share link of the current archive / part or PGC episode
    /// (optionally with the playback second). The link is not logged.
    fn copy_link(&self, with_time: bool) {
        let url = {
            let content = self.ctx.content.borrow();
            let t = if with_time {
                crate::share_link::whole_secs((self.ctx.position)())
            } else {
                0
            };
            match &*content {
                VodContent::Archive(info) => {
                    if info.bvid.is_empty() {
                        return;
                    }
                    let page =
                        crate::share_link::part_number(&info.pages, self.ctx.current_cid.get());
                    crate::share_link::video_link(&info.bvid, page, t)
                }
                VodContent::Pgc { .. } => {
                    let Some(target) = content.pgc_target() else {
                        return;
                    };
                    crate::share_link::pgc_link(target.ep_id(), t)
                }
            }
        };
        self.widget.clipboard().set_text(&url);
        crate::toasts::show_replacing(&self.ctx.toasts, "已复制", &self.copy_toast);
    }

    fn bind_owner(&self, mid: i64) {
        if self.owner_mid.replace(mid) == mid {
            return;
        }
        self.card_gen.set(self.card_gen.get().wrapping_add(1));
        self.owner_followers.set_visible(false);
        self.card_pending.set(mid > 0);
        self.owner_link
            .set_cursor_from_name((mid > 0).then_some("pointer"));
        self.bind_follow(mid);
        if self.widget.is_mapped() {
            self.load_owner_card();
        }
    }

    // A change while hidden waits for the next map. Remapping the same UP
    // keeps both a completed card and any request already in flight.
    fn load_owner_card(&self) {
        if !self.card_pending.replace(false) {
            return;
        }
        let mid = self.owner_mid.get();
        let generation = self.card_gen.get();
        let client = self.ctx.client.clone();
        let weak = self.weak();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.card(mid).await }).await;
            let Some(this) = weak.upgrade() else { return };
            if this.owner_mid.get() != mid || this.card_gen.get() != generation {
                return;
            }
            match result {
                Ok(Ok(card)) => {
                    this.owner_followers
                        .set_label(&format!("粉丝 {}", format_views(card.follower)));
                    this.owner_followers.set_visible(true);
                }
                _ => tracing::debug!("owner card unavailable"),
            }
        });
    }

    /// Rebuild the follow button when the UP changes; hide it without a
    /// valid mid.
    fn bind_follow(&self, mid: i64) {
        if self.follow.borrow().as_ref().map(|(m, _)| *m) == Some(mid) {
            return;
        }
        if let Some((_, old)) = self.follow.borrow_mut().take() {
            self.follow_slot.remove(old.button());
        }
        if mid <= 0 {
            self.follow_slot.set_visible(false);
            return;
        }
        let toasts = self.ctx.toasts.downgrade();
        let toast: crate::follow_button::FollowToast = Rc::new(move |message: &str| {
            if let Some(toasts) = toasts.upgrade() {
                crate::toasts::show(&toasts, message);
            }
        });
        let content = crate::follow_button::follow_content();
        let btn = gtk4::Button::builder()
            .child(&content)
            .valign(gtk4::Align::Center)
            .css_classes(["pill", theme::DETAIL_FOLLOW_BTN])
            .build();
        let button = FollowButton::attach_with_icons(
            btn,
            content,
            self.ctx.client.clone(),
            mid,
            toast,
            None,
        );
        self.follow_slot.append(button.button());
        self.follow_slot.set_visible(true);
        *self.follow.borrow_mut() = Some((mid, button));
    }

    fn render_watch_later(&self) {
        if self.ctx.content.borrow().is_pgc() {
            return;
        }
        let btn = &self.watch_later;
        if !watch_later::logged_in(&self.ctx.client) {
            btn.set_sensitive(false);
            btn.set_tooltip_text(Some(watch_later::LOGIN_TOOLTIP));
            btn.remove_css_class(theme::INTERACT_DONE);
            return;
        }
        let (added, busy) = match self.watch_state.get() {
            WatchLater::Idle => (false, false),
            WatchLater::Added => (true, false),
            WatchLater::Busy { added } => (added, true),
        };
        btn.set_sensitive(!busy);
        btn.set_tooltip_text(Some(if added {
            "移出稍后再看"
        } else {
            "稍后再看"
        }));
        if added {
            btn.add_css_class(theme::INTERACT_DONE);
        } else {
            btn.remove_css_class(theme::INTERACT_DONE);
        }
    }

    fn on_watch_later(self: &Rc<Self>) {
        if self.ctx.content.borrow().is_pgc() {
            return;
        }
        let added = match self.watch_state.get() {
            WatchLater::Idle => false,
            WatchLater::Added => true,
            WatchLater::Busy { .. } => return,
        };
        if !watch_later::logged_in(&self.ctx.client) {
            self.ctx.toast("请先登录");
            return;
        }
        let (bvid, aid) = {
            let content = self.ctx.content.borrow();
            let Some(info) = content.archive() else {
                return;
            };
            (info.bvid.clone(), i64::try_from(info.aid).unwrap_or(0))
        };
        if added && aid <= 0 {
            return;
        }
        self.watch_state.set(WatchLater::Busy { added });
        self.render_watch_later();
        let generation = self.archive_gen.get();
        let weak = Rc::downgrade(self);
        let done = move |ok: bool| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            // An answer for a previous archive only toasts.
            if this.archive_gen.get() != generation {
                return;
            }
            this.watch_state.set(if ok != added {
                WatchLater::Added
            } else {
                WatchLater::Idle
            });
            this.render_watch_later();
        };
        if added {
            watch_later::remove(
                &self.ctx.client,
                &self.ctx.toasts,
                &self.watch_toast,
                aid,
                done,
            );
        } else {
            watch_later::add(
                &self.ctx.client,
                &self.ctx.toasts,
                &self.watch_toast,
                bvid,
                done,
            );
        }
    }

    /// Request tags of `bvid` once (mapped panels only). Empty or failed
    /// answers hide the row without a toast.
    fn load_tags(&self, bvid: &str) {
        if self.ctx.content.borrow().is_pgc() {
            return;
        }
        if !self.mapped.get() || bvid.is_empty() || *self.tags_bvid.borrow() == bvid {
            return;
        }
        *self.tags_bvid.borrow_mut() = bvid.to_owned();
        let generation = self.archive_gen.get();
        let client = self.ctx.client.clone();
        let req = bvid.to_owned();
        let weak = self.weak();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.video_tags(&req).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.archive_gen.get() != generation {
                return;
            }
            match result {
                Ok(Ok(tags)) => this.show_tags(&tags),
                Ok(Err(e)) => tracing::debug!(error = %e, "video tags failed"),
                Err(e) => tracing::debug!(error = %e, "video tags join failed"),
            }
        });
    }

    fn weak(&self) -> Weak<Self> {
        self.me.get().cloned().unwrap_or_default()
    }

    fn clear_tags(&self) {
        self.tags.remove_all();
        self.tags.set_visible(false);
    }

    fn show_tags(&self, tags: &[bili_api::VideoTag]) {
        self.clear_tags();
        for tag in tags {
            let hash = gtk4::Label::builder()
                .label("#")
                .css_classes(["dim-label"])
                .build();
            let name_label = gtk4::Label::new(Some(&tag.name));
            let content = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(2)
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .build();
            content.append(&hash);
            content.append(&name_label);
            let button = gtk4::Button::builder()
                .child(&content)
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::Center)
                .css_classes(["flat", theme::DETAIL_TAG])
                .build();
            let name = tag.name.clone();
            let weak = self.weak();
            button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    (this.ctx.open_search)(name.clone());
                }
            });
            self.tags.append(&button);
        }
        self.tags.set_visible(!tags.is_empty());
    }

    fn bind_content(&self, content: &VodContent) {
        self.ctx.park_panel_focus(&self.widget);
        self.copyright_notice
            .set_visible(show_copyright_notice(content));
        let message = declaration_text(content);
        self.argue_label.set_label(message);
        self.argue_notice.set_visible(!message.is_empty());
        match content {
            VodContent::Archive(info) => {
                self.pgc_season_id.set(0);
                self.pgc_row.set_visible(false);
                self.owner_group.set_visible(true);
                self.has_stats.set(true);
                self._actions.widget().set_visible(true);
                self.watch_later.set_visible(true);
                self.share.set_sensitive(true);
                self.phase.set_visible(false);
                self.bind(info);
            }
            VodContent::Pgc { season, current: _ } => {
                self.archive_gen.set(self.archive_gen.get().wrapping_add(1));
                self.pgc_season_id.set(season.season_id);
                self.pgc_channel
                    .set(bili_api::PgcChannel::from_season_type(season.season_type));
                self.bvid.borrow_mut().clear();
                self.bvid_label.set_visible(false);
                self.tags_bvid.borrow_mut().clear();
                self.clear_tags();
                self.watch_state.set(WatchLater::Idle);
                self.watch_later.set_visible(false);
                if let Some(up) = season.up_info.as_ref() {
                    self.bind_owner(up.mid);
                    self.owner_name.set_label(&up.name);
                    self.avatar.set_text(Some(&up.name));
                    self.avatar
                        .set_custom_image(Option::<&gtk4::gdk::Paintable>::None);
                    if self.mapped.get() {
                        self.load_avatar(&up.name, &up.avatar);
                    } else {
                        *self.request_url.borrow_mut() = None;
                    }
                    self.owner_group.set_visible(true);
                } else {
                    self.bind_owner(0);
                    self.owner_name.set_label("");
                    self.avatar.set_text(None);
                    self.avatar
                        .set_custom_image(Option::<&gtk4::gdk::Paintable>::None);
                    *self.request_url.borrow_mut() = None;
                    self.owner_group.set_visible(false);
                };
                let has_stat = if let Some(stat) = season.stat.as_ref() {
                    self.stat_views.set_label(&format_views(stat.views));
                    self.stat_danmaku.set_label(&format_views(stat.danmakus));
                    self.stat_date_box.set_visible(false);
                    true
                } else {
                    self.stat_views.set_label("");
                    self.stat_danmaku.set_label("");
                    self.stat_date_box.set_visible(false);
                    false
                };
                self.has_stats.set(has_stat);
                let playable = content.pgc_target().is_some();
                self._actions.widget().set_visible(playable);
                if !playable {
                    self.share.popdown();
                }
                self.share.set_sensitive(playable);
                self.update_playback_phase();
                self.phase.set_visible(true);
                self.pgc_row.set_visible(true);
                self.sync_pgc_follow_button();
                self.apply_desc(&season.evaluate);
            }
        }
    }

    fn sync_stats_visibility(&self) {
        let has_stats = self.has_stats.get();
        self.stat_views_box.set_visible(has_stats);
        self.stat_danmaku_box.set_visible(has_stats);
        let show_stats = has_stats
            || self.stat_watching_box.get_visible()
            || self.stat_date_box.get_visible()
            || self.copyright_notice.get_visible()
            || self.argue_notice.get_visible();
        self.stats_col.set_visible(show_stats);
        self.meta_row
            .set_visible(show_stats || self.owner_group.get_visible());
    }

    fn update_playback_phase(&self) {
        self.phase
            .set_label(&pgc_phase_text(&(self.ctx.playback_status)()));
    }

    fn bind(&self, info: &VideoInfo) {
        self.bind_owner(info.owner_mid);
        self.bvid_label.set_label(&info.bvid);
        self.bvid_label.set_visible(!info.bvid.is_empty());
        if *self.bvid.borrow() != info.bvid {
            *self.bvid.borrow_mut() = info.bvid.clone();
            self.archive_gen.set(self.archive_gen.get().wrapping_add(1));
            self.watch_state.set(WatchLater::Idle);
            self.tags_bvid.borrow_mut().clear();
            self.clear_tags();
            self.load_tags(&info.bvid);
        }
        self.render_watch_later();
        self.owner_name.set_label(&info.owner_name);
        self.avatar.set_text(Some(&info.owner_name));
        self.avatar
            .set_custom_image(Option::<&gtk4::gdk::Paintable>::None);
        if self.mapped.get() {
            self.load_avatar(&info.owner_name, &info.owner_face);
        } else {
            *self.request_url.borrow_mut() = None;
        }
        self.stat_views.set_label(&format_views(info.stat.view));
        self.stat_danmaku
            .set_label(&format_views(info.stat.danmaku));
        let date = format_pubdate(info.pubdate);
        if date.is_empty() {
            self.stat_date.set_label("");
            self.stat_date_box.set_visible(false);
        } else {
            self.stat_date.set_label(&date);
            self.stat_date_box.set_visible(true);
        }
        self.apply_desc(&info.desc);
    }

    fn load_avatar(&self, name: &str, face: &str) {
        self.avatar.set_text(Some(name));
        self.avatar
            .set_custom_image(Option::<&gtk4::gdk::Paintable>::None);
        if face.is_empty() {
            *self.request_url.borrow_mut() = None;
            return;
        }
        let url = crate::cover_cache::avatar_url(face);
        *self.request_url.borrow_mut() = Some(url.clone());
        let avatar = self.avatar.downgrade();
        let request_url = Rc::clone(&self.request_url);
        let guard = url.clone();
        self.ctx.cache.request_once(&url, move |texture| {
            if request_url.borrow().as_deref() != Some(guard.as_str()) {
                return;
            }
            let Some(avatar) = avatar.upgrade() else {
                return;
            };
            if let Some(texture) = texture {
                crate::cover_cache::set_avatar_image(&avatar, texture);
            }
        });
    }

    fn apply_desc(&self, raw: &str) {
        let text = raw.trim();
        *self.full_desc.borrow_mut() = text.to_owned();
        self.expanded.set(false);
        self.desc.set_lines(COLLAPSED_LINES);
        self.desc.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        self.expand.set_label("展开");
        if self.desc.label().as_str() != text {
            self.desc.set_label(text);
        }
        self.desc_bin.set_visible(!text.is_empty());
        if text.is_empty() {
            self.expand.set_visible(false);
            return;
        }
        self.desc_layout.imp().dirty.set(true);
        if self.desc.width() > 0 {
            self.sync_desc_overflow();
        } else {
            // Explicit newlines are the only safe lower bound before allocation.
            self.expand
                .set_visible(text.lines().count() > COLLAPSED_LINES as usize);
        }
        self.desc_bin.queue_allocate();
    }

    fn schedule_desc_overflow_check(&self) {
        if self.desc_check_pending.replace(true) {
            return;
        }
        let weak = self.weak();
        glib::idle_add_local_once(move || {
            if let Some(this) = weak.upgrade() {
                this.desc_check_pending.set(false);
                this.sync_desc_overflow();
            }
        });
    }

    fn sync_desc_overflow(&self) {
        let width = self.desc.width();
        if width <= 0 || !self.desc_bin.is_visible() {
            return;
        }
        let full = self.full_desc.borrow();
        let collapsed = collapse_to_lines(&self.desc, &full, width, COLLAPSED_LINES);
        let overflows = collapsed.is_some();
        if !overflows && self.expanded.get() {
            self.expanded.set(false);
            self.desc.set_lines(COLLAPSED_LINES);
            self.desc.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            self.expand.set_label("展开");
        }
        let target = if self.expanded.get() {
            full.as_str()
        } else {
            collapsed.as_deref().unwrap_or(full.as_str())
        };
        if self.desc.label().as_str() != target {
            self.desc.set_label(target);
        }
        self.expand.set_visible(overflows);
    }

    fn toggle_expand(&self) {
        let next = !self.expanded.get();
        self.expanded.set(next);
        let full = self.full_desc.borrow();
        if next {
            self.desc.set_lines(0);
            self.desc.set_ellipsize(gtk4::pango::EllipsizeMode::None);
            if self.desc.label().as_str() != full.as_str() {
                self.desc.set_label(&full);
            }
            self.expand.set_label("收起");
        } else {
            self.desc.set_lines(COLLAPSED_LINES);
            self.desc.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            let width = self.desc.width();
            let collapsed = if width > 0 {
                collapse_to_lines(&self.desc, &full, width, COLLAPSED_LINES)
            } else {
                None
            };
            let target = collapsed.as_deref().unwrap_or(full.as_str());
            if self.desc.label().as_str() != target {
                self.desc.set_label(target);
            }
            self.expand.set_label("展开");
        }
    }
}

impl Panel for IntroPanel {
    fn widget(&self) -> gtk4::Widget {
        self.widget.clone()
    }

    fn on_video_changed(&self, content: &VodContent) {
        self.on_watching_changed(None);
        self.bind_content(content);
        self.sync_stats_visibility();
    }

    fn on_watching_changed(&self, text: Option<&str>) {
        let text = text.map(str::trim).unwrap_or_default();
        if self.stat_watching.label().as_str() == text {
            return;
        }
        self.stat_watching.set_label(text);
        self.stat_watching_box.set_visible(!text.is_empty());
        self.sync_stats_visibility();
    }

    fn on_playback_changed(&self, content: &VodContent) {
        if content.is_pgc() {
            // Same-identity access/quality changes are not content switches:
            // preserve description expansion, selection and keyboard focus.
            self.update_playback_phase();
        }
    }

    fn teardown(&self) {
        self.card_pending.set(false);
        self.card_gen.set(self.card_gen.get().wrapping_add(1));
        // Late tag / watch-later answers drop (toasts still show).
        self.archive_gen.set(self.archive_gen.get().wrapping_add(1));
    }
}

fn declaration_text(content: &VodContent) -> &str {
    let VodContent::Archive(info) = content else {
        return "";
    };
    let message = info.argue_msg.trim();
    if message == NO_REPRINT_TEXT {
        ""
    } else {
        message
    }
}

fn show_copyright_notice(content: &VodContent) -> bool {
    matches!(content, VodContent::Archive(info) if info.copyright == 1 && info.no_reprint)
}

fn pgc_phase_text(playback_status: &str) -> String {
    playback_status.to_owned()
}

type WidthObserver = Box<dyn Fn()>;

mod desc_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct DescLayout {
        pub(super) width: Cell<i32>,
        pub(super) dirty: Cell<bool>,
        pub(super) on_width: RefCell<Option<WidthObserver>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DescLayout {
        const NAME: &'static str = "BilinuxIntroDescLayout";
        type Type = super::DescLayout;
        type ParentType = gtk4::LayoutManager;
    }

    impl ObjectImpl for DescLayout {}

    impl LayoutManagerImpl for DescLayout {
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
    pub struct DescLayout(ObjectSubclass<desc_layout_imp::DescLayout>) @extends gtk4::LayoutManager;
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::{COLLAPSED_LINES, IntroPanel, STAT_ICON_PX, collapse_to_lines, pgc_phase_text};
    use crate::interact::Interactions;
    use crate::link_open::{LinkHooks, LinkRouter};
    use crate::panels::{DetailCtx, Panel};
    use crate::pgc_follow::PgcFollowStore;
    use crate::vod::VodContent;
    use crate::widgets::stat_icon::{StatGlyph, StatIcon};
    use gtk4::prelude::*;
    use libadwaita as adw;

    #[test]
    fn pgc_phase_text_reports_playback_status_without_unwired_follow_placeholder() {
        for status in ["完整播放", "试看"] {
            let text = pgc_phase_text(status);
            assert_eq!(text, status);
            assert!(!text.contains("追番与稍后再看本阶段未接入"));
        }
    }

    fn test_archive(copyright: u8, no_reprint: bool, desc: &str) -> VodContent {
        VodContent::Archive(bili_api::VideoInfo {
            bvid: "BV1GJ411x7h7".into(),
            aid: 1,
            title: "t".into(),
            pic: String::new(),
            desc: desc.into(),
            pubdate: 1_766_660_000,
            owner_mid: 12345,
            owner_name: "测试UP主名称".into(),
            owner_face: String::new(),
            stat: bili_api::VideoStat {
                view: 12345,
                danmaku: 678,
                ..bili_api::VideoStat::default()
            },
            pages: Vec::new(),
            season: None,
            copyright,
            no_reprint,
            argue_msg: String::new(),
        })
    }

    #[test]
    fn declarations_are_trimmed_and_do_not_repeat_copyright() {
        let mut content = test_archive(1, true, "");
        for (raw, expected) in [
            ("  ", ""),
            (" 未经作者授权，禁止转载 ", ""),
            (" 剧情演绎 ", "剧情演绎"),
        ] {
            let VodContent::Archive(info) = &mut content else {
                unreachable!()
            };
            info.argue_msg = raw.into();
            assert_eq!(super::declaration_text(&content), expected);
        }
    }

    #[test]
    fn copyright_notice_only_for_restricted_original_archives() {
        for (copyright, no_reprint, desc, visible) in [
            (1, true, "简介", true),
            (1, false, "简介", false),
            (2, true, "简介", false),
            (0, true, "简介", false),
            (1, true, "", true),
        ] {
            let content = test_archive(copyright, no_reprint, desc);
            assert_eq!(super::show_copyright_notice(&content), visible);
        }
        let season = test_season(42290, 1, true);
        let current = season.episodes[0].clone();
        assert!(!super::show_copyright_notice(&VodContent::Pgc {
            season,
            current
        }));
    }

    fn test_season(season_id: u64, season_type: u64, playable: bool) -> bili_api::PgcSeason {
        let ep_json = if playable {
            serde_json::json!({
                "id": 3001, "ep_id": 3001, "aid": 4001,
                "bvid": "BV1GJ411x7h7", "cid": 5001,
                "title": "1", "long_title": "第一集", "duration": 1440000
            })
        } else {
            serde_json::json!({
                "id": 3003, "ep_id": 3003,
                "title": "3", "long_title": "不可播集"
            })
        };
        let body = serde_json::json!({
            "code": 0,
            "result": {
                "season_id": season_id,
                "media_id": 2000,
                "type": season_type,
                "title": "测试番剧",
                "evaluate": "简介",
                "cover": "",
                "episodes": [ep_json]
            }
        });
        let server =
            crate::vod::playback::tests::LocalMock::new(vec![("/pgc/view/web/season", vec![body])]);
        crate::vod::playback::tests::run(
            server
                .client()
                .pgc_season(bili_api::PgcId::Season(season_id)),
        )
        .expect("season")
    }

    #[test]
    #[ignore = "requires an X11/Wayland display (run under xvfb-run)"]
    fn intro_pgc_follow_widget_checks() {
        adw::init().expect("display");
        crate::theme::install();
        let server = crate::vod::playback::tests::LocalMock::new(vec![(
            "/x/web-interface/card",
            vec![
                serde_json::json!({"code":0,"data":{"card":{"mid":"12345","name":"UP"},"follower":678}}),
                serde_json::json!({"code":0,"data":{"card":{"mid":"222","name":"PGC"},"follower":123}}),
            ],
        )]);
        let client = server.client();
        let toasts = adw::ToastOverlay::new();
        let pgc_follow = PgcFollowStore::new();
        let season = test_season(42290, 1, true);
        let current = season.episodes[0].clone();
        let router_window = gtk4::Window::new();
        let ctx = Rc::new(DetailCtx {
            generation: Cell::new(0),
            content: RefCell::new(VodContent::Pgc { season, current }),
            media_dimensions: Rc::new(|| None),
            playback_status: Rc::new(|| "完整播放".to_owned()),
            park_focus: Rc::new(|| {}),
            current_cid: Cell::new(5001),
            client: client.clone(),
            cache: crate::cover_cache::CoverCache::new(client.clone()),
            toasts: toasts.clone(),
            pref: bili_api::Preference::default(),
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            position: Rc::new(|| None),
            switch: RefCell::new(None),
            seek: RefCell::new(None),
            router: LinkRouter::new(
                client.clone(),
                &router_window,
                LinkHooks {
                    open_space: Rc::new(|_, _| {}),
                    open_search: Rc::new(|_| {}),
                    open_dynamic: Rc::new(|_| {}),
                    open_article: Rc::new(|_| {}),
                    open_prepared: Rc::new(|_| Ok(())),
                    open_live: Rc::new(|_| Ok(())),
                    toast: Rc::new(|_| {}),
                },
            ),
            interactions: Interactions::new(client, toasts),
            queue: RefCell::new(None),
            jump_queue: RefCell::new(None),
            own_mid: 0,
            on_subscription_changed: Rc::new(|_, _| {}),
            pgc_follow: Rc::clone(&pgc_follow),
            open_tab_bg: None,
        });
        let panel = IntroPanel::new(Rc::clone(&ctx));

        // PGC can show the shared audience even without owner or season stats.
        assert!(!panel.meta_row.is_visible());
        assert!(!panel.stat_watching_box.is_visible());
        panel.on_watching_changed(Some("1.2万+ 人在看"));
        assert!(panel.meta_row.is_visible());
        assert!(panel.stats_col.is_visible());
        assert!(!panel.stat_views_box.is_visible());
        assert!(!panel.stat_danmaku_box.is_visible());
        assert!(!panel.stat_date_box.is_visible());
        assert!(panel.stat_watching_box.is_visible());
        assert_eq!(panel.stat_watching.label(), "1.2万+ 人在看");
        let icon = panel
            .stat_watching_box
            .first_child()
            .unwrap()
            .downcast::<gtk4::Image>()
            .unwrap();
        assert_eq!(icon.pixel_size(), STAT_ICON_PX);
        assert_eq!(icon.icon_name().as_deref(), Some(crate::icons::GROUP));
        panel.on_watching_changed(None);
        assert!(!panel.meta_row.is_visible());
        assert!(!panel.stats_col.is_visible());

        // Before allocation, only explicit newlines prove overflow.
        let description = "用于验证简介按实际宽度换行".repeat(6);
        assert!(description.chars().count() > 75);
        panel.apply_desc("一\n二\n三\n四");
        assert!(panel.expand.is_visible());
        panel.apply_desc(&description);
        assert!(!panel.expand.is_visible());
        panel.apply_desc("  ");
        assert!(!panel.desc_bin.is_visible());
        assert!(!panel.expand.is_visible());

        // Logged out -> visible, disabled, label 追番.
        assert!(panel.pgc_row.is_visible());
        assert!(panel.pgc_follow_btn.is_visible());
        assert!(!panel.pgc_follow_btn.is_sensitive());
        assert_eq!(panel.pgc_follow_btn.label().as_deref(), Some("追番"));

        // Logged in & not followed -> suggested-action, enabled.
        pgc_follow.reset_identity(true, 1001);
        let mut unfollowed = test_season(42290, 1, true);
        unfollowed.evaluate = format!("  {description}  ");
        let cur = unfollowed.episodes[0].clone();
        let content = VodContent::Pgc {
            season: unfollowed,
            current: cur,
        };
        *ctx.content.borrow_mut() = content.clone();
        pgc_follow.seed_status(42290, Some(false));
        panel.on_video_changed(&content);
        assert_eq!(panel.desc.label(), description);
        assert!(!panel.expand.is_visible(), "PGC waits for its first width");
        assert!(panel.pgc_follow_btn.is_sensitive());
        assert!(panel.pgc_follow_btn.has_css_class("suggested-action"));
        assert_eq!(panel.pgc_follow_btn.label().as_deref(), Some("追番"));

        // Followed -> 已追番 without suggested-action or destructive-action.
        pgc_follow.seed_status(42290, Some(true));
        assert_eq!(panel.pgc_follow_btn.label().as_deref(), Some("已追番"));
        assert!(!panel.pgc_follow_btn.has_css_class("suggested-action"));
        assert!(!panel.pgc_follow_btn.has_css_class("destructive-action"));

        // Unplayable cinema season still keeps follow button while _actions hides.
        let cinema = test_season(41863, 3, false);
        let cur_c = cinema.episodes[0].clone();
        let c_content = VodContent::Pgc {
            season: cinema,
            current: cur_c,
        };
        *ctx.content.borrow_mut() = c_content.clone();
        pgc_follow.seed_status(41863, Some(false));
        panel.on_video_changed(&c_content);
        assert!(!panel._actions.widget().is_visible());
        assert!(panel.pgc_row.is_visible());
        assert!(panel.pgc_follow_btn.is_sensitive());
        assert_eq!(panel.pgc_follow_btn.label().as_deref(), Some("追剧"));

        // Archive hides pgc_row.
        let archive = test_archive(1, false, &description);
        assert!(!panel.copyright_notice.is_visible(), "PGC");
        panel.on_video_changed(&test_archive(1, true, ""));
        assert!(panel.copyright_notice.is_visible());
        assert!(!panel.desc_bin.is_visible());
        panel.on_video_changed(&c_content);
        assert!(!panel.copyright_notice.is_visible(), "switch back to PGC");
        *ctx.content.borrow_mut() = archive.clone();
        panel.on_video_changed(&archive);
        assert!(!panel.pgc_row.is_visible());
        assert!(panel.meta_row.is_visible());
        assert!(panel.owner_group.is_visible());
        assert!(panel.follow_slot.is_visible());
        assert!(panel.stats_col.is_visible());
        assert!(panel.bvid_label.is_visible());
        assert_eq!(panel.bvid_label.label(), "BV1GJ411x7h7");
        assert!(!panel.bvid_label.is_selectable());
        assert!(panel.bvid_label.has_css_class(crate::theme::DETAIL_STATS));
        assert!(panel.bvid_label.has_css_class("dim-label"));
        assert!(!panel.owner_followers.is_visible());
        assert!(server.requests().is_empty());

        let watching_changes = Rc::new(Cell::new(0));
        let changes = watching_changes.clone();
        panel
            .stat_watching
            .connect_label_notify(move |_| changes.set(changes.get() + 1));
        panel.on_watching_changed(Some("128 人在看"));
        panel.on_watching_changed(Some("128 人在看"));
        assert_eq!(
            watching_changes.get(),
            1,
            "unchanged audience must not write widgets"
        );
        assert!(panel.stat_watching_box.is_visible());
        panel.on_watching_changed(Some("1000+ 人在看"));
        assert_eq!(panel.stat_watching.label(), "1000+ 人在看");
        panel.on_watching_changed(Some("  "));
        assert!(!panel.stat_watching_box.is_visible());
        assert!(panel.stats_col.is_visible());
        assert!(panel.meta_row.is_visible());
        panel.on_watching_changed(Some("54 人在看"));
        panel.on_video_changed(&archive);
        assert!(
            !panel.stat_watching_box.is_visible(),
            "switches clear the audience"
        );

        // No redundant "简介" header label and no `.bilinux-detail-title` label.
        fn walk(w: &gtk4::Widget, found_intro_hdr: &mut bool, found_title_cls: &mut bool) {
            if let Some(label) = w.downcast_ref::<gtk4::Label>()
                && label.label() == "简介"
            {
                *found_intro_hdr = true;
            }
            if w.has_css_class("bilinux-detail-title") {
                *found_title_cls = true;
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                walk(&child, found_intro_hdr, found_title_cls);
                c = child.next_sibling();
            }
        }
        let (mut found_intro_hdr, mut found_title_cls) = (false, false);
        walk(&panel.widget, &mut found_intro_hdr, &mut found_title_cls);
        assert!(!found_intro_hdr, "intro panel must not render 简介 header");
        assert!(
            !found_title_cls,
            "intro panel must not render duplicate detail title"
        );

        // Present to verify WrapBox tags compactness and wide/narrow meta_row alignment.
        let test_tags = vec![
            bili_api::VideoTag {
                id: 1,
                name: "AI".into(),
                kind: String::new(),
            },
            bili_api::VideoTag {
                id: 2,
                name: "这是一个比较长的测试标签".into(),
                kind: String::new(),
            },
        ];
        // Keep the first-map loader from replacing fixtures with live tags.
        *panel.tags_bvid.borrow_mut() = panel.bvid.borrow().clone();
        panel.show_tags(&test_tags);
        let win = gtk4::Window::builder()
            .default_width(600)
            .default_height(400)
            .child(&panel.widget)
            .build();
        win.present();
        let pump = |ms: u64| {
            let ctx = gtk4::glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < deadline {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        pump(160);
        assert!(panel.owner_followers.is_visible());
        assert_eq!(panel.owner_followers.label(), "粉丝 678");
        panel.on_video_changed(&archive);
        assert!(panel.owner_followers.is_visible());
        assert!(!panel.card_pending.get());
        pump(50);
        assert_eq!(panel.desc.width(), panel.desc_bin.width());
        assert!(
            collapse_to_lines(
                &panel.desc,
                &panel.full_desc.borrow(),
                panel.desc.width(),
                COLLAPSED_LINES
            )
            .is_none()
        );
        assert!(
            !panel.expand.is_visible(),
            "wide description fits three lines"
        );

        fn find_icon(widget: &gtk4::Widget, glyph: StatGlyph) -> Option<StatIcon> {
            if let Some(icon) = widget.downcast_ref::<StatIcon>()
                && icon.glyph() == glyph
            {
                return Some(icon.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(icon) = find_icon(&current, glyph) {
                    return Some(icon);
                }
                child = current.next_sibling();
            }
            None
        }
        let bv_font = panel.bvid_label.pango_context().font_description().unwrap();
        assert_eq!(bv_font.size(), 14 * gtk4::pango::SCALE);
        assert_eq!(
            bv_font,
            panel.stat_views.pango_context().font_description().unwrap()
        );
        let assert_toolbar = |wrapped: bool| {
            let play = find_icon(panel.stats_col.upcast_ref(), StatGlyph::Play).expect("play icon");
            let like = find_icon(panel._actions.widget().upcast_ref(), StatGlyph::Like)
                .expect("like icon");
            let play_bounds = play.compute_bounds(&panel.widget).expect("play bounds");
            let like_bounds = like.compute_bounds(&panel.widget).expect("like bounds");
            assert!(
                (play_bounds.x() - like_bounds.x()).abs() <= 1.0,
                "like must align with play: {like_bounds:?} vs {play_bounds:?}"
            );
            let bar = panel._actions.widget();
            let end = panel._actions.end().compute_bounds(bar).unwrap();
            assert!((end.x() + end.width() - bar.width() as f32).abs() <= 1.0);
            assert!(
                bar.compute_bounds(&panel.widget).unwrap().x() + bar.width() as f32
                    <= panel.widget.width() as f32
            );
            assert_eq!(
                end.y() >= 48.0,
                wrapped,
                "unexpected toolbar layout: {end:?}"
            );
            let watch = panel.watch_later.compute_bounds(bar).unwrap();
            let share = panel.share.compute_bounds(bar).unwrap();
            for button in [watch, share] {
                assert!(
                    button.width() >= 48.0 && button.height() >= 48.0,
                    "{button:?}"
                );
                assert!(button.x() >= end.x() && button.x() + button.width() <= bar.width() as f32);
            }
            assert!(watch.x() + watch.width() <= share.x());
        };
        assert_toolbar(false);

        let tag1 = panel.tags.first_child().expect("first tag");
        let tag2 = tag1.next_sibling().expect("second tag");
        assert!(
            tag2.width() > tag1.width() + 40,
            "tag widths must fit their labels ({} vs {})",
            tag1.width(),
            tag2.width()
        );
        let meta_w = panel.meta_row.width() as f32;
        let stats_b = panel
            .stats_col
            .compute_bounds(&panel.meta_row)
            .expect("stats bounds");
        let owner_b = panel
            .owner_group
            .compute_bounds(&panel.meta_row)
            .expect("owner bounds");
        assert!(
            (owner_b.x() + owner_b.width() - meta_w).abs() <= 1.0,
            "owner_group must align flush right on wide panel: {owner_b:?} in {meta_w}"
        );
        let stats_cy = stats_b.y() + stats_b.height() * 0.5;
        let owner_cy = owner_b.y() + owner_b.height() * 0.5;
        assert!(
            (stats_cy - owner_cy).abs() <= 2.0,
            "stats ({stats_b:?}) and owner ({owner_b:?}) must be vertically centered on the same row"
        );

        win.set_default_size(360, 400);
        pump(150);
        let stats_n = panel
            .stats_col
            .compute_bounds(&panel.meta_row)
            .expect("stats narrow");
        let owner_n = panel
            .owner_group
            .compute_bounds(&panel.meta_row)
            .expect("owner narrow");
        assert!(
            owner_n.y() >= stats_n.y() + stats_n.height(),
            "owner_group must wrap cleanly on narrow panel: {stats_n:?} vs {owner_n:?}"
        );
        assert!(
            collapse_to_lines(
                &panel.desc,
                &panel.full_desc.borrow(),
                panel.desc.width(),
                COLLAPSED_LINES
            )
            .is_some()
        );
        assert!(panel.expand.is_visible(), "narrow description overflows");
        assert!(panel.desc.label().ends_with('…'));
        assert!(!panel.desc.label().ends_with("……"));
        assert!(panel.desc.layout().line_count() <= COLLAPSED_LINES);
        assert!(!panel.desc.layout().is_ellipsized());
        assert!(panel.widget.width() <= 360);
        assert_toolbar(false);

        // Long counts must not force a wider window or clip the trailing actions.
        let VodContent::Archive(mut popular) = archive.clone() else {
            unreachable!()
        };
        popular.stat.like = 123_456;
        popular.stat.coin = 8_888;
        popular.stat.favorite = 98_765;
        ctx.interactions.reset(&popular);
        pump(120);
        assert!(panel.widget.width() <= 360);
        assert_toolbar(true);
        panel.expand.emit_clicked();
        assert!(panel.expanded.get());
        assert_eq!(panel.desc.label(), description);
        assert_eq!(panel.desc.ellipsize(), gtk4::pango::EllipsizeMode::None);
        win.set_default_size(600, 400);
        pump(160);
        assert_toolbar(false);
        assert!(
            !panel.expanded.get(),
            "widening must collapse a fitting description"
        );
        assert!(!panel.expand.is_visible());
        assert_eq!(panel.desc.label(), description);
        assert_eq!(panel.desc.lines(), COLLAPSED_LINES);
        assert_eq!(panel.expand.label().as_deref(), Some("展开"));

        // Multi-paragraph newline-separated descriptions must genuinely collapse
        // to three total lines instead of displaying all lines alongside 展开.
        let multiline = "00:00 开场\n01:20 正片\n05:40 总结\n09:00 彩蛋";
        panel.apply_desc(multiline);
        pump(120);
        assert!(panel.expand.is_visible());
        assert_eq!(panel.desc.layout().line_count(), COLLAPSED_LINES);
        assert!(panel.desc.label().ends_with('…'));
        assert!(!panel.desc.label().contains("彩蛋"));
        panel.expand.emit_clicked();
        pump(80);
        assert_eq!(panel.desc.label(), multiline);
        assert_eq!(panel.desc.layout().line_count(), 4);
        panel.expand.emit_clicked();
        pump(80);
        assert_eq!(panel.desc.layout().line_count(), COLLAPSED_LINES);
        assert!(!panel.desc.label().contains("彩蛋"));

        // Content changes at a settled width must also remeasure; <75 chars
        // can exceed three lines (wide CJK glyphs in a narrow allocation).
        win.set_default_size(360, 400);
        pump(160);
        let short = "宽".repeat(74);
        panel.apply_desc(&short);
        pump(120);
        assert!(
            collapse_to_lines(
                &panel.desc,
                &panel.full_desc.borrow(),
                panel.desc.width(),
                COLLAPSED_LINES
            )
            .is_some()
        );
        assert!(panel.expand.is_visible());
        assert!(panel.desc.label().ends_with('…'));
        assert!(panel.desc.layout().line_count() <= COLLAPSED_LINES);
        panel.apply_desc("简短简介");
        pump(120);
        assert!(!panel.expand.is_visible());
        panel.apply_desc(" ");
        pump(120);
        assert!(
            !panel.desc_bin.is_visible(),
            "empty description hides its top margin"
        );

        let mut declared = test_archive(1, true, "");
        let VodContent::Archive(info) = &mut declared else {
            unreachable!()
        };
        info.argue_msg =
            "本视频包含人工智能生成的虚构剧情和专业人员演示的危险动作，请勿模仿".into();
        panel.on_video_changed(&declared);
        let stats = panel.stats_col.first_child().unwrap();
        assert!(stats.has_css_class(crate::theme::DETAIL_STATS));
        assert!(stats.has_css_class("dim-label"));
        assert_eq!(panel.desc_bin.margin_top(), 16);
        assert!(!panel.desc_bin.is_visible());
        for (item, name) in [
            (&panel.copyright_notice, crate::icons::BLOCK),
            (&panel.argue_notice, crate::icons::WARNING),
        ] {
            assert_eq!(item.parent().as_ref(), Some(&stats));
            assert!(item.is_visible());
            let icon = item.first_child().and_downcast::<gtk4::Image>().unwrap();
            assert_eq!(icon.icon_name().as_deref(), Some(name));
            assert!(icon.has_css_class(crate::theme::DETAIL_NOTICE_ICON));
            assert_eq!(icon.pixel_size(), STAT_ICON_PX);
            assert_eq!(icon.valign(), gtk4::Align::Center);
        }
        use crate::appearance::{ColorScheme, PaletteMode, UiStyle};
        for (style, palette) in [
            (UiStyle::System, PaletteMode::System),
            (UiStyle::Bilinux, PaletteMode::System),
            (UiStyle::Bilinux, PaletteMode::Design),
        ] {
            crate::theme::apply_appearance(style, palette);
            for scheme in [ColorScheme::Dark, ColorScheme::Light] {
                crate::theme::apply_color_scheme(scheme);
                pump(220);
                for item in [&panel.copyright_notice, &panel.argue_notice] {
                    let color = item.first_child().unwrap().color();
                    assert!(
                        color.red() > color.green() && color.red() > color.blue(),
                        "expected red icon in {style:?}/{palette:?}/{scheme:?}: {color:?}"
                    );
                }
            }
        }
        for w in [360, 1100] {
            win.set_default_size(w, 500);
            pump(160);
            assert!(panel.widget.width() <= w);
            let bounds = panel.argue_notice.compute_bounds(&panel.meta_row).unwrap();
            assert!(
                bounds.x() >= 0.0 && bounds.x() + bounds.width() <= panel.meta_row.width() as f32
            );
            assert!(bounds.y() + bounds.height() <= panel.meta_row.height() as f32);
            assert_eq!(panel.argue_label.layout().line_count() > 1, w == 360);
            assert!(!panel.argue_label.layout().is_ellipsized());
            assert_eq!(
                panel.argue_label.pango_context().font_description(),
                panel.stat_views.pango_context().font_description()
            );
        }
        let assert_idle = || {
            // Allow finite theme, scrollbar and window-resize transitions to settle.
            pump(1200);
            let paints = Rc::new(Cell::new(0u32));
            let count = Rc::clone(&paints);
            let clock = win.surface().expect("surface").frame_clock();
            let id = clock.connect_paint(move |_| count.set(count.get() + 1));
            pump(750);
            clock.disconnect(id);
            assert_eq!(paints.get(), 0, "settled intro must emit zero paints");
        };
        assert_idle();
        panel.has_stats.set(false);
        panel.owner_group.set_visible(false);
        panel.stat_date_box.set_visible(false);
        panel.copyright_notice.set_visible(false);
        panel.sync_stats_visibility();
        assert!(panel.stats_col.is_visible() && panel.meta_row.is_visible());
        let VodContent::Archive(info) = &mut declared else {
            unreachable!()
        };
        info.argue_msg = super::NO_REPRINT_TEXT.into();
        panel.on_video_changed(&declared);
        assert!(panel.copyright_notice.is_visible() && !panel.argue_notice.is_visible());
        win.set_default_size(360, 400);
        let mut published = content.clone();
        let VodContent::Pgc { season, .. } = &mut published else {
            unreachable!()
        };
        season.up_info = Some(bili_api::PgcUpInfo {
            mid: 222,
            name: "PGC".into(),
            avatar: String::new(),
        });
        panel.on_video_changed(&published);
        assert!(!panel.copyright_notice.is_visible() && !panel.argue_notice.is_visible());
        assert!(!panel.bvid_label.is_visible());
        assert!(!panel.owner_followers.is_visible());
        pump(160);
        assert!(panel.owner_followers.is_visible());
        assert_eq!(panel.owner_followers.label(), "粉丝 123");

        // Repeat real allocation checks through the PGC binding path.
        panel.on_video_changed(&content);
        assert!(!panel.bvid_label.is_visible());
        assert!(!panel.owner_followers.is_visible());
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|r| r.contains("/x/web-interface/card"))
                .count(),
            2
        );
        pump(160);
        assert!(panel.expand.is_visible());
        panel.expand.emit_clicked();
        win.set_default_size(600, 400);
        pump(160);
        assert!(!panel.expand.is_visible());
        assert!(!panel.expanded.get());
        assert!(!panel.desc_check_pending.get());
        assert_idle();
        win.destroy();
    }
}
