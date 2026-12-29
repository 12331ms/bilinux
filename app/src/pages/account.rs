//! Account subpage: QR login, error / guest states, or the signed-in mine overview.
//!
//! Root of the mine destination `adw::NavigationView`. Reports login-state
//! changes so the shell can update the rail avatar and reload the feed.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use bili_api::{
    Client, FavFolderPage, HistoryPreview, NavInfo, NavStat, PollStatus, PreviewItem, Session,
    SessionStore, ToviewPreview, ToviewWatchState,
};
use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::subclass::prelude::*;
use gtk4::{graphene, gsk, prelude::*};
use libadwaita as adw;
use libadwaita::prelude::*;
use qrcode::QrCode;

use crate::cover_cache::CoverCache;
use crate::feed_model::format_views;
use crate::guest_mode::{self, GuestState};
use crate::runtime;
use crate::theme;
use crate::vod::{self, VodRequest};
use crate::widgets::bili_badge::LevelBadge;
use crate::widgets::history_card::DateSnapshot;
use crate::widgets::overview_tile::OverviewTile;

mod switcher;
use switcher::Switcher;

const QR_CANVAS_PX: usize = 240;
const QR_MIN_QUIET_MODULES: usize = 4;
const QR_CORNER_RADIUS: f32 = 12.0;
const AVATAR_PX: i32 = 72;
const EXP_BAR_WIDTH: i32 = 160;
const SHELF_MIN_STEP: f64 = 212.0;

/// Login state shared with the shell: the rail avatar and the feed
/// personalization depend on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginState {
    LoggedIn {
        uname: String,
        mid: i64,
        face: String,
    },
    LoggedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentitySwitchKind {
    Guest,
    Account,
    Logout,
}

pub enum Boot {
    LoggedIn(NavInfo),
    NeedQr,
    /// Guest mode flag is on: the keyring was not read, the client is
    /// logged out.
    Guest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccountErrorKind {
    Network,
    Keyring,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AccountError {
    pub(crate) kind: AccountErrorKind,
    pub(crate) detail: String,
}

impl AccountError {
    fn other(detail: impl Into<String>) -> Self {
        Self {
            kind: AccountErrorKind::Other,
            detail: detail.into(),
        }
    }
}

/// Shell-owned pieces the overview needs once the user is signed in.
pub struct MineHooks {
    pub cache: Rc<CoverCache>,
    pub toasts: adw::ToastOverlay,
    pub on_prepared: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>,
    pub on_open_space: Rc<dyn Fn(i64, String)>,
    pub on_open_follow: Rc<dyn Fn(i64)>,
    pub on_open_fans: Rc<dyn Fn(i64)>,
    pub on_open_later: Rc<dyn Fn()>,
    pub on_open_history: Rc<dyn Fn()>,
    pub on_open_fav: Rc<dyn Fn(i64, String)>,
    pub on_open_fav_folders: Rc<dyn Fn(i64)>,
    /// Reset navigation before publishing the new identity.
    pub on_identity_switch: Rc<dyn Fn(IdentitySwitchKind)>,
    pub tab_open: Option<crate::tab_open::TabOpenHooks>,
}

enum QrEvent {
    Ready { url: String },
    Waiting,
    Scanned,
    Expired,
    Success(Client, Session),
    Failed(AccountError),
}

mod login;
use login::LoginAttempt;
pub(crate) use login::bootstrap;

mod qr_paintable {
    use super::*;

    mod imp {
        use super::*;

        pub struct QrPaintable {
            pub(super) texture: OnceCell<gdk::Texture>,
        }

        #[glib::object_subclass]
        impl ObjectSubclass for QrPaintable {
            type ParentType = glib::Object;
            type Type = super::QrPaintable;
            const NAME: &'static str = "BilinuxQrPaintable";
            type Interfaces = (gdk::Paintable,);

            fn new() -> Self {
                Self {
                    texture: OnceCell::new(),
                }
            }
        }

        impl ObjectImpl for QrPaintable {}

        impl PaintableImpl for QrPaintable {
            fn intrinsic_width(&self) -> i32 {
                QR_CANVAS_PX as i32
            }

            fn intrinsic_height(&self) -> i32 {
                QR_CANVAS_PX as i32
            }

            fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
                let Some(texture) = self.texture.get() else {
                    return;
                };
                let Some(snapshot) = snapshot.downcast_ref::<gtk4::Snapshot>() else {
                    return;
                };
                if width <= 0.0 || height <= 0.0 {
                    return;
                }
                let rect = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
                let clip = gsk::RoundedRect::from_rect(rect, QR_CORNER_RADIUS);
                snapshot.push_rounded_clip(&clip);
                snapshot.append_scaled_texture(texture, gsk::ScalingFilter::Nearest, &rect);
                snapshot.pop();
            }
        }
    }

    glib::wrapper! {
        pub struct QrPaintable(ObjectSubclass<imp::QrPaintable>)
            @implements gdk::Paintable;
    }

    impl QrPaintable {
        pub fn new(texture: gdk::Texture) -> Self {
            let this: Self = glib::Object::new();
            this.imp()
                .texture
                .set(texture)
                .expect("qr texture set once");
            this
        }
    }
}

use qr_paintable::QrPaintable;

#[derive(Clone)]
struct Widgets {
    stack: gtk4::Stack,
    loading_spinner: gtk4::Spinner,
    qr_stack: gtk4::Stack,
    qr_spinner: gtk4::Spinner,
    qr_picture: gtk4::Picture,
    qr_cover: gtk4::Box,
    qr_scanned_box: gtk4::Box,
    qr_expired_box: gtk4::Box,
    qr_a11y_status: gtk4::Label,
    refresh_btn: gtk4::Button,
    avatar: adw::Avatar,
    name_label: gtk4::Label,
    level_badge: LevelBadge,
    exp_bar: gtk4::ProgressBar,
    exp_meta_label: gtk4::Label,
    account_card: gtk4::Box,
    exp_row: gtk4::Box,
    account_vsep: gtk4::Separator,
    account_hsep: gtk4::Separator,
    counts_row: gtk4::Box,
    dyn_btn: gtk4::Button,
    dyn_num_label: gtk4::Label,
    following_btn: gtk4::Button,
    following_num_label: gtk4::Label,
    follower_btn: gtk4::Button,
    follower_num_label: gtk4::Label,
    identity_btn: gtk4::Button,
    fav_slot: gtk4::Box,
    toview_slot: gtk4::Box,
    history_slot: gtk4::Box,
    picker: Switcher,
    add_btn: gtk4::Button,
    cancel_qr: gtk4::Button,
    cancel_error: gtk4::Button,
    logout_btn: gtk4::Button,
    enter_guest_btn: gtk4::Button,
    exit_guest_btn: gtk4::Button,
    error_status: adw::StatusPage,
    error_raw_label: gtk4::Label,
    details_btn: gtk4::Button,
    details_btn_label: gtk4::Label,
    details_chevron: gtk4::Image,
    details_revealer: gtk4::Revealer,
    retry_btn: gtk4::Button,
}

type OnLoginState = Rc<dyn Fn(LoginState)>;

struct AccountInner {
    widgets: Widgets,
    client: Client,
    qr_ttl: Duration,
    hooks: MineHooks,
    on_change: OnLoginState,
    poll_task: RefCell<Option<tokio::task::JoinHandle<()>>>,
    stat_task: RefCell<Option<tokio::task::AbortHandle>>,
    fav_task: RefCell<Option<tokio::task::AbortHandle>>,
    toview_task: RefCell<Option<tokio::task::AbortHandle>>,
    history_task: RefCell<Option<tokio::task::AbortHandle>>,
    nav_refresh_task: RefCell<Option<tokio::task::AbortHandle>>,
    pending_session: RefCell<Option<LoginAttempt>>,
    poll_serial: Cell<u64>,
    pending_logout: Cell<Option<i64>>,
    generation: Cell<u64>,
    opening: Cell<bool>,
    mapped: Cell<bool>,
    details_expanded: Cell<bool>,
    has_saved_accounts: Cell<bool>,
    mid: Cell<i64>,
    uname: RefCell<String>,
    avatar_url: RefCell<Option<String>>,
    following: Cell<i64>,
}

impl Drop for AccountInner {
    fn drop(&mut self) {
        self.bump();
        abort(&self.poll_task);
        self.abort_previews();
    }
}

/// Mine destination root. The shell holds this for the window lifetime
/// so in-flight preview tasks stay abortable without a widget-tree cycle.
pub struct AccountPage {
    nav_page: adw::NavigationPage,
    _inner: Rc<AccountInner>,
}

impl AccountPage {
    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    /// Adjust the displayed following count by `delta` (e.g. `-1` on unfollow,
    /// `+1` on undo) without re-fetching `nav_stat`. Clamped at 0.
    pub fn adjust_following(&self, delta: i32) {
        self._inner.adjust_following(delta);
    }
}

/// Build the account page and start its boot sequence. When `initial_nav`
/// matches the live session cookies, renders the profile and kicks off the
/// overview shelves immediately while refreshing `nav` in the background.
/// `on_change` fires on every login and logout (callers dedupe no-op
/// transitions).
pub fn build_page(
    client: Client,
    qr_ttl: Duration,
    on_change: OnLoginState,
    hooks: MineHooks,
    initial_nav: Option<NavInfo>,
) -> Rc<AccountPage> {
    let page = build_page_shell(client, qr_ttl, on_change, hooks);
    page._inner.start_initial(initial_nav);
    page
}

#[cfg(test)]
pub(crate) fn build_page_offline(
    client: Client,
    qr_ttl: Duration,
    on_change: OnLoginState,
    hooks: MineHooks,
) -> Rc<AccountPage> {
    build_page_shell(client, qr_ttl, on_change, hooks)
}

fn build_page_shell(
    client: Client,
    qr_ttl: Duration,
    on_change: OnLoginState,
    hooks: MineHooks,
) -> Rc<AccountPage> {
    crate::theme::install();
    crate::pages::home::install_css();

    let (widgets, bp_bin) = build_widgets();
    let inner = Rc::new(AccountInner {
        widgets,
        client,
        qr_ttl,
        hooks,
        on_change,
        poll_task: RefCell::new(None),
        stat_task: RefCell::new(None),
        fav_task: RefCell::new(None),
        toview_task: RefCell::new(None),
        history_task: RefCell::new(None),
        nav_refresh_task: RefCell::new(None),
        pending_session: RefCell::new(None),
        poll_serial: Cell::new(0),
        pending_logout: Cell::new(None),
        generation: Cell::new(0),
        opening: Cell::new(false),
        mapped: Cell::new(false),
        details_expanded: Cell::new(false),
        has_saved_accounts: Cell::new(false),
        mid: Cell::new(0),
        uname: RefCell::new(String::new()),
        avatar_url: RefCell::new(None),
        following: Cell::new(0),
    });

    bind_signals(&inner, &bp_bin);

    let toolbar = build_toolbar(&inner.widgets.stack, &inner.widgets.picker.button);
    let page = adw::NavigationPage::with_tag(&toolbar, "我的", "account");

    {
        let this = Rc::downgrade(&inner);
        page.connect_map(move |_| {
            if let Some(this) = this.upgrade() {
                this.mapped.set(true);
                this.sync_spinners();
                this.resume_qr_if_needed();
            }
        });
    }
    {
        let this = Rc::downgrade(&inner);
        page.connect_unmap(move |_| {
            if let Some(this) = this.upgrade() {
                this.mapped.set(false);
                this.abort_poll();
                this.sync_spinners();
            }
        });
    }
    // Popping (or covering) the page stops QR polling only. Preview
    // requests stay alive so returning from a player/space/fav page
    // still has the overview; they abort on destroy / logout.
    {
        let this = Rc::downgrade(&inner);
        page.connect_hidden(move |_| {
            if let Some(this) = this.upgrade() {
                this.abort_poll();
            }
        });
    }
    {
        // The mine dest is often unmapped (home is the startup child).
        // `hidden` aborts QR poll; `shown` resumes it so switching back
        // to 我的 is not stuck on a dead QR.
        let this = Rc::downgrade(&inner);
        page.connect_shown(move |_| {
            if let Some(this) = this.upgrade() {
                this.resume_qr_if_needed();
            }
        });
    }
    {
        let this = Rc::downgrade(&inner);
        page.connect_destroy(move |_| {
            if let Some(this) = this.upgrade() {
                this.mapped.set(false);
                this.bump();
                this.abort_poll();
                this.abort_previews();
                this.sync_spinners();
            }
        });
    }

    Rc::new(AccountPage {
        nav_page: page,
        _inner: inner,
    })
}

fn bind_signals(inner: &Rc<AccountInner>, bp_bin: &adw::BreakpointBin) {
    {
        let this = Rc::downgrade(inner);
        inner.widgets.add_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.widgets.picker.button.popdown();
                this.start_qr();
            }
        });
    }
    for button in [&inner.widgets.cancel_qr, &inner.widgets.cancel_error] {
        let this = Rc::downgrade(inner);
        button.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.cancel_add();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.logout_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.widgets.picker.button.popdown();
                this.confirm_logout();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.enter_guest_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.widgets.picker.button.popdown();
                this.confirm_enter_guest();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.exit_guest_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.confirm_exit_guest();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.retry_btn.connect_clicked(move |_| {
            let Some(this) = this.upgrade() else {
                return;
            };
            let retry = this.pending_session.borrow_mut().take();
            if let Some(mid) = this.pending_logout.get() {
                this.widgets.stack.set_visible_child_name("loading");
                this.sync_spinners();
                this.finish_logout(mid, None, this.client.config().clone());
            } else if let Some(login) = retry {
                this.begin_login(login);
            } else if this.mid.get() != 0 {
                this.start_qr();
            } else {
                this.start_boot();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.details_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.toggle_error_details();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.refresh_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.start_qr();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.identity_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.open_own_space();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.dyn_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.open_own_space();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.following_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.open_follow();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        inner.widgets.follower_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.open_fans();
            }
        });
    }
    {
        let this = Rc::downgrade(inner);
        bp_bin.connect_current_breakpoint_notify(move |bin| {
            if let Some(this) = this.upgrade() {
                this.apply_profile_narrow(bin.current_breakpoint().is_some());
            }
        });
    }
}

fn build_widgets() -> (Widgets, adw::BreakpointBin) {
    let loading_spinner = gtk4::Spinner::builder()
        .width_request(32)
        .height_request(32)
        .halign(gtk4::Align::Center)
        .build();
    let loading_inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(24)
        .margin_end(24)
        .build();
    loading_inner.append(&loading_spinner);
    loading_inner.append(
        &gtk4::Label::builder()
            .label("正在连接…")
            .css_classes([theme::QR_DESC, "dim-label"])
            .build(),
    );
    let loading_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&loading_inner)
        .build();

    let qr_spinner = gtk4::Spinner::builder()
        .width_request(32)
        .height_request(32)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .build();
    let qr_placeholder = gtk4::Box::builder()
        .width_request(QR_CANVAS_PX as i32)
        .height_request(QR_CANVAS_PX as i32)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes([theme::QR_PLACEHOLDER])
        .build();
    qr_placeholder.append(&qr_spinner);
    qr_spinner.set_hexpand(true);
    qr_spinner.set_vexpand(true);

    let qr_picture = gtk4::Picture::builder()
        .width_request(QR_CANVAS_PX as i32)
        .height_request(QR_CANVAS_PX as i32)
        .content_fit(gtk4::ContentFit::Contain)
        .can_shrink(false)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .alternative_text("登录二维码")
        .css_classes([theme::QR_BOX])
        .build();

    let qr_stack = gtk4::Stack::builder()
        .hhomogeneous(true)
        .vhomogeneous(true)
        .build();
    qr_stack.add_named(&qr_placeholder, Some("pending"));
    qr_stack.add_named(&qr_picture, Some("picture"));
    qr_stack.set_visible_child_name("pending");

    let qr_scanned_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    qr_scanned_box.append(
        &gtk4::Image::builder()
            .icon_name(crate::icons::SMARTPHONE)
            .pixel_size(32)
            .build(),
    );
    qr_scanned_box.append(
        &gtk4::Label::builder()
            .label("已扫码，请在手机上确认")
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .css_classes([theme::QR_COVER_LABEL])
            .build(),
    );

    let refresh_btn = gtk4::Button::builder()
        .label("刷新")
        .css_classes(["pill", "suggested-action"])
        .halign(gtk4::Align::Center)
        .build();
    let qr_expired_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    qr_expired_box.append(
        &gtk4::Label::builder()
            .label("二维码已过期")
            .css_classes([theme::QR_COVER_LABEL])
            .build(),
    );
    qr_expired_box.append(&refresh_btn);

    let qr_cover = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Fill)
        .css_classes([theme::QR_COVER])
        .visible(false)
        .build();
    let qr_cover_center = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .vexpand(true)
        .build();
    qr_cover_center.append(&qr_scanned_box);
    qr_cover_center.append(&qr_expired_box);
    qr_cover.append(&qr_cover_center);

    let qr_a11y_status = gtk4::Label::builder()
        .label("正在生成登录二维码")
        .accessible_role(gtk4::AccessibleRole::Status)
        .opacity(0.0)
        .can_target(false)
        .focusable(false)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .width_request(0)
        .height_request(0)
        .build();

    let qr_overlay = gtk4::Overlay::builder()
        .width_request(QR_CANVAS_PX as i32)
        .height_request(QR_CANVAS_PX as i32)
        .halign(gtk4::Align::Center)
        .margin_top(24)
        .build();
    qr_overlay.set_child(Some(&qr_stack));
    qr_overlay.add_overlay(&qr_cover);
    qr_overlay.add_overlay(&qr_a11y_status);

    let qr_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(24)
        .margin_end(24)
        .build();
    qr_box.append(
        &gtk4::Label::builder()
            .label("扫码登录")
            .justify(gtk4::Justification::Center)
            .css_classes([theme::QR_TITLE])
            .build(),
    );
    qr_box.append(
        &gtk4::Label::builder()
            .label("打开哔哩哔哩 App，扫描二维码登录")
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .margin_top(8)
            .css_classes([theme::QR_DESC, "dim-label"])
            .build(),
    );
    qr_box.append(&qr_overlay);
    qr_box.append(
        &gtk4::Label::builder()
            .label("登录信息会保存在系统密钥环中")
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .margin_top(16)
            .css_classes([theme::QR_FOOT, "dim-label"])
            .build(),
    );

    let cancel_qr = gtk4::Button::builder()
        .label("取消添加")
        .halign(gtk4::Align::Center)
        .margin_top(12)
        .css_classes(["flat"])
        .visible(false)
        .build();
    qr_box.append(&cancel_qr);

    let qr_clamp = adw::Clamp::builder()
        .maximum_size(360)
        .tightening_threshold(360)
        .valign(gtk4::Align::Center)
        .vexpand(true)
        .child(&qr_box)
        .build();
    let qr_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&qr_clamp)
        .build();

    let avatar = adw::Avatar::builder()
        .size(AVATAR_PX)
        .show_initials(true)
        .build();
    let name_label = gtk4::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes([theme::ACCOUNT_NAME])
        .build();
    let level_badge = LevelBadge::new(16);
    let name_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .build();
    name_row.append(&name_label);
    name_row.append(&level_badge);

    let exp_bar = gtk4::ProgressBar::builder()
        .width_request(EXP_BAR_WIDTH)
        .valign(gtk4::Align::Center)
        .halign(gtk4::Align::Start)
        .css_classes([theme::ACCOUNT_EXP_BAR])
        .build();
    // Fraction is written once in `apply_nav_header`. Do not pulse: a
    // pulsing bar would keep painting while the overview is idle.
    exp_bar.set_fraction(0.0);

    let exp_meta_label = gtk4::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["caption", "dim-label"])
        .build();
    let exp_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .build();
    exp_row.append(&exp_bar);
    exp_row.append(&exp_meta_label);

    let id_text = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(6)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .build();
    id_text.append(&name_row);
    id_text.append(&exp_row);

    let id_content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(16)
        .valign(gtk4::Align::Center)
        .build();
    id_content.append(&avatar);
    id_content.append(&id_text);

    let identity_btn = gtk4::Button::builder()
        .css_classes(["flat", theme::ACCOUNT_ID_BTN])
        .hexpand(true)
        .tooltip_text("进入我的空间")
        .child(&id_content)
        .build();

    let (dyn_btn, dyn_num_label) = stat_button("动态");
    let (following_btn, following_num_label) = stat_button("关注");
    let (follower_btn, follower_num_label) = stat_button("粉丝");
    let counts_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(4)
        .halign(gtk4::Align::End)
        .valign(gtk4::Align::Center)
        .build();
    counts_row.append(&dyn_btn);
    counts_row.append(&following_btn);
    counts_row.append(&follower_btn);

    let enter_guest_btn = crate::widgets::popup_menu::text_button("进入游客模式");
    let logout_btn = crate::widgets::popup_menu::text_button("退出登录");
    logout_btn.add_css_class(theme::DESTRUCTIVE_TEXT);
    let add_btn = crate::widgets::popup_menu::icon_button(crate::icons::ADD, "添加账号");
    add_btn.add_css_class(theme::MENU_AVATAR_ACTION_ROW);
    let menu_actions = crate::widgets::popup_menu::section();
    menu_actions.append(&add_btn);
    menu_actions.append(&crate::widgets::popup_menu::separator());
    menu_actions.append(&enter_guest_btn);
    menu_actions.append(&logout_btn);
    let picker = Switcher::new(menu_actions);

    let account_vsep = gtk4::Separator::builder()
        .orientation(gtk4::Orientation::Vertical)
        .css_classes([theme::ACCOUNT_VSEP])
        .build();
    let account_hsep = gtk4::Separator::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .css_classes([theme::ACCOUNT_HSEP])
        .visible(false)
        .build();

    let account_card = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .css_classes(["card", theme::ACCOUNT_CARD])
        .build();
    account_card.append(&identity_btn);
    account_card.append(&account_vsep);
    account_card.append(&account_hsep);
    account_card.append(&counts_row);

    let fav_slot = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .visible(false)
        .build();
    let toview_slot = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .visible(false)
        .build();
    let history_slot = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .visible(false)
        .build();
    let profile_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(32)
        .margin_top(24)
        .margin_bottom(32)
        .margin_start(24)
        .margin_end(24)
        .build();
    profile_box.append(&account_card);
    profile_box.append(&fav_slot);
    profile_box.append(&toview_slot);
    profile_box.append(&history_slot);

    let profile_clamp = adw::Clamp::builder()
        .maximum_size(1040)
        .tightening_threshold(1040)
        .child(&profile_box)
        .build();
    let profile_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&profile_clamp)
        .build();

    let bp_bin = adw::BreakpointBin::builder()
        .width_request(320)
        .height_request(240)
        .child(&profile_scroll)
        .build();
    let bp_760 = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        760.0,
        adw::LengthUnit::Px,
    ));
    bp_bin.add_breakpoint(bp_760);

    let retry_btn = gtk4::Button::builder()
        .label("重试")
        .css_classes(["pill", "suggested-action"])
        .halign(gtk4::Align::Center)
        .build();
    let details_chevron = gtk4::Image::builder()
        .icon_name(crate::icons::ARROW_RIGHT)
        .pixel_size(16)
        .css_classes([theme::ERROR_CHEVRON])
        .build();
    let details_btn_label = gtk4::Label::new(Some("显示详细信息"));
    let details_btn_content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .build();
    details_btn_content.append(&details_chevron);
    details_btn_content.append(&details_btn_label);
    let details_btn = gtk4::Button::builder()
        .css_classes(["flat", theme::ERROR_DETAILS_BTN])
        .halign(gtk4::Align::Center)
        .child(&details_btn_content)
        .build();

    let error_raw_label = gtk4::Label::builder()
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::Char)
        .xalign(0.0)
        .hexpand(true)
        .css_classes([theme::ERROR_RAW, "dim-label"])
        .build();
    let details_revealer = gtk4::Revealer::builder()
        .transition_type(gtk4::RevealerTransitionType::SlideDown)
        .transition_duration(150)
        .reveal_child(false)
        .child(&error_raw_label)
        .build();

    let error_actions = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .halign(gtk4::Align::Center)
        .build();
    let cancel_error = gtk4::Button::builder()
        .label("取消添加")
        .css_classes(["flat"])
        .visible(false)
        .build();
    error_actions.append(&retry_btn);
    error_actions.append(&cancel_error);
    error_actions.append(&details_btn);
    error_actions.append(&details_revealer);
    let error_clamp = adw::Clamp::builder()
        .maximum_size(360)
        .tightening_threshold(360)
        .child(&error_actions)
        .build();
    let error_status = adw::StatusPage::builder()
        .icon_name(crate::icons::WARNING)
        .title("无法完成登录")
        .description("哔哩哔哩返回了意外的结果，请稍后重试。")
        .css_classes([theme::STATUS_PAGE, theme::ACCOUNT_STATUS])
        .child(&error_clamp)
        .build();

    // Guest mode: status page only. No QR here, so a stray scan cannot
    // replace the saved session.
    let guest_desc_label = gtk4::Label::builder()
        .label("动态、消息、投币和评论需要登录后使用。")
        .wrap(true)
        .justify(gtk4::Justification::Center)
        .css_classes([theme::QR_DESC, "dim-label"])
        .build();
    let exit_guest_btn = gtk4::Button::builder()
        .label("退出游客模式")
        .css_classes(["pill", "suggested-action"])
        .halign(gtk4::Align::Center)
        .margin_top(20)
        .build();
    let guest_body = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .halign(gtk4::Align::Center)
        .build();
    guest_body.append(&guest_desc_label);
    guest_body.append(&exit_guest_btn);
    let guest_clamp = adw::Clamp::builder()
        .maximum_size(360)
        .tightening_threshold(360)
        .child(&guest_body)
        .build();
    let guest_status = adw::StatusPage::builder()
        .icon_name(crate::icons::PERSON)
        .title("游客模式")
        .css_classes([theme::STATUS_PAGE, theme::ACCOUNT_STATUS])
        .child(&guest_clamp)
        .build();

    let stack = gtk4::Stack::new();
    stack.add_named(&loading_scroll, Some("loading"));
    stack.add_named(&qr_scroll, Some("qr"));
    stack.add_named(&bp_bin, Some("profile"));
    stack.add_named(&guest_status, Some("guest"));
    stack.add_named(&error_status, Some("error"));
    stack.set_visible_child_name("loading");

    (
        Widgets {
            stack,
            loading_spinner,
            qr_stack,
            qr_spinner,
            qr_picture,
            qr_cover,
            qr_scanned_box,
            qr_expired_box,
            qr_a11y_status,
            refresh_btn,
            avatar,
            name_label,
            level_badge,
            exp_bar,
            exp_meta_label,
            account_card,
            exp_row,
            account_vsep,
            account_hsep,
            counts_row,
            dyn_btn,
            dyn_num_label,
            following_btn,
            following_num_label,
            follower_btn,
            follower_num_label,
            identity_btn,
            fav_slot,
            toview_slot,
            history_slot,
            picker,
            add_btn,
            cancel_qr,
            cancel_error,
            logout_btn,
            enter_guest_btn,
            exit_guest_btn,
            error_status,
            error_raw_label,
            details_btn,
            details_btn_label,
            details_chevron,
            details_revealer,
            retry_btn,
        },
        bp_bin,
    )
}

fn stat_button(caption: &str) -> (gtk4::Button, gtk4::Label) {
    let num_label = gtk4::Label::builder()
        .label("—")
        .xalign(0.5)
        .css_classes([theme::ACCOUNT_STAT_NUM])
        .build();
    let cap_label = gtk4::Label::builder()
        .label(caption)
        .xalign(0.5)
        .css_classes(["caption", "dim-label"])
        .build();
    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(2)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .build();
    content.append(&num_label);
    content.append(&cap_label);
    let btn = gtk4::Button::builder()
        .css_classes(["flat", theme::ACCOUNT_STAT_BTN])
        .child(&content)
        .build();
    (btn, num_label)
}

fn build_toolbar(content: &gtk4::Stack, picker_btn: &gtk4::MenuButton) -> adw::ToolbarView {
    // As the mine dest root there is no back button; AdwHeaderBar still
    // shows one automatically if a page is pushed above this root.
    let header = crate::widgets::page_chrome::header_bar();
    header.pack_end(picker_btn);
    crate::widgets::page_chrome::page_toolbar(&header, &[], content.upcast_ref())
}

impl AccountInner {
    fn bump(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        *self.pending_session.borrow_mut() = None;
    }

    fn abort_poll(&self) {
        // Aborting a producer cannot retract events already queued for GTK.
        self.poll_serial.set(self.poll_serial.get().wrapping_add(1));
        abort(&self.poll_task);
    }

    fn poll_running(&self) -> bool {
        self.poll_task
            .borrow()
            .as_ref()
            .is_some_and(|h| !h.is_finished())
    }

    /// Restart QR polling when the mine dest becomes visible again after
    /// `hidden` aborted it. This includes the Add Account QR flow.
    fn resume_qr_if_needed(self: &Rc<Self>) {
        if !self.mapped.get() {
            return;
        }
        if self.widgets.stack.visible_child_name().as_deref() != Some("qr") {
            return;
        }
        if self.poll_running() {
            return;
        }
        self.start_qr();
    }

    fn abort_previews(&self) {
        for slot in [
            &self.stat_task,
            &self.fav_task,
            &self.toview_task,
            &self.history_task,
            &self.nav_refresh_task,
        ] {
            if let Some(task) = slot.take() {
                task.abort();
            }
        }
    }

    fn sync_spinners(&self) {
        let mapped = self.mapped.get();
        let active_stack = self.widgets.stack.visible_child_name();
        let qr_child = self.widgets.qr_stack.visible_child_name();

        let loading_run = mapped && active_stack.as_deref() == Some("loading");
        if loading_run {
            self.widgets.loading_spinner.start();
        } else {
            self.widgets.loading_spinner.stop();
        }

        let qr_run = mapped
            && active_stack.as_deref() == Some("qr")
            && qr_child.as_deref() == Some("pending");
        if qr_run {
            self.widgets.qr_spinner.start();
        } else {
            self.widgets.qr_spinner.stop();
        }
        self.sync_picker();
    }

    fn apply_profile_narrow(&self, narrow: bool) {
        if narrow {
            self.widgets
                .account_card
                .set_orientation(gtk4::Orientation::Vertical);
            self.widgets.account_vsep.set_visible(false);
            self.widgets.account_hsep.set_visible(true);
            self.widgets
                .exp_row
                .set_orientation(gtk4::Orientation::Vertical);
            self.widgets.exp_row.set_spacing(4);
            self.widgets.counts_row.set_halign(gtk4::Align::Center);
        } else {
            self.widgets
                .account_card
                .set_orientation(gtk4::Orientation::Horizontal);
            self.widgets.account_vsep.set_visible(true);
            self.widgets.account_hsep.set_visible(false);
            self.widgets
                .exp_row
                .set_orientation(gtk4::Orientation::Horizontal);
            self.widgets.exp_row.set_spacing(8);
            self.widgets.counts_row.set_halign(gtk4::Align::End);
        }
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.hooks.toasts, message);
    }

    fn open_own_space(&self) {
        let mid = self.mid.get();
        if mid == 0 {
            return;
        }
        let uname = self.uname.borrow().clone();
        (self.hooks.on_open_space)(mid, uname);
    }

    fn open_follow(&self) {
        let mid = self.mid.get();
        if mid == 0 {
            return;
        }
        (self.hooks.on_open_follow)(mid);
    }

    fn open_fans(&self) {
        let mid = self.mid.get();
        if mid == 0 {
            return;
        }
        (self.hooks.on_open_fans)(mid);
    }

    fn open_later(&self) {
        if self.mid.get() == 0 {
            return;
        }
        (self.hooks.on_open_later)();
    }

    fn open_history(&self) {
        if self.mid.get() == 0 {
            return;
        }
        (self.hooks.on_open_history)();
    }

    fn open_fav(&self, media_id: i64, title: String) {
        if self.mid.get() == 0 || media_id <= 0 {
            return;
        }
        (self.hooks.on_open_fav)(media_id, title);
    }

    fn open_fav_folders(&self) {
        let mid = self.mid.get();
        if mid == 0 {
            return;
        }
        (self.hooks.on_open_fav_folders)(mid);
    }

    fn adjust_following(&self, delta: i32) {
        if self.mid.get() == 0 {
            return;
        }
        let n = self.following.get().saturating_add(i64::from(delta)).max(0);
        self.following.set(n);
        self.widgets
            .following_num_label
            .set_text(&format_views(n as u64));
    }

    fn start_initial(self: &Rc<Self>, initial_nav: Option<NavInfo>) {
        let fast = !guest_mode::current().enabled
            && initial_nav.as_ref().is_some_and(|nav| {
                nav.is_login
                    && nav.mid > 0
                    && self.client.self_uid() == Some(nav.mid as u64)
                    && self.client.has_cookie("SESSDATA")
            });
        if fast && let Some(nav) = initial_nav {
            self.show_profile(nav);
            self.refresh_nav_header_bg();
        } else {
            self.start_boot();
        }
    }

    fn refresh_nav_header_bg(self: &Rc<Self>) {
        let ticket = self.generation.get();
        let expected_mid = self.mid.get();
        let switches = guest_mode::switches();
        let client = self.client.clone();
        let handle = runtime::spawn(async move { client.nav().await });
        if let Some(old) = self.nav_refresh_task.replace(Some(handle.abort_handle())) {
            old.abort();
        }
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(result) = handle.await else {
                return;
            };
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.generation.get() != ticket
                || guest_mode::switches() != switches
                || this.mid.get() != expected_mid
            {
                return;
            }
            match result {
                Ok(fresh) if fresh.is_login && fresh.mid == expected_mid => {
                    this.apply_nav_header(&fresh);
                }
                Ok(_) | Err(bili_api::Error::NotLoggedIn) => {
                    this.start_boot();
                }
                Err(e) => {
                    tracing::debug!(error = %e, "background nav refresh failed");
                }
            }
        });
    }

    fn start_boot(self: &Rc<Self>) {
        self.bump();
        self.abort_poll();
        self.abort_previews();
        self.opening.set(false);
        self.widgets.stack.set_visible_child_name("loading");
        self.sync_spinners();
        let ticket = self.generation.get();
        let client = self.client.clone();
        let switches = guest_mode::switches();
        // Ordinary startup shares the shell transport with waiting CLI work.
        // When leaving guest mode, prepare privately until nav is verified.
        let isolate = switches != 0 && client.self_uid().is_none();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                let client = if isolate {
                    Client::new(client.config().clone()).map_err(|e| classify_bili_error(&e))?
                } else {
                    client
                };
                let boot = bootstrap(client.clone(), switches).await?;
                Ok::<_, AccountError>((client, boot))
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.generation.get() != ticket {
                return;
            }
            if guest_mode::switches() != switches {
                this.start_boot();
                return;
            }
            match result {
                Ok(Ok((client, Boot::LoggedIn(nav)))) => {
                    if isolate {
                        this.client.adopt_session(&client);
                    }
                    this.show_profile(nav);
                }
                Ok(Ok((_, Boot::NeedQr))) => {
                    (this.on_change)(LoginState::LoggedOut);
                    this.start_qr();
                }
                Ok(Ok((_, Boot::Guest))) => this.show_guest(),
                Ok(Err(e)) => this.show_error(e),
                Err(_) => this.show_error(AccountError::other("background task failed")),
            }
        });
    }

    fn start_qr(self: &Rc<Self>) {
        self.abort_poll();
        self.widgets.cancel_qr.set_visible(self.mid.get() > 0);
        if self.mid.get() == 0 {
            self.update_switchers();
        }
        self.set_qr_pending();
        self.widgets.stack.set_visible_child_name("qr");
        self.sync_spinners();

        if !self.mapped.get() {
            return;
        }
        let (tx, rx) = async_channel::bounded::<QrEvent>(4);
        let serial = self.poll_serial.get();
        let config = self.client.config().clone();
        let qr_ttl = self.qr_ttl;
        let handle = runtime::spawn(async move {
            match login::isolated_client(config).await {
                Ok(client) => poll_loop(client, qr_ttl, tx).await,
                Err(error) => {
                    let _ = tx.send(QrEvent::Failed(error)).await;
                }
            }
        });
        self.poll_task.replace(Some(handle));

        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(ev) = rx.recv().await {
                let Some(this) = this.upgrade() else {
                    return;
                };
                if this.poll_serial.get() != serial {
                    return;
                }
                match ev {
                    QrEvent::Ready { url } => match qr_texture(&url) {
                        Ok(tex) => this.set_qr_ready(&tex),
                        Err(e) => {
                            this.abort_poll();
                            this.show_error(AccountError::other(e));
                        }
                    },
                    QrEvent::Waiting => this.set_qr_waiting(),
                    QrEvent::Scanned => this.set_qr_scanned(),
                    QrEvent::Expired => this.set_qr_expired(),
                    QrEvent::Success(client, session) => {
                        this.begin_login(LoginAttempt::Scanned(client, session));
                    }
                    QrEvent::Failed(e) => this.show_error(e),
                }
            }
        });
    }

    fn set_qr_pending(&self) {
        self.widgets
            .qr_picture
            .set_paintable(None::<&gdk::Paintable>);
        self.widgets.qr_stack.set_visible_child_name("pending");
        self.widgets.qr_cover.set_visible(false);
        self.widgets.qr_scanned_box.set_visible(false);
        self.widgets.qr_expired_box.set_visible(false);
        self.widgets.qr_a11y_status.set_text("正在生成登录二维码");
        self.sync_spinners();
    }

    fn set_qr_ready(&self, texture: &gdk::MemoryTexture) {
        let paintable = QrPaintable::new(texture.clone().upcast());
        self.widgets.qr_picture.set_paintable(Some(&paintable));
        self.widgets.qr_stack.set_visible_child_name("picture");
        self.set_qr_waiting();
        self.sync_spinners();
    }

    fn set_qr_waiting(&self) {
        self.widgets.qr_cover.set_visible(false);
        self.widgets.qr_scanned_box.set_visible(false);
        self.widgets.qr_expired_box.set_visible(false);
        self.widgets.qr_a11y_status.set_text("等待扫码");
    }

    fn set_qr_scanned(&self) {
        self.widgets.qr_scanned_box.set_visible(true);
        self.widgets.qr_expired_box.set_visible(false);
        self.widgets.qr_cover.set_visible(true);
        self.widgets
            .qr_a11y_status
            .set_text("已扫码，请在手机上确认");
    }

    fn set_qr_expired(&self) {
        self.widgets.qr_scanned_box.set_visible(false);
        self.widgets.qr_expired_box.set_visible(true);
        self.widgets.qr_cover.set_visible(true);
        self.widgets.qr_a11y_status.set_text("二维码已过期");
    }

    fn confirm_logout(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        self.confirm_switch(
            "退出登录",
            "仅退出当前账号，其他账号会保留。已打开的页面和播放窗口会关闭。",
            "退出登录",
            true,
            move || {
                if let Some(this) = this.upgrade() {
                    this.logout();
                }
            },
        );
    }

    fn show_guest(&self) {
        self.mid.set(0);
        self.uname.borrow_mut().clear();
        *self.avatar_url.borrow_mut() = None;
        self.widgets.stack.set_visible_child_name("guest");
        self.sync_spinners();
    }

    fn confirm_enter_guest(self: &Rc<Self>) {
        if self.mid.get() == 0 {
            return;
        }
        let this = Rc::downgrade(self);
        self.confirm_switch(
            "进入游客模式",
            "之后按未登录使用，已保存的账号不会退出，可以随时切回。\n\
             已打开的页面（正在看的视频、直播间等）会被关闭。",
            "进入",
            false,
            move || {
                if let Some(this) = this.upgrade() {
                    this.enter_guest();
                }
            },
        );
    }

    fn confirm_exit_guest(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        self.confirm_switch(
            "退出游客模式",
            "将切回已保存的账号。\n已打开的页面（正在看的视频、直播间等）会被关闭。",
            "退出",
            false,
            move || {
                if let Some(this) = this.upgrade() {
                    this.exit_guest();
                }
            },
        );
    }

    /// Centred confirm (372 px); cancel / close changes nothing.
    /// `on_accept` is owned by the response handler.
    fn confirm_switch(
        &self,
        heading: &str,
        body: &str,
        accept: &str,
        destructive: bool,
        on_accept: impl Fn() + 'static,
    ) -> adw::MessageDialog {
        let parent = self.widgets.stack.root().and_downcast::<gtk4::Window>();
        crate::confirm_dialog::present_confirm(
            parent.as_ref(),
            crate::confirm_dialog::ConfirmSpec {
                heading,
                body,
                warning: None,
                confirm_id: "ok",
                confirm_label: accept,
                tone: if destructive {
                    crate::confirm_dialog::ConfirmTone::DestructiveText
                } else {
                    crate::confirm_dialog::ConfirmTone::Suggested
                },
            },
            on_accept,
        )
    }

    /// Logged out like a real logout, but the keyring session stays and
    /// the server session is not ended (no `/login/exit/v2`).
    fn enter_guest(self: &Rc<Self>) {
        let Ok(_guard) = login::LOGIN_LOCK.try_lock() else {
            self.toast("正在恢复登录信息，请稍后重试");
            return;
        };
        if self.mid.get() == 0 {
            return;
        }
        let state = GuestState { enabled: true };
        // Flag first: if it cannot be saved, a restart would log back in
        // while this run is a guest, so do not switch at all.
        if let Err(e) = guest_mode::store(&state) {
            tracing::warn!(error = %e, "guest mode: cannot save flag");
            self.toast("无法进入游客模式：保存设置失败");
            return;
        }
        self.retire_overview();
        (self.hooks.on_identity_switch)(IdentitySwitchKind::Guest);
        self.client.clear_session();
        self.show_guest();
        tracing::info!("guest mode: entered");
        (self.on_change)(LoginState::LoggedOut);
    }

    /// Back to the saved account through the normal boot (keyring, cookie
    /// refresh, nav); an expired session ends on the QR page as usual.
    fn exit_guest(self: &Rc<Self>) {
        let Ok(_guard) = login::LOGIN_LOCK.try_lock() else {
            self.toast("正在恢复登录信息，请稍后重试");
            return;
        };
        if let Err(e) = guest_mode::store(&GuestState::default()) {
            tracing::warn!(error = %e, "guest mode: cannot save flag");
            self.toast("无法退出游客模式：保存设置失败");
            return;
        }
        tracing::info!("guest mode: exited");
        (self.hooks.on_identity_switch)(IdentitySwitchKind::Guest);
        self.start_boot();
    }

    fn show_profile(self: &Rc<Self>, nav: NavInfo) {
        self.mid.set(nav.mid);
        *self.uname.borrow_mut() = nav.uname.clone();
        *self.pending_session.borrow_mut() = None;
        self.apply_nav_header(&nav);
        self.reset_overview_slots();
        self.widgets.stack.set_visible_child_name("profile");
        self.sync_spinners();
        (self.on_change)(LoginState::LoggedIn {
            uname: nav.uname.clone(),
            mid: nav.mid,
            face: nav.face.clone(),
        });
        tracing::info!("account page: logged in");
        self.start_overview();
        self.update_switchers();
    }

    fn apply_nav_header(self: &Rc<Self>, nav: &NavInfo) {
        self.widgets.avatar.set_text(Some(&nav.uname));
        self.widgets.name_label.set_text(&nav.uname);
        self.widgets
            .level_badge
            .set_level(nav.level.current_level, nav.is_senior_member);
        self.widgets.exp_meta_label.set_text(&format!(
            "经验 {} / {} · 硬币 {}",
            nav.level.current_exp,
            nav.level.next_exp,
            format_money(nav.money)
        ));
        self.widgets.exp_bar.set_fraction(exp_fraction(
            nav.level.current_level,
            nav.level.current_exp,
            nav.level.next_exp,
        ));
        let url = (!nav.face.is_empty()).then(|| bili_api::cover_url(&nav.face, 160, 160));
        if *self.avatar_url.borrow() != url {
            *self.avatar_url.borrow_mut() = url.clone();
            self.widgets
                .avatar
                .set_custom_image(None::<&gdk::Paintable>);
            if let Some(url) = url {
                let this = Rc::downgrade(self);
                let mid = nav.mid;
                let expected = url.clone();
                self.hooks.cache.request_once(&url, move |texture| {
                    if let Some(this) = this.upgrade()
                        && this.mid.get() == mid
                        && this.avatar_url.borrow().as_deref() == Some(expected.as_str())
                        && let Some(texture) = texture
                    {
                        crate::cover_cache::set_avatar_image(&this.widgets.avatar, texture);
                    }
                });
            }
        }
    }

    fn reset_overview_slots(&self) {
        self.widgets.dyn_num_label.set_text("—");
        self.following.set(0);
        self.widgets.following_num_label.set_text("—");
        self.widgets.follower_num_label.set_text("—");
        clear_slot(&self.widgets.fav_slot);
        clear_slot(&self.widgets.toview_slot);
        clear_slot(&self.widgets.history_slot);
    }

    fn start_overview(self: &Rc<Self>) {
        self.bump();
        self.abort_previews();
        // Start each shelf independently so its covers can load as soon as
        // its own response arrives, even if another request is retrying.
        self.load_fav_rail();
        self.load_history_rail();
        self.load_toview_rail();

        let client = self.client.clone();
        self.load_preview(
            &self.stat_task,
            async move { client.nav_stat().await },
            Self::apply_stat,
        );
    }

    fn load_preview<T: Send + 'static>(
        self: &Rc<Self>,
        slot: &RefCell<Option<tokio::task::AbortHandle>>,
        request: impl Future<Output = bili_api::Result<T>> + Send + 'static,
        apply: fn(&Rc<Self>, bili_api::Result<T>),
    ) {
        let ticket = self.generation.get();
        let handle = runtime::spawn(request);
        if let Some(old) = slot.replace(Some(handle.abort_handle())) {
            old.abort();
        }
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Ok(result) = handle.await
                && let Some(this) = this.upgrade()
                && this.generation.get() == ticket
            {
                apply(&this, result);
            }
        });
    }

    fn apply_stat(self: &Rc<Self>, stat: bili_api::Result<NavStat>) {
        match stat {
            Ok(stat) => {
                self.widgets
                    .dyn_num_label
                    .set_text(&format_views(stat.dynamic_count.max(0) as u64));
                let following = stat.following.max(0);
                self.following.set(following);
                self.widgets
                    .following_num_label
                    .set_text(&format_views(following as u64));
                self.widgets
                    .follower_num_label
                    .set_text(&format_views(stat.follower.max(0) as u64));
            }
            Err(e) => {
                tracing::warn!(error = %e, "nav_stat failed");
                self.widgets.dyn_num_label.set_text("—");
                self.following.set(0);
                self.widgets.following_num_label.set_text("—");
                self.widgets.follower_num_label.set_text("—");
            }
        }
    }

    fn apply_fav_result(self: &Rc<Self>, res: bili_api::Result<FavFolderPage>) {
        match res {
            Ok(page) if page.folders.is_empty() => clear_slot(&self.widgets.fav_slot),
            Ok(page) => self.fill_fav_rail(&page),
            Err(e) => {
                tracing::warn!(error = %e, "fav_folders failed");
                let this = Rc::downgrade(self);
                fill_rail_error(
                    &self.widgets.fav_slot,
                    &self.fav_heading(),
                    &short_err(&e),
                    move || {
                        if let Some(this) = this.upgrade() {
                            this.load_fav_rail();
                        }
                    },
                );
            }
        }
    }

    fn apply_toview_result(self: &Rc<Self>, res: bili_api::Result<ToviewPreview>) {
        match res {
            Ok(page) if page.items.is_empty() => clear_slot(&self.widgets.toview_slot),
            Ok(page) => self.fill_toview_rail(&page),
            Err(e) => {
                tracing::warn!(error = %e, "toview_preview failed");
                let this = Rc::downgrade(self);
                fill_rail_error(
                    &self.widgets.toview_slot,
                    &self.toview_heading(),
                    &short_err(&e),
                    move || {
                        if let Some(this) = this.upgrade() {
                            this.load_toview_rail();
                        }
                    },
                );
            }
        }
    }

    fn apply_history_result(self: &Rc<Self>, res: bili_api::Result<HistoryPreview>) {
        match res {
            Ok(page) if page.items.is_empty() => clear_slot(&self.widgets.history_slot),
            Ok(page) => self.fill_history_rail(&page),
            Err(e) => {
                tracing::warn!(error = %e, "history_preview failed");
                let this = Rc::downgrade(self);
                fill_rail_error(
                    &self.widgets.history_slot,
                    &self.history_heading(),
                    &short_err(&e),
                    move || {
                        if let Some(this) = this.upgrade() {
                            this.load_history_rail();
                        }
                    },
                );
            }
        }
    }

    fn load_fav_rail(self: &Rc<Self>) {
        let mid = self.mid.get();
        if mid == 0 {
            return;
        }
        let client = self.client.clone();
        self.load_preview(
            &self.fav_task,
            async move { client.fav_folders(mid, 1).await },
            Self::apply_fav_result,
        );
    }

    fn load_toview_rail(self: &Rc<Self>) {
        if self.mid.get() == 0 {
            return;
        }
        let client = self.client.clone();
        self.load_preview(
            &self.toview_task,
            async move { client.toview_preview().await },
            Self::apply_toview_result,
        );
    }

    fn load_history_rail(self: &Rc<Self>) {
        if self.mid.get() == 0 {
            return;
        }
        let client = self.client.clone();
        self.load_preview(
            &self.history_task,
            async move { client.history_preview().await },
            Self::apply_history_result,
        );
    }

    fn fill_fav_rail(self: &Rc<Self>, page: &FavFolderPage) {
        let tiles = page
            .folders
            .iter()
            .map(|folder| {
                let tile = OverviewTile::new();
                tile.set_title(&folder.title, true);
                let vis = if folder.is_public() {
                    "公开"
                } else {
                    "私密"
                };
                tile.set_meta(&format!(
                    "{} 个内容 · {vis}",
                    format_views(folder.media_count.max(0) as u64)
                ));
                if folder.id > 0 {
                    let media_id = folder.id;
                    let title = folder.title.clone();
                    let this = Rc::downgrade(self);
                    tile.set_on_activate(Rc::new(move |_| {
                        if let Some(this) = this.upgrade() {
                            this.open_fav(media_id, title.clone());
                        }
                    }));
                } else {
                    tile.set_activatable(false);
                }
                (tile, folder.cover.as_str())
            })
            .collect();
        fill_shelf(
            &self.widgets.fav_slot,
            &self.fav_heading(),
            (page.count > 0).then_some(page.count),
            tiles,
            &self.hooks.cache,
        );
    }

    fn fill_toview_rail(self: &Rc<Self>, page: &ToviewPreview) {
        let tiles = page
            .items
            .iter()
            .map(|item| {
                let tile = OverviewTile::new();
                tile.set_title(&item.title, false);
                tile.set_duration(item.duration);
                tile.set_progress(overview_progress(item));
                tile.set_meta(&item.author_name);
                let pgc = item.pgc;
                let input = item.input.clone();
                let this = Rc::downgrade(self);
                tile.set_on_activate(Rc::new(move |tile| {
                    if let Some(this) = this.upgrade() {
                        this.on_rail_activated(pgc, &input, tile);
                    }
                }));
                if let Some(hooks) = &self.hooks.tab_open
                    && let Some(mut spec) = crate::tab_open::spec_from_rail_target(
                        item.pgc,
                        &item.input,
                        &item.title,
                        &item.cover,
                    )
                {
                    if spec.meta.subtitle.is_empty() && !item.author_name.trim().is_empty() {
                        spec.meta.subtitle = item.author_name.trim().to_owned();
                    }
                    tile.set_tab_open(hooks.clone(), spec);
                }
                (tile, item.cover.as_str())
            })
            .collect();
        fill_shelf(
            &self.widgets.toview_slot,
            &self.toview_heading(),
            (page.count > 0).then_some(page.count),
            tiles,
            &self.hooks.cache,
        );
    }

    fn fill_history_rail(self: &Rc<Self>, page: &HistoryPreview) {
        let date_snap = DateSnapshot::local_now();
        let tiles = page
            .items
            .iter()
            .map(|item| {
                let tile = OverviewTile::new();
                tile.set_title(&item.title, false);
                match item.business.as_str() {
                    "live" => {
                        tile.set_type_badge(Some(crate::icons::VIDEO), Some("直播"));
                    }
                    "article" | "article-list" => {
                        tile.set_type_badge(Some(crate::icons::ARTICLE), Some("专栏"));
                    }
                    _ => {
                        tile.set_duration(item.duration);
                        tile.set_progress(overview_progress(item));
                    }
                }
                tile.set_meta(&date_snap.format_time(item.view_at));
                let pgc = item.pgc;
                let input = item.input.clone();
                let this = Rc::downgrade(self);
                tile.set_on_activate(Rc::new(move |tile| {
                    if let Some(this) = this.upgrade() {
                        this.on_rail_activated(pgc, &input, tile);
                    }
                }));
                if let Some(hooks) = &self.hooks.tab_open
                    && let Some(mut spec) = crate::tab_open::spec_from_rail_target(
                        item.pgc,
                        &item.input,
                        &item.title,
                        &item.cover,
                    )
                {
                    if spec.meta.subtitle.is_empty() && !item.author_name.trim().is_empty() {
                        spec.meta.subtitle = item.author_name.trim().to_owned();
                    }
                    tile.set_tab_open(hooks.clone(), spec);
                }
                (tile, item.cover.as_str())
            })
            .collect();
        fill_shelf(
            &self.widgets.history_slot,
            &self.history_heading(),
            None,
            tiles,
            &self.hooks.cache,
        );
    }

    fn fav_heading(self: &Rc<Self>) -> gtk4::Button {
        let heading = shelf_heading_btn("收藏夹");
        let this = Rc::downgrade(self);
        heading.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.open_fav_folders();
            }
        });
        heading
    }

    fn toview_heading(self: &Rc<Self>) -> gtk4::Button {
        let heading = shelf_heading_btn("稍后再看");
        let this = Rc::downgrade(self);
        heading.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.open_later();
            }
        });
        heading
    }

    fn history_heading(self: &Rc<Self>) -> gtk4::Button {
        let heading = shelf_heading_btn("观看记录");
        let this = Rc::downgrade(self);
        heading.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.open_history();
            }
        });
        heading
    }

    fn on_rail_activated(
        self: &Rc<Self>,
        pgc: Option<bili_api::PgcId>,
        input: &str,
        tile: &OverviewTile,
    ) {
        let target = classify_rail_target(pgc, input);
        if matches!(target, RailTarget::Unsupported) {
            self.toast("暂不支持");
            return;
        }
        if self.opening.replace(true) {
            return;
        }
        tile.set_sensitive(false);
        let ticket = self.generation.get();
        let switches = crate::guest_mode::switches();
        let this = Rc::downgrade(self);
        let tile = tile.clone();
        crate::open_timing::begin();
        let client = self.client.clone();
        match target {
            RailTarget::Pgc(id) => {
                let pref = vod::saved_preference();
                let intent = bili_api::PgcRef { id, start: None };
                glib::spawn_future_local(async move {
                    let result =
                        runtime::spawn(
                            async move { vod::prepare_pgc_on(client, intent, pref).await },
                        )
                        .await;
                    let Some(this) = this.upgrade() else {
                        return;
                    };
                    if this.generation.get() == ticket {
                        this.opening.set(false);
                    }
                    tile.set_sensitive(true);
                    if this.generation.get() != ticket || crate::guest_mode::switches() != switches
                    {
                        return;
                    }
                    let handler = Rc::clone(&this.hooks.on_prepared);
                    match result {
                        Ok(Ok(prepared)) => {
                            if let Err(e) = handler(prepared) {
                                tracing::error!(error = %e, "cannot open player page");
                                this.toast(&format!("{e:#}"));
                            }
                        }
                        Ok(Err(e)) => {
                            tracing::warn!(error = %e, "pgc prepare failed");
                            this.toast(&format!("{e:#}"));
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "pgc prepare join failed");
                            this.toast("后台任务失败");
                        }
                    }
                });
            }
            RailTarget::Vod(input) => {
                let req = VodRequest::in_app(input);
                glib::spawn_future_local(async move {
                    let result =
                        runtime::spawn(async move { vod::prepare_on(client, &req).await }).await;
                    let Some(this) = this.upgrade() else {
                        return;
                    };
                    if this.generation.get() == ticket {
                        this.opening.set(false);
                    }
                    tile.set_sensitive(true);
                    if this.generation.get() != ticket || crate::guest_mode::switches() != switches
                    {
                        return;
                    }
                    let handler = Rc::clone(&this.hooks.on_prepared);
                    match result {
                        Ok(Ok(prepared)) => {
                            if let Err(e) = handler(prepared) {
                                tracing::error!(error = %e, "cannot open player page");
                                this.toast(&format!("{e:#}"));
                            }
                        }
                        Ok(Err(e)) => {
                            tracing::warn!(error = %e, "vod prepare failed");
                            this.toast(&format!("{e:#}"));
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "vod prepare join failed");
                            this.toast("后台任务失败");
                        }
                    }
                });
            }
            RailTarget::Unsupported => unreachable!(),
        }
    }

    fn show_error(&self, err: AccountError) {
        self.widgets.cancel_error.set_visible(self.mid.get() > 0);
        let (icon, title, desc) = error_copy(err.kind);
        self.widgets.error_status.set_icon_name(Some(icon));
        self.widgets.error_status.set_title(title);
        self.widgets.error_status.set_description(Some(desc));
        self.widgets.error_raw_label.set_text(&err.detail);
        self.set_error_details_expanded(false);
        self.widgets.stack.set_visible_child_name("error");
        self.sync_spinners();
    }

    fn toggle_error_details(&self) {
        self.set_error_details_expanded(!self.details_expanded.get());
    }

    fn set_error_details_expanded(&self, expanded: bool) {
        self.details_expanded.set(expanded);
        self.widgets.details_revealer.set_reveal_child(expanded);
        self.widgets.details_btn_label.set_text(if expanded {
            "隐藏详细信息"
        } else {
            "显示详细信息"
        });
        if expanded {
            self.widgets
                .details_chevron
                .add_css_class(theme::ERROR_CHEVRON_OPEN);
        } else {
            self.widgets
                .details_chevron
                .remove_css_class(theme::ERROR_CHEVRON_OPEN);
        }
    }
}

fn fill_shelf(
    slot: &gtk4::Box,
    heading: &gtk4::Button,
    count: Option<i64>,
    tiles: Vec<(OverviewTile, &str)>,
    cache: &Rc<CoverCache>,
) {
    clear_children(slot);
    let head = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(4)
        .build();
    head.append(heading);
    if let Some(n) = count.filter(|&n| n > 0) {
        head.append(
            &gtk4::Label::builder()
                .label(format!("{n} 个"))
                .margin_start(4)
                .css_classes(["caption", "dim-label"])
                .build(),
        );
    }
    head.append(&gtk4::Box::builder().hexpand(true).build());

    let prev_btn = gtk4::Button::builder()
        .icon_name(crate::icons::CHEVRON_LEFT)
        .tooltip_text("向前滚动")
        .sensitive(false)
        .css_classes(["flat", theme::ICON_BTN])
        .build();
    let next_btn = gtk4::Button::builder()
        .icon_name(crate::icons::CHEVRON_RIGHT)
        .tooltip_text("向后滚动")
        .sensitive(false)
        .css_classes(["flat", theme::ICON_BTN])
        .build();
    head.append(&prev_btn);
    head.append(&next_btn);
    slot.append(&head);

    let row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(0)
        .build();
    for (tile, _) in &tiles {
        row.append(tile);
    }
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .overlay_scrolling(true)
        .propagate_natural_height(true)
        .hexpand(true)
        .css_classes([theme::ACCOUNT_SHELF_SCROLL])
        .child(&row)
        .build();

    OverviewTile::bind_shelf_covers(&scroll, tiles, cache);
    bind_shelf_scroll_buttons(&scroll, &prev_btn, &next_btn);
    slot.append(&scroll);
    slot.set_visible(true);
}

fn bind_shelf_scroll_buttons(
    scroll: &gtk4::ScrolledWindow,
    prev_btn: &gtk4::Button,
    next_btn: &gtk4::Button,
) {
    let adj = scroll.hadjustment();
    let sync = |adj: &gtk4::Adjustment,
                prev: &glib::WeakRef<gtk4::Button>,
                next: &glib::WeakRef<gtk4::Button>| {
        let lower = adj.lower();
        let upper = adj.upper();
        let page = adj.page_size();
        let value = adj.value();
        let max_val = (upper - page).max(lower);
        if let Some(prev) = prev.upgrade() {
            prev.set_sensitive(value > lower + 1.0);
        }
        if let Some(next) = next.upgrade() {
            next.set_sensitive(page > 0.0 && value < max_val - 1.0);
        }
    };
    sync(&adj, &prev_btn.downgrade(), &next_btn.downgrade());
    {
        let prev = prev_btn.downgrade();
        let next = next_btn.downgrade();
        adj.connect_value_changed(move |adj| sync(adj, &prev, &next));
    }
    {
        let prev = prev_btn.downgrade();
        let next = next_btn.downgrade();
        adj.connect_changed(move |adj| sync(adj, &prev, &next));
    }
    {
        let adj_weak = adj.downgrade();
        prev_btn.connect_clicked(move |_| {
            let Some(adj) = adj_weak.upgrade() else {
                return;
            };
            let step = (adj.page_size() * 0.8).max(SHELF_MIN_STEP);
            let target = (adj.value() - step).max(adj.lower());
            adj.set_value(target);
        });
    }
    {
        let adj_weak = adj.downgrade();
        next_btn.connect_clicked(move |_| {
            let Some(adj) = adj_weak.upgrade() else {
                return;
            };
            let step = (adj.page_size() * 0.8).max(SHELF_MIN_STEP);
            let max_val = (adj.upper() - adj.page_size()).max(adj.lower());
            let target = (adj.value() + step).min(max_val);
            adj.set_value(target);
        });
    }
}

pub(crate) fn classify_bili_error(err: &bili_api::Error) -> AccountError {
    let kind = match err {
        bili_api::Error::Network { .. } => AccountErrorKind::Network,
        bili_api::Error::Keyring(_) => AccountErrorKind::Keyring,
        _ => AccountErrorKind::Other,
    };
    AccountError {
        kind,
        detail: err.to_string(),
    }
}

fn error_copy(kind: AccountErrorKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        AccountErrorKind::Network => (
            crate::icons::WIFI_OFF,
            "无法连接到哔哩哔哩",
            "请检查网络连接，然后重试。",
        ),
        AccountErrorKind::Keyring => (
            crate::icons::KEY,
            "无法保存登录信息",
            "系统密钥环不可用或已锁定。请解锁密钥环，或确认已安装密钥环服务，然后重试。",
        ),
        AccountErrorKind::Other => (
            crate::icons::WARNING,
            "无法完成登录",
            "哔哩哔哩返回了意外的结果，请稍后重试。",
        ),
    }
}

async fn poll_loop(client: Client, qr_ttl: Duration, tx: async_channel::Sender<QrEvent>) {
    let qr = match client.qr_generate().await {
        Ok(q) => q,
        Err(e) => {
            // The receiver only disappears if the page is already gone.
            let _ = tx.send(QrEvent::Failed(classify_bili_error(&e))).await;
            return;
        }
    };
    if tx.send(QrEvent::Ready { url: qr.url }).await.is_err() {
        return;
    }
    let deadline = Instant::now() + qr_ttl;
    loop {
        if Instant::now() >= deadline {
            // Same as above: a closed UI must not keep the poll task alive.
            let _ = tx.send(QrEvent::Expired).await;
            break;
        }
        match client.qr_poll(&qr.key).await {
            Ok(PollStatus::Waiting) => {
                if tx.send(QrEvent::Waiting).await.is_err() {
                    break;
                }
            }
            Ok(PollStatus::Scanned) => {
                if tx.send(QrEvent::Scanned).await.is_err() {
                    break;
                }
            }
            Ok(PollStatus::Expired) => {
                // The receiver only disappears if the page is already gone.
                let _ = tx.send(QrEvent::Expired).await;
                break;
            }
            Ok(PollStatus::Success(session)) => {
                // The receiver only disappears if the page is already gone.
                let _ = tx.send(QrEvent::Success(client, session)).await;
                break;
            }
            Err(e) => {
                // The receiver only disappears if the page is already gone.
                let _ = tx.send(QrEvent::Failed(classify_bili_error(&e))).await;
                break;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn abort(task: &RefCell<Option<tokio::task::JoinHandle<()>>>) {
    if let Some(h) = task.borrow_mut().take() {
        h.abort();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RailTarget {
    Pgc(bili_api::PgcId),
    Vod(String),
    Unsupported,
}

fn classify_rail_target(pgc: Option<bili_api::PgcId>, input: &str) -> RailTarget {
    if let Some(id) = pgc {
        RailTarget::Pgc(id)
    } else if !input.is_empty() {
        RailTarget::Vod(input.to_owned())
    } else {
        RailTarget::Unsupported
    }
}

fn overview_progress(item: &PreviewItem) -> Option<f64> {
    if item.duration <= 0 || item.progress == 0 {
        return None;
    }
    match item.watch_state() {
        ToviewWatchState::Finished => Some(1.0),
        ToviewWatchState::Watching => {
            Some((item.progress as f64 / item.duration as f64).clamp(0.0, 1.0))
        }
        ToviewWatchState::Unseen => None,
    }
}

/// Title + `icons::CHEVRON_RIGHT` as one flat button. The allocated block
/// (text, icon, padding) is the hit target — not the icon alone.
fn shelf_heading_btn(title: &str) -> gtk4::Button {
    let label = gtk4::Label::builder().label(title).xalign(0.0).build();
    let icon = gtk4::Image::builder()
        .icon_name(crate::icons::CHEVRON_RIGHT)
        .css_classes(["dim-label"])
        .build();
    let row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(4)
        .build();
    row.append(&label);
    row.append(&icon);
    gtk4::Button::builder()
        .css_classes(["flat", theme::ACCOUNT_SHELF_LINK])
        .halign(gtk4::Align::Start)
        .child(&row)
        .build()
}

fn fill_rail_error(
    slot: &gtk4::Box,
    heading: &impl IsA<gtk4::Widget>,
    message: &str,
    on_retry: impl Fn() + 'static,
) {
    clear_children(slot);
    slot.append(heading);
    let err_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .valign(gtk4::Align::Center)
        .build();
    err_row.append(
        &gtk4::Image::builder()
            .icon_name(crate::icons::WARNING)
            .pixel_size(16)
            .css_classes(["dim-label"])
            .build(),
    );
    err_row.append(
        &gtk4::Label::builder()
            .label(format!("加载失败：{message}"))
            .wrap(true)
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build(),
    );
    let retry = gtk4::Button::builder()
        .label("重试")
        .css_classes(["flat"])
        .valign(gtk4::Align::Center)
        .build();
    retry.connect_clicked(move |_| on_retry());
    err_row.append(&retry);
    slot.append(&err_row);
    slot.set_visible(true);
}

fn clear_slot(slot: &gtk4::Box) {
    clear_children(slot);
    slot.set_visible(false);
}

fn clear_children(box_: &gtk4::Box) {
    while let Some(child) = box_.first_child() {
        box_.remove(&child);
    }
}

fn short_err(err: &bili_api::Error) -> String {
    match err {
        bili_api::Error::NotLoggedIn => "未登录".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发风控，请稍后再试".to_owned(),
        bili_api::Error::Blocked { .. } => "请求被拦截，请稍后再试".to_owned(),
        other => other.to_string(),
    }
}

fn format_money(money: f64) -> String {
    if !money.is_finite() {
        return "0".to_owned();
    }
    if (money - money.round()).abs() < 1e-6 {
        format!("{}", money.round() as i64)
    } else {
        format!("{money:.1}")
    }
}

fn exp_fraction(level: i64, current: i64, next: i64) -> f64 {
    if next <= 0 {
        return if level >= 6 { 1.0 } else { 0.0 };
    }
    (current as f64 / next as f64).clamp(0.0, 1.0)
}

/// Integer module sizing inside a 240×240 canvas with at least `min_quiet`
/// modules on each side. Returns `(canvas_px, module_px, offset_px)`.
pub(crate) fn qr_layout(
    modules: usize,
    target_px: usize,
    min_quiet: usize,
) -> (usize, usize, usize) {
    let min_dim = modules + min_quiet * 2;
    if min_dim == 0 {
        return (target_px, 1, 0);
    }
    if min_dim <= target_px {
        let module_px = (target_px / min_dim).max(1);
        let code_px = modules * module_px;
        let offset = (target_px - code_px) / 2;
        (target_px, module_px, offset)
    } else {
        (min_dim, 1, min_quiet)
    }
}

fn qr_texture(url: &str) -> Result<gdk::MemoryTexture, String> {
    let qr = QrCode::new(url.as_bytes()).map_err(|e| e.to_string())?;
    let w = qr.width();
    let colors = qr.to_colors();
    let (px, module_px, offset) = qr_layout(w, QR_CANVAS_PX, QR_MIN_QUIET_MODULES);
    let mut pixels = vec![255u8; px * px * 4];
    for y in 0..w {
        for x in 0..w {
            if colors[y * w + x] != qrcode::Color::Dark {
                continue;
            }
            let x0 = offset + x * module_px;
            let y0 = offset + y * module_px;
            for dy in 0..module_px {
                for dx in 0..module_px {
                    let i = ((y0 + dy) * px + (x0 + dx)) * 4;
                    pixels[i] = 0;
                    pixels[i + 1] = 0;
                    pixels[i + 2] = 0;
                    pixels[i + 3] = 255;
                }
            }
        }
    }
    Ok(gdk::MemoryTexture::new(
        px as i32,
        px as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(pixels),
        px * 4,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::FavFolder;

    #[test]
    fn classify_rail_target_prefers_pgc_over_input_and_rejects_empty() {
        assert_eq!(
            classify_rail_target(Some(bili_api::PgcId::Episode(326789)), "BV1xx411c7mD"),
            RailTarget::Pgc(bili_api::PgcId::Episode(326789))
        );
        assert_eq!(
            classify_rail_target(Some(bili_api::PgcId::Season(26193)), ""),
            RailTarget::Pgc(bili_api::PgcId::Season(26193))
        );
        assert_eq!(
            classify_rail_target(None, "BV1xx411c7mD"),
            RailTarget::Vod("BV1xx411c7mD".into())
        );
        assert_eq!(classify_rail_target(None, ""), RailTarget::Unsupported);
    }

    #[test]
    fn format_money_drops_whole_fraction() {
        assert_eq!(format_money(12.0), "12");
        assert_eq!(format_money(3.5), "3.5");
        assert_eq!(format_money(f64::NAN), "0");
    }

    #[test]
    fn exp_fraction_clamps_and_lv6_full() {
        assert!((exp_fraction(3, 50, 100) - 0.5).abs() < f64::EPSILON);
        assert_eq!(exp_fraction(6, 28800, 0), 1.0);
        assert_eq!(exp_fraction(1, 0, 0), 0.0);
        assert_eq!(exp_fraction(3, 200, 100), 1.0);
    }

    #[test]
    fn qr_layout_uses_integer_modules_and_quiet_zone_in_240() {
        let (canvas, mod_px, offset) = qr_layout(29, 240, 4);
        assert_eq!(canvas, 240);
        assert_eq!(mod_px, 6);
        assert_eq!(offset, 33);
        assert!(offset >= 4 * mod_px);

        let (canvas2, mod_px2, offset2) = qr_layout(37, 240, 4);
        assert_eq!(canvas2, 240);
        assert!(mod_px2 >= 5);
        assert!(offset2 >= 4 * mod_px2);
    }

    #[test]
    fn classify_bili_error_maps_kinds_and_preserves_sanitized_detail() {
        let kr = classify_bili_error(&bili_api::Error::Keyring("locked".into()));
        assert_eq!(kr.kind, AccountErrorKind::Keyring);
        assert!(kr.detail.contains("locked"));
        assert_eq!(
            error_copy(AccountErrorKind::Keyring),
            (
                crate::icons::KEY,
                "无法保存登录信息",
                "系统密钥环不可用或已锁定。请解锁密钥环，或确认已安装密钥环服务，然后重试。",
            )
        );
        assert_eq!(
            error_copy(AccountErrorKind::Network),
            (
                crate::icons::WIFI_OFF,
                "无法连接到哔哩哔哩",
                "请检查网络连接，然后重试。",
            )
        );
        assert_eq!(
            error_copy(AccountErrorKind::Other),
            (
                crate::icons::WARNING,
                "无法完成登录",
                "哔哩哔哩返回了意外的结果，请稍后重试。",
            )
        );

        let http = classify_bili_error(&bili_api::Error::Http {
            op: "qr_poll",
            status: 502,
        });
        assert_eq!(http.kind, AccountErrorKind::Other);

        let api = classify_bili_error(&bili_api::Error::Api {
            op: "qr_poll",
            code: -412,
            message: "blocked".into(),
        });
        assert_eq!(api.kind, AccountErrorKind::Other);
        assert!(!api.detail.contains("qrcode_key"));
    }

    #[test]
    fn overview_progress_matches_watch_states() {
        let base = PreviewItem {
            title: "t".into(),
            cover: String::new(),
            input: "BV1xx411c7mD".into(),
            pgc: None,
            author_name: "up".into(),
            duration: 100,
            progress: 50,
            view_at: 0,
            business: String::new(),
        };
        assert_eq!(overview_progress(&base), Some(0.5));
        let finished = PreviewItem {
            progress: -1,
            ..base.clone()
        };
        assert_eq!(overview_progress(&finished), Some(1.0));
        let unseen = PreviewItem {
            progress: 0,
            ..base
        };
        assert_eq!(overview_progress(&unseen), None);
    }

    #[test]
    #[ignore = "requires an X11/Wayland display (run under xvfb-run)"]
    fn account_page_widget_checks() {
        adw::init().expect("display");
        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let toasts = adw::ToastOverlay::new();
        let identity_switches: Rc<RefCell<Vec<IdentitySwitchKind>>> = Rc::default();
        let hooks = MineHooks {
            cache,
            toasts: toasts.clone(),
            on_prepared: Rc::new(|_| Ok(())),
            on_open_space: Rc::new(|_, _| {}),
            on_open_follow: Rc::new(|_| {}),
            on_open_fans: Rc::new(|_| {}),
            on_open_later: Rc::new(|| {}),
            on_open_history: Rc::new(|| {}),
            on_open_fav: Rc::new(|_, _| {}),
            on_open_fav_folders: Rc::new(|_| {}),
            on_identity_switch: {
                let switches = Rc::clone(&identity_switches);
                Rc::new(move |kind| switches.borrow_mut().push(kind))
            },
            tab_open: None,
        };
        let page = build_page_offline(client, Duration::from_secs(180), Rc::new(|_| {}), hooks);
        let nav = adw::NavigationView::new();
        nav.set_animate_transitions(false);
        nav.push(page.nav_page());
        toasts.set_child(Some(&nav));
        let win = adw::ApplicationWindow::builder()
            .default_width(1280)
            .default_height(720)
            .content(&toasts)
            .build();
        crate::app_window::reset_stale_focus_chain(win.upcast_ref());
        win.present();

        let ctx = glib::MainContext::default();
        let run_ms = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        run_ms(50);

        let inner = &page._inner;
        let w = &inner.widgets;

        // 1. Loading state spins when mapped and visible.
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("loading"));
        assert!(w.loading_spinner.is_spinning());
        assert!(!w.qr_spinner.is_spinning());

        // 2. QR states: pending -> ready/waiting -> scanned -> expired.
        inner.set_qr_pending();
        w.stack.set_visible_child_name("qr");
        inner.sync_spinners();
        run_ms(20);
        assert!(!w.loading_spinner.is_spinning());
        assert!(w.qr_spinner.is_spinning());

        let tex = qr_texture("https://account.bilibili.com/h5/account-h5/auth/scan-web?k=1")
            .expect("qr texture");
        assert_eq!(tex.width(), 240);
        assert_eq!(tex.height(), 240);
        inner.set_qr_ready(&tex);
        run_ms(20);
        assert!(!w.qr_spinner.is_spinning());
        assert!(!w.qr_cover.is_visible());
        assert_eq!(w.qr_picture.width(), 240);
        assert_eq!(w.qr_picture.height(), 240);
        assert_eq!(w.qr_a11y_status.label().as_str(), "等待扫码");

        inner.set_qr_scanned();
        assert!(w.qr_cover.is_visible());
        assert!(w.qr_scanned_box.is_visible());
        assert_eq!(w.qr_a11y_status.label().as_str(), "已扫码，请在手机上确认");

        inner.set_qr_expired();
        assert!(w.qr_cover.is_visible());
        assert!(w.qr_expired_box.is_visible());
        assert_eq!(w.qr_a11y_status.label().as_str(), "二维码已过期");

        // 3. Error state: 3 kinds + details toggle + reset on next error.
        inner.show_error(AccountError {
            kind: AccountErrorKind::Keyring,
            detail: "Secret Service locked".into(),
        });
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("error"));
        assert_eq!(w.error_status.title().as_str(), "无法保存登录信息");
        assert!(!w.details_revealer.reveals_child());
        inner.toggle_error_details();
        assert!(w.details_revealer.reveals_child());
        assert_eq!(w.details_btn_label.label().as_str(), "隐藏详细信息");
        inner.show_error(AccountError {
            kind: AccountErrorKind::Network,
            detail: "dns error".into(),
        });
        assert_eq!(w.error_status.title().as_str(), "无法连接到哔哩哔哩");
        assert!(!w.details_revealer.reveals_child());
        assert_eq!(w.details_btn_label.label().as_str(), "显示详细信息");

        // 4. Guest state: no saved-account description line and no picker.
        inner.show_guest();
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("guest"));
        assert!(!w.picker.button.is_visible());
        assert!(!w.picker.button.is_mapped());

        // 5. Profile state: card, counts, shelves, scroll buttons, account menu, 480px width.
        let nav_info = NavInfo {
            is_login: true,
            uname: "测试账号".into(),
            mid: 42,
            face: String::new(),
            money: 12.5,
            is_senior_member: false,
            level: bili_api::LevelInfo {
                current_level: 5,
                current_exp: 1000,
                next_exp: 28800,
            },
            wbi_img: bili_api::WbiImg {
                img_url: String::new(),
                sub_url: String::new(),
            },
        };
        inner.mid.set(42);
        *inner.uname.borrow_mut() = "测试账号".into();
        inner.apply_nav_header(&nav_info);
        inner.reset_overview_slots();
        w.stack.set_visible_child_name("profile");
        inner.sync_spinners();
        let mut refreshed_nav = nav_info.clone();
        refreshed_nav.money = 20.0;
        inner.apply_nav_header(&refreshed_nav);
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("profile"));
        assert!(w.exp_meta_label.label().contains("硬币 20"));
        let fav_items: Vec<FavFolder> = (1..=8)
            .map(|i| FavFolder {
                id: i,
                title: format!("收藏夹 {i}"),
                intro: String::new(),
                cover: String::new(),
                media_count: i * 10,
                attr: if i == 1 { 0 } else { 2 },
                mtime: 0,
            })
            .collect();
        // An outstanding shelf must not hold up the other results.
        inner.load_preview(
            &inner.fav_task,
            std::future::pending(),
            AccountInner::apply_fav_result,
        );
        inner.load_preview(
            &inner.stat_task,
            async {
                Ok(NavStat {
                    dynamic_count: 10,
                    following: 25,
                    follower: 100,
                })
            },
            AccountInner::apply_stat,
        );
        run_ms(100);
        assert_eq!(w.following_num_label.label().as_str(), "25");
        assert!(!inner.fav_task.borrow().as_ref().unwrap().is_finished());
        inner.abort_previews();
        inner.apply_fav_result(Ok(FavFolderPage {
            folders: fav_items,
            count: 8,
        }));
        inner.apply_history_result(Err(bili_api::Error::Http {
            op: "history_preview",
            status: 503,
        }));
        inner.apply_toview_result(Ok(ToviewPreview {
            items: vec![PreviewItem {
                title: "稍后再看视频".into(),
                cover: String::new(),
                input: "BV1xx411c7mD".into(),
                pgc: None,
                author_name: "作者".into(),
                duration: 120,
                progress: 60,
                view_at: 0,
                business: String::new(),
            }],
            count: 1,
        }));
        run_ms(50);
        assert_eq!(w.following_num_label.label().as_str(), "25");
        page.adjust_following(-1);
        assert_eq!(w.following_num_label.label().as_str(), "24");
        page.adjust_following(1);
        assert_eq!(w.following_num_label.label().as_str(), "25");
        assert!(w.fav_slot.is_visible());
        assert!(w.toview_slot.is_visible());
        assert!(w.history_slot.is_visible());
        assert!(w.picker.button.is_visible());
        assert!(w.picker.actions.property::<bool>("visible"));

        // Check shelf prev/next scroll buttons on fav_slot (8 tiles > 1040px).
        let head = w
            .fav_slot
            .first_child()
            .and_downcast::<gtk4::Box>()
            .expect("head");
        let next_btn = head
            .last_child()
            .and_downcast::<gtk4::Button>()
            .expect("next");
        let prev_btn = next_btn
            .prev_sibling()
            .and_downcast::<gtk4::Button>()
            .expect("prev");
        let fav_scroll = w
            .fav_slot
            .last_child()
            .and_downcast::<gtk4::ScrolledWindow>()
            .expect("fav shelf scroll");
        let fav_row = fav_scroll
            .first_child()
            .and_then(|vp| vp.first_child())
            .and_downcast::<gtk4::Box>()
            .expect("fav shelf row");
        if let Some(first_tile) = fav_row.first_child() {
            assert!(
                fav_scroll.height() >= first_tile.height(),
                "fav shelf scroll height {} must not clip tile height {}",
                fav_scroll.height(),
                first_tile.height()
            );
        }
        assert!(!prev_btn.is_sensitive());
        assert!(next_btn.is_sensitive());
        next_btn.emit_clicked();
        run_ms(30);
        assert!(prev_btn.is_sensitive());

        // History ends the overview; switcher lives in the HeaderBar.
        assert!(w.history_slot.next_sibling().is_none());
        assert!(
            w.picker
                .button
                .ancestor(adw::HeaderBar::static_type())
                .is_some()
        );
        assert_eq!(
            w.account_card.last_child(),
            Some(w.counts_row.clone().upcast::<gtk4::Widget>())
        );
        assert_eq!(w.counts_row.valign(), gtk4::Align::Center);
        assert_eq!(
            w.counts_row.parent(),
            Some(w.account_card.clone().upcast::<gtk4::Widget>())
        );
        assert_eq!(w.enter_guest_btn.parent(), w.logout_btn.parent());
        assert!(
            w.enter_guest_btn
                .is_ancestor(&w.picker.button.popover().expect("account popover"))
        );
        assert!(
            w.add_btn
                .is_ancestor(&w.picker.button.popover().expect("account popover"))
        );
        let stored = [
            bili_api::StoredAccount {
                mid: 42,
                uname: "测试账号".into(),
                face: String::new(),
            },
            bili_api::StoredAccount {
                mid: 43,
                uname: "宽度有限时应当省略的测试账号昵称".repeat(5),
                face: String::new(),
            },
            bili_api::StoredAccount {
                mid: 44,
                uname: String::new(),
                face: String::new(),
            },
        ];
        inner.apply_accounts(&stored);
        w.picker.button.popup();
        run_ms(120);
        assert_eq!(w.add_btn.icon_name().as_deref(), Some(crate::icons::ADD));
        assert_eq!(w.add_btn.tooltip_text().as_deref(), Some("添加账号"));
        assert!(w.add_btn.label().is_none());
        assert_eq!(w.add_btn.halign(), gtk4::Align::Fill);
        assert!(w.add_btn.hexpands());
        let add_bounds = w
            .add_btn
            .compute_bounds(&w.picker.actions)
            .expect("add bounds");
        assert!(
            (add_bounds.x() + add_bounds.width() / 2.0 - w.picker.actions.width() as f32 / 2.0)
                .abs()
                <= 1.0,
            "the full-width add row stays centered in the action list"
        );
        assert!(
            (add_bounds.width() - w.picker.actions.width() as f32).abs() <= 1.0,
            "add target fills the action list width"
        );
        assert!(w.add_btn.has_css_class(theme::MENU_ROW));
        assert!(w.add_btn.has_css_class(theme::MENU_AVATAR_ACTION_ROW));
        assert!(!w.add_btn.has_css_class(theme::MENU_AVATAR_ROW));
        assert_eq!(
            w.picker.actions.first_child(),
            Some(w.add_btn.clone().upcast())
        );
        let sep = w.add_btn.next_sibling().expect("separator after add row");
        assert!(sep.is::<gtk4::Separator>());
        assert_eq!(sep.next_sibling(), Some(w.enter_guest_btn.clone().upcast()));
        assert_eq!(
            w.enter_guest_btn.next_sibling(),
            Some(w.logout_btn.clone().upcast())
        );
        assert!(w.logout_btn.next_sibling().is_none());
        assert!(w.picker.actions.is_visible());
        let active = w
            .picker
            .rows
            .first_child()
            .and_downcast::<gtk4::Button>()
            .unwrap();
        assert_eq!(active.tooltip_text().as_deref(), Some("测试账号，当前账号"));
        assert_eq!(active.height_request(), -1, "avatar rows grow naturally");
        let content = active.child().expect("account row content");
        assert_eq!(content.margin_top(), 0);
        assert_eq!(content.margin_bottom(), 0);
        assert!(active.has_css_class(theme::MENU_ROW));
        assert!(active.has_css_class(theme::MENU_AVATAR_ROW));
        let avatar = content
            .first_child()
            .and_downcast::<adw::Avatar>()
            .expect("account avatar");
        let body = w.picker.actions.parent().expect("menu body");
        assert!(body.has_css_class(theme::MENU_BODY));
        let popover = w.picker.button.popover().expect("account popover");
        // Compare physical bounds in one coordinate space, including CSS padding.
        let avatar_bounds = avatar.compute_bounds(&popover).expect("avatar bounds");
        let row_bounds = active.compute_bounds(&popover).expect("avatar row bounds");
        assert!(
            (add_bounds.height() - row_bounds.height()).abs() <= 1.0,
            "add and avatar rows have equal outer heights"
        );
        assert!(
            (add_bounds.height() - 44.0).abs() <= 1.0,
            "add row outer height is 44px"
        );
        assert!(
            (row_bounds.height() - 44.0).abs() <= 1.0,
            "avatar row outer height is 44px"
        );
        let body_bounds = body.compute_bounds(&popover).expect("menu body bounds");
        let row_left = avatar_bounds.x() - row_bounds.x();
        let row_top = avatar_bounds.y() - row_bounds.y();
        assert!(
            (row_left - row_top).abs() <= 1.0,
            "avatar row leading/top insets differ: {row_left}/{row_top}"
        );
        assert!((row_left - 6.0).abs() <= 1.0 && (row_top - 6.0).abs() <= 1.0);
        let body_left = avatar_bounds.x() - body_bounds.x();
        let body_top = avatar_bounds.y() - body_bounds.y();
        assert!(
            (body_left - body_top).abs() <= 1.0,
            "menu body leading/top insets differ: {body_left}/{body_top}"
        );
        assert!((body_left - 12.0).abs() <= 1.0 && (body_top - 12.0).abs() <= 1.0);
        assert_eq!(w.picker.rows.spacing(), 0);
        assert_eq!(w.picker.actions.spacing(), 0);
        let icon = w
            .add_btn
            .child()
            .and_downcast::<gtk4::Image>()
            .expect("centered icon");
        let bounds = icon.compute_bounds(&w.picker.actions).expect("icon bounds");
        assert!(
            (bounds.x() + bounds.width() / 2.0 - (add_bounds.x() + add_bounds.width() / 2.0)).abs()
                <= 1.0
        );
        assert!(
            (bounds.y() + bounds.height() / 2.0 - (add_bounds.y() + add_bounds.height() / 2.0))
                .abs()
                <= 1.0,
            "add icon stays vertically centered"
        );
        assert_eq!(
            active
                .child()
                .unwrap()
                .last_child()
                .and_downcast::<gtk4::Image>()
                .unwrap()
                .icon_name()
                .as_deref(),
            Some(crate::icons::CHECK)
        );
        assert_eq!(
            w.picker
                .rows
                .last_child()
                .unwrap()
                .tooltip_text()
                .as_deref(),
            Some("切换到 已保存账号")
        );
        active.emit_clicked();
        assert!(identity_switches.borrow().is_empty());
        assert_eq!(inner.mid.get(), 42);
        assert!(login::is_target(&nav_info, 42, "42"));
        assert!(!login::is_target(&nav_info, 43, "42"));
        assert!(!login::is_target(&nav_info, 42, "43"));
        let mut expired = nav_info.clone();
        expired.is_login = false;
        assert!(!login::is_target(&expired, 42, "42"));

        // Simulate cancellation with a QR success event already queued.
        let serial = inner.poll_serial.get();
        let generation = inner.generation.get();
        w.stack.set_visible_child_name("qr");
        inner.sync_spinners();
        assert!(!w.picker.button.is_visible());
        w.cancel_qr.set_visible(true);
        w.cancel_qr.emit_clicked();
        assert_ne!(inner.poll_serial.get(), serial);
        assert_eq!(inner.generation.get(), generation);
        assert_eq!(inner.mid.get(), 42);
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("profile"));
        assert!(w.picker.button.is_visible());
        assert!(w.picker.actions.property::<bool>("visible"));
        assert!(w.qr_picture.paintable().is_none());
        assert!(w.history_slot.is_visible());
        assert!(identity_switches.borrow().is_empty());

        // Check logout confirmation dialog: cancel does not switch identity.
        let confirmed = Rc::new(Cell::new(false));
        let dlg = {
            let confirmed = Rc::clone(&confirmed);
            inner.confirm_switch(
                "退出登录",
                "仅退出当前账号，其他账号会保留。已打开的页面和播放窗口会关闭。",
                "退出登录",
                true,
                move || confirmed.set(true),
            )
        };
        run_ms(20);
        assert_eq!(dlg.default_response().as_deref(), Some("cancel"));
        assert_eq!(dlg.close_response().as_str(), "cancel");
        assert_eq!(
            dlg.response_appearance("ok"),
            adw::ResponseAppearance::Destructive
        );
        dlg.response("cancel");
        run_ms(20);
        assert!(!confirmed.get());
        assert!(identity_switches.borrow().is_empty());

        let dlg_ok = {
            let confirmed = Rc::clone(&confirmed);
            inner.confirm_switch(
                "退出登录",
                "仅退出当前账号，其他账号会保留。已打开的页面和播放窗口会关闭。",
                "退出登录",
                true,
                move || confirmed.set(true),
            )
        };
        run_ms(20);
        dlg_ok.response("ok");
        run_ms(20);
        assert!(confirmed.get());

        let guest_dlg = inner.confirm_switch(
            "退出游客模式",
            "将切回已保存的账号。\n已打开的页面（正在看的视频、直播间等）会被关闭。",
            "退出",
            false,
            || {},
        );
        run_ms(20);
        assert_eq!(guest_dlg.default_response().as_deref(), Some("ok"));
        assert_eq!(
            guest_dlg.response_appearance("ok"),
            adw::ResponseAppearance::Suggested
        );
        guest_dlg.response("cancel");
        run_ms(20);

        // Check narrow 480px measurement fits without overflow.
        let (min_w, _, _, _) = page
            .nav_page()
            .child()
            .expect("child")
            .measure(gtk4::Orientation::Horizontal, -1);
        assert!(min_w <= 480, "min width {min_w} exceeds 480");

        win.set_default_size(480, 720);
        run_ms(180);
        assert_eq!(w.account_card.orientation(), gtk4::Orientation::Vertical);
        assert!(w.picker.button.is_mapped());
        assert!(w.picker.button.height() >= 32);

        // 6. Idle 2000ms zero-frames check.
        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            win.frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        // GTK4 ScrolledWindow overlay scrollbar waits ~2.3 s after scroll
        // before running a ~1 s fade-out animation.
        run_ms(4500);
        frames.set(0);
        run_ms(2000);
        assert_eq!(frames.get(), 0, "idle AccountPage draws nothing");

        // Signed-out accounts remain selectable via the same HeaderBar button; guest mode hides it.
        inner.retire_overview();
        assert!(w.picker.rows.first_child().is_none());
        assert!(!w.picker.button.is_visible());
        w.stack.set_visible_child_name("qr");
        inner.sync_spinners();
        assert!(!w.picker.button.is_visible());
        inner.apply_accounts(&stored[1..]);
        assert!(w.picker.button.is_visible());
        assert!(!w.picker.actions.property::<bool>("visible"));
        inner.apply_accounts(&[]);
        assert!(!w.picker.button.is_visible());
        inner.show_guest();
        assert!(!w.picker.button.is_visible());
        assert!(!w.picker.button.is_mapped());

        // Unmap stops any spinner even if switched back to loading.
        w.stack.set_visible_child_name("loading");
        inner.sync_spinners();
        assert!(w.loading_spinner.is_spinning());
        win.set_visible(false);
        run_ms(20);
        assert!(!w.loading_spinner.is_spinning());

        win.close();
    }
}
