//! Unified live room + streamer info panel (`PanelId::LiveInfo`): room title,
//! status badge + manual retry, wrap-intact info segments (room id, concurrent
//! viewers, popularity, cumulative viewers, live duration), and streamer row (avatar, name, followers, follow
//! button).
//!
//! Switches between wide two-column (≥ 900 px) and narrow three-tier (< 900 px)
//! layout via `adw::BreakpointBin` without rebuilding widgets. Room refresh
//! (30 s) and playback state updates stay on `LivePage`; unchanged text never
//! invokes label setters. The streamer's `Client::card` and `FollowButton`
//! relation requests are deferred to the first `map`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{Client, LiveRoom, SpaceCard};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::feed_model::format_views;
use crate::follow_button::{FollowButton, FollowToast};
use crate::live::{self, LiveState};
use crate::panels::on_first_map;
use crate::runtime;
use crate::theme;

const AVATAR_SIZE: i32 = 48;
/// Switch from two-column horizontal to three-tier vertical below 900 px.
const NARROW_BREAKPOINT: &str = "max-width: 899sp";

pub type OpenSpace = Rc<dyn Fn(i64, String)>;

pub struct StreamerOpen {
    pub client: Client,
    pub cache: Rc<CoverCache>,
    pub uid: u64,
    /// Name from the room lookup, shown until the card arrives.
    pub uname: Option<String>,
    pub toast: FollowToast,
    pub open_space: Option<OpenSpace>,
}

pub struct LiveInfoPanel {
    widget: gtk4::ScrolledWindow,
    #[cfg_attr(not(test), allow(dead_code))]
    layout_box: gtk4::Box,
    title: gtk4::Label,
    badge: gtk4::Box,
    badge_icon: gtk4::Image,
    badge_icon_name: Cell<&'static str>,
    badge_label: gtk4::Label,
    retry: gtk4::Button,
    room_id_label: gtk4::Label,
    popularity_label: gtk4::Label,
    concurrent_label: gtk4::Label,
    watched_label: gtk4::Label,
    elapsed_label: gtk4::Label,
    avatar: adw::Avatar,
    streamer_name: gtk4::Label,
    followers: gtk4::Label,
    follow_slot: gtk4::Box,
    client: Client,
    cache: Rc<CoverCache>,
    uid: u64,
    toast: FollowToast,
    follow: RefCell<Option<Rc<FollowButton>>>,
    torn_down: Cell<bool>,
}

impl LiveInfoPanel {
    pub fn new(room: &LiveRoom, now_unix: i64, streamer: StreamerOpen) -> Rc<Self> {
        theme::install();
        let StreamerOpen {
            client,
            cache,
            uid,
            uname,
            toast,
            open_space,
        } = streamer;
        let uname = uname.filter(|s| !s.is_empty());

        let title = gtk4::Label::builder()
            .label(&room.title)
            .tooltip_text(&room.title)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes([theme::LIVE_TITLE])
            .build();

        let initial_icon = state_icon_name(LiveState::Loading);
        let badge_icon = gtk4::Image::builder()
            .icon_name(initial_icon)
            .pixel_size(12)
            .valign(gtk4::Align::Center)
            .build();
        let badge_label = gtk4::Label::builder()
            .xalign(0.0)
            .valign(gtk4::Align::Center)
            .build();
        let badge = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .valign(gtk4::Align::Center)
            .css_classes([theme::LIVE_BADGE])
            .build();
        badge.append(&badge_icon);
        badge.append(&badge_label);

        let retry = gtk4::Button::builder()
            .label("重试")
            .valign(gtk4::Align::Center)
            .css_classes(["pill", theme::LIVE_RETRY])
            .build();

        let room_id_label = meta_label();
        let popularity_label = meta_label();
        let concurrent_label = meta_label();
        let elapsed_label = meta_label();
        let watched_label = meta_label();

        let meta_wrap = crate::widgets::wrap_box::WrapBox::new(4, 8);
        for child in [badge.upcast_ref::<gtk4::Widget>(), retry.upcast_ref()] {
            child.set_halign(gtk4::Align::Start);
            child.set_valign(gtk4::Align::Center);
            meta_wrap.append(child);
        }
        for label in [
            &room_id_label,
            &concurrent_label,
            &popularity_label,
            &watched_label,
            &elapsed_label,
        ] {
            let separator = gtk4::Label::builder()
                .label("|")
                .css_classes(["dim-label"])
                .build();
            separator.set_opacity(0.45);
            let item = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            item.append(&separator);
            item.append(label);
            meta_wrap.append(&item);
        }
        retry.set_visible(false);

        let left_col = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .build();
        left_col.append(&title);
        left_col.append(&meta_wrap);

        let avatar = adw::Avatar::new(AVATAR_SIZE, uname.as_deref(), true);
        let avatar_ring = gtk4::Box::builder()
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes([theme::AVATAR_RING])
            .build();
        avatar_ring.append(&avatar);

        let streamer_name = gtk4::Label::builder()
            .label(uname.as_deref().unwrap_or("主播"))
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(20)
            .css_classes([theme::LIVE_STREAMER_NAME])
            .build();
        let followers = gtk4::Label::builder()
            .xalign(0.0)
            .visible(false)
            .css_classes(["dim-label", theme::LIVE_META])
            .build();
        let streamer_text = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .build();
        streamer_text.append(&streamer_name);
        streamer_text.append(&followers);

        let streamer_link = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(12)
            .valign(gtk4::Align::Center)
            .css_classes([theme::LIVE_STREAMER_LINK])
            .build();
        streamer_link.append(&avatar_ring);
        streamer_link.append(&streamer_text);

        let follow_slot = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .margin_start(16)
            .valign(gtk4::Align::Center)
            .build();

        let streamer_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(0)
            .valign(gtk4::Align::Center)
            .hexpand(false)
            .build();
        streamer_row.append(&streamer_link);
        streamer_row.append(&follow_slot);

        let layout_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(24)
            .valign(gtk4::Align::Start)
            .css_classes([theme::LIVE_INFO])
            .build();
        layout_box.append(&left_col);
        layout_box.append(&streamer_row);

        let bin = adw::BreakpointBin::builder()
            .width_request(120)
            .height_request(1)
            .child(&layout_box)
            .build();
        let condition = adw::BreakpointCondition::parse(NARROW_BREAKPOINT)
            .expect("static live info breakpoint condition parses");
        let breakpoint = adw::Breakpoint::new(condition);
        breakpoint.add_setter(
            &layout_box,
            "orientation",
            Some(&gtk4::Orientation::Vertical.to_value()),
        );
        breakpoint.add_setter(&layout_box, "spacing", Some(&12i32.to_value()));
        breakpoint.add_setter(&left_col, "spacing", Some(&12i32.to_value()));
        breakpoint.add_setter(&streamer_row, "hexpand", Some(&true.to_value()));
        breakpoint.add_setter(&streamer_link, "hexpand", Some(&true.to_value()));
        bin.add_breakpoint(breakpoint);

        // Scrolled: a long title or narrow height never raises the panel's
        // minimum size (the split keeps its position; the video cell does not
        // move).
        let widget = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .css_classes([theme::PANEL_SURFACE])
            .child(&bin)
            .build();
        crate::widgets::smooth_scroll::install(&widget);

        let panel = Rc::new(Self {
            widget,
            layout_box,
            title,
            badge,
            badge_icon,
            badge_icon_name: Cell::new(initial_icon),
            badge_label,
            retry,
            room_id_label,
            popularity_label,
            concurrent_label,
            watched_label,
            elapsed_label,
            avatar,
            streamer_name,
            followers,
            follow_slot,
            client,
            cache,
            uid,
            toast,
            follow: RefCell::new(None),
            torn_down: Cell::new(false),
        });
        panel.apply_info_parts(room, now_unix);
        panel.set_audience(bili_live::LiveAudience::default());

        if let Some(open) = open_space.filter(|_| uid != 0) {
            streamer_link.add_css_class(theme::LIVE_STREAMER_CLICKABLE);
            streamer_link.set_cursor_from_name(Some("pointer"));
            streamer_link.set_tooltip_text(Some("主播空间"));
            let click = gtk4::GestureClick::new();
            click.connect_pressed(|gesture, _, _, _| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
            });
            let weak = Rc::downgrade(&panel);
            click.connect_released(move |_, _, _, _| {
                if let Some(panel) = weak.upgrade() {
                    open(panel.uid as i64, panel.streamer_name.label().to_string());
                }
            });
            streamer_link.add_controller(click);
        }

        {
            let weak = Rc::downgrade(&panel);
            on_first_map(&panel.widget, move || {
                if let Some(panel) = weak.upgrade() {
                    panel.load();
                }
            });
        }

        panel
    }

    pub fn widget(&self) -> gtk4::Widget {
        self.widget.clone().upcast()
    }

    /// The retry button's action (set once by `LivePage`).
    pub fn connect_retry(&self, f: impl Fn() + 'static) {
        self.retry.connect_clicked(move |_| f());
    }

    /// Room refresh result. Unchanged text → no setter (no relayout / redraw).
    pub fn apply_room(&self, room: &LiveRoom, now_unix: i64) {
        if self.title.label() != room.title {
            self.title.set_label(&room.title);
            self.title.set_tooltip_text(Some(&room.title));
        }
        self.apply_info_parts(room, now_unix);
    }

    fn apply_info_parts(&self, room: &LiveRoom, now_unix: i64) {
        let parts = live::header_info_parts(room, now_unix, bili_live::LiveAudience::default());
        set_if_changed(&self.room_id_label, &parts.room_id);
        set_optional_item(&self.popularity_label, parts.popularity.as_deref());
        set_optional_item(&self.elapsed_label, parts.elapsed.as_deref());
    }

    /// Websocket count delivery; unchanged text never triggers layout.
    pub fn set_audience(&self, audience: bili_live::LiveAudience) {
        if !self.torn_down.get() {
            let concurrent = audience.online.map(live::online_text);
            let watched = audience.watched.map(live::watched_text);
            set_optional_item(&self.concurrent_label, concurrent.as_deref());
            set_optional_item(&self.watched_label, watched.as_deref());
        }
    }

    pub fn set_state(&self, state: LiveState, opened_offline: bool) {
        let text = live::header_state_text(state, opened_offline);
        set_if_changed(&self.badge_label, &text);
        let icon = state_icon_name(state);
        if self.badge_icon_name.get() != icon {
            self.badge_icon_name.set(icon);
            self.badge_icon.set_icon_name(Some(icon));
        }
        let is_live = state == LiveState::Playing;
        if self.badge.has_css_class(theme::LIVE_BADGE_LIVE) != is_live {
            if is_live {
                self.badge.add_css_class(theme::LIVE_BADGE_LIVE);
            } else {
                self.badge.remove_css_class(theme::LIVE_BADGE_LIVE);
            }
        }
        let failed = state == LiveState::Failed;
        if self.retry.is_visible() != failed {
            self.retry.set_visible(failed);
        }
    }

    fn load(self: &Rc<Self>) {
        if self.torn_down.get() || self.uid == 0 {
            return;
        }
        let Ok(mid) = i64::try_from(self.uid) else {
            return;
        };
        let content = crate::follow_button::follow_content();
        let btn = gtk4::Button::builder()
            .child(&content)
            .valign(gtk4::Align::Center)
            .css_classes(["pill", theme::DETAIL_FOLLOW_BTN])
            .build();
        let follow = FollowButton::attach_with_icons(
            btn,
            content,
            self.client.clone(),
            mid,
            Rc::clone(&self.toast),
            None,
        );
        self.follow_slot.append(follow.button());
        *self.follow.borrow_mut() = Some(follow);

        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.card(mid).await }).await;
            let Some(panel) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(card)) => panel.apply_card(&card),
                Ok(Err(e)) => tracing::debug!(error = %e, "streamer card failed"),
                Err(e) => tracing::debug!(error = %e, "streamer card join failed"),
            }
        });
    }

    fn apply_card(self: &Rc<Self>, card: &SpaceCard) {
        if self.torn_down.get() {
            return;
        }
        if !card.name.is_empty() {
            set_if_changed(&self.streamer_name, &card.name);
            self.avatar.set_text(Some(&card.name));
        }
        set_if_changed(
            &self.followers,
            &format!("粉丝 {}", format_views(card.follower)),
        );
        if !self.followers.is_visible() {
            self.followers.set_visible(true);
        }
        if card.face.is_empty() {
            return;
        }
        let url = crate::cover_cache::avatar_url(&card.face);
        let weak = Rc::downgrade(self);
        self.cache.request_once(&url, move |texture| {
            if let Some(panel) = weak.upgrade()
                && !panel.torn_down.get()
                && let Some(texture) = texture
            {
                crate::cover_cache::set_avatar_image(&panel.avatar, texture);
            }
        });
    }

    /// Late card / avatar / relation results are dropped afterwards.
    pub fn teardown(&self) {
        self.torn_down.set(true);
        self.follow.borrow_mut().take();
    }
}

fn meta_label() -> gtk4::Label {
    gtk4::Label::builder()
        .xalign(0.0)
        .valign(gtk4::Align::Center)
        .css_classes(["dim-label", theme::LIVE_META])
        .build()
}

fn state_icon_name(state: LiveState) -> &'static str {
    match state {
        LiveState::Playing => crate::icons::LIVE_DOT,
        LiveState::Offline(_) => crate::icons::STOP,
        LiveState::Failed => crate::icons::WARNING,
        LiveState::WaitingNetwork => crate::icons::WIFI_OFF,
        LiveState::Loading
        | LiveState::Buffering
        | LiveState::Switching(_)
        | LiveState::Reconnecting(_) => crate::icons::REFRESH,
    }
}

fn set_if_changed(label: &gtk4::Label, text: &str) {
    if label.label() != text {
        label.set_label(text);
    }
}

fn set_optional_item(label: &gtk4::Label, text: Option<&str>) {
    if let Some(text) = text {
        set_if_changed(label, text);
    }
    if let Some(item) = label.parent()
        && item.is_visible() != text.is_some()
    {
        item.set_visible(text.is_some());
    }
    if label.is_visible() != text.is_some() {
        label.set_visible(text.is_some());
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use bili_api::{ClientConfig, LiveStatus};

    use super::*;

    fn pump(d: Duration) {
        let ctx = glib::MainContext::default();
        let end = Instant::now() + d;
        while Instant::now() < end {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn sample_room() -> LiveRoom {
        LiveRoom {
            room_id: 23929781,
            title: "示例直播间标题：测试 900px 断点与静止零出帧".into(),
            cover: String::new(),
            uname: Some("示例主播".into()),
            uid: 0,
            online: Some(128_600),
            status: LiveStatus::Live,
            live_time: Some("2026-11-10 17:43:18".into()),
        }
    }

    // Xvfb: env -u WAYLAND_DISPLAY GDK_BACKEND=x11 xvfb-run -a -s "-screen 0 1920x1080x24" \
    //   cargo test -p bilinux panels::live_info::tests::breakpoint_and_idle_frames \
    //   -- --ignored --exact --test-threads=1 --nocapture
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn breakpoint_and_idle_frames() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        crate::theme::install();

        let room = sample_room();
        let now = 1_794_303_798 + 42 * 60;
        let client = Client::new(ClientConfig::default()).expect("client");
        let panel = LiveInfoPanel::new(
            &room,
            now,
            StreamerOpen {
                client: client.clone(),
                cache: CoverCache::new(client),
                uid: 0,
                uname: room.uname.clone(),
                toast: Rc::new(|_| {}),
                open_space: None,
            },
        );
        panel.set_state(LiveState::Playing, false);

        // Wide (≥ 900 px): two-column horizontal layout.
        let window = gtk4::Window::new();
        window.set_default_size(960, 160);
        window.set_child(Some(&panel.widget()));
        window.present();
        pump(Duration::from_millis(400));
        assert_eq!(
            panel.layout_box.orientation(),
            gtk4::Orientation::Horizontal,
            "width >= 900 must be horizontal"
        );
        assert!(panel.badge.has_css_class(theme::LIVE_BADGE_LIVE));
        let meta_wrap = panel.badge.parent().expect("meta wrap parent");
        let badge_bounds = panel
            .badge
            .compute_bounds(&meta_wrap)
            .expect("badge bounds");
        let room_bounds = panel
            .room_id_label
            .compute_bounds(&meta_wrap)
            .expect("room id bounds");
        let online_bounds = panel
            .popularity_label
            .compute_bounds(&meta_wrap)
            .expect("online bounds");
        assert_eq!(
            badge_bounds.width().round() as i32,
            panel.badge.measure(gtk4::Orientation::Horizontal, -1).1,
            "badge outer width must tightly fit its content"
        );
        assert!(badge_bounds.width() < room_bounds.width());
        assert_eq!(
            (panel
                .room_id_label
                .parent()
                .unwrap()
                .compute_bounds(&meta_wrap)
                .unwrap()
                .x()
                - (badge_bounds.x() + badge_bounds.width()))
            .round() as i32,
            8,
            "the separator stays inside its field with one outer gap"
        );
        assert_eq!(
            online_bounds.width().round() as i32,
            panel
                .popularity_label
                .measure(gtk4::Orientation::Horizontal, -1)
                .1,
            "online label width must tightly fit its content"
        );
        assert!(!panel.retry.is_visible());

        // Idle + unchanged 30 s room refresh: strictly 0 drawn frames.
        let clock = window.frame_clock().expect("realized window");
        let drawn = Rc::new(Cell::new(0u32));
        let h = clock.connect_paint({
            let drawn = Rc::clone(&drawn);
            move |_| drawn.set(drawn.get() + 1)
        });
        pump(Duration::from_millis(800));
        let idle_wide = drawn.replace(0);
        panel.apply_room(&room, now);
        panel.set_audience(bili_live::LiveAudience::default());
        pump(Duration::from_millis(400));
        let noop_refresh = drawn.replace(0);

        assert!(!panel.watched_label.parent().unwrap().is_visible());
        assert!(!panel.concurrent_label.parent().unwrap().is_visible());
        panel.set_audience(bili_live::LiveAudience {
            online: Some(137),
            watched: Some(12_345),
        });
        assert_eq!(panel.watched_label.label(), "累计 1.2万 人看过");
        assert_eq!(panel.concurrent_label.label(), "137 人在线");
        assert!(panel.concurrent_label.parent().unwrap().is_visible());
        let mut refreshed = room.clone();
        refreshed.online = Some(900_000);
        panel.apply_room(&refreshed, now);
        assert_eq!(
            panel.concurrent_label.label(),
            "137 人在线",
            "HTTP refresh must not replace online counts"
        );
        assert_eq!(panel.watched_label.label(), "累计 1.2万 人看过");
        assert_eq!(panel.popularity_label.label(), "人气 90万");
        assert!(panel.watched_label.parent().unwrap().is_visible());
        pump(Duration::from_millis(200));
        drawn.set(0);
        panel.set_audience(bili_live::LiveAudience {
            online: Some(137),
            watched: Some(12_345),
        });
        pump(Duration::from_millis(200));
        assert_eq!(
            drawn.replace(0),
            0,
            "unchanged viewer counts must not repaint"
        );
        panel.set_audience(bili_live::LiveAudience {
            online: Some(0),
            watched: None,
        });
        assert_eq!(panel.concurrent_label.label(), "0 人在线");
        assert!(panel.concurrent_label.parent().unwrap().is_visible());
        assert!(!panel.watched_label.parent().unwrap().is_visible());
        panel.set_audience(bili_live::LiveAudience {
            online: None,
            watched: Some(0),
        });
        assert_eq!(panel.watched_label.label(), "累计 0 人看过");
        assert!(!panel.concurrent_label.parent().unwrap().is_visible());
        assert!(panel.watched_label.parent().unwrap().is_visible());
        panel.set_audience(bili_live::LiveAudience::default());
        assert!(!panel.concurrent_label.parent().unwrap().is_visible());
        assert!(!panel.watched_label.parent().unwrap().is_visible());

        // Failed state shows retry and removes live accent; Playing restores.
        panel.set_state(LiveState::Failed, false);
        assert!(panel.retry.is_visible());
        assert!(!panel.badge.has_css_class(theme::LIVE_BADGE_LIVE));
        panel.set_state(LiveState::Playing, false);
        assert!(!panel.retry.is_visible());
        assert!(panel.badge.has_css_class(theme::LIVE_BADGE_LIVE));

        // Narrow (< 900 px): three-tier vertical layout.
        window.set_default_size(700, 220);
        pump(Duration::from_millis(400));
        assert_eq!(
            panel.layout_box.orientation(),
            gtk4::Orientation::Vertical,
            "width < 900 must be vertical"
        );
        drawn.set(0);
        pump(Duration::from_millis(800));
        let idle_narrow = drawn.replace(0);

        clock.disconnect(h);
        panel.teardown();
        panel.set_audience(bili_live::LiveAudience {
            online: Some(137),
            watched: Some(12_345),
        });
        assert!(
            !panel.concurrent_label.parent().unwrap().is_visible(),
            "late audience update after teardown is discarded"
        );
        assert!(!panel.watched_label.parent().unwrap().is_visible());
        window.close();

        assert_eq!(idle_wide, 0, "wide live info ran idle frames");
        assert_eq!(noop_refresh, 0, "unchanged room refresh ran frames");
        assert_eq!(idle_narrow, 0, "narrow live info ran idle frames");
    }
}
