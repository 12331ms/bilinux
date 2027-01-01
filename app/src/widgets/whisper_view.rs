//! Adaptive split-view private-message (whisper) tab for the Messages page.
//!
//! Uses `AdwBreakpointBin(max-width: 720sp)` + `AdwNavigationSplitView`:
//! wide windows show the session sidebar alongside the conversation stream;
//! narrow windows collapse into a master/detail navigation split with a back
//! button in the chat header. Zero background timers or periodic polling.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use bili_api::{
    Client, DynPic, WHISPER_MSG_PAGE_SIZE, WHISPER_SESSION_PAGE_SIZE, WhisperBody,
    WhisperFetchCursor, WhisperMsg, WhisperMsgPage, WhisperSession, WhisperSessionFilter,
    WhisperSessionPage, WhisperUserCard,
};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::feed_model::content_shorter_than_viewport;
use crate::icons;
use crate::link_open::LinkFn;
use crate::msg_alert::{MsgBadge, after_message_paint};
use crate::runtime;
use crate::theme;
use crate::whisper_model::{
    SessionProfile, WhisperChatModel, WhisperChatSnapshot, WhisperChatTicket,
    WhisperSessionListModel, WhisperSessionTicket, format_msg_time, should_show_time_divider,
    whisper_write_error_text,
};
use crate::widgets::bili_badge::OfficialBadge;
use crate::widgets::chips::group_chip;
use crate::widgets::grid_end::GridEndOverlay;
use crate::widgets::whisper_composer::WhisperComposer;
use crate::widgets::whisper_msg_row::{
    WhisperMsgCallbacks, WhisperMsgObject, WhisperMsgRow, WhisperMsgRowData,
};
use crate::widgets::whisper_session_row::{
    WhisperSessionAction, WhisperSessionObject, WhisperSessionRow,
};

const BREAKPOINT_CONDITION: &str = "max-width: 720sp";
const HEADER_AVATAR_SIZE: i32 = 32;
const OLDER_SCROLL_THRESHOLD: f64 = 80.0;
const CHAT_CACHE_MAX: usize = 16;
const CHAT_PREFETCH_COUNT: usize = 2;

enum SessionLoadEvent {
    Page(bili_api::Result<WhisperSessionPage>),
    Cards {
        requested: Vec<u64>,
        cards: bili_api::Result<HashMap<u64, WhisperUserCard>>,
    },
}

type SpaceFn = Rc<dyn Fn(i64, String)>;
type ImageFn = Rc<dyn Fn(Rc<[DynPic]>, usize)>;

#[derive(Default)]
struct Handlers {
    open_space: Option<SpaceFn>,
    open_link: Option<LinkFn>,
    open_image: Option<ImageFn>,
}

pub struct WhisperView {
    root: adw::BreakpointBin,
    split: adw::NavigationSplitView,
    header_size_group: gtk4::SizeGroup,
    client: Client,
    cache: Rc<CoverCache>,
    toasts: adw::ToastOverlay,
    badge: Rc<MsgBadge>,
    handlers: Rc<RefCell<Handlers>>,

    // Left column (sessions).
    all_chip: gtk4::ToggleButton,
    unfollow_chip: gtk4::ToggleButton,
    session_model: RefCell<WhisperSessionListModel>,
    session_store: gio::ListStore,
    session_stack: gtk4::Stack,
    session_status: adw::StatusPage,
    session_spinner: gtk4::Spinner,
    session_retry_btn: gtk4::Button,
    session_vadj: gtk4::Adjustment,
    session_list_end: GridEndOverlay,

    // Right column (active conversation).
    content_stack: gtk4::Stack,
    back_btn: gtk4::Button,
    peer_avatar_wrap: gtk4::Box,
    peer_avatar: adw::Avatar,
    peer_avatar_url: RefCell<Option<String>>,
    peer_name: gtk4::Label,
    peer_verified: OfficialBadge,
    peer_dnd: gtk4::Image,
    peer_space: RefCell<Option<(i64, String)>>,
    chat_refresh_btn: gtk4::Button,
    chat_body_stack: gtk4::Stack,
    chat_status: adw::StatusPage,
    chat_spinner: gtk4::Spinner,
    chat_retry_btn: gtk4::Button,
    older_bar: gtk4::Box,
    older_spinner: gtk4::Spinner,
    older_label: gtk4::Label,
    older_btn: gtk4::Button,
    msg_store: gio::ListStore,
    msg_list_view: gtk4::ListView,
    msg_vadj: gtk4::Adjustment,
    chat_model: RefCell<WhisperChatModel>,
    chat_cache: RefCell<HashMap<u64, WhisperChatSnapshot>>,
    chat_cache_order: RefCell<VecDeque<u64>>,
    prefetched_chats: RefCell<HashSet<u64>>,
    composer: Rc<WhisperComposer>,

    // Lifecycle & selection state.
    selected_talker: Cell<Option<u64>>,
    /// Cached `(talker_id, profile, is_dnd)` for the currently open chat so
    /// sidebar refreshes or filter switches do not wipe peer avatars/links.
    active_peer: RefCell<Option<(u64, SessionProfile, bool)>>,
    active_tab: Cell<bool>,
    pending_reenter_sync: Cell<bool>,
    fetching_newer: Cell<Option<WhisperChatTicket>>,
    fetch_after_send: Cell<bool>,
    logged_in: Cell<bool>,
    identity_gen: Cell<u32>,
    open_talker_gen: Cell<u32>,
    withdrawing_keys: RefCell<HashSet<u64>>,
    pending_removes: Rc<RefCell<HashSet<u64>>>,
    suppress_older_scroll: Cell<bool>,
    msg_anchor_gen: Cell<u32>,
    pending_older_load: Cell<bool>,
    pending_older_bar_sync: Cell<bool>,
    last_msg_scroll: Cell<f64>,
    pending_scroll_bottom: Cell<bool>,
    older_failed: Cell<bool>,
}

impl WhisperView {
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        badge: Rc<MsgBadge>,
        logged_in: bool,
    ) -> Rc<Self> {
        theme::install();
        let handlers = Rc::new(RefCell::new(Handlers::default()));

        // --- Sidebar (session list) ---
        let all_chip = group_chip("全部");
        all_chip.set_active(true);
        let unfollow_chip = group_chip("未关注");
        unfollow_chip.set_group(Some(&all_chip));
        let filter_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .css_classes([theme::WHISPER_FILTER_BAR])
            .build();
        filter_bar.append(&all_chip);
        filter_bar.append(&unfollow_chip);

        let session_store = gio::ListStore::new::<WhisperSessionObject>();
        let session_list_view = gtk4::ListView::new(
            Some(gtk4::NoSelection::new(Some(session_store.clone()))),
            None::<gtk4::SignalListItemFactory>,
        );
        session_list_view.set_single_click_activate(true);
        session_list_view.set_hexpand(true);
        session_list_view.set_vexpand(true);
        session_list_view.add_css_class(theme::WHISPER_SESSION_LIST);
        let session_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .child(&session_list_view)
            .build();
        crate::widgets::smooth_scroll::install(&session_scroll);
        let session_vadj = session_scroll.vadjustment();
        let session_list_end = GridEndOverlay::for_widget(&session_scroll, &session_list_view);

        let session_spinner = gtk4::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk4::Align::Center)
            .build();
        let session_retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::STATUS_PILL])
            .build();
        let session_status = adw::StatusPage::builder()
            .title("加载中")
            .css_classes([theme::STATUS_PAGE])
            .child(&session_spinner)
            .vexpand(true)
            .build();

        let session_stack = gtk4::Stack::new();
        session_stack.set_transition_type(gtk4::StackTransitionType::None);
        session_stack.set_vexpand(true);
        session_stack.add_named(session_list_end.widget(), Some("list"));
        session_stack.add_named(&session_status, Some("status"));
        session_stack.set_visible_child_name("status");

        let sidebar_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .vexpand(true)
            .css_classes([theme::WHISPER_SIDEBAR])
            .build();
        sidebar_box.append(&filter_bar);
        sidebar_box.append(&session_stack);

        let sidebar_page = adw::NavigationPage::builder()
            .title("会话")
            .tag("whisper-sessions")
            .child(&sidebar_box)
            .build();

        // --- Content (active conversation) ---
        let empty_status = adw::StatusPage::builder()
            .icon_name(icons::MESSAGES)
            .title("选择一个会话")
            .description("从左侧列表选择会话查看私信")
            .css_classes([theme::STATUS_PAGE])
            .vexpand(true)
            .hexpand(true)
            .build();

        let back_btn = gtk4::Button::builder()
            .icon_name(icons::CHEVRON_LEFT)
            .tooltip_text("返回会话列表")
            .css_classes(["flat", theme::ICON_BTN])
            .visible(false)
            .valign(gtk4::Align::Center)
            .build();
        let peer_avatar = adw::Avatar::new(HEADER_AVATAR_SIZE, None, true);
        let peer_avatar_wrap = gtk4::Box::builder()
            .valign(gtk4::Align::Center)
            .css_classes([theme::MSG_AVATAR])
            .build();
        peer_avatar_wrap.append(&peer_avatar);
        let peer_name = gtk4::Label::builder()
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .xalign(0.0)
            .css_classes([theme::WHISPER_CHAT_TITLE])
            .build();
        let peer_verified = OfficialBadge::inline(15);
        let peer_dnd = gtk4::Image::builder()
            .icon_name(icons::VOLUME_OFF)
            .pixel_size(14)
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label"])
            .visible(false)
            .build();
        let peer_meta = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .build();
        peer_meta.append(&peer_name);
        peer_meta.append(&peer_verified);
        peer_meta.append(&peer_dnd);
        let chat_refresh_btn = gtk4::Button::builder()
            .icon_name(icons::REFRESH)
            .tooltip_text("刷新对话")
            .css_classes(["flat", theme::ICON_BTN])
            .valign(gtk4::Align::Center)
            .build();

        let chat_header = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .css_classes([theme::WHISPER_CHAT_HEADER])
            .build();
        chat_header.append(&back_btn);
        chat_header.append(&peer_avatar_wrap);
        chat_header.append(&peer_meta);
        chat_header.append(&chat_refresh_btn);
        let header_size_group = gtk4::SizeGroup::new(gtk4::SizeGroupMode::Vertical);

        let older_spinner = gtk4::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .visible(false)
            .build();
        let older_label = gtk4::Label::builder().css_classes(["dim-label"]).build();
        let older_btn = gtk4::Button::builder()
            .label("加载更早消息")
            .css_classes(["flat", theme::WHISPER_NOTIFY_LINK])
            .visible(false)
            .build();
        let older_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .halign(gtk4::Align::Center)
            .css_classes([theme::WHISPER_OLDER_BAR])
            .visible(false)
            .build();
        older_bar.append(&older_spinner);
        older_bar.append(&older_label);
        older_bar.append(&older_btn);

        let msg_store = gio::ListStore::new::<WhisperMsgObject>();
        let msg_list_view = gtk4::ListView::new(
            Some(gtk4::NoSelection::new(Some(msg_store.clone()))),
            None::<gtk4::SignalListItemFactory>,
        );
        msg_list_view.set_single_click_activate(false);
        msg_list_view.set_hexpand(true);
        msg_list_view.set_vexpand(true);
        msg_list_view.add_css_class(theme::WHISPER_MSG_LIST);

        let msg_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .hexpand(true)
            .child(&msg_list_view)
            .build();
        crate::widgets::smooth_scroll::install(&msg_scroll);
        let msg_vadj = msg_scroll.vadjustment();

        let chat_list_container = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .vexpand(true)
            .hexpand(true)
            .build();
        chat_list_container.append(&older_bar);
        chat_list_container.append(&msg_scroll);

        let chat_spinner = gtk4::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk4::Align::Center)
            .build();
        let chat_retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::STATUS_PILL])
            .build();
        let chat_status = adw::StatusPage::builder()
            .title("加载中")
            .css_classes([theme::STATUS_PAGE])
            .child(&chat_spinner)
            .vexpand(true)
            .hexpand(true)
            .build();

        let chat_body_stack = gtk4::Stack::new();
        chat_body_stack.set_transition_type(gtk4::StackTransitionType::None);
        chat_body_stack.set_vexpand(true);
        chat_body_stack.set_hexpand(true);
        chat_body_stack.add_named(&chat_list_container, Some("list"));
        chat_body_stack.add_named(&chat_status, Some("status"));
        chat_body_stack.set_visible_child_name("status");

        let composer = WhisperComposer::new(client.clone(), toasts.clone());

        let chat_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .vexpand(true)
            .hexpand(true)
            .build();
        chat_box.append(&chat_header);
        chat_box.append(&chat_body_stack);
        chat_box.append(composer.widget());

        let content_stack = gtk4::Stack::new();
        content_stack.set_transition_type(gtk4::StackTransitionType::None);
        content_stack.set_vexpand(true);
        content_stack.set_hexpand(true);
        content_stack.add_named(&empty_status, Some("empty"));
        content_stack.add_named(&chat_box, Some("chat"));
        content_stack.set_visible_child_name("empty");

        let content_page = adw::NavigationPage::builder()
            .title("对话")
            .tag("whisper-chat")
            .child(&content_stack)
            .build();

        let split = adw::NavigationSplitView::builder()
            .min_sidebar_width(280.0)
            .max_sidebar_width(340.0)
            .sidebar_width_fraction(0.32)
            .sidebar(&sidebar_page)
            .content(&content_page)
            .hexpand(true)
            .vexpand(true)
            .build();

        let root = adw::BreakpointBin::builder()
            .width_request(360)
            .height_request(240)
            .hexpand(true)
            .vexpand(true)
            .child(&split)
            .build();
        let condition = adw::BreakpointCondition::parse(BREAKPOINT_CONDITION)
            .expect("static whisper breakpoint condition parses");
        let breakpoint = adw::Breakpoint::new(condition);
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        root.add_breakpoint(breakpoint);

        let this = Rc::new(Self {
            root,
            split,
            header_size_group,
            client,
            cache,
            toasts,
            badge,
            handlers,
            all_chip,
            unfollow_chip,
            session_model: RefCell::new(WhisperSessionListModel::new()),
            session_store,
            session_stack,
            session_status,
            session_spinner,
            session_retry_btn,
            session_vadj,
            session_list_end,
            content_stack,
            back_btn,
            peer_avatar_wrap,
            peer_avatar,
            peer_avatar_url: RefCell::new(None),
            peer_name,
            peer_verified,
            peer_dnd,
            peer_space: RefCell::new(None),
            chat_refresh_btn,
            chat_body_stack,
            chat_status,
            chat_spinner,
            chat_retry_btn,
            older_bar,
            older_spinner,
            older_label,
            older_btn,
            msg_store,
            msg_list_view,
            msg_vadj,
            chat_model: RefCell::new(WhisperChatModel::new()),
            chat_cache: RefCell::new(HashMap::new()),
            chat_cache_order: RefCell::new(VecDeque::new()),
            prefetched_chats: RefCell::new(HashSet::new()),
            composer,
            selected_talker: Cell::new(None),
            active_peer: RefCell::new(None),
            active_tab: Cell::new(false),
            pending_reenter_sync: Cell::new(false),
            fetching_newer: Cell::new(None),
            fetch_after_send: Cell::new(false),
            logged_in: Cell::new(logged_in),
            identity_gen: Cell::new(0),
            open_talker_gen: Cell::new(0),
            withdrawing_keys: RefCell::new(HashSet::new()),
            pending_removes: Rc::default(),
            suppress_older_scroll: Cell::new(false),
            msg_anchor_gen: Cell::new(0),
            pending_older_load: Cell::new(false),
            pending_older_bar_sync: Cell::new(false),
            last_msg_scroll: Cell::new(0.0),
            pending_scroll_bottom: Cell::new(false),
            older_failed: Cell::new(false),
        });
        this.header_size_group.add_widget(&filter_bar);
        this.header_size_group.add_widget(&chat_header);
        this.bind_signals(&session_list_view);
        this
    }

    pub fn widget(&self) -> &adw::BreakpointBin {
        &self.root
    }

    pub fn connect_open_space(&self, f: SpaceFn) {
        self.handlers.borrow_mut().open_space = Some(f);
    }

    pub fn connect_open_link(&self, f: LinkFn) {
        self.handlers.borrow_mut().open_link = Some(f);
    }

    pub fn connect_open_image(&self, f: ImageFn) {
        self.handlers.borrow_mut().open_image = Some(f);
    }

    fn bind_signals(self: &Rc<Self>, session_list_view: &gtk4::ListView) {
        // Attach sidebar session list factory (needs weak self for row actions).
        let session_factory = gtk4::SignalListItemFactory::new();
        session_factory.connect_setup(|_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            list_item.set_child(Some(&WhisperSessionRow::new()));
        });
        {
            let weak = Rc::downgrade(self);
            session_factory.connect_bind(move |_, object| {
                let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let (Some(row), Some(obj), Some(this)) = (
                    list_item.child().and_downcast::<WhisperSessionRow>(),
                    list_item.item().and_downcast::<WhisperSessionObject>(),
                    weak.upgrade(),
                ) else {
                    return;
                };
                let weak_act = Rc::downgrade(&this);
                let on_action = Rc::new(move |talker_id, action| {
                    if let Some(this) = weak_act.upgrade() {
                        this.on_session_action(talker_id, action);
                    }
                });
                row.bind(&obj, &this.cache, Some(on_action));
            });
        }
        session_factory.connect_unbind(|_, object| {
            if let Some(row) = object
                .downcast_ref::<gtk4::ListItem>()
                .and_then(|li| li.child())
                .and_downcast::<WhisperSessionRow>()
            {
                row.unbind();
            }
        });
        session_list_view.set_factory(Some(&session_factory));

        // Attach message list factory (needs weak self for image-viewer & withdraw).
        let msg_factory = gtk4::SignalListItemFactory::new();
        msg_factory.connect_setup(|_, object| {
            let Some(item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            item.set_child(Some(&WhisperMsgRow::new()));
        });
        {
            let weak = Rc::downgrade(self);
            msg_factory.connect_bind(move |_, object| {
                let Some(item) = object.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let (Some(row), Some(obj), Some(this)) = (
                    item.child().and_downcast::<WhisperMsgRow>(),
                    item.item().and_downcast::<WhisperMsgObject>(),
                    weak.upgrade(),
                ) else {
                    return;
                };
                let callbacks = {
                    let h = this.handlers.borrow();
                    let weak_img = Rc::downgrade(&this);
                    let weak_withdraw = Rc::downgrade(&this);
                    WhisperMsgCallbacks {
                        on_open_space: h.open_space.clone(),
                        on_link: h.open_link.clone(),
                        on_open_image: Some(Rc::new(move |msg_key, msg_seqno| {
                            if let Some(this) = weak_img.upgrade() {
                                this.open_chat_image(msg_key, msg_seqno);
                            }
                        })),
                        on_withdraw: Some(Rc::new(move |msg_key| {
                            if let Some(this) = weak_withdraw.upgrade() {
                                this.withdraw_message(msg_key);
                            }
                        })),
                    }
                };
                row.bind(&obj, &this.cache, callbacks);
            });
        }
        msg_factory.connect_unbind(|_, object| {
            if let Some(row) = object
                .downcast_ref::<gtk4::ListItem>()
                .and_then(|li| li.child())
                .and_downcast::<WhisperMsgRow>()
            {
                row.unbind();
            }
        });
        self.msg_list_view.set_factory(Some(&msg_factory));

        // Composer sent callback -> update sidebar preview & fetch newer messages.
        {
            let weak = Rc::downgrade(self);
            self.composer.set_on_sent(move |talker_id, last_msg| {
                if let Some(this) = weak.upgrade() {
                    this.on_composer_sent(talker_id, last_msg);
                }
            });
        }

        // Breakpoint collapsed <-> back button visibility.
        self.back_btn.set_visible(self.split.is_collapsed());
        {
            let weak = Rc::downgrade(self);
            self.split.connect_collapsed_notify(move |split| {
                if let Some(this) = weak.upgrade() {
                    this.back_btn.set_visible(split.is_collapsed());
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.back_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.split.set_show_content(false);
                }
            });
        }

        // Sidebar filter chips (All / Unfollow).
        {
            let weak = Rc::downgrade(self);
            self.all_chip.connect_toggled(move |chip| {
                if chip.is_active()
                    && let Some(this) = weak.upgrade()
                {
                    this.set_filter(WhisperSessionFilter::All);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.unfollow_chip.connect_toggled(move |chip| {
                if chip.is_active()
                    && let Some(this) = weak.upgrade()
                {
                    this.set_filter(WhisperSessionFilter::Unfollow);
                }
            });
        }

        // Session row activation -> open conversation.
        {
            let weak = Rc::downgrade(self);
            session_list_view.connect_activate(move |_, position| {
                let Some(this) = weak.upgrade() else { return };
                let Some(obj) = this
                    .session_store
                    .item(position)
                    .and_downcast::<WhisperSessionObject>()
                else {
                    return;
                };
                // A late profile-page lookup must not override this click.
                this.open_talker_gen
                    .set(this.open_talker_gen.get().wrapping_add(1));
                this.open_session(obj.talker_id());
            });
        }

        // Sidebar paging & retry.
        {
            let weak = Rc::downgrade(self);
            self.session_retry_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.load_sessions();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.session_vadj.connect_value_changed(move |adj| {
                let Some(this) = weak.upgrade() else { return };
                if !this.is_active() {
                    return;
                }
                let should_load = this.session_model.borrow_mut().scroll_should_load(
                    adj.upper(),
                    adj.value(),
                    adj.page_size(),
                );
                if should_load {
                    this.load_sessions();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.session_vadj.connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.autofill_if_short();
                }
            });
        }

        // Chat header peer avatar & name click -> open space.
        for widget in [
            self.peer_avatar_wrap.upcast_ref::<gtk4::Widget>(),
            self.peer_name.upcast_ref::<gtk4::Widget>(),
        ] {
            let click = gtk4::GestureClick::new();
            click.set_button(1);
            let weak = Rc::downgrade(self);
            click.connect_released(move |gesture, _, _, _| {
                let Some(this) = weak.upgrade() else { return };
                let target = this.peer_space.borrow().clone();
                let handler = this.handlers.borrow().open_space.clone();
                if let (Some((mid, name)), Some(open)) = (target, handler) {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    open(mid, name);
                }
            });
            widget.add_controller(click);
        }

        // Chat manual refresh & retry.
        {
            let weak = Rc::downgrade(self);
            self.chat_refresh_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.refresh_chat();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.chat_retry_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.refresh_chat();
                }
            });
        }

        // Upward older-history scroll trigger & manual fallback button.
        {
            let weak = Rc::downgrade(self);
            self.older_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.load_older();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.msg_vadj.connect_value_changed(move |adj| {
                let Some(this) = weak.upgrade() else { return };
                let val = adj.value();
                let prev = this.last_msg_scroll.replace(val);
                if !this.is_active() || this.suppress_older_scroll.get() {
                    return;
                }
                if val < prev
                    && val <= OLDER_SCROLL_THRESHOLD
                    && adj.upper() > adj.page_size() + 1.0
                {
                    this.schedule_load_older();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.msg_vadj.connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule_sync_older_bar();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.msg_list_view.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    if this.pending_scroll_bottom.get() {
                        this.flush_pending_scroll_bottom();
                    } else {
                        this.schedule_chat_ack();
                    }
                }
            });
        }

        // Visibility-gated spinner sync on map/unmap.
        {
            let weak = Rc::downgrade(self);
            self.root.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    if this.pending_reenter_sync.replace(false) {
                        this.sync_latest_in_place();
                    }
                    this.sync_spinners();
                    this.autofill_if_short();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.root.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.pending_reenter_sync.set(this.active_tab.get());
                    this.stop_activity();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.session_status.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sync_spinners();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.session_status.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.session_spinner.stop();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.chat_status.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sync_spinners();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.chat_status.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.chat_spinner.stop();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.older_bar.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sync_spinners();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.older_bar.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.older_spinner.stop();
                }
            });
        }
    }

    fn is_active(&self) -> bool {
        self.logged_in.get() && self.active_tab.get() && self.root.is_mapped()
    }

    fn cache_clear(&self) {
        self.chat_cache.borrow_mut().clear();
        self.chat_cache_order.borrow_mut().clear();
        self.prefetched_chats.borrow_mut().clear();
    }

    fn cache_remove(&self, talker_id: u64) {
        self.chat_cache.borrow_mut().remove(&talker_id);
        self.chat_cache_order
            .borrow_mut()
            .retain(|&id| id != talker_id);
    }

    fn cache_get(&self, talker_id: u64) -> Option<WhisperChatSnapshot> {
        let snap = self.chat_cache.borrow().get(&talker_id)?.clone();
        let mut order = self.chat_cache_order.borrow_mut();
        order.retain(|&id| id != talker_id);
        order.push_back(talker_id);
        Some(snap)
    }

    fn cache_put(&self, talker_id: u64, snap: WhisperChatSnapshot) {
        let mut cache = self.chat_cache.borrow_mut();
        let mut order = self.chat_cache_order.borrow_mut();
        order.retain(|&id| id != talker_id);
        order.push_back(talker_id);
        cache.insert(talker_id, snap);
        while order.len() > CHAT_CACHE_MAX {
            if let Some(evicted) = order.pop_front() {
                cache.remove(&evicted);
            }
        }
    }

    fn save_active_chat_to_cache(&self) {
        if let Some((talker_id, snap)) = self.chat_model.borrow().snapshot() {
            self.cache_put(talker_id, snap);
        }
    }

    /// Called by `MessagesPage` when switching to/from the Whisper tab or
    /// leaving the Messages destination.
    pub fn set_active(self: &Rc<Self>, active: bool) {
        let entering = !self.active_tab.replace(active);
        if !active {
            self.pending_reenter_sync.set(false);
            self.stop_activity();
            return;
        }
        if self.logged_in.get() && !self.session_model.borrow().started() {
            self.load_sessions();
        } else if entering {
            self.sync_latest_in_place();
        }
        self.sync_spinners();
        self.autofill_if_short();
        self.schedule_chat_ack();
    }

    pub fn on_whisper_unread_increased(self: &Rc<Self>) {
        self.sync_latest_in_place();
    }

    /// Reconcile both panes without entering a loading state or resetting scroll.
    fn sync_latest_in_place(self: &Rc<Self>) {
        if !self.logged_in.get() || !self.active_tab.get() {
            return;
        }
        if !self.root.is_mapped() {
            self.pending_reenter_sync.set(true);
            return;
        }
        if !self.chat_model.borrow().failed_initial() {
            self.fetch_newer_messages();
        }
        let Some(ticket) = self.session_model.borrow_mut().begin_refresh_top() else {
            return;
        };
        let id_gen = self.identity_gen.get();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        let request = runtime::spawn(async move {
            client
                .whisper_sessions(ticket.filter, None, WHISPER_SESSION_PAGE_SIZE)
                .await
        });
        glib::spawn_future_local(async move {
            let result = request.await;
            let Some(this) = weak.upgrade() else { return };
            if !this.logged_in.get() || this.identity_gen.get() != id_gen {
                return;
            }
            let page = match result {
                Ok(Ok(mut page)) => {
                    let pending = this.pending_removes.borrow();
                    page.sessions.retain(|s| !pending.contains(&s.talker_id));
                    Some(page)
                }
                _ => {
                    tracing::debug!("whisper session refresh failed");
                    None
                }
            };
            let Some(missing) = this
                .session_model
                .borrow_mut()
                .finish_refresh_top(ticket, page)
            else {
                return;
            };
            this.sync_session_store();
            if this.session_store.n_items() > 0 {
                this.session_stack.set_visible_child_name("list");
                this.session_list_end
                    .set_end(this.session_model.borrow().end(), true);
            }
            this.fetch_user_cards(missing);
            this.sync_active_peer();
        });
    }

    /// Stop every spinner immediately (tab switch, unmap, destination leave, logout).
    pub fn stop_activity(&self) {
        self.pending_older_load.set(false);
        self.session_spinner.stop();
        self.chat_spinner.stop();
        self.older_spinner.stop();
        self.composer.stop_activity();
    }

    /// Synchronize spinner animation with visibility and loading state.
    pub fn sync_spinners(&self) {
        let active = self.is_active();
        let session_loading = active
            && self.session_status.is_mapped()
            && self.session_stack.visible_child_name().as_deref() == Some("status")
            && self.session_status.child().as_ref() == Some(self.session_spinner.upcast_ref())
            && self.session_model.borrow().loading();
        if session_loading {
            self.session_spinner.start();
        } else {
            self.session_spinner.stop();
        }

        let chat_loading = active
            && self.chat_status.is_mapped()
            && self.content_stack.visible_child_name().as_deref() == Some("chat")
            && self.chat_body_stack.visible_child_name().as_deref() == Some("status")
            && self.chat_status.child().as_ref() == Some(self.chat_spinner.upcast_ref())
            && self.chat_model.borrow().loading_initial();
        if chat_loading {
            self.chat_spinner.start();
        } else {
            self.chat_spinner.stop();
        }

        let older_loading = active
            && self.older_bar.is_mapped()
            && self.chat_body_stack.visible_child_name().as_deref() == Some("list")
            && self.chat_model.borrow().loading_older();
        if older_loading {
            self.older_spinner.start();
        } else {
            self.older_spinner.stop();
        }
        self.composer.sync_spinners();
    }

    /// Reset all whisper state on login/logout/account switch.
    pub fn set_logged_in(self: &Rc<Self>, logged_in: bool) {
        self.stop_activity();
        self.logged_in.set(logged_in);
        self.pending_reenter_sync.set(false);
        self.fetching_newer.set(None);
        if !logged_in {
            self.active_tab.set(false);
        }
        self.identity_gen
            .set(self.identity_gen.get().wrapping_add(1));
        self.open_talker_gen
            .set(self.open_talker_gen.get().wrapping_add(1));
        self.withdrawing_keys.borrow_mut().clear();
        self.cache_clear();
        self.session_model.borrow_mut().clear_identity();
        self.chat_model.borrow_mut().close();
        self.composer.clear_all();
        self.selected_talker.set(None);
        *self.active_peer.borrow_mut() = None;
        self.suppress_older_scroll.set(false);
        self.msg_anchor_gen
            .set(self.msg_anchor_gen.get().wrapping_add(1));
        self.pending_older_load.set(false);
        self.pending_older_bar_sync.set(false);
        self.last_msg_scroll.set(0.0);
        self.pending_scroll_bottom.set(false);
        self.older_failed.set(false);
        self.session_store.remove_all();
        self.msg_store.remove_all();
        self.session_list_end.set_end(false, false);
        self.session_vadj.set_value(0.0);
        self.msg_vadj.set_value(0.0);
        *self.peer_avatar_url.borrow_mut() = None;
        *self.peer_space.borrow_mut() = None;
        self.peer_avatar.set_custom_image(None::<&gdk::Paintable>);
        self.peer_avatar.set_text(None);
        self.peer_name.set_label("");
        self.peer_verified.set_kind(None);
        self.peer_dnd.set_visible(false);
        self.older_bar.set_visible(false);
        self.older_btn.set_visible(false);
        self.content_stack.set_visible_child_name("empty");
        self.split.set_show_content(false);
        if !self.all_chip.is_active() {
            self.all_chip.set_active(true);
        }
        if logged_in && self.active_tab.get() {
            self.load_sessions();
        }
    }

    pub fn blocks_refresh(&self) -> bool {
        self.composer.blocks_refresh()
    }

    /// Manual refresh from the Messages page header button.
    pub fn refresh(self: &Rc<Self>) {
        if !self.logged_in.get() {
            return;
        }
        self.stop_activity();
        self.cache_clear();
        self.session_list_end.set_end(false, false);
        self.session_model.borrow_mut().restart();
        self.session_store.remove_all();
        self.session_vadj.set_value(0.0);
        self.load_sessions();
        if self.chat_model.borrow().talker_id().is_some() {
            self.refresh_chat();
        }
    }

    fn set_filter(self: &Rc<Self>, filter: WhisperSessionFilter) {
        if !self.session_model.borrow_mut().set_filter(filter) {
            return;
        }
        self.session_list_end.set_end(false, false);
        self.session_store.remove_all();
        self.session_vadj.set_value(0.0);
        if self.logged_in.get() {
            self.load_sessions();
        }
    }

    fn load_sessions(self: &Rc<Self>) {
        if !self.logged_in.get() {
            return;
        }
        let Some(ticket) = self.session_model.borrow_mut().begin_load() else {
            return;
        };
        if self.session_store.n_items() == 0 {
            self.show_session_loading();
        }
        self.sync_spinners();
        let client = self.client.clone();
        let id_gen = self.identity_gen.get();
        let queried = self.session_model.borrow().queried_uids_snapshot();
        let (tx, rx) = async_channel::bounded::<SessionLoadEvent>(2);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !weak
                .upgrade()
                .is_some_and(|this| this.session_model.borrow().accepts(ticket))
            {
                return;
            }
            let handle = runtime::spawn(async move {
                let page_res = client
                    .whisper_sessions(ticket.filter, ticket.end_ts, WHISPER_SESSION_PAGE_SIZE)
                    .await;
                let missing = match &page_res {
                    Ok(page) => {
                        let mut seen = HashSet::new();
                        page.sessions
                            .iter()
                            .filter(|s| {
                                s.talker_id > 0
                                    && s.system_msg_type == 0
                                    && s.account_info.is_none()
                                    && !queried.contains(&s.talker_id)
                                    && seen.insert(s.talker_id)
                            })
                            .map(|s| s.talker_id)
                            .collect()
                    }
                    Err(_) => Vec::new(),
                };
                if tx.send(SessionLoadEvent::Page(page_res)).await.is_err() {
                    return;
                }
                if !missing.is_empty() {
                    let cards = client.whisper_user_cards(&missing).await;
                    let _ = tx
                        .send(SessionLoadEvent::Cards {
                            requested: missing,
                            cards,
                        })
                        .await;
                }
            });
            while let Ok(ev) = rx.recv().await {
                let Some(this) = weak.upgrade() else { return };
                match ev {
                    SessionLoadEvent::Page(Ok(page)) => {
                        if !this.session_model.borrow().accepts(ticket) {
                            return;
                        }
                        this.on_sessions_loaded_inner(ticket, page, true, true);
                    }
                    SessionLoadEvent::Page(Err(e)) => {
                        this.on_sessions_failed(ticket, &error_text(&e));
                        return;
                    }
                    SessionLoadEvent::Cards { requested, cards } => {
                        if !this.logged_in.get() || this.identity_gen.get() != id_gen {
                            return;
                        }
                        match cards {
                            Ok(cards) => this.apply_user_cards(&requested, cards),
                            Err(e) => tracing::debug!(error = %e, "whisper user cards failed"),
                        }
                    }
                }
            }
            if let Err(e) = handle.await {
                tracing::warn!(error = %e, "whisper sessions join failed");
                if let Some(this) = weak.upgrade() {
                    this.on_sessions_failed(ticket, "后台任务失败");
                }
            }
        });
    }

    #[cfg(test)]
    fn on_sessions_loaded(self: &Rc<Self>, ticket: WhisperSessionTicket, page: WhisperSessionPage) {
        self.on_sessions_loaded_inner(ticket, page, false, false);
    }

    fn on_sessions_loaded_inner(
        self: &Rc<Self>,
        ticket: WhisperSessionTicket,
        page: WhisperSessionPage,
        skip_card_fetch: bool,
        enable_prefetch: bool,
    ) {
        let missing = {
            let mut model = self.session_model.borrow_mut();
            let Some(fresh) = model.loaded(ticket, page) else {
                return;
            };
            model.missing_card_uids(&fresh)
        };
        self.sync_session_store();
        let end = self.session_model.borrow().end();
        self.session_list_end
            .set_end(end, self.session_store.n_items() > 0);

        if !skip_card_fetch && !missing.is_empty() {
            self.fetch_user_cards(missing);
        }
        if enable_prefetch
            && ticket.end_ts.is_none()
            && self.is_active()
            && self.chat_model.borrow().talker_id().is_none()
        {
            let top_ids: Vec<u64> = self
                .session_model
                .borrow()
                .sessions()
                .iter()
                .map(|s| s.talker_id)
                .filter(|&id| id > 0)
                .take(CHAT_PREFETCH_COUNT)
                .collect();
            self.prefetch_top_chats(&top_ids);
        }

        self.sync_active_peer();

        if self.session_store.n_items() > 0 {
            self.session_spinner.stop();
            self.session_stack.set_visible_child_name("list");
        } else if end {
            self.show_session_empty();
            return;
        } else {
            self.load_sessions();
            return;
        }
        self.sync_spinners();
        if self.session_model.borrow().can_autofill() {
            let weak = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn sync_active_peer(self: &Rc<Self>) {
        // If a conversation is already open (e.g. concurrent manual refresh),
        // refresh its cached peer profile and rendered peer rows if updated.
        if let Some(open_id) = self.chat_model.borrow().talker_id()
            && let Some((profile, is_dnd)) = {
                let model = self.session_model.borrow();
                model
                    .session_by_id(open_id)
                    .map(|s| (model.profile_of(s), s.is_dnd))
            }
        {
            let changed = self
                .active_peer
                .borrow()
                .as_ref()
                .is_none_or(|(id, p, dnd)| *id != open_id || *p != profile || *dnd != is_dnd);
            if changed {
                *self.active_peer.borrow_mut() = Some((open_id, profile.clone(), is_dnd));
                self.apply_chat_header(&profile, is_dnd);
                self.refresh_msg_peer_profiles(&profile);
            }
            self.sync_composer_for_talker(Some(open_id));
            // On refresh, the conversation can paint before the sidebar
            // supplies its unread counts.
            self.schedule_chat_ack();
        }
    }

    fn prefetch_top_chats(self: &Rc<Self>, talker_ids: &[u64]) {
        if !self.logged_in.get() {
            return;
        }
        let id_gen = self.identity_gen.get();
        for &talker_id in talker_ids {
            if talker_id == 0
                || self.chat_cache.borrow().contains_key(&talker_id)
                || !self.prefetched_chats.borrow_mut().insert(talker_id)
            {
                continue;
            }
            let client = self.client.clone();
            let weak = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                let result = runtime::spawn(async move {
                    client
                        .whisper_messages(
                            talker_id,
                            WhisperFetchCursor::Initial,
                            WHISPER_MSG_PAGE_SIZE,
                        )
                        .await
                })
                .await;
                let Some(this) = weak.upgrade() else { return };
                if !this.logged_in.get() || this.identity_gen.get() != id_gen {
                    return;
                }
                if let Ok(Ok(page)) = result
                    && !this.chat_cache.borrow().contains_key(&talker_id)
                {
                    this.cache_put(talker_id, WhisperChatSnapshot::from_initial_page(page));
                }
            });
        }
    }

    fn on_sessions_failed(&self, ticket: WhisperSessionTicket, message: &str) {
        if !self.session_model.borrow_mut().fail(ticket) {
            return;
        }
        tracing::debug!("whisper sessions page failed");
        if self.session_store.n_items() == 0 {
            self.show_session_failed(message);
        } else {
            crate::toasts::show(&self.toasts, message);
        }
        self.sync_spinners();
    }

    fn fetch_user_cards(self: &Rc<Self>, uids: Vec<u64>) {
        if !self.logged_in.get() || uids.is_empty() {
            return;
        }
        let id_gen = self.identity_gen.get();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        let requested = uids.clone();
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.whisper_user_cards(&uids).await }).await;
            let Some(this) = weak.upgrade() else { return };
            if !this.logged_in.get() || this.identity_gen.get() != id_gen {
                return;
            }
            match result {
                Ok(Ok(cards)) => this.apply_user_cards(&requested, cards),
                Ok(Err(e)) => tracing::debug!(error = %e, "whisper user cards failed"),
                Err(e) => tracing::debug!(error = %e, "whisper user cards join failed"),
            }
        });
    }

    fn apply_user_cards(self: &Rc<Self>, requested: &[u64], cards: HashMap<u64, WhisperUserCard>) {
        let affected = self
            .session_model
            .borrow_mut()
            .record_cards(requested, cards);
        if affected.is_empty() {
            return;
        }
        let n = self.session_store.n_items();
        for pos in 0..n {
            let Some(obj) = self
                .session_store
                .item(pos)
                .and_downcast::<WhisperSessionObject>()
            else {
                continue;
            };
            if !affected.contains(&obj.talker_id()) {
                continue;
            }
            let profile = self.session_model.borrow().profile_of(obj.session());
            if *obj.profile() != profile {
                let updated = obj.with_profile(profile);
                self.session_store.splice(pos, 1, &[updated]);
            }
        }
        if let Some(open_id) = self.chat_model.borrow().talker_id()
            && affected.contains(&open_id)
            && let Some((profile, is_dnd)) = self.session_lookup(open_id)
        {
            *self.active_peer.borrow_mut() = Some((open_id, profile.clone(), is_dnd));
            self.apply_chat_header(&profile, is_dnd);
            self.refresh_msg_peer_profiles(&profile);
        }
    }

    /// Synchronize `session_store` with `session_model.sessions()` while
    /// preserving unchanged prefix and suffix objects across top-page updates.
    fn sync_session_store(&self) {
        let model = self.session_model.borrow();
        let sessions = model.sessions();
        let selected = self.selected_talker.get();
        let existing_len = self.session_store.n_items() as usize;
        let matches = |pos: usize, index: usize| {
            let Some(obj) = self
                .session_store
                .item(pos as u32)
                .and_downcast::<WhisperSessionObject>()
            else {
                return false;
            };
            let s = &sessions[index];
            obj.selected() == (selected == Some(s.talker_id))
                && obj.session() == s
                && obj.profile() == &model.profile_of(s)
        };
        let common = existing_len.min(sessions.len());
        let first_diff = (0..common).take_while(|&i| matches(i, i)).count();
        let suffix = (0..common - first_diff)
            .take_while(|&i| matches(existing_len - 1 - i, sessions.len() - 1 - i))
            .count();
        let to_remove = (existing_len - first_diff - suffix) as u32;
        let additions: Vec<WhisperSessionObject> = sessions[first_diff..sessions.len() - suffix]
            .iter()
            .map(|s| {
                WhisperSessionObject::new(
                    s.clone(),
                    model.profile_of(s),
                    selected == Some(s.talker_id),
                )
            })
            .collect();
        if to_remove > 0 || !additions.is_empty() {
            self.session_store
                .splice(first_diff as u32, to_remove, &additions);
        }
    }

    fn session_lookup(&self, talker_id: u64) -> Option<(SessionProfile, bool)> {
        let model = self.session_model.borrow();
        if let Some(s) = model.session_by_id(talker_id) {
            return Some((model.profile_of(s), s.is_dnd));
        }
        drop(model);
        self.active_peer
            .borrow()
            .as_ref()
            .filter(|(id, _, _)| *id == talker_id)
            .map(|(_, profile, is_dnd)| (profile.clone(), *is_dnd))
    }

    fn update_session_selection(&self, new_talker: Option<u64>) {
        let prev = self.selected_talker.replace(new_talker);
        if prev == new_talker {
            return;
        }
        let n = self.session_store.n_items();
        for pos in 0..n {
            let Some(obj) = self
                .session_store
                .item(pos)
                .and_downcast::<WhisperSessionObject>()
            else {
                continue;
            };
            let id = obj.talker_id();
            let want = new_talker == Some(id);
            if obj.selected() != want {
                self.session_store
                    .splice(pos, 1, &[obj.with_selected(want)]);
            }
        }
    }

    fn sync_composer_for_talker(&self, talker_id: Option<u64>) {
        match talker_id {
            Some(id) => {
                let readonly = self
                    .session_model
                    .borrow()
                    .session_by_id(id)
                    .is_some_and(|s| s.system_msg_type == 5);
                self.composer.set_talker(Some(id), readonly);
            }
            None => self.composer.set_talker(None, false),
        }
    }

    fn open_session(self: &Rc<Self>, talker_id: u64) {
        if !self.logged_in.get() {
            return;
        }
        // Re-selecting the current conversation must not reconstruct its rows
        // or restart an in-flight initial request.
        if self.selected_talker.get() == Some(talker_id)
            && self.chat_model.borrow().talker_id() == Some(talker_id)
            && !self.chat_model.borrow().failed_initial()
        {
            self.split.set_show_content(true);
            self.fetch_newer_messages();
            return;
        }
        self.save_active_chat_to_cache();
        self.update_session_selection(Some(talker_id));
        if let Some((profile, is_dnd)) = self.session_lookup(talker_id) {
            *self.active_peer.borrow_mut() = Some((talker_id, profile.clone(), is_dnd));
            self.apply_chat_header(&profile, is_dnd);
        }
        self.sync_composer_for_talker(Some(talker_id));
        self.content_stack.set_visible_child_name("chat");
        self.split.set_show_content(true);
        if let Some(snap) = self.cache_get(talker_id) {
            let generation = self.chat_model.borrow_mut().restore(talker_id, snap);
            self.suppress_older_scroll.set(true);
            self.msg_anchor_gen
                .set(self.msg_anchor_gen.get().wrapping_add(1));
            self.pending_older_load.set(false);
            self.pending_scroll_bottom.set(false);
            self.older_failed.set(false);
            self.last_msg_scroll.set(0.0);
            let objs = {
                let chat = self.chat_model.borrow();
                self.build_msg_objects(talker_id, chat.messages())
            };
            self.msg_store.splice(0, self.msg_store.n_items(), &objs);
            self.sync_older_bar();
            if self.msg_store.n_items() > 0 {
                self.chat_spinner.stop();
                self.chat_body_stack.set_visible_child_name("list");
                self.pending_scroll_bottom.set(true);
                let weak = Rc::downgrade(self);
                glib::idle_add_local_once(move || {
                    let Some(this) = weak.upgrade() else { return };
                    if this.chat_model.borrow().generation() == generation {
                        this.flush_pending_scroll_bottom();
                        this.suppress_older_scroll.set(false);
                        this.sync_older_bar();
                    }
                });
            } else {
                self.suppress_older_scroll.set(false);
                self.show_chat_empty();
            }
            self.sync_spinners();

            self.fetch_newer_messages();
            return;
        }
        let ticket = self.chat_model.borrow_mut().open(talker_id);
        self.start_chat_initial(ticket);
    }

    /// Navigate directly to a specific user's whisper conversation (e.g. from
    /// the UP space page "发私信" button). Selects an already-loaded session,
    /// fetches `session_detail` if absent, or synthesizes a local ephemeral
    /// session when the server reports `1000004` (never chatted).
    pub fn open_talker(self: &Rc<Self>, talker_id: u64, name: String, face: String) {
        if !self.logged_in.get() || talker_id == 0 {
            return;
        }
        self.session_model
            .borrow_mut()
            .seed_profile_hint(talker_id, name, face);
        let req_gen = self.open_talker_gen.get().wrapping_add(1);
        self.open_talker_gen.set(req_gen);

        if self
            .session_model
            .borrow()
            .session_by_id(talker_id)
            .is_some()
        {
            let already_open = {
                let chat = self.chat_model.borrow();
                self.selected_talker.get() == Some(talker_id)
                    && chat.talker_id() == Some(talker_id)
                    && !chat.loading_initial()
                    && !chat.failed_initial()
                    && self.content_stack.visible_child_name().as_deref() == Some("chat")
            };
            if already_open {
                self.sync_session_store();
                if let Some((profile, is_dnd)) = self.session_lookup(talker_id) {
                    let changed = self
                        .active_peer
                        .borrow()
                        .as_ref()
                        .is_none_or(|(id, p, dnd)| {
                            *id != talker_id || *p != profile || *dnd != is_dnd
                        });
                    if changed {
                        *self.active_peer.borrow_mut() = Some((talker_id, profile.clone(), is_dnd));
                        self.apply_chat_header(&profile, is_dnd);
                        self.refresh_msg_peer_profiles(&profile);
                    }
                }
                self.sync_composer_for_talker(Some(talker_id));
                self.split.set_show_content(true);
                self.fetch_newer_messages();
            } else {
                self.open_session(talker_id);
            }
            return;
        }

        if self.session_model.borrow().filter() != WhisperSessionFilter::All {
            self.all_chip.set_active(true);
        } else if !self.session_model.borrow().started() {
            self.load_sessions();
        }

        let id_gen = self.identity_gen.get();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.whisper_session_detail(talker_id).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.logged_in.get()
                || this.identity_gen.get() != id_gen
                || this.open_talker_gen.get() != req_gen
            {
                return;
            }
            match result {
                Ok(Ok(opt)) => {
                    let (session, ephemeral) = match opt {
                        Some(session) => (session, false),
                        None => (
                            WhisperSession {
                                talker_id,
                                session_type: 1,
                                top_ts: 0,
                                is_follow: false,
                                is_dnd: false,
                                session_ts: unix_now_micros(),
                                ack_seqno: 0,
                                max_seqno: 0,
                                unread_count: 0,
                                biz_msg_unread_count: 0,
                                system_msg_type: 0,
                                account_info: None,
                                last_msg: None,
                                live_status: 0,
                            },
                            true,
                        ),
                    };
                    let missing = {
                        let mut model = this.session_model.borrow_mut();
                        let missing = model.missing_card_uids(std::slice::from_ref(&session));
                        model.upsert_session(session, ephemeral);
                        missing
                    };
                    this.sync_session_store();
                    if this.session_store.n_items() > 0 {
                        this.session_spinner.stop();
                        this.session_stack.set_visible_child_name("list");
                    }
                    if !missing.is_empty() {
                        this.fetch_user_cards(missing);
                    }
                    this.open_session(talker_id);
                }
                Ok(Err(e)) => crate::toasts::show(&this.toasts, &whisper_write_error_text(&e)),
                Err(e) => {
                    tracing::warn!(error = %e, "whisper session detail join failed");
                    crate::toasts::show(&this.toasts, "操作失败，请稍后重试");
                }
            }
        });
    }

    fn on_composer_sent(self: &Rc<Self>, talker_id: u64, last_msg: WhisperMsg) {
        if !self.logged_in.get() {
            return;
        }
        if self
            .session_model
            .borrow_mut()
            .on_session_sent(talker_id, last_msg, unix_now_micros())
        {
            self.sync_session_store();
            if self.session_store.n_items() > 0 {
                self.session_spinner.stop();
                self.session_stack.set_visible_child_name("list");
            }
        }
        if self.chat_model.borrow().talker_id() == Some(talker_id) {
            // A request started before the send may not contain this message.
            if self
                .fetching_newer
                .get()
                .is_some_and(|t| t.generation == self.chat_model.borrow().generation())
            {
                self.fetch_after_send.set(true);
            } else {
                self.fetch_newer_messages();
            }
        }
    }

    fn fetch_newer_messages(self: &Rc<Self>) {
        if !self.logged_in.get() {
            return;
        }
        let Some(ticket) = self.chat_model.borrow_mut().begin_fetch_newer() else {
            return;
        };
        if self.fetching_newer.replace(Some(ticket)) == Some(ticket) {
            return;
        }
        self.fetch_after_send.set(false);
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !weak
                .upgrade()
                .is_some_and(|this| this.chat_model.borrow().generation() == ticket.generation)
            {
                return;
            }
            let result = runtime::spawn(async move {
                client
                    .whisper_messages(ticket.talker_id, ticket.cursor, WHISPER_MSG_PAGE_SIZE)
                    .await
            })
            .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.fetching_newer.get() != Some(ticket)
                || this.chat_model.borrow().generation() != ticket.generation
            {
                return;
            }
            this.fetching_newer.set(None);
            match result {
                Ok(Ok(page)) => this.on_chat_newer_loaded(ticket, page),
                Ok(Err(e)) => tracing::debug!(error = %e, "whisper fetch newer failed"),
                Err(e) => tracing::debug!(error = %e, "whisper fetch newer join failed"),
            }
            if this.fetch_after_send.replace(false) {
                this.fetch_newer_messages();
            }
        });
    }

    fn on_chat_newer_loaded(self: &Rc<Self>, ticket: WhisperChatTicket, page: WhisperMsgPage) {
        let prev_ts = self
            .chat_model
            .borrow()
            .messages()
            .iter()
            .rev()
            .find(|m| m.timestamp > 0)
            .map(|m| m.timestamp);
        let Some(fresh) = self.chat_model.borrow_mut().apply_newer_page(ticket, page) else {
            return;
        };
        if fresh.is_empty() {
            self.schedule_chat_ack();
            return;
        }
        self.save_active_chat_to_cache();
        let objs = self.build_msg_objects_after(ticket.talker_id, &fresh, prev_ts);
        self.msg_store.splice(self.msg_store.n_items(), 0, &objs);
        if let Some(last) = fresh.last()
            && self
                .session_model
                .borrow_mut()
                .on_chat_append(ticket.talker_id, last)
        {
            self.sync_session_store();
        }
        self.chat_spinner.stop();
        self.chat_body_stack.set_visible_child_name("list");
        self.pending_scroll_bottom.set(true);
        let generation = ticket.generation;
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else { return };
            if this.chat_model.borrow().generation() == generation {
                this.flush_pending_scroll_bottom();
                this.sync_older_bar();
            }
        });
        self.sync_older_bar();
        self.sync_spinners();
    }

    fn withdraw_message(self: &Rc<Self>, msg_key: u64) {
        if !self.logged_in.get() || msg_key == 0 {
            return;
        }
        let Some(talker_id) = self.chat_model.borrow().talker_id() else {
            return;
        };
        if !self.withdrawing_keys.borrow_mut().insert(msg_key) {
            return;
        }
        let id_gen = self.identity_gen.get();
        let chat_gen = self.chat_model.borrow().generation();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result =
                runtime::spawn(async move { client.whisper_withdraw(talker_id, msg_key).await })
                    .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.identity_gen.get() == id_gen {
                this.withdrawing_keys.borrow_mut().remove(&msg_key);
            }
            if !this.logged_in.get() || this.identity_gen.get() != id_gen {
                return;
            }
            match result {
                Ok(Ok(_)) => {
                    let recalled = {
                        let same_gen = this.chat_model.borrow().generation() == chat_gen;
                        if same_gen {
                            this.chat_model.borrow_mut().apply_recalled(msg_key)
                        } else {
                            None
                        }
                    };
                    if let Some((idx, updated)) = recalled {
                        this.save_active_chat_to_cache();
                        this.replace_msg_in_store(idx, updated);
                    }
                    if this
                        .session_model
                        .borrow_mut()
                        .update_last_msg_recalled(talker_id, msg_key)
                    {
                        this.sync_session_store();
                    }
                }
                Ok(Err(e)) => crate::toasts::show(&this.toasts, &whisper_write_error_text(&e)),
                Err(e) => {
                    tracing::warn!(error = %e, "whisper withdraw join failed");
                    crate::toasts::show(&this.toasts, "操作失败，请稍后重试");
                }
            }
        });
    }

    fn replace_msg_in_store(self: &Rc<Self>, hint_idx: usize, updated: WhisperMsg) {
        let key = updated.msg_key;
        let n = self.msg_store.n_items();
        let pos = u32::try_from(hint_idx)
            .ok()
            .filter(|&p| {
                p < n
                    && self
                        .msg_store
                        .item(p)
                        .and_downcast::<WhisperMsgObject>()
                        .is_some_and(|obj| obj.msg().msg_key == key)
            })
            .or_else(|| {
                (0..n).find(|&p| {
                    self.msg_store
                        .item(p)
                        .and_downcast::<WhisperMsgObject>()
                        .is_some_and(|obj| obj.msg().msg_key == key)
                })
            });
        if let Some(pos) = pos
            && let Some(obj) = self.msg_store.item(pos).and_downcast::<WhisperMsgObject>()
        {
            let replacement = obj.with_msg(updated);
            self.splice_msgs_preserving_scroll(|| {
                self.msg_store.splice(pos, 1, &[replacement]);
            });
        }
    }

    fn splice_msgs_preserving_scroll(self: &Rc<Self>, mutate: impl FnOnce()) {
        let upper = self.msg_vadj.upper();
        let page = self.msg_vadj.page_size();
        let val = self.msg_vadj.value();
        let was_at_bottom =
            self.pending_scroll_bottom.get() || upper <= page + 1.0 || (upper - page - val) <= 48.0;
        let generation = self.chat_model.borrow().generation();
        let anchor_gen = self.msg_anchor_gen.get().wrapping_add(1);
        self.msg_anchor_gen.set(anchor_gen);
        self.pending_older_load.set(false);
        self.suppress_older_scroll.set(true);

        mutate();

        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else { return };
            if this.chat_model.borrow().generation() != generation
                || this.msg_anchor_gen.get() != anchor_gen
            {
                return;
            }
            if this.msg_list_view.is_mapped() {
                let n = this.msg_store.n_items();
                let max_v = (this.msg_vadj.upper() - this.msg_vadj.page_size()).max(0.0);
                if was_at_bottom && n > 0 {
                    this.msg_vadj.set_value(max_v);
                    this.msg_list_view
                        .scroll_to(n - 1, gtk4::ListScrollFlags::NONE, None);
                } else {
                    this.msg_vadj.set_value(val.clamp(0.0, max_v));
                }
            }
            this.last_msg_scroll.set(this.msg_vadj.value());
            if !this.chat_model.borrow().loading_initial()
                && !this.chat_model.borrow().loading_older()
                && !this.pending_scroll_bottom.get()
            {
                this.suppress_older_scroll.set(false);
            }
        });
    }

    fn on_session_action(self: &Rc<Self>, talker_id: u64, action: WhisperSessionAction) {
        if !self.logged_in.get() || talker_id == 0 {
            return;
        }
        if matches!(action, WhisperSessionAction::Remove)
            && self.session_model.borrow().is_ephemeral(talker_id)
        {
            self.finish_remove_session(talker_id);
            return;
        }
        if matches!(action, WhisperSessionAction::Remove) {
            self.start_remove_session(talker_id);
            return;
        }
        let id_gen = self.identity_gen.get();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move {
                match action {
                    WhisperSessionAction::SetTop(pinned) => {
                        client.whisper_set_top(talker_id, pinned).await
                    }
                    WhisperSessionAction::SetDnd(dnd) => {
                        client.whisper_set_dnd(talker_id, dnd).await
                    }
                    WhisperSessionAction::Remove => client.whisper_remove_session(talker_id).await,
                }
            })
            .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.logged_in.get() || this.identity_gen.get() != id_gen {
                return;
            }
            match result {
                Ok(Ok(())) => match action {
                    WhisperSessionAction::SetTop(pinned) => {
                        if this.session_model.borrow_mut().apply_top(
                            talker_id,
                            pinned,
                            unix_now_micros(),
                        ) {
                            this.sync_session_store();
                        }
                    }
                    WhisperSessionAction::SetDnd(dnd) => {
                        if this.session_model.borrow_mut().apply_dnd(talker_id, dnd) {
                            this.sync_session_store();
                        }
                        if this.selected_talker.get() == Some(talker_id) {
                            if let Some((_, _, active_dnd)) = this.active_peer.borrow_mut().as_mut()
                            {
                                *active_dnd = dnd;
                            }
                            this.peer_dnd.set_visible(dnd);
                        }
                    }
                    WhisperSessionAction::Remove => {
                        this.finish_remove_session(talker_id);
                    }
                },
                Ok(Err(e)) => crate::toasts::show(&this.toasts, &whisper_write_error_text(&e)),
                Err(e) => {
                    tracing::warn!(error = %e, "whisper session action join failed");
                    crate::toasts::show(&this.toasts, "操作失败，请稍后重试");
                }
            }
        });
    }

    fn start_remove_session(self: &Rc<Self>, talker_id: u64) {
        if self.pending_removes.borrow().contains(&talker_id) {
            return;
        }
        let saved_gen = self.identity_gen.get();
        let saved_filter = self.session_model.borrow().filter();
        let Some(snapshot) = self.finish_remove_session(talker_id) else {
            return;
        };
        self.pending_removes.borrow_mut().insert(talker_id);
        let pending = crate::toasts::PendingRemoval::new(&self.pending_removes, talker_id);
        let page = Rc::downgrade(self);
        let on_undo = {
            let page = page.clone();
            let snapshot = snapshot.clone();
            let pending = Rc::clone(&pending);
            move || {
                pending.finish();
                if let Some(page) = page.upgrade() {
                    page.restore_removed_session(snapshot, saved_gen, saved_filter);
                }
            }
        };
        let client = self.client.clone();
        let overlay = self.toasts.downgrade();
        let on_commit = move || {
            let task =
                runtime::spawn(async move { client.whisper_remove_session(talker_id).await });
            runtime::spawn_for_identity(async move {
                let message = match task.await {
                    Ok(Ok(())) => {
                        pending.finish();
                        return;
                    }
                    Ok(Err(e)) => whisper_write_error_text(&e),
                    Err(_) => "操作失败，请稍后重试".to_owned(),
                };
                pending.finish();
                if let Some(page) = page.upgrade() {
                    if !page.logged_in.get() || page.identity_gen.get() != saved_gen {
                        return;
                    }
                    page.restore_removed_session(snapshot, saved_gen, saved_filter);
                    crate::toasts::show(&page.toasts, &message);
                } else if let Some(overlay) = overlay.upgrade() {
                    crate::toasts::show(&overlay, &message);
                }
            });
        };
        crate::toasts::show_with_undo(&self.toasts, "已删除会话", "撤销", on_undo, on_commit);
    }

    fn restore_removed_session(
        &self,
        snapshot: WhisperSession,
        saved_gen: u32,
        saved_filter: WhisperSessionFilter,
    ) {
        if !self.logged_in.get()
            || self.identity_gen.get() != saved_gen
            || self.session_model.borrow().filter() != saved_filter
        {
            return;
        }
        let unread = snapshot.unread_count;
        if self.session_model.borrow_mut().restore_session(snapshot) {
            self.badge.restore_whisper_unread(unread);
            self.sync_session_store();
            self.session_spinner.stop();
            self.session_stack.set_visible_child_name("list");
            self.session_list_end
                .set_end(self.session_model.borrow().end(), true);
        }
    }

    fn finish_remove_session(&self, talker_id: u64) -> Option<WhisperSession> {
        self.cache_remove(talker_id);
        let removed = self.session_model.borrow_mut().remove_session(talker_id);
        if let Some(removed) = &removed
            && removed.unread_count > 0
        {
            // D3: deduct normal chat unread only (never biz_msg_unread_count).
            self.badge.consume_whisper_unread(removed.unread_count);
        }
        self.sync_session_store();
        let end = self.session_model.borrow().end();
        self.session_list_end
            .set_end(end, self.session_store.n_items() > 0);
        if self.session_store.n_items() == 0 && end {
            self.show_session_empty();
        }
        if self.selected_talker.get() == Some(talker_id) {
            self.selected_talker.set(None);
            *self.active_peer.borrow_mut() = None;
            self.chat_model.borrow_mut().close();
            self.suppress_older_scroll.set(false);
            self.msg_anchor_gen
                .set(self.msg_anchor_gen.get().wrapping_add(1));
            self.pending_older_load.set(false);
            self.pending_older_bar_sync.set(false);
            self.pending_scroll_bottom.set(false);
            self.older_failed.set(false);
            self.msg_store.remove_all();
            self.msg_vadj.set_value(0.0);
            self.composer.set_talker(None, false);
            *self.peer_avatar_url.borrow_mut() = None;
            *self.peer_space.borrow_mut() = None;
            self.peer_avatar.set_custom_image(None::<&gdk::Paintable>);
            self.peer_avatar.set_text(None);
            self.peer_name.set_label("");
            self.peer_verified.set_kind(None);
            self.peer_dnd.set_visible(false);
            self.older_bar.set_visible(false);
            self.older_btn.set_visible(false);
            self.content_stack.set_visible_child_name("empty");
            if self.split.is_collapsed() {
                self.split.set_show_content(false);
            }
            self.sync_spinners();
        }
        removed
    }

    fn refresh_chat(self: &Rc<Self>) {
        if !self.logged_in.get() {
            return;
        }
        let Some(ticket) = self.chat_model.borrow_mut().refresh() else {
            return;
        };
        self.start_chat_initial(ticket);
    }

    fn start_chat_initial(self: &Rc<Self>, ticket: WhisperChatTicket) {
        tracing::debug!(
            generation = ticket.generation,
            "whisper chat initial fetch started"
        );
        self.suppress_older_scroll.set(true);
        self.msg_anchor_gen
            .set(self.msg_anchor_gen.get().wrapping_add(1));
        self.pending_older_load.set(false);
        self.pending_scroll_bottom.set(false);
        self.older_failed.set(false);
        self.last_msg_scroll.set(0.0);
        self.msg_store.remove_all();
        self.msg_vadj.set_value(0.0);
        self.older_bar.set_visible(false);
        self.older_btn.set_visible(false);
        self.show_chat_loading();
        self.sync_spinners();

        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !weak
                .upgrade()
                .is_some_and(|this| this.chat_model.borrow().accepts(ticket))
            {
                return;
            }
            let result = runtime::spawn(async move {
                client
                    .whisper_messages(ticket.talker_id, ticket.cursor, WHISPER_MSG_PAGE_SIZE)
                    .await
            })
            .await;
            let Some(this) = weak.upgrade() else { return };
            match result {
                Ok(Ok(page)) => this.on_chat_initial_loaded(ticket, page),
                Ok(Err(e)) => this.on_chat_failed(ticket, &error_text(&e)),
                Err(e) => {
                    tracing::warn!(error = %e, "whisper messages join failed");
                    this.on_chat_failed(ticket, "后台任务失败");
                }
            }
        });
    }

    fn on_chat_initial_loaded(self: &Rc<Self>, ticket: WhisperChatTicket, page: WhisperMsgPage) {
        let Some(fresh) = self.chat_model.borrow_mut().finish_initial(ticket, page) else {
            return;
        };
        self.save_active_chat_to_cache();
        self.older_failed.set(false);
        let objs = self.build_msg_objects(ticket.talker_id, &fresh);
        if !objs.is_empty() {
            self.msg_store.splice(0, 0, &objs);
        }
        self.sync_older_bar();

        if self.msg_store.n_items() > 0 {
            self.chat_spinner.stop();
            self.chat_body_stack.set_visible_child_name("list");
            self.pending_scroll_bottom.set(true);
            let generation = ticket.generation;
            let weak = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                let Some(this) = weak.upgrade() else { return };
                if this.chat_model.borrow().generation() == generation {
                    this.flush_pending_scroll_bottom();
                    this.suppress_older_scroll.set(false);
                    this.sync_older_bar();
                }
            });
        } else {
            self.suppress_older_scroll.set(false);
            self.pending_scroll_bottom.set(false);
            self.show_chat_empty();
        }
        self.sync_spinners();
    }

    fn flush_pending_scroll_bottom(self: &Rc<Self>) {
        if !self.pending_scroll_bottom.get() || !self.msg_list_view.is_mapped() {
            return;
        }
        let n = self.msg_store.n_items();
        if n > 0 {
            self.pending_scroll_bottom.set(false);
            self.msg_list_view
                .scroll_to(n - 1, gtk4::ListScrollFlags::NONE, None);
            self.schedule_chat_ack();
        }
    }

    fn schedule_load_older(self: &Rc<Self>) {
        if self.pending_older_load.replace(true) {
            return;
        }
        let generation = self.chat_model.borrow().generation();
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else { return };
            if this.chat_model.borrow().generation() != generation {
                return;
            }
            if !this.pending_older_load.replace(false) {
                return;
            }
            if !this.is_active() || this.suppress_older_scroll.get() {
                return;
            }
            if this.msg_vadj.value() <= OLDER_SCROLL_THRESHOLD
                && this.msg_vadj.upper() > this.msg_vadj.page_size() + 1.0
            {
                this.load_older();
            }
        });
    }

    fn schedule_sync_older_bar(self: &Rc<Self>) {
        if self.pending_older_bar_sync.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else { return };
            if !this.pending_older_bar_sync.replace(false) {
                return;
            }
            this.sync_older_bar();
        });
    }

    fn load_older(self: &Rc<Self>) {
        if !self.logged_in.get() {
            return;
        }
        let Some(ticket) = self.chat_model.borrow_mut().begin_older() else {
            return;
        };
        self.older_failed.set(false);
        self.sync_older_bar();
        self.sync_spinners();

        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !weak
                .upgrade()
                .is_some_and(|this| this.chat_model.borrow().accepts(ticket))
            {
                return;
            }
            let result = runtime::spawn(async move {
                client
                    .whisper_messages(ticket.talker_id, ticket.cursor, WHISPER_MSG_PAGE_SIZE)
                    .await
            })
            .await;
            let Some(this) = weak.upgrade() else { return };
            match result {
                Ok(Ok(page)) => this.on_chat_older_loaded(ticket, page),
                Ok(Err(e)) => this.on_chat_failed(ticket, &error_text(&e)),
                Err(e) => {
                    tracing::warn!(error = %e, "whisper older messages join failed");
                    this.on_chat_failed(ticket, "后台任务失败");
                }
            }
        });
    }

    fn on_chat_older_loaded(self: &Rc<Self>, ticket: WhisperChatTicket, page: WhisperMsgPage) {
        let Some(fresh) = self.chat_model.borrow_mut().finish_older(ticket, page) else {
            return;
        };
        self.save_active_chat_to_cache();
        self.older_failed.set(false);
        self.sync_older_bar();
        if fresh.is_empty() {
            self.sync_spinners();
            return;
        }
        let objs = self.build_msg_objects(ticket.talker_id, &fresh);
        let prepended = objs.len() as u32;
        self.msg_anchor_gen
            .set(self.msg_anchor_gen.get().wrapping_add(1));
        self.pending_older_load.set(false);
        self.suppress_older_scroll.set(true);

        // Re-evaluate time divider on the previously-first message against the
        // last newly-prepended message with a valid timestamp so there is no
        // redundant divider seam.
        if let (Some(last_new), Some(old_first)) = (
            fresh.iter().rev().find(|m| m.timestamp > 0),
            self.msg_store.item(0).and_downcast::<WhisperMsgObject>(),
        ) {
            let show =
                should_show_time_divider(Some(last_new.timestamp), old_first.msg().timestamp);
            if old_first.data().show_time_divider != show {
                let label = if show {
                    format_msg_time(old_first.msg().timestamp, unix_now())
                } else {
                    String::new()
                };
                self.msg_store
                    .splice(0, 1, &[old_first.with_time_divider(show, label)]);
            }
        }
        self.msg_store.splice(0, 0, &objs);

        let generation = ticket.generation;
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else { return };
            if this.chat_model.borrow().generation() == generation {
                if this.msg_list_view.is_mapped() && this.msg_store.n_items() > prepended {
                    this.msg_list_view
                        .scroll_to(prepended, gtk4::ListScrollFlags::NONE, None);
                }
                this.suppress_older_scroll.set(false);
                this.sync_older_bar();
            }
        });
        self.sync_spinners();
    }

    fn on_chat_failed(&self, ticket: WhisperChatTicket, message: &str) {
        if !self.chat_model.borrow_mut().fail(ticket) {
            return;
        }
        self.suppress_older_scroll.set(false);
        tracing::debug!("whisper messages fetch failed");
        match ticket.cursor {
            WhisperFetchCursor::Initial => self.show_chat_failed(message),
            WhisperFetchCursor::OlderThan(_) | WhisperFetchCursor::NewerThan(_) => {
                self.older_failed.set(true);
                crate::toasts::show(&self.toasts, message);
            }
        }
        self.sync_older_bar();
        self.sync_spinners();
    }

    fn chat_visible(&self) -> bool {
        self.is_active()
            && self.msg_list_view.is_mapped()
            && (!self.split.is_collapsed() || self.split.shows_content())
            && !self.pending_scroll_bottom.get()
    }

    // A cached chat, a late first page and an incremental response all go
    // through the same visibility gate. Revisit on remap if we navigated away.
    fn schedule_chat_ack(self: &Rc<Self>) {
        if !self.chat_visible() || self.msg_store.n_items() == 0 {
            return;
        }
        let chat = self.chat_model.borrow();
        let Some(id) = chat.talker_id() else { return };
        if !self
            .session_model
            .borrow()
            .session_by_id(id)
            .is_some_and(|s| {
                (s.unread_count > 0 || s.biz_msg_unread_count > 0)
                    && chat.ack_target(s.max_seqno).is_some()
            })
        {
            return;
        }
        let generation = chat.generation();
        let weak = Rc::downgrade(self);
        after_message_paint(&self.msg_list_view, move || {
            let Some(this) = weak.upgrade() else { return };
            if this.chat_visible() && this.chat_model.borrow().generation() == generation {
                this.ack_visible_chat();
            }
        });
    }

    fn ack_visible_chat(self: &Rc<Self>) {
        let Some(talker_id) = self.chat_model.borrow().talker_id() else {
            return;
        };
        let Some((expected_chat_unread, session_max)) = self
            .session_model
            .borrow()
            .session_by_id(talker_id)
            .filter(|s| s.unread_count > 0 || s.biz_msg_unread_count > 0)
            .map(|s| (s.unread_count, s.max_seqno))
        else {
            return;
        };
        let Some(ack_seqno) = self.chat_model.borrow_mut().take_ack_target(session_max) else {
            return;
        };
        self.save_active_chat_to_cache();
        let id_gen = self.identity_gen.get();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        let request = runtime::spawn(async move { client.whisper_ack(talker_id, ack_seqno).await });
        glib::spawn_future_local(async move {
            match request.await {
                Ok(Ok(())) => {
                    let Some(this) = weak.upgrade() else { return };
                    // Once update_ack succeeded on the server for the current
                    // identity, still reconcile the sidebar row and badge even
                    // if the user switched to another chat while in flight.
                    if !this.logged_in.get() || this.identity_gen.get() != id_gen {
                        return;
                    }
                    // D3: only deduct normal chat unread_count (never biz_msg_unread_count).
                    // If the user switched sidebar filters while ack was in flight, fall back
                    // to the snapshotted chat unread_count so the badge still reconciles.
                    let chat_delta = match this
                        .session_model
                        .borrow_mut()
                        .clear_session_unread(talker_id, ack_seqno)
                    {
                        Some((prev_chat_unread, prev_biz)) => {
                            if prev_chat_unread > 0 || prev_biz > 0 {
                                this.clear_session_row_unread(talker_id, ack_seqno);
                            }
                            prev_chat_unread
                        }
                        None => expected_chat_unread,
                    };
                    if chat_delta > 0 {
                        this.badge.consume_whisper_unread(chat_delta);
                    }
                }
                Ok(Err(e)) => tracing::debug!(error = %e, "whisper update_ack failed"),
                Err(e) => tracing::debug!(error = %e, "whisper update_ack join failed"),
            }
        });
    }

    fn clear_session_row_unread(&self, talker_id: u64, ack_seqno: u64) {
        let n = self.session_store.n_items();
        for pos in 0..n {
            let Some(obj) = self
                .session_store
                .item(pos)
                .and_downcast::<WhisperSessionObject>()
            else {
                continue;
            };
            if obj.talker_id() == talker_id {
                let cleared = obj.with_cleared_unread(ack_seqno);
                self.session_store.splice(pos, 1, &[cleared]);
                break;
            }
        }
    }

    fn build_msg_objects(&self, talker_id: u64, messages: &[WhisperMsg]) -> Vec<WhisperMsgObject> {
        self.build_msg_objects_after(talker_id, messages, None)
    }

    fn build_msg_objects_after(
        &self,
        talker_id: u64,
        messages: &[WhisperMsg],
        initial_prev_ts: Option<i64>,
    ) -> Vec<WhisperMsgObject> {
        let self_uid = self.client.self_uid();
        let now = unix_now();
        let profile = self
            .session_lookup(talker_id)
            .map(|(p, _)| p)
            .unwrap_or(SessionProfile {
                name: format!("用户 {talker_id}"),
                avatar_url: String::new(),
                is_official: false,
                official_type: -1,
                official_title: String::new(),
                vip_nickname_color: String::new(),
                can_open_space: false,
            });
        let peer_mid = profile
            .can_open_space
            .then(|| i64::try_from(talker_id).ok())
            .flatten()
            .filter(|&m| m > 0);
        let mut prev_ts: Option<i64> = initial_prev_ts;
        messages
            .iter()
            .map(|msg| {
                let show_div = should_show_time_divider(prev_ts, msg.timestamp);
                if msg.timestamp > 0 {
                    prev_ts = Some(msg.timestamp);
                }
                let time_label = if show_div {
                    format_msg_time(msg.timestamp, now)
                } else {
                    String::new()
                };
                let is_self = match self_uid {
                    Some(uid) => msg.sender_uid == uid,
                    None => msg.sender_uid != talker_id,
                };
                WhisperMsgObject::new(WhisperMsgRowData {
                    msg: msg.clone(),
                    is_self,
                    show_time_divider: show_div,
                    time_label,
                    peer_name: profile.name.clone(),
                    peer_avatar: profile.avatar_url.clone(),
                    peer_mid,
                })
            })
            .collect()
    }

    fn apply_chat_header(self: &Rc<Self>, profile: &SessionProfile, is_dnd: bool) {
        self.peer_name.set_label(&profile.name);
        self.peer_verified.set_profile(profile);
        self.peer_dnd.set_visible(is_dnd);

        let mid = self
            .selected_talker
            .get()
            .and_then(|id| {
                profile
                    .can_open_space
                    .then(|| i64::try_from(id).ok())
                    .flatten()
            })
            .filter(|&m| m > 0);
        if let Some(mid) = mid {
            *self.peer_space.borrow_mut() = Some((mid, profile.name.clone()));
            self.peer_name.set_cursor_from_name(Some("pointer"));
            self.peer_avatar_wrap.set_cursor_from_name(Some("pointer"));
        } else {
            *self.peer_space.borrow_mut() = None;
            self.peer_name.set_cursor_from_name(None);
            self.peer_avatar_wrap.set_cursor_from_name(None);
        }

        self.peer_avatar.set_text(Some(profile.name.as_str()));
        self.peer_avatar.set_custom_image(None::<&gdk::Paintable>);
        *self.peer_avatar_url.borrow_mut() = None;
        if !profile.avatar_url.is_empty() {
            let url = crate::cover_cache::avatar_url(&profile.avatar_url);
            *self.peer_avatar_url.borrow_mut() = Some(url.clone());
            let weak_this = Rc::downgrade(self);
            let alive_this = Rc::downgrade(self);
            let alive_guard = url.clone();
            let guard_url = url.clone();
            self.cache.request_while(
                &url,
                move || {
                    alive_this.upgrade().is_some_and(|this| {
                        this.peer_avatar_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(this) = weak_this.upgrade()
                        && this.peer_avatar_url.borrow().as_deref() == Some(guard_url.as_str())
                        && let Some(texture) = texture
                    {
                        crate::cover_cache::set_avatar_image(&this.peer_avatar, texture);
                    }
                },
            );
        }
    }

    fn refresh_msg_peer_profiles(self: &Rc<Self>, profile: &SessionProfile) {
        let talker_id = self.chat_model.borrow().talker_id().unwrap_or(0);
        let peer_mid = profile
            .can_open_space
            .then(|| i64::try_from(talker_id).ok())
            .flatten()
            .filter(|&m| m > 0);
        let n = self.msg_store.n_items();
        let mut updates = Vec::new();
        for pos in 0..n {
            let Some(obj) = self.msg_store.item(pos).and_downcast::<WhisperMsgObject>() else {
                continue;
            };
            if obj.data().is_self {
                continue;
            }
            if obj.data().peer_name != profile.name
                || obj.data().peer_avatar != profile.avatar_url
                || obj.data().peer_mid != peer_mid
            {
                updates.push((
                    pos,
                    obj.with_peer_profile(
                        profile.name.clone(),
                        profile.avatar_url.clone(),
                        peer_mid,
                    ),
                ));
            }
        }
        if updates.is_empty() {
            return;
        }
        self.splice_msgs_preserving_scroll(|| {
            for (pos, updated) in updates {
                self.msg_store.splice(pos, 1, &[updated]);
            }
        });
    }

    fn open_chat_image(&self, clicked_msg_key: u64, clicked_msg_seqno: u64) {
        let mut pics = Vec::new();
        let mut clicked_index = None;
        let n = self.msg_store.n_items();
        for pos in 0..n {
            let Some(obj) = self.msg_store.item(pos).and_downcast::<WhisperMsgObject>() else {
                continue;
            };
            let msg = obj.msg();
            if let WhisperBody::Image {
                url,
                width,
                height,
                expired: false,
                ..
            } = &msg.body
                && !url.is_empty()
            {
                if msg.msg_key == clicked_msg_key && msg.msg_seqno == clicked_msg_seqno {
                    clicked_index = Some(pics.len());
                }
                pics.push(DynPic {
                    url: url.clone(),
                    width: *width,
                    height: *height,
                });
            }
        }
        if pics.is_empty() {
            return;
        }
        let open = self.handlers.borrow().open_image.clone();
        if let Some(open) = open {
            open(Rc::from(pics), clicked_index.unwrap_or(0));
        }
    }

    pub fn autofill_if_short(self: &Rc<Self>) {
        let fill = self.is_active()
            && self.session_model.borrow().can_autofill()
            && content_shorter_than_viewport(
                self.session_vadj.upper(),
                self.session_vadj.page_size(),
            );
        if fill {
            self.load_sessions();
        }
    }

    fn sync_older_bar(&self) {
        let chat = self.chat_model.borrow();
        let has_items = self.msg_store.n_items() > 0;
        let short_viewport =
            content_shorter_than_viewport(self.msg_vadj.upper(), self.msg_vadj.page_size());
        if chat.loading_older() {
            self.older_spinner.set_visible(true);
            self.older_label.set_label("正在加载更早消息…");
            self.older_label.set_visible(true);
            self.older_btn.set_visible(false);
            self.older_bar.set_visible(true);
        } else if has_items && chat.has_more_older() && (self.older_failed.get() || short_viewport)
        {
            self.older_spinner.stop();
            self.older_spinner.set_visible(false);
            self.older_label.set_visible(false);
            self.older_btn.set_visible(true);
            self.older_bar.set_visible(true);
        } else if has_items && !chat.has_more_older() {
            self.older_spinner.stop();
            self.older_spinner.set_visible(false);
            self.older_label.set_label("已加载全部历史消息");
            self.older_label.set_visible(true);
            self.older_btn.set_visible(false);
            self.older_bar.set_visible(true);
        } else {
            self.older_spinner.stop();
            self.older_spinner.set_visible(false);
            self.older_label.set_visible(false);
            self.older_btn.set_visible(false);
            self.older_bar.set_visible(false);
        }
    }

    fn show_session_loading(&self) {
        self.session_retry_btn.set_visible(false);
        self.session_status.set_title("加载中");
        self.session_status.set_description(None);
        self.session_status.set_child(Some(&self.session_spinner));
        self.session_stack.set_visible_child_name("status");
    }

    fn show_session_failed(&self, message: &str) {
        self.session_spinner.stop();
        self.session_status.set_title("加载失败");
        self.session_status.set_description(Some(message));
        self.session_status.set_child(Some(&self.session_retry_btn));
        self.session_retry_btn.set_visible(true);
        self.session_stack.set_visible_child_name("status");
    }

    fn show_session_empty(&self) {
        self.session_spinner.stop();
        let title = match self.session_model.borrow().filter() {
            WhisperSessionFilter::All => "还没有私信会话",
            WhisperSessionFilter::Unfollow => "还没有未关注私信",
        };
        self.session_status.set_title(title);
        self.session_status.set_description(None);
        self.session_status.set_child(None::<&gtk4::Widget>);
        self.session_stack.set_visible_child_name("status");
    }

    fn show_chat_loading(&self) {
        self.chat_retry_btn.set_visible(false);
        self.chat_status.set_title("加载中");
        self.chat_status.set_description(None);
        self.chat_status.set_child(Some(&self.chat_spinner));
        self.chat_body_stack.set_visible_child_name("status");
    }

    fn show_chat_failed(&self, message: &str) {
        self.chat_spinner.stop();
        self.chat_status.set_title("加载失败");
        self.chat_status.set_description(Some(message));
        self.chat_status.set_child(Some(&self.chat_retry_btn));
        self.chat_retry_btn.set_visible(true);
        self.chat_body_stack.set_visible_child_name("status");
    }

    fn show_chat_empty(&self) {
        self.chat_spinner.stop();
        self.chat_status.set_title("暂无消息");
        self.chat_status.set_description(None);
        self.chat_status.set_child(None::<&gtk4::Widget>);
        self.chat_body_stack.set_visible_child_name("status");
    }

    #[cfg(test)]
    pub(crate) fn split_view(&self) -> &adw::NavigationSplitView {
        &self.split
    }

    #[cfg(test)]
    pub(crate) fn back_button(&self) -> &gtk4::Button {
        &self.back_btn
    }

    #[cfg(test)]
    pub(crate) fn sessions_started_for_test(&self) -> bool {
        self.session_model.borrow().started()
    }

    #[cfg(test)]
    pub(crate) fn ack_dispatched_for_test(&self) -> bool {
        self.chat_model
            .borrow()
            .snapshot()
            .is_some_and(|(_, snapshot)| snapshot.acked_seqno.is_some())
    }

    #[cfg(test)]
    pub(crate) fn session_store(&self) -> &gio::ListStore {
        &self.session_store
    }

    #[cfg(test)]
    pub(crate) fn msg_store(&self) -> &gio::ListStore {
        &self.msg_store
    }

    #[cfg(test)]
    pub(crate) fn chat_body_visible_name(&self) -> Option<String> {
        self.chat_body_stack
            .visible_child_name()
            .map(|s| s.to_string())
    }

    #[cfg(test)]
    pub(crate) fn peer_name_text(&self) -> String {
        self.peer_name.label().to_string()
    }

    #[cfg(test)]
    pub(crate) fn peer_name_label(&self) -> &gtk4::Label {
        &self.peer_name
    }

    #[cfg(test)]
    pub(crate) fn msg_vadj(&self) -> &gtk4::Adjustment {
        &self.msg_vadj
    }

    #[cfg(test)]
    pub(crate) fn chat_loading_older(&self) -> bool {
        self.chat_model.borrow().loading_older()
    }

    #[cfg(test)]
    pub(crate) fn chat_has_more_older(&self) -> bool {
        self.chat_model.borrow().has_more_older()
    }

    #[cfg(test)]
    pub(crate) fn older_failed_for_test(&self) -> bool {
        self.older_failed.get()
    }

    #[cfg(test)]
    pub(crate) fn suppress_older_scroll_for_test(&self) -> bool {
        self.suppress_older_scroll.get()
    }

    #[cfg(test)]
    pub(crate) fn pending_older_load_for_test(&self) -> bool {
        self.pending_older_load.get()
    }

    #[cfg(test)]
    pub(crate) fn apply_recalled_for_test(self: &Rc<Self>, msg_key: u64) -> bool {
        let recalled = self.chat_model.borrow_mut().apply_recalled(msg_key);
        if let Some((idx, updated)) = recalled {
            self.replace_msg_in_store(idx, updated);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(crate) fn composer(&self) -> &Rc<WhisperComposer> {
        &self.composer
    }

    #[cfg(test)]
    pub(crate) fn spinners_spinning(&self) -> bool {
        self.session_spinner.is_spinning()
            || self.chat_spinner.is_spinning()
            || self.older_spinner.is_spinning()
            || self.composer.spinners_spinning()
    }

    #[cfg(test)]
    pub(crate) fn seed_sessions_for_test(self: &Rc<Self>, page: WhisperSessionPage) {
        self.session_model.borrow_mut().restart();
        self.session_store.remove_all();
        let ticket = self.session_model.borrow_mut().begin_load().unwrap();
        self.on_sessions_loaded(ticket, page);
    }

    #[cfg(test)]
    pub(crate) fn seed_chat_for_test(self: &Rc<Self>, talker_id: u64, page: WhisperMsgPage) {
        let scroll = self
            .msg_list_view
            .parent()
            .and_downcast::<gtk4::ScrolledWindow>()
            .expect("the message list fills the scroll pane directly");
        assert_eq!(scroll.vadjustment(), self.msg_vadj);
        self.save_active_chat_to_cache();
        self.update_session_selection(Some(talker_id));
        if let Some((profile, is_dnd)) = self.session_lookup(talker_id) {
            *self.active_peer.borrow_mut() = Some((talker_id, profile.clone(), is_dnd));
            self.apply_chat_header(&profile, is_dnd);
        }
        self.sync_composer_for_talker(Some(talker_id));
        self.msg_store.remove_all();
        self.content_stack.set_visible_child_name("chat");
        self.split.set_show_content(true);
        let ticket = self.chat_model.borrow_mut().open(talker_id);
        self.on_chat_initial_loaded(ticket, page);
    }

    #[cfg(test)]
    pub(crate) fn open_session_for_test(self: &Rc<Self>, talker_id: u64) {
        self.open_session(talker_id);
    }
}

fn error_text(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::NotLoggedIn => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        e => e.to_string(),
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn unix_now_micros() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}
