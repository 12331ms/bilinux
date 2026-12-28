//! Posting a danmaku from the OSD bar: the viewer's rights → limits
//! (pure), the per-page cooldown and `rnd` counter, the bar's entry and
//! style popover, and the send flow (post on tokio, then the local
//! insert through [`DanmakuLayer::insert_own`]).
//!
//! A live room ([`DanmakuSender::set_live_target`]) shares the entry and
//! its focus handling but has no style popover, no cooldown and no local
//! insert: the websocket echo is the feedback.
//!
//! Nothing here runs while idle: no timer outside a cooldown, no redraw.
//! The message text never reaches a log (only cid / room, mode, length,
//! code, dmid).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use bili_api::{Client, DmMode, DmPost, LiveDmPost, PgcPlayerInfo, PlayerInfo};
use danmaku::{Danmaku, Kind};
use gtk4::glib;
use gtk4::prelude::*;

use crate::danmaku_layer::DanmakuLayer;

/// Placeholder when sending is possible.
pub const PLACEHOLDER: &str = "发个弹幕见证当下";
const REASON_LOGGED_OUT: &str = "登录后发弹幕";
const REASON_LEVEL0: &str = "答题转正后才能发弹幕";
const REASON_BANNED: &str = "账号封禁中";
const REASON_MUTED: &str = "已被禁言";
const RISK_TEXT: &str = "收到神秘力量干扰，请稍后再试";
const UNKNOWN_TEXT: &str = "发送失败，未知错误";
/// Live entry length when `getInfoByUser` gives none.
pub const LIVE_DEFAULT_MAX: u32 = 20;

/// The web player's preset colours (RGB888), white first (the default).
pub const PRESET_COLORS: [u32; 14] = [
    0xFFFFFF, 0xFE0302, 0xFF7204, 0xFFAA02, 0xFFD302, 0xFFFF00, 0xA0EE00, 0x00CD00, 0x019899,
    0x4266BE, 0x89D5FF, 0xCC0273, 0x222222, 0x9B9B9B,
];
const WHITE: u32 = 0xFFFFFF;
/// Wire `fontsize`: standard and small.
pub const SIZE_STANDARD: u8 = 25;
pub const SIZE_SMALL: u8 = 18;
/// Weight the web player gives its locally inserted own comment.
const OWN_WEIGHT: i32 = 10;

/// The viewer's danmaku rights from `/x/player/wbi/v2` (see
/// [`PlayerInfo`]); `level` / `permission` `None` when absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DmRights {
    pub level: Option<i64>,
    pub permission: Option<String>,
    pub block_time: i64,
    pub login_mid_hash: String,
}

impl DmRights {
    pub fn from_player_info(p: &PlayerInfo) -> Self {
        Self {
            level: p.level,
            permission: p.permission.clone(),
            block_time: p.block_time,
            login_mid_hash: p.login_mid_hash.clone(),
        }
    }

    pub fn from_pgc_player_info(p: &PgcPlayerInfo) -> Self {
        Self {
            level: p.level,
            permission: p.permission.clone(),
            block_time: p.block_time,
            login_mid_hash: p.login_mid_hash.clone(),
        }
    }
}

/// Where an open's danmaku rights come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RightsSource {
    /// No `bili_jct`: no request (sending shows the logged-out reason).
    LoggedOut,
    /// The open's own player/v2 request (progress opens); `None` = it failed.
    Known(Option<DmRights>),
    /// Logged in without progress handling: the open does not wait for
    /// player/v2; the sender fetches the rights after the page is built.
    Deferred,
    /// Logged in on PGC: wait for the page's single 4-param `pgc_player_info`
    /// read instead of issuing a 2-param `player_info` request here.
    Pending,
}

/// How an open gets the danmaku rights (see [`RightsSource`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightsPlan {
    LoggedOut,
    /// Reuse the open's player/v2 request (made for resume / subtitles).
    WithOpen,
    /// Fetch after the page is built; the open never waits for it.
    Deferred,
}

pub fn rights_plan(has_csrf: bool, progress: bool) -> RightsPlan {
    match (has_csrf, progress) {
        (false, _) => RightsPlan::LoggedOut,
        (true, true) => RightsPlan::WithOpen,
        (true, false) => RightsPlan::Deferred,
    }
}

/// Danmaku role from `permission` (the web player's `setDMPermission`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Empty or `9999`: muted.
    Limited,
    /// `5000`.
    Registered,
    Normal,
    /// `30000` / `25000`.
    Vip,
    /// `20000` / `32000` / `31300`.
    Advanced,
}

/// Role of a comma-separated `permission`; the highest one present wins
/// (muted always wins).
pub fn role(permission: &str) -> Role {
    let codes: Vec<&str> = permission
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let has = |set: &[&str]| codes.iter().any(|c| set.contains(c));
    if codes.is_empty() || has(&["9999"]) {
        Role::Limited
    } else if has(&["20000", "32000", "31300"]) {
        Role::Advanced
    } else if has(&["30000", "25000"]) {
        Role::Vip
    } else if has(&["5000"]) {
        Role::Registered
    } else {
        Role::Normal
    }
}

/// What the viewer may send on this page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Why sending is impossible (shown as the placeholder); `None` = can send.
    pub blocked: Option<&'static str>,
    /// Characters per comment (entry `max_length`).
    pub max_chars: u32,
    pub cooldown: Duration,
    /// Top / bottom modes (Lv3+).
    pub top_bottom: bool,
    /// Colours other than white (Lv2+).
    pub color: bool,
    /// `level` or `permission` was missing and treated as Lv3 / normal.
    pub assumed: bool,
}

impl Limits {
    pub fn can_send(&self) -> bool {
        self.blocked.is_none()
    }
}

/// Limits from the session and rights (design 「权限推导」). Missing rights
/// (request failed) or a missing `level` / `permission` are permissive:
/// the server's error codes are the real check.
pub fn limits(logged_in: bool, rights: Option<&DmRights>) -> Limits {
    let level = rights.and_then(|r| r.level);
    let permission = rights.and_then(|r| r.permission.as_deref());
    let assumed = level.is_none() || permission.is_none();
    let level = level.unwrap_or(3);
    let role = permission.map_or(Role::Normal, role);
    let (mut max_chars, cooldown_s) = match role {
        Role::Limited | Role::Registered => (20, 10),
        Role::Normal => (100, 5),
        Role::Vip | Role::Advanced => (100, 1),
    };
    if level == 1 {
        max_chars = max_chars.min(20);
    }
    let blocked = if !logged_in {
        Some(REASON_LOGGED_OUT)
    } else if rights.is_some_and(|r| r.block_time > 0) {
        Some(REASON_BANNED)
    } else if level <= 0 {
        Some(REASON_LEVEL0)
    } else if role == Role::Limited {
        Some(REASON_MUTED)
    } else {
        None
    };
    Limits {
        blocked,
        max_chars,
        cooldown: Duration::from_secs(cooldown_s),
        top_bottom: level >= 3,
        color: level >= 2,
        assumed: logged_in && assumed,
    }
}

/// Live room limits: logged out cannot send; the length is the room's
/// `property.danmu.length` (fallback [`LIVE_DEFAULT_MAX`]); no cooldown,
/// white scroll only.
pub fn live_limits(logged_in: bool, max_len: Option<u32>) -> Limits {
    Limits {
        blocked: (!logged_in).then_some(REASON_LOGGED_OUT),
        max_chars: max_len.filter(|&n| n > 0).unwrap_or(LIVE_DEFAULT_MAX),
        cooldown: Duration::ZERO,
        top_bottom: false,
        color: false,
        assumed: false,
    }
}

/// Toast for a failed live post: the soft-failure short codes (`code 0`
/// with a message) in Chinese, other messages verbatim, the rest as
/// [`error_text`].
pub fn live_error_text(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::Api {
            code: 0, message, ..
        } => match message.trim() {
            "msg in 1s" | "msg repeat" => "发送太快或内容重复，请稍后再试".to_owned(),
            "max limit" => "房间弹幕太多，请稍后再试".to_owned(),
            "k" => "含有主播屏蔽的词".to_owned(),
            "u" => "你已被主播屏蔽".to_owned(),
            "fire" => "发送失败，请稍后再试".to_owned(),
            _ => error_text(e),
        },
        e => error_text(e),
    }
}

/// Chosen style; kept for the page only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    pub mode: DmMode,
    pub color: u32,
    pub size: u8,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            mode: DmMode::Scroll,
            color: WHITE,
            size: SIZE_STANDARD,
        }
    }
}

impl Style {
    /// Drops what `limits` does not allow (scroll, white).
    pub fn clamp(self, limits: &Limits) -> Self {
        Self {
            mode: if limits.top_bottom {
                self.mode
            } else {
                DmMode::Scroll
            },
            color: if limits.color { self.color } else { WHITE },
            size: self.size,
        }
    }
}

/// End of the cooldown after the last successful post.
#[derive(Debug, Clone, Copy, Default)]
pub struct Cooldown {
    until: Option<Instant>,
}

impl Cooldown {
    pub fn start(&mut self, now: Instant, length: Duration) {
        self.until = Some(now + length);
    }

    /// Whole seconds left, rounded up; 0 when over.
    pub fn remaining_secs(&self, now: Instant) -> u64 {
        match self.until {
            Some(until) if until > now => {
                let left = until - now;
                left.as_secs() + u64::from(left.subsec_nanos() > 0)
            }
            _ => 0,
        }
    }
}

/// The text to post: newlines (pasted) become spaces, trimmed; `None` when
/// blank.
pub fn message(text: &str) -> Option<String> {
    let one_line: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let trimmed = one_line.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// `progress` (ms) of a post at video position `pos_s`: rounded up like
/// the web player.
pub fn progress_ms(pos_s: f64) -> u64 {
    if pos_s.is_finite() && pos_s > 0.0 {
        (pos_s * 1000.0).ceil() as u64
    } else {
        0
    }
}

/// Toast for a failed post: the server's message, fixed text for risk
/// control and empty messages.
pub fn error_text(e: &bili_api::Error) -> String {
    use bili_api::Error;
    match e {
        Error::RiskVerification { .. } => RISK_TEXT.to_owned(),
        Error::Api { message, .. } if !message.trim().is_empty() => message.trim().to_owned(),
        Error::Api { .. } => UNKNOWN_TEXT.to_owned(),
        Error::Network { .. } => "网络错误，弹幕未发出".to_owned(),
        e => crate::interact::common_error_text(e)
            .unwrap_or(UNKNOWN_TEXT)
            .to_owned(),
    }
}

/// Placeholder: the blocked reason, the cooldown countdown, or the prompt.
pub fn placeholder(limits: &Limits, cooldown_left: u64) -> String {
    match limits.blocked {
        Some(reason) => reason.to_owned(),
        None if cooldown_left > 0 => format!("{cooldown_left} 秒后可以再发"),
        None => PLACEHOLDER.to_owned(),
    }
}

fn kind_of(mode: DmMode) -> Kind {
    match mode {
        DmMode::Scroll => Kind::Scroll,
        DmMode::Top => Kind::Top,
        DmMode::Bottom => Kind::Bottom,
    }
}

/// The locally inserted copy of a posted comment.
pub fn own_item(dmid: u64, time_ms: u64, style: Style, text: String, mid_hash: String) -> Danmaku {
    Danmaku {
        id: dmid,
        time_ms: u32::try_from(time_ms).unwrap_or(u32::MAX),
        kind: kind_of(style.mode),
        color: style.color & 0x00ff_ffff,
        size: style.size,
        text,
        weight: OWN_WEIGHT,
        mid_hash,
        own: true,
        rich: None,
    }
}

/// Where the bar posts to.
#[derive(Debug, Clone, Default)]
enum Target {
    #[default]
    Unset,
    /// A VOD part, and the viewer's rights there.
    Vod {
        aid: u64,
        cid: u64,
        rights: Option<DmRights>,
    },
    /// A live room (long id).
    Live { room_id: u64 },
}

/// The OSD bar's danmaku entry and style popover (VOD); the entry alone in
/// a live room.
pub struct DanmakuSender {
    /// `[样式][entry]`, appended to the bar by `Controls`.
    pub root: gtk4::Box,
    entry: gtk4::Entry,
    pub(crate) entry_wrap: gtk4::Box,
    entry_slot: gtk4::Overlay,
    entry_max_width: Cell<i32>,
    entry_position_handler: RefCell<Option<glib::SignalHandlerId>>,
    count_label: gtk4::Label,
    pub(crate) style_button: gtk4::MenuButton,
    popover: gtk4::Popover,
    style_content: gtk4::Box,
    /// Compose is owned by Controls; a weak handle closes it on Esc/success.
    compose: RefCell<Option<glib::WeakRef<gtk4::Popover>>>,
    mode_buttons: Vec<(DmMode, gtk4::ToggleButton)>,
    color_buttons: Vec<(u32, gtk4::ToggleButton)>,
    size_buttons: Vec<(u8, gtk4::ToggleButton)>,
    client: Client,
    layer: Weak<DanmakuLayer>,
    toast: Rc<dyn Fn(&str)>,
    on_hold: Box<dyn Fn(bool)>,
    target: RefCell<Target>,
    limits: Cell<Limits>,
    style: Cell<Style>,
    cooldown: Cell<Cooldown>,
    cooldown_id: RefCell<Option<glib::SourceId>>,
    /// `rnd` of the next post (per page, from 1 like the web player).
    rnd: Cell<u64>,
    sending: Cell<bool>,
    /// The entry holds the OSD (focus inside it); keeps holds balanced.
    held: Cell<bool>,
    /// Guards popover / programmatic toggles from re-entering.
    syncing: Cell<bool>,
    alive: Cell<bool>,
    warned_assumed: Cell<bool>,
    /// True while waiting for `resolve_pending_rights` on the current VOD target.
    pending_rights: Cell<bool>,
    /// Bumped by every target change; a deferred rights reply for an older
    /// one is dropped.
    target_gen: Cell<u64>,
}

impl DanmakuSender {
    /// `on_hold(true)` while the entry has focus or the style popover is
    /// open (keeps the OSD shown); always balanced. `live`: a live room's
    /// entry (the style button is never shown).
    pub fn new(
        client: Client,
        layer: &Rc<DanmakuLayer>,
        toast: Rc<dyn Fn(&str)>,
        live: bool,
        on_hold: impl Fn(bool) + 'static,
    ) -> Rc<Self> {
        let entry = gtk4::Entry::builder()
            .placeholder_text(PLACEHOLDER)
            .width_chars(6)
            .max_width_chars(28)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .has_frame(false)
            // Out of GTK's automatic focus moves (initial focus, focus
            // restore after a popover / menu closes): a focused entry makes
            // the player let every key through. Only `focus()` and a click
            // on the entry let it take focus; leaving reverts this.
            .focusable(false)
            .can_focus(false)
            .build();
        entry.add_css_class("bilinux-dm-entry");
        let count_label = gtk4::Label::builder()
            .visible(false)
            .css_classes(["bilinux-dm-count"])
            .build();
        let entry_wrap = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .height_request(32)
            .width_request(220)
            .css_classes(["bilinux-dm-entry-box"])
            .build();
        entry_wrap.append(&entry);
        entry_wrap.append(&count_label);
        let entry_slot = gtk4::Overlay::new();
        entry_slot.set_width_request(220);
        entry_slot.set_height_request(32);
        entry_slot.set_valign(gtk4::Align::Center);
        entry_slot.set_child(Some(&gtk4::Box::new(gtk4::Orientation::Horizontal, 0)));
        entry_slot.add_overlay(&entry_wrap);
        let popover = gtk4::Popover::new();
        popover.set_focusable(false);
        popover.set_autohide(true);
        popover.set_has_arrow(false);
        popover.set_width_request(340);
        popover.set_css_classes(&["bilinux-osd-popover", "bilinux-dm-style-popover"]);
        popover.set_offset(0, -6);
        let style_button = gtk4::MenuButton::builder()
            .icon_name(crate::icons::TEXT_FORMAT)
            .direction(gtk4::ArrowType::Up)
            .width_request(32)
            .height_request(32)
            .css_classes(["bilinux-osd-icon"])
            .focusable(false)
            .has_frame(false)
            .tooltip_text("弹幕样式")
            .popover(&popover)
            .build();
        // Same as the danmaku panel: the internal toggle must not take
        // focus when the popover closes (space would reopen it).
        let mut child = style_button.first_child();
        while let Some(w) = child {
            if !w.is::<gtk4::Popover>() {
                w.set_focusable(false);
                w.set_focus_on_click(false);
            }
            child = w.next_sibling();
        }

        let toggle = |label: &str| {
            let b = gtk4::ToggleButton::with_label(label);
            b.set_focusable(false);
            b.set_focus_on_click(false);
            b
        };
        let mode_buttons: Vec<(DmMode, gtk4::ToggleButton)> = [
            (DmMode::Scroll, "滚动"),
            (DmMode::Top, "顶部"),
            (DmMode::Bottom, "底部"),
        ]
        .into_iter()
        .map(|(m, l)| (m, toggle(l)))
        .collect();
        let size_buttons: Vec<(u8, gtk4::ToggleButton)> =
            [(SIZE_STANDARD, "标准"), (SIZE_SMALL, "小")]
                .into_iter()
                .map(|(s, l)| (s, toggle(l)))
                .collect();
        let color_buttons: Vec<(u32, gtk4::ToggleButton)> = PRESET_COLORS
            .iter()
            .enumerate()
            .map(|(index, &c)| {
                let b = gtk4::ToggleButton::new();
                b.set_size_request(24, 24);
                b.add_css_class("bilinux-dm-swatch");
                b.add_css_class(&format!("bilinux-dm-swatch-{index}"));
                b.set_focusable(false);
                b.set_focus_on_click(false);
                b.set_tooltip_text(Some(&format!("#{c:06X}")));
                (c, b)
            })
            .collect();
        for group in [
            mode_buttons.iter().map(|(_, b)| b).collect::<Vec<_>>(),
            size_buttons.iter().map(|(_, b)| b).collect(),
            color_buttons.iter().map(|(_, b)| b).collect(),
        ] {
            for b in group.iter().skip(1) {
                b.set_group(Some(group[0]));
            }
        }

        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        content.add_css_class("bilinux-dm-style-content");
        let row = |title: &str, buttons: &[&gtk4::ToggleButton]| {
            let r = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
            r.set_height_request(36);
            r.append(
                &gtk4::Label::builder()
                    .label(title)
                    .width_request(40)
                    .xalign(0.0)
                    .css_classes(["bilinux-osd-dim"])
                    .build(),
            );
            let segments = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .valign(gtk4::Align::Center)
                .css_classes(["linked", "bilinux-dm-style-seg"])
                .build();
            for b in buttons {
                segments.append(*b);
            }
            r.append(&segments);
            r
        };
        content.append(&row(
            "模式",
            &mode_buttons.iter().map(|(_, b)| b).collect::<Vec<_>>(),
        ));
        content.append(&row(
            "字号",
            &size_buttons.iter().map(|(_, b)| b).collect::<Vec<_>>(),
        ));
        let color_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        color_row.set_margin_top(4);
        color_row.append(
            &gtk4::Label::builder()
                .label("颜色")
                .xalign(0.0)
                .width_request(40)
                .valign(gtk4::Align::Start)
                .css_classes(["bilinux-osd-dim"])
                .build(),
        );
        let grid = gtk4::Grid::builder()
            .row_spacing(8)
            .column_spacing(12)
            .build();
        for (i, (_, b)) in color_buttons.iter().enumerate() {
            let i = i32::try_from(i).unwrap_or(0);
            grid.attach(b, i % 7, i / 7, 1, 1);
        }
        color_row.append(&grid);
        content.append(&color_row);
        popover.set_child(Some(&crate::controls::popover_focus_host(&content)));
        popover.connect_unmap(crate::controls::release_popover_focus);

        let root = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        root.append(&style_button);
        root.append(&entry_slot);
        // Live sends white scroll only: the style button stays hidden.
        style_button.set_visible(!live);

        let this = Rc::new(Self {
            root,
            entry,
            entry_wrap,
            entry_slot,
            entry_max_width: Cell::new(220),
            entry_position_handler: RefCell::new(None),
            count_label,
            style_button,
            popover,
            style_content: content,
            compose: RefCell::new(None),
            mode_buttons,
            color_buttons,
            size_buttons,
            client,
            layer: Rc::downgrade(layer),
            toast,
            on_hold: Box::new(on_hold),
            target: RefCell::new(Target::default()),
            limits: Cell::new(limits(false, None)),
            style: Cell::new(Style::default()),
            cooldown: Cell::new(Cooldown::default()),
            cooldown_id: RefCell::new(None),
            rnd: Cell::new(1),
            sending: Cell::new(false),
            held: Cell::new(false),
            syncing: Cell::new(false),
            alive: Cell::new(true),
            warned_assumed: Cell::new(false),
            pending_rights: Cell::new(false),
            target_gen: Cell::new(0),
        });
        this.bind();
        this
    }

    /// Signal handlers live on our own widgets: capture weakly.
    fn bind(self: &Rc<Self>) {
        // Pure allocation only: the field stretches in two-row layouts but never
        // exceeds 360px. There is no setter, visibility change or reparent here.
        let weak = Rc::downgrade(self);
        let id = self
            .entry_slot
            .connect_get_child_position(move |slot, child| {
                let this = weak.upgrade()?;
                if child != this.entry_wrap.upcast_ref::<gtk4::Widget>()
                    || slot.width() <= 0
                    || slot.height() <= 0
                {
                    return None;
                }
                Some(gtk4::gdk::Rectangle::new(
                    0,
                    0,
                    slot.width().min(this.entry_max_width.get()),
                    slot.height(),
                ))
            });
        *self.entry_position_handler.borrow_mut() = Some(id);
        let focus = gtk4::EventControllerFocus::new();
        {
            let this = Rc::downgrade(self);
            focus.connect_enter(move |_| {
                if let Some(this) = this.upgrade() {
                    this.set_held(true);
                    this.sync_entry_state();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            focus.connect_leave(move |_| {
                if let Some(this) = this.upgrade() {
                    this.set_held(false);
                    // Window deactivation also sends a leave but keeps the
                    // window's focus widget: stay focusable for its return.
                    if !this.has_focus() {
                        this.allow_focus(false);
                    }
                    this.sync_entry_state();
                }
            });
        }
        self.entry.add_controller(focus);
        {
            let this = Rc::downgrade(self);
            self.entry.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.sync_entry_state();
                }
            });
        }
        {
            // Bubble, after the inner text (and its input method) had the
            // key: an Esc it leaves unhandled must not reach the navigation
            // view (pop-on-escape) and leave the page; it only hands focus
            // back to the player, the draft stays.
            let keys = gtk4::EventControllerKey::new();
            let this = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, _| match this.upgrade() {
                Some(this) if key == gtk4::gdk::Key::Escape && this.has_focus() => {
                    if this.is_open() {
                        this.popdown();
                    } else {
                        this.release_focus();
                        this.close_compose();
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            });
            self.entry.add_controller(keys);
        }
        {
            // Capture phase, before the inner `GtkText`'s own click gesture
            // (which grabs focus and places the cursor): never claims, so
            // cursor placement and selection work as usual.
            let click = gtk4::GestureClick::new();
            click.set_button(gtk4::gdk::BUTTON_PRIMARY);
            click.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let this = Rc::downgrade(self);
            click.connect_pressed(move |_, _, _, _| {
                if let Some(this) = this.upgrade() {
                    this.allow_focus(true);
                    this.revert_unless_focused();
                }
            });
            self.entry.add_controller(click);
        }
        {
            // Keep the full padded box (32px windowed / 40px fullscreen) clickable
            // even though the inner entry is vertically centered.
            let box_click = gtk4::GestureClick::new();
            box_click.set_button(gtk4::gdk::BUTTON_PRIMARY);
            let this = Rc::downgrade(self);
            box_click.connect_pressed(move |_, _, _, _| {
                if let Some(this) = this.upgrade()
                    && !this.has_focus()
                {
                    this.focus();
                }
            });
            self.entry_wrap.add_controller(box_click);
        }
        {
            // The cooldown tick skips updates while the OSD is hidden.
            let this = Rc::downgrade(self);
            self.entry.connect_map(move |_| {
                if let Some(this) = this.upgrade() {
                    this.sync_placeholder();
                    this.sync_entry_state();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.entry.connect_activate(move |_| {
                if let Some(this) = this.upgrade() {
                    this.send();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.popover.connect_show(move |_| {
                if let Some(this) = this.upgrade() {
                    this.style_button.add_css_class("bilinux-osd-open");
                    (this.on_hold)(true);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.popover.connect_closed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.style_button.remove_css_class("bilinux-osd-open");
                    (this.on_hold)(false);
                }
            });
        }
        for (mode, b) in &self.mode_buttons {
            let (this, mode) = (Rc::downgrade(self), *mode);
            b.connect_toggled(move |b| {
                if let Some(this) = this.upgrade()
                    && b.is_active()
                {
                    this.pick(|s| s.mode = mode);
                }
            });
        }
        for (size, b) in &self.size_buttons {
            let (this, size) = (Rc::downgrade(self), *size);
            b.connect_toggled(move |b| {
                if let Some(this) = this.upgrade()
                    && b.is_active()
                {
                    this.pick(|s| s.size = size);
                }
            });
        }
        for (color, b) in &self.color_buttons {
            let (this, color) = (Rc::downgrade(self), *color);
            b.connect_toggled(move |b| {
                if let Some(this) = this.upgrade()
                    && b.is_active()
                {
                    this.pick(|s| s.color = color);
                }
            });
        }
    }

    /// The entry (and its inner text) may take focus.
    fn allow_focus(&self, allow: bool) {
        if self.entry.can_focus() != allow {
            self.entry.set_can_focus(allow);
        }
    }

    /// An explicit focus request that did not end with the focus inside
    /// the entry must not leave it open to automatic focus moves.
    fn revert_unless_focused(&self) {
        let entry = self.entry.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(entry) = entry.upgrade()
                && !entry_has_focus(&entry)
            {
                entry.set_can_focus(false);
            }
        });
    }

    fn set_held(&self, held: bool) {
        if self.held.replace(held) != held {
            (self.on_hold)(held);
        }
    }

    fn pick(&self, f: impl FnOnce(&mut Style)) {
        if self.syncing.get() {
            return;
        }
        let mut style = self.style.get();
        f(&mut style);
        self.style.set(style.clamp(&self.limits.get()));
        self.sync_style();
    }

    /// The part posted to (page open, part switch) and where the viewer's
    /// rights there come from. `Deferred` applies the permissive limits now
    /// (no warning while the request is in flight) and fetches player/v2 on
    /// tokio; the reply is dropped if the target changed or the page was
    /// torn down meanwhile. The cooldown and `rnd` carry over.
    pub fn set_target(self: &Rc<Self>, aid: u64, cid: u64, source: RightsSource) {
        let generation = self.target_gen.get().wrapping_add(1);
        self.target_gen.set(generation);
        match source {
            RightsSource::LoggedOut => {
                self.pending_rights.set(false);
                self.apply_target(aid, cid, None, false);
            }
            RightsSource::Known(rights) => {
                self.pending_rights.set(false);
                self.apply_target(aid, cid, rights, false);
            }
            RightsSource::Pending if !self.logged_in() => {
                self.pending_rights.set(false);
                self.apply_target(aid, cid, None, false);
            }
            RightsSource::Pending => {
                self.pending_rights.set(true);
                self.apply_target(aid, cid, None, true);
            }
            RightsSource::Deferred if !self.logged_in() => {
                self.pending_rights.set(false);
                self.apply_target(aid, cid, None, false);
            }
            RightsSource::Deferred => {
                self.pending_rights.set(false);
                self.apply_target(aid, cid, None, true);
                let client = self.client.clone();
                let weak = Rc::downgrade(self);
                glib::spawn_future_local(async move {
                    let result =
                        crate::runtime::spawn(async move { client.player_info(aid, cid).await })
                            .await;
                    let Some(this) = weak.upgrade() else {
                        return;
                    };
                    if !this.alive.get() || this.target_gen.get() != generation {
                        tracing::debug!(cid, "danmaku send rights reply dropped (stale)");
                        return;
                    }
                    let rights = match result {
                        Ok(Ok(info)) => Some(DmRights::from_player_info(&info)),
                        Ok(Err(e)) => {
                            tracing::debug!(error = %e, "player info unknown; danmaku rights unknown");
                            None
                        }
                        Err(e) => {
                            tracing::debug!(error = %e, "danmaku rights task failed");
                            None
                        }
                    };
                    this.apply_target(aid, cid, rights, false);
                });
            }
        }
    }

    /// Supply the page-fetched PGC rights when the active target matches `(aid, cid)`
    /// and is still awaiting `RightsSource::Pending`.
    pub fn resolve_pending_rights(&self, aid: u64, cid: u64, rights: Option<DmRights>) {
        if !self.alive.get() || !self.pending_rights.get() {
            return;
        }
        let matches = matches!(
            *self.target.borrow(),
            Target::Vod {
                aid: cur_aid,
                cid: cur_cid,
                ..
            } if cur_aid == aid && cur_cid == cid
        );
        if !matches {
            tracing::debug!(cid, "pgc danmaku rights reply dropped (target changed)");
            return;
        }
        self.pending_rights.set(false);
        self.apply_target(aid, cid, rights, false);
    }

    #[cfg(test)]
    pub(crate) fn test_limits(&self) -> Limits {
        self.limits.get()
    }

    #[cfg(test)]
    pub(crate) fn test_target_vod(&self) -> Option<(u64, u64)> {
        match *self.target.borrow() {
            Target::Vod { aid, cid, .. } => Some((aid, cid)),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_pending_rights(&self) -> bool {
        self.pending_rights.get()
    }

    fn logged_in(&self) -> bool {
        self.client.has_cookie("bili_jct") && self.client.has_cookie("SESSDATA")
    }

    /// Re-derives limits from `rights` (`None`: unknown → permissive;
    /// `pending`: a request is still in flight, so no warning yet), clamps
    /// the style and updates the widgets.
    fn apply_target(&self, aid: u64, cid: u64, rights: Option<DmRights>, pending: bool) {
        let logged_in = self.logged_in();
        let limits = limits(logged_in, rights.as_ref());
        if limits.assumed && !pending && !self.warned_assumed.replace(true) {
            tracing::warn!(
                known = rights.is_some(),
                "danmaku send rights unknown; allowing, the server decides"
            );
        }
        tracing::debug!(
            cid,
            pending,
            level = rights.as_ref().and_then(|r| r.level),
            can_send = limits.can_send(),
            max_chars = limits.max_chars,
            cooldown_s = limits.cooldown.as_secs(),
            top_bottom = limits.top_bottom,
            color = limits.color,
            "danmaku send limits"
        );
        *self.target.borrow_mut() = Target::Vod { aid, cid, rights };
        self.limits.set(limits);
        self.style.set(self.style.get().clamp(&limits));
        let max = i32::try_from(limits.max_chars).unwrap_or(i32::MAX);
        if self.entry.max_length() != max {
            self.entry.set_max_length(max);
        }
        if !limits.can_send() {
            // An insensitive focus widget may not see its focus leave:
            // drop the focus and the OSD hold here so they stay balanced.
            self.release_focus();
            self.set_held(false);
            self.allow_focus(false);
        }
        self.entry.set_sensitive(limits.can_send());
        self.style_button.set_sensitive(limits.can_send());
        let top_bottom_tip = (!limits.top_bottom).then_some("当前等级不能发顶部 / 底部弹幕");
        for (mode, b) in &self.mode_buttons {
            let allowed = *mode == DmMode::Scroll || limits.top_bottom;
            b.set_sensitive(allowed);
            b.set_tooltip_text(if allowed { None } else { top_bottom_tip });
        }
        for (color, b) in &self.color_buttons {
            let allowed = *color == WHITE || limits.color;
            b.set_sensitive(allowed);
            if allowed {
                b.set_tooltip_text(Some(&format!("#{color:06X}")));
            } else {
                b.set_tooltip_text(Some("当前等级不能发彩色弹幕"));
            }
        }
        self.sync_style();
        self.sync_placeholder();
        self.sync_entry_state();
    }

    /// The live room posted to (once per page). Logged in: the room's
    /// length limit is fetched once on tokio (the fallback applies until
    /// it arrives, or for good if it fails); dropped if the page was torn
    /// down or the target changed meanwhile. Logged out: no request.
    pub fn set_live_target(self: &Rc<Self>, room_id: u64) {
        self.pending_rights.set(false);
        let generation = self.target_gen.get().wrapping_add(1);
        self.target_gen.set(generation);
        self.apply_live(room_id, None);
        if !self.logged_in() {
            return;
        }
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                crate::runtime::spawn(async move { client.live_dm_user_info(room_id).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.alive.get() || this.target_gen.get() != generation {
                tracing::debug!(room_id, "live danmaku length reply dropped (stale)");
                return;
            }
            match result {
                Ok(Ok(info)) => this.apply_live(room_id, info.max_len),
                Ok(Err(e)) => {
                    tracing::debug!(room_id, error = %e, "live danmaku length unknown");
                }
                Err(e) => tracing::debug!(room_id, error = %e, "live danmaku length task failed"),
            }
        });
    }

    /// Live limits from the session and `max_len`; updates the entry.
    fn apply_live(&self, room_id: u64, max_len: Option<u32>) {
        let limits = live_limits(self.logged_in(), max_len);
        tracing::debug!(
            room_id,
            can_send = limits.can_send(),
            max_chars = limits.max_chars,
            known = max_len.is_some(),
            "live danmaku send limits"
        );
        *self.target.borrow_mut() = Target::Live { room_id };
        self.limits.set(limits);
        self.style.set(Style::default());
        let max = i32::try_from(limits.max_chars).unwrap_or(i32::MAX);
        if self.entry.max_length() != max {
            self.entry.set_max_length(max);
        }
        if !limits.can_send() {
            // Same as `apply_target`: keep focus and hold balanced.
            self.release_focus();
            self.set_held(false);
            self.allow_focus(false);
        }
        self.entry.set_sensitive(limits.can_send());
        self.sync_placeholder();
        self.sync_entry_state();
    }

    /// Toggles and the button's swatch follow `style`.
    fn sync_style(&self) {
        let style = self.style.get();
        self.syncing.set(true);
        for (mode, b) in &self.mode_buttons {
            b.set_active(*mode == style.mode);
        }
        for (size, b) in &self.size_buttons {
            b.set_active(*size == style.size);
        }
        for (color, b) in &self.color_buttons {
            b.set_active(*color == style.color);
        }
        self.syncing.set(false);
    }

    fn sync_placeholder(&self) {
        let left = self.cooldown.get().remaining_secs(Instant::now());
        let text = placeholder(&self.limits.get(), left);
        if self.entry.placeholder_text().as_deref() != Some(text.as_str()) {
            self.entry.set_placeholder_text(Some(&text));
        }
    }

    /// Focus the entry (Enter on the player). `false` when it cannot take
    /// focus (sending blocked).
    pub fn focus(&self) -> bool {
        if !self.entry.is_sensitive() {
            return false;
        }
        self.allow_focus(true);
        if !self.entry.grab_focus() {
            // Just shown with the OSD: try again once it is mapped; if that
            // fails too, drop focusability again.
            let entry = self.entry.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(entry) = entry.upgrade()
                    && !entry.grab_focus()
                {
                    entry.set_can_focus(false);
                }
            });
        }
        true
    }

    /// The window focus is inside the entry.
    pub fn has_focus(&self) -> bool {
        entry_has_focus(&self.entry)
    }

    /// Focus back to the player (Esc, after a send); the text stays.
    pub fn release_focus(&self) {
        if self.has_focus()
            && let Some(window) = self.window()
        {
            gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        }
        self.allow_focus(false);
        self.set_held(false);
        self.sync_entry_state();
    }

    pub(crate) fn can_send(&self) -> bool {
        self.limits.get().can_send() && self.alive.get()
    }

    fn sync_entry_state(&self) {
        let focused = self.has_focus();
        let sending = self.sending.get();
        set_class(&self.entry_wrap, "bilinux-dm-focused", focused && !sending);
        set_class(&self.entry_wrap, "bilinux-dm-sending", sending);
        set_class(
            &self.entry_wrap,
            "bilinux-dm-disabled",
            !self.limits.get().can_send(),
        );
        let want_cursor = (self.limits.get().can_send() && !sending).then_some("text");
        if self.entry_wrap.cursor().and_then(|c| c.name()).as_deref() != want_cursor {
            self.entry_wrap.set_cursor_from_name(want_cursor);
        }
        let text = self.entry.text();
        let show = focused && !text.is_empty();
        if show {
            let value = format!("{}/{}", text.chars().count(), self.limits.get().max_chars);
            if self.count_label.label().as_str() != value {
                self.count_label.set_label(&value);
            }
        }
        if self.count_label.get_visible() != show {
            self.count_label.set_visible(show);
        }
    }

    pub(crate) fn set_compose(&self, popover: &gtk4::Popover, narrow: bool) {
        let in_compose = self.compose.borrow().is_some();
        if in_compose == narrow {
            return;
        }
        self.release_focus();
        if narrow {
            self.entry_slot.remove_overlay(&self.entry_wrap);
            popover.set_child(Some(&crate::controls::popover_focus_host(&self.entry_wrap)));
            *self.compose.borrow_mut() = Some(popover.downgrade());
        } else {
            popover.popdown();
            if let Some(host) = self.entry_wrap.parent().and_downcast::<gtk4::Stack>() {
                host.remove(&self.entry_wrap);
            }
            popover.set_child(None::<&gtk4::Widget>);
            self.entry_slot.add_overlay(&self.entry_wrap);
            self.compose.borrow_mut().take();
        }
    }

    pub(crate) fn close_compose(&self) {
        let popover = self.compose.borrow().as_ref().and_then(|p| p.upgrade());
        if let Some(popover) = popover {
            popover.popdown();
        }
    }

    pub(crate) fn set_entry_layout(
        &self,
        fullscreen: bool,
        two_row: bool,
        compact: bool,
        narrow: bool,
    ) {
        let expand = two_row && !narrow;
        let width = if expand {
            120
        } else if fullscreen && !narrow {
            280
        } else if compact && !narrow {
            160
        } else {
            220
        };
        self.entry_max_width.set(if expand { 360 } else { width });
        let height = if fullscreen && !narrow { 40 } else { 32 };
        if self.entry_wrap.height_request() != height {
            self.entry_wrap.set_height_request(height);
        }
        if self.entry_slot.height_request() != height {
            self.entry_slot.set_height_request(height);
        }
        if self.entry_wrap.width_request() != width {
            self.entry_wrap.set_width_request(width);
        }
        if self.entry_slot.width_request() != width {
            self.entry_slot.set_width_request(width);
        }
        if self.entry_slot.get_visible() == narrow {
            self.entry_slot.set_visible(!narrow);
        }
        if self.root.get_visible() == narrow {
            self.root.set_visible(!narrow);
        }
        if self.entry_slot.hexpands() != expand {
            self.entry_slot.set_hexpand(expand);
        }
        if self.root.hexpands() != expand {
            self.root.set_hexpand(expand);
        }
    }

    pub(crate) fn borrow_style_content(&self) -> gtk4::Box {
        self.popdown();
        if let Some(host) = self.style_content.parent().and_downcast::<gtk4::Stack>() {
            host.remove(&self.style_content);
        }
        self.popover.set_child(None::<&gtk4::Widget>);
        self.style_content.clone()
    }

    pub(crate) fn restore_style_content(&self) {
        if self
            .popover
            .child()
            .and_downcast::<gtk4::Stack>()
            .is_some_and(|host| self.style_content.parent().as_ref() == Some(host.upcast_ref()))
        {
            return;
        }
        if let Some(parent) = self.style_content.parent().and_downcast::<gtk4::Box>() {
            parent.remove(&self.style_content);
        } else if let Some(parent) = self.style_content.parent().and_downcast::<gtk4::Stack>() {
            parent.remove(&self.style_content);
        }
        self.popover
            .set_child(Some(&crate::controls::popover_focus_host(
                &self.style_content,
            )));
    }

    pub(crate) fn style_text(&self) -> String {
        let style = self.style.get();
        let mode = match style.mode {
            DmMode::Scroll => "滚动",
            DmMode::Top => "顶部",
            DmMode::Bottom => "底部",
        };
        let size = if style.size == SIZE_SMALL {
            "小"
        } else {
            "标准"
        };
        format!("{mode} · {size}")
    }

    pub fn is_open(&self) -> bool {
        self.popover.is_visible()
    }

    pub fn popdown(&self) {
        self.popover.popdown();
    }

    fn window(&self) -> Option<gtk4::Window> {
        self.entry
            .root()
            .and_then(|r| r.downcast::<gtk4::Window>().ok())
    }

    /// Entry `activate`.
    fn send(self: &Rc<Self>) {
        if !self.alive.get() || self.sending.get() {
            return;
        }
        let limits = self.limits.get();
        if !limits.can_send() {
            return;
        }
        let Some(msg) = message(self.entry.text().as_str()) else {
            return;
        };
        let left = self.cooldown.get().remaining_secs(Instant::now());
        if left > 0 {
            (self.toast)(&format!("{left} 秒后可以再发"));
            return;
        }
        let Some(layer) = self.layer.upgrade() else {
            return;
        };
        let target = self.target.borrow().clone();
        let (aid, cid, mid_hash) = match target {
            Target::Unset => return,
            Target::Live { room_id } => {
                self.send_live(room_id, msg);
                return;
            }
            Target::Vod { aid, cid, rights } => {
                let hash = rights
                    .as_ref()
                    .map(|r| r.login_mid_hash.clone())
                    .unwrap_or_default();
                (aid, cid, hash)
            }
        };
        // The position on screen when Enter was pressed: both the post's
        // `progress` and the local copy's time.
        let progress = progress_ms(layer.send_position_s());
        let style = self.style.get().clamp(&limits);
        let rnd = self.rnd.get();
        self.rnd.set(rnd.wrapping_add(1));
        let chars = msg.chars().count();
        tracing::debug!(
            cid,
            mode = style.mode.code(),
            chars,
            progress_ms = progress,
            rnd,
            "danmaku send requested"
        );
        self.sending.set(true);
        self.entry.set_editable(false);
        self.sync_entry_state();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let posted_msg = msg.clone();
            let result = crate::runtime::spawn(async move {
                client
                    .post_danmaku(&DmPost {
                        aid,
                        cid,
                        msg: &posted_msg,
                        progress_ms: progress,
                        color: style.color,
                        fontsize: style.size,
                        mode: style.mode,
                        rnd,
                    })
                    .await
            })
            .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.alive.get() {
                return;
            }
            this.sending.set(false);
            this.entry.set_editable(true);
            this.sync_entry_state();
            match result {
                Ok(Ok(reply)) => {
                    tracing::info!(
                        cid,
                        mode = style.mode.code(),
                        chars,
                        dmid = reply.dmid,
                        visible = reply.visible,
                        rewritten = !reply.dm_content.is_empty(),
                        "danmaku posted"
                    );
                    let text = if reply.dm_content.is_empty() {
                        msg
                    } else {
                        reply.dm_content
                    };
                    let item = own_item(reply.dmid, progress, style, text, mid_hash);
                    let shown_on = this.layer.upgrade().map(|layer| {
                        let inserted = layer.insert_own(cid, item);
                        tracing::debug!(cid, dmid = reply.dmid, inserted, "own danmaku inserted");
                        layer.is_enabled()
                    });
                    this.entry.set_text("");
                    this.release_focus();
                    this.close_compose();
                    this.start_cooldown(limits.cooldown);
                    if shown_on == Some(false) {
                        (this.toast)("已发送（弹幕已关闭）");
                    }
                }
                Ok(Err(e)) => {
                    let code = match &e {
                        bili_api::Error::Api { code, .. } => *code,
                        _ => 0,
                    };
                    tracing::warn!(
                        cid,
                        mode = style.mode.code(),
                        chars,
                        code,
                        "danmaku post failed"
                    );
                    (this.toast)(&error_text(&e));
                }
                Err(e) => {
                    tracing::warn!(cid, error = %e, "danmaku post task failed");
                    (this.toast)(UNKNOWN_TEXT);
                }
            }
        });
    }

    /// Live post: no local insert (the websocket echo shows it), no
    /// cooldown. Success clears the entry and hands focus back; failure
    /// keeps the text and toasts why.
    fn send_live(self: &Rc<Self>, room_id: u64, msg: String) {
        let chars = msg.chars().count();
        tracing::debug!(room_id, chars, "live danmaku send requested");
        self.sending.set(true);
        self.entry.set_editable(false);
        self.sync_entry_state();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = crate::runtime::spawn(async move {
                client
                    .live_send_danmaku(&LiveDmPost { room_id, msg: &msg })
                    .await
            })
            .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.alive.get() {
                return;
            }
            this.sending.set(false);
            this.entry.set_editable(true);
            this.sync_entry_state();
            match result {
                Ok(Ok(reply)) => {
                    tracing::info!(
                        room_id,
                        chars,
                        has_id = reply.id_str.is_some(),
                        "live danmaku posted"
                    );
                    this.entry.set_text("");
                    this.release_focus();
                    this.close_compose();
                    let shown = this.layer.upgrade().map(|layer| layer.is_enabled());
                    if shown == Some(false) {
                        (this.toast)("已发送（弹幕已关闭）");
                    }
                }
                Ok(Err(e)) => {
                    let (code, soft) = match &e {
                        bili_api::Error::Api { code, .. } => (*code, *code == 0),
                        _ => (0, false),
                    };
                    // Soft-failure messages are fixed server codes, but a
                    // server message is still kept out of the log line.
                    tracing::warn!(room_id, chars, code, soft, "live danmaku post failed");
                    (this.toast)(&live_error_text(&e));
                }
                Err(e) => {
                    tracing::warn!(room_id, error = %e, "live danmaku post task failed");
                    (this.toast)(UNKNOWN_TEXT);
                }
            }
        });
    }

    /// Countdown in the placeholder, one update per second, only while the
    /// cooldown lasts.
    fn start_cooldown(self: &Rc<Self>, length: Duration) {
        let mut cd = self.cooldown.get();
        cd.start(Instant::now(), length);
        self.cooldown.set(cd);
        self.sync_placeholder();
        if let Some(id) = self.cooldown_id.borrow_mut().take() {
            id.remove();
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_secs(1), move || {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // Hidden OSD: no widget update (the map handler catches up).
            if this.entry.is_mapped() {
                this.sync_placeholder();
            }
            if this.cooldown.get().remaining_secs(Instant::now()) == 0 {
                this.cooldown_id.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        *self.cooldown_id.borrow_mut() = Some(id);
    }

    /// Capability removed while the page/controls survive (Archive -> PGC).
    /// Release the hold before teardown, clear the draft/target and ensure
    /// that detached popovers cannot regain automatic focus.
    pub fn detach(&self) {
        self.popdown();
        self.release_focus();
        self.set_held(false);
        self.allow_focus(false);
        self.entry.set_text("");
        *self.target.borrow_mut() = Target::Unset;
        self.target_gen.set(self.target_gen.get().wrapping_add(1));
        self.teardown();
    }

    /// Page teardown: no timer, no late reply handling. A hold still held
    /// is dropped with the controls.
    pub fn teardown(&self) {
        self.alive.set(false);
        if let Some(id) = self.entry_position_handler.borrow_mut().take() {
            self.entry_slot.disconnect(id);
        }
        if let Some(id) = self.cooldown_id.borrow_mut().take() {
            id.remove();
        }
        self.popdown();
        self.close_compose();
        self.release_focus();
        self.restore_style_content();
        self.compose.borrow_mut().take();
    }
}

/// The window focus is `entry` or inside it.
fn entry_has_focus(entry: &gtk4::Entry) -> bool {
    entry
        .root()
        .and_then(|r| r.downcast::<gtk4::Window>().ok())
        .and_then(|w| gtk4::prelude::GtkWindowExt::focus(&w))
        .is_some_and(|f| f == *entry.upcast_ref::<gtk4::Widget>() || f.is_ancestor(entry))
}

fn set_class(widget: &impl IsA<gtk4::Widget>, class: &str, active: bool) {
    if widget.has_css_class(class) == active {
        return;
    }
    if active {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs Xvfb, isolated BILINUX_CONFIG_DIR and XDG_RUNTIME_DIR"]
    fn osd_sender_five_states_compose_and_style() {
        gtk4::test_synced(|| {
            libadwaita::init().expect("adw");
            let pump = || {
                while glib::MainContext::default().iteration(false) {}
            };
            let (controls, window, layer) = crate::controls::osd_test_controls(false);
            controls.set_danmaku(layer.clone());
            controls.add_danmaku_sender(
                Client::new(bili_api::ClientConfig::default()).expect("client"),
                Rc::new(|_| {}),
            );
            let sender = controls.test_sender().expect("sender");
            sender.set_target(1, 1, RightsSource::LoggedOut);
            assert!(!sender.entry.is_sensitive());
            assert!(sender.entry_wrap.has_css_class("bilinux-dm-disabled"));
            assert_eq!(
                sender.entry.placeholder_text().as_deref(),
                Some(REASON_LOGGED_OUT)
            );
            // In-memory rights only. No credentials and no post are needed for UI states.
            sender.limits.set(limits(true, None));
            sender.entry.set_sensitive(true);
            sender.style_button.set_sensitive(true);
            sender.entry.set_max_length(100);
            sender.sync_entry_state();
            assert_eq!(sender.entry_wrap.height_request(), 32);
            assert_eq!(sender.entry.valign(), gtk4::Align::Center);
            assert!(!sender.count_label.is_visible());
            assert!(!sender.entry_wrap.has_css_class("bilinux-dm-focused"));
            window.present();
            pump();
            assert_eq!(
                controls.on_key(gtk4::gdk::Key::Return, gtk4::gdk::ModifierType::empty()),
                glib::Propagation::Stop
            );
            pump();
            sender.entry.set_text("测试🙂");
            pump();
            assert!(sender.has_focus());
            let wrap_h = sender.entry_wrap.height();
            assert!(wrap_h > 0);
            let bounds = sender
                .entry
                .compute_bounds(&sender.entry_wrap)
                .expect("entry bounds");
            assert!(
                bounds.y() > 0.0 && bounds.y() + bounds.height() < wrap_h as f32,
                "entry must stay vertically centered inside entry_wrap: {bounds:?} in {wrap_h}px"
            );
            assert!(sender.entry_wrap.has_css_class("bilinux-dm-focused"));
            assert_eq!(sender.count_label.label().as_str(), "3/100");
            assert!(sender.count_label.is_visible());
            sender.sending.set(true);
            sender.entry.set_editable(false);
            sender.sync_entry_state();
            assert!(sender.entry_wrap.has_css_class("bilinux-dm-sending"));
            assert!(!sender.entry_wrap.has_css_class("bilinux-dm-focused"));
            assert!(!sender.entry.is_editable());
            sender.sending.set(false);
            sender.entry.set_editable(true);
            sender.sync_entry_state();
            sender.start_cooldown(Duration::from_secs(2));
            assert_eq!(
                sender.entry.placeholder_text().as_deref(),
                Some("2 秒后可以再发")
            );
            assert!(sender.entry.is_editable());
            sender.release_focus();
            pump();
            assert!(!sender.count_label.is_visible());
            assert!(!sender.entry.can_focus());
            window.set_default_size(500, 420);
            let deadline = Instant::now() + Duration::from_secs(2);
            while sender.compose.borrow().is_none() && Instant::now() < deadline {
                pump();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(sender.compose.borrow().is_some(), "narrow reuses the entry");
            assert!(
                !sender.root.is_visible() && !sender.entry_slot.is_visible(),
                "narrow hides the empty bar slot"
            );
            assert_eq!(
                sender.entry.text().as_str(),
                "测试🙂",
                "reparent preserves draft"
            );
            controls.on_key(gtk4::gdk::Key::Return, gtk4::gdk::ModifierType::empty());
            pump();
            assert!(sender.has_focus());
            let compose = sender
                .compose
                .borrow()
                .as_ref()
                .and_then(|p| p.upgrade())
                .expect("compose");
            assert!(compose.is_visible());
            assert!(sender.entry_wrap.is_ancestor(&compose));
            assert_eq!(
                controls.on_key(gtk4::gdk::Key::Escape, gtk4::gdk::ModifierType::empty()),
                glib::Propagation::Stop
            );
            pump();
            assert!(!compose.is_visible());
            assert!(!sender.has_focus());
            assert_eq!(sender.entry.text().as_str(), "测试🙂");
            assert_eq!(sender.popover.width_request(), 340);
            assert_eq!(sender.style_button.direction(), gtk4::ArrowType::Up);
            assert_eq!(sender.color_buttons.len(), 14);
            for (_, button) in &sender.color_buttons {
                assert_eq!(button.width_request(), 24);
                assert_eq!(button.height_request(), 24);
                assert!(button.has_css_class("bilinux-dm-swatch"));
                assert!(!button.is_focusable());
            }
            let color_row = sender
                .style_content
                .last_child()
                .and_downcast::<gtk4::Box>()
                .expect("color row");
            let grid = color_row
                .last_child()
                .and_downcast::<gtk4::Grid>()
                .expect("grid");
            assert_eq!(grid.column_spacing(), 12);
            assert_eq!(grid.row_spacing(), 8);
            assert!(grid.child_at(6, 1).is_some());
            assert!(grid.child_at(7, 1).is_none());
            // Both mode/colour restrictions omit numerical account levels.
            sender.apply_target(
                1,
                1,
                Some(DmRights {
                    level: Some(1),
                    permission: Some("10000".into()),
                    ..Default::default()
                }),
                false,
            );
            for (_, button) in &sender.mode_buttons {
                if let Some(tooltip) = button.tooltip_text() {
                    assert!(!tooltip.chars().any(|c| c.is_ascii_digit()));
                }
            }
            for (color, button) in &sender.color_buttons {
                if *color != WHITE && !button.is_sensitive() {
                    assert_eq!(
                        button.tooltip_text().as_deref(),
                        Some("当前等级不能发彩色弹幕")
                    );
                }
            }
            // The style stack temporarily borrows the exact same content, then returns it.
            sender.limits.set(limits(true, None));
            let more = controls.test_more();
            more.test_open_style(&sender);
            pump();
            assert!(sender.popover.child().is_none());
            assert!(sender.style_content.parent().is_some());
            more.popdown();
            pump();
            assert!(more.test_is_main());
            assert!(sender.style_content.is_ancestor(&sender.popover));
            let weak = Rc::downgrade(&sender);
            controls.teardown();
            assert!(sender.cooldown_id.borrow().is_none());
            drop(sender);
            drop(more);
            drop(controls);
            layer.teardown();
            window.destroy();
            pump();
            assert!(
                weak.upgrade().is_none(),
                "compose and style callbacks are weak"
            );

            let (controls, window, layer) = crate::controls::osd_test_controls(true);
            controls.set_danmaku(layer.clone());
            controls.add_danmaku_sender(
                Client::new(bili_api::ClientConfig::default()).expect("client"),
                Rc::new(|_| {}),
            );
            controls.set_live_danmaku_target(1);
            let sender = controls.test_sender().expect("live sender");
            assert!(!sender.style_button.get_visible());
            assert_eq!(sender.entry.max_length(), 20);
            sender.limits.set(live_limits(true, Some(20)));
            sender.entry.set_sensitive(true);
            window.present();
            pump();
            controls.on_key(gtk4::gdk::Key::Return, gtk4::gdk::ModifierType::empty());
            pump();
            sender.entry.set_text("直播测试");
            pump();
            assert_eq!(sender.count_label.label().as_str(), "4/20");
            assert!(sender.cooldown_id.borrow().is_none());
            controls.teardown();
            layer.teardown();
            window.destroy();
            pump();
        });
    }

    #[test]
    fn rights_wait_for_the_open_only_with_progress() {
        assert_eq!(rights_plan(false, true), RightsPlan::LoggedOut);
        assert_eq!(rights_plan(false, false), RightsPlan::LoggedOut);
        assert_eq!(rights_plan(true, true), RightsPlan::WithOpen);
        assert_eq!(rights_plan(true, false), RightsPlan::Deferred);
    }

    fn rights(level: i64, permission: &str) -> DmRights {
        DmRights {
            level: Some(level),
            permission: Some(permission.to_owned()),
            block_time: 0,
            login_mid_hash: String::new(),
        }
    }

    fn lim(level: i64, permission: &str) -> Limits {
        limits(true, Some(&rights(level, permission)))
    }

    #[test]
    fn logged_out_cannot_send() {
        let l = limits(false, None);
        assert_eq!(l.blocked, Some("登录后发弹幕"));
        assert!(!l.assumed);
        assert_eq!(
            limits(false, Some(&rights(6, "10000"))).blocked,
            Some("登录后发弹幕")
        );
    }

    #[test]
    fn level_zero_banned_and_muted_cannot_send() {
        assert_eq!(lim(0, "10000").blocked, Some("答题转正后才能发弹幕"));
        let banned = DmRights {
            block_time: 1_700_000_000,
            ..rights(5, "10000")
        };
        assert_eq!(limits(true, Some(&banned)).blocked, Some("账号封禁中"));
        assert_eq!(lim(4, "").blocked, Some("已被禁言"));
        assert_eq!(lim(4, " , ").blocked, Some("已被禁言"));
        assert_eq!(lim(4, "10000,9999").blocked, Some("已被禁言"));
        assert_eq!(lim(4, "9999").max_chars, 20);
        assert_eq!(lim(4, "9999").cooldown, Duration::from_secs(10));
    }

    #[test]
    fn roles_give_length_and_cooldown() {
        let row = |l: Limits| (l.blocked, l.max_chars, l.cooldown.as_secs());
        assert_eq!(row(lim(3, "5000")), (None, 20, 10));
        assert_eq!(row(lim(3, "10000")), (None, 100, 5));
        assert_eq!(row(lim(3, "10000,1001")), (None, 100, 5));
        for vip in ["30000", "25000", "10000,30000"] {
            assert_eq!(row(lim(3, vip)), (None, 100, 1), "{vip}");
        }
        for adv in ["20000", "32000", "31300", "5000,20000"] {
            assert_eq!(row(lim(3, adv)), (None, 100, 1), "{adv}");
        }
        assert_eq!(role("5000,30000"), Role::Vip, "highest role wins");
    }

    #[test]
    fn levels_gate_modes_colour_and_length() {
        let lv1 = lim(1, "10000");
        assert_eq!(
            (lv1.max_chars, lv1.top_bottom, lv1.color),
            (20, false, false)
        );
        assert_eq!(lim(1, "30000").max_chars, 20, "Lv1 caps every role");
        let lv2 = lim(2, "10000");
        assert_eq!(
            (lv2.max_chars, lv2.top_bottom, lv2.color),
            (100, false, true)
        );
        let lv3 = lim(3, "10000");
        assert_eq!((lv3.top_bottom, lv3.color), (true, true));
        let lv6 = lim(6, "10000");
        assert_eq!(
            (lv6.top_bottom, lv6.color, lv6.assumed),
            (true, true, false)
        );
    }

    #[test]
    fn missing_rights_are_permissive() {
        let none = limits(true, None);
        assert_eq!(none.blocked, None);
        assert_eq!(
            (
                none.max_chars,
                none.cooldown.as_secs(),
                none.top_bottom,
                none.color
            ),
            (100, 5, true, true)
        );
        assert!(none.assumed);
        let no_level = DmRights {
            level: None,
            ..rights(0, "5000")
        };
        let l = limits(true, Some(&no_level));
        assert_eq!(
            (l.blocked, l.max_chars, l.top_bottom, l.assumed),
            (None, 20, true, true)
        );
        let no_perm = DmRights {
            permission: None,
            ..rights(2, "")
        };
        let l = limits(true, Some(&no_perm));
        assert_eq!(
            (l.blocked, l.max_chars, l.top_bottom, l.color),
            (None, 100, false, true)
        );
        assert!(l.assumed);
    }

    #[test]
    fn style_clamps_to_limits() {
        let fancy = Style {
            mode: DmMode::Top,
            color: 0xFE0302,
            size: SIZE_SMALL,
        };
        let lv1 = fancy.clamp(&lim(1, "10000"));
        assert_eq!(
            (lv1.mode, lv1.color, lv1.size),
            (DmMode::Scroll, WHITE, SIZE_SMALL)
        );
        let lv2 = fancy.clamp(&lim(2, "10000"));
        assert_eq!((lv2.mode, lv2.color), (DmMode::Scroll, 0xFE0302));
        assert_eq!(fancy.clamp(&lim(3, "10000")), fancy);
        assert_eq!(Style::default().mode, DmMode::Scroll);
        assert_eq!(PRESET_COLORS[0], WHITE);
    }

    #[test]
    fn cooldown_counts_whole_seconds_up() {
        let t0 = Instant::now();
        let mut cd = Cooldown::default();
        assert_eq!(cd.remaining_secs(t0), 0);
        cd.start(t0, Duration::from_secs(5));
        assert_eq!(cd.remaining_secs(t0), 5);
        assert_eq!(cd.remaining_secs(t0 + Duration::from_millis(100)), 5);
        assert_eq!(cd.remaining_secs(t0 + Duration::from_millis(4001)), 1);
        assert_eq!(cd.remaining_secs(t0 + Duration::from_secs(5)), 0);
        assert_eq!(cd.remaining_secs(t0 + Duration::from_secs(9)), 0);
    }

    #[test]
    fn message_progress_and_placeholder() {
        assert_eq!(message("  \n "), None);
        assert_eq!(message(" a\nb \r"), Some("a b".to_owned()));
        assert_eq!(progress_ms(12.3456), 12_346);
        assert_eq!(progress_ms(-1.0), 0);
        assert_eq!(progress_ms(f64::NAN), 0);
        let ok = lim(3, "10000");
        assert_eq!(placeholder(&ok, 0), PLACEHOLDER);
        assert_eq!(placeholder(&ok, 4), "4 秒后可以再发");
        assert_eq!(placeholder(&lim(0, "10000"), 4), "答题转正后才能发弹幕");
    }

    #[test]
    fn own_item_takes_style_and_flags() {
        let style = Style {
            mode: DmMode::Bottom,
            color: 0x89D5FF,
            size: SIZE_SMALL,
        };
        let d = own_item(
            9_007_199_254_740_993,
            61_234,
            style,
            "hi".into(),
            "d2b24dbe".into(),
        );
        assert_eq!(d.id, 9_007_199_254_740_993);
        assert_eq!(
            (d.time_ms, d.kind, d.color, d.size),
            (61_234, Kind::Bottom, 0x89D5FF, 18)
        );
        assert_eq!(
            (d.weight, d.own, d.mid_hash.as_str()),
            (10, true, "d2b24dbe")
        );
    }

    #[test]
    fn errors_become_toasts() {
        use bili_api::Error;
        let api = |code, message: &str| Error::Api {
            op: "dm_post",
            code,
            message: message.to_owned(),
        };
        assert_eq!(error_text(&api(36703, "发送频率过快")), "发送频率过快");
        assert_eq!(error_text(&api(36715, "  ")), "发送失败，未知错误");
        assert_eq!(
            error_text(&Error::RiskVerification { op: "dm_post" }),
            "收到神秘力量干扰，请稍后再试"
        );
        assert_eq!(error_text(&Error::NotLoggedIn), "请先登录");
        assert_eq!(
            error_text(&Error::CsrfInvalid { op: "dm_post" }),
            "登录已过期，请重新登录"
        );
        assert_eq!(
            error_text(&Error::Decode {
                op: "dm_post",
                detail: "x".into()
            }),
            "发送失败，未知错误"
        );
    }

    #[test]
    fn live_limits_block_logged_out_and_fall_back_to_20() {
        let out = live_limits(false, Some(40));
        assert_eq!(out.blocked, Some("登录后发弹幕"));
        assert_eq!(placeholder(&out, 0), "登录后发弹幕");
        let known = live_limits(true, Some(40));
        assert_eq!((known.blocked, known.max_chars), (None, 40));
        assert_eq!(placeholder(&known, 0), PLACEHOLDER);
        assert_eq!(live_limits(true, None).max_chars, 20);
        assert_eq!(live_limits(true, Some(0)).max_chars, 20);
        let l = live_limits(true, Some(30));
        assert_eq!(
            (l.cooldown, l.top_bottom, l.color, l.assumed),
            (Duration::ZERO, false, false, false)
        );
        assert_eq!(Style::default().clamp(&l), Style::default());
    }

    #[test]
    fn live_soft_failures_become_chinese_toasts() {
        use bili_api::Error;
        let api = |code, message: &str| Error::Api {
            op: "live_dm_send",
            code,
            message: message.to_owned(),
        };
        let same = "发送太快或内容重复，请稍后再试";
        assert_eq!(live_error_text(&api(0, "msg in 1s")), same);
        assert_eq!(live_error_text(&api(0, " msg repeat ")), same);
        assert_eq!(
            live_error_text(&api(0, "max limit")),
            "房间弹幕太多，请稍后再试"
        );
        assert_eq!(live_error_text(&api(0, "k")), "含有主播屏蔽的词");
        assert_eq!(live_error_text(&api(0, "u")), "你已被主播屏蔽");
        assert_eq!(live_error_text(&api(0, "fire")), "发送失败，请稍后再试");
        assert_eq!(live_error_text(&api(0, "你被禁言啦")), "你被禁言啦");
        assert_eq!(
            live_error_text(&api(10031, "您发送弹幕的频率过快")),
            "您发送弹幕的频率过快"
        );
        // Short codes only count as soft failures (code 0).
        assert_eq!(live_error_text(&api(-400, "k")), "k");
        assert_eq!(live_error_text(&Error::NotLoggedIn), "请先登录");
        assert_eq!(
            live_error_text(&Error::RiskVerification { op: "live_dm_send" }),
            "收到神秘力量干扰，请稍后再试"
        );
    }

    /// Diagnostic (not acceptance): the GTK behaviour the entry's focus
    /// gating relies on. `can_focus(false)` keeps the entry out of
    /// automatic focus moves; enabling it lets an explicit grab in.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn entry_stays_out_of_automatic_focus() {
        gtk4::init().expect("display");
        let pump = || {
            let ctx = glib::MainContext::default();
            while ctx.iteration(false) {}
        };
        let entry = gtk4::Entry::builder()
            .focusable(false)
            .can_focus(false)
            .build();
        let other = gtk4::Button::with_label("x");
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        row.append(&entry);
        row.append(&other);
        let window = gtk4::Window::builder().child(&row).build();
        window.present();
        pump();
        assert!(!entry_has_focus(&entry), "initial focus");
        for _ in 0..4 {
            window.child_focus(gtk4::DirectionType::TabForward);
            pump();
            assert!(!entry_has_focus(&entry), "tab focus");
        }
        assert!(!entry.grab_focus(), "grab while gated");
        entry.set_can_focus(true);
        assert!(entry.grab_focus(), "explicit grab");
        pump();
        assert!(entry_has_focus(&entry));
        gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        entry.set_can_focus(false);
        pump();
        window.child_focus(gtk4::DirectionType::TabForward);
        pump();
        assert!(!entry_has_focus(&entry), "gated again");
        window.destroy();
    }

    #[test]
    fn dm_rights_from_pgc_player_info_maps_levels_and_roles() {
        use crate::vod::playback::tests::{LocalMock, run, season_body};
        use bili_api::pgc::PgcId;

        let server = LocalMock::new(vec![("/pgc/view/web/season", vec![season_body()])]);
        let target = run(server.client().pgc_season(PgcId::Episode(3001)))
            .expect("season")
            .media_target(3001)
            .expect("target");
        let pgc_info = PgcPlayerInfo {
            target,
            tracks: Vec::new(),
            chapters: Vec::new(),
            level: Some(5),
            permission: Some("10000,1001".to_owned()),
            block_time: 0,
            login_mid_hash: "abc123".to_owned(),
        };
        let mapped = DmRights::from_pgc_player_info(&pgc_info);
        assert_eq!(mapped.level, Some(5));
        assert_eq!(mapped.permission.as_deref(), Some("10000,1001"));
        assert_eq!(mapped.block_time, 0);
        assert_eq!(mapped.login_mid_hash, "abc123");
        let lim = limits(true, Some(&mapped));
        assert_eq!(
            (
                lim.blocked,
                lim.max_chars,
                lim.cooldown.as_secs(),
                lim.top_bottom,
                lim.color,
                lim.assumed
            ),
            (None, 100, 5, true, true, false)
        );
    }
}
