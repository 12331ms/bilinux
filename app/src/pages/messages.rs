//! Message-center destination: count chips, immutable unread snapshots,
//! four virtualized lists (replies, @, likes, system notifications), and the
//! adaptive split-view private messages (whisper) tab. All animation, popover
//! and viewer activity is gated by visibility; asynchronous requests use
//! generation-checked pure models.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{Client, MsgItem, MsgKind, MsgOpen, MsgPage, SysMsgItem, SysMsgPage};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::content_shorter_than_viewport;
use crate::layout_config::NavId;
use crate::link_open::LinkFn;
use crate::msg_alert::{MsgBadge, after_message_paint};
use crate::msg_model::{
    MsgFeed, MsgTab, MsgTicket, MsgUnread, SysMsgFeed, SysMsgTicket, tab_label, tab_title,
};
use crate::runtime;
use crate::theme;
use crate::widgets::chips::group_chip;
use crate::widgets::detached_stack::DetachedStack;
use crate::widgets::grid_end::GridEndOverlay;
use crate::widgets::image_viewer::ImageViewer;
use crate::widgets::like_detail_popover::LikeDetailPopover;
use crate::widgets::msg_row::{MsgObject, MsgRow};
use crate::widgets::sys_msg_row::{SysMsgObject, SysMsgRow};
use crate::widgets::unread_badge;
use crate::widgets::virtual_list_view::{HeightMode, VirtualListView};
use crate::widgets::whisper_view::WhisperView;

/// Widest the message column gets on a wide window.
const MAX_WIDTH: i32 = 860;

type OpenFn = Rc<dyn Fn(MsgOpen)>;
type SpaceFn = Rc<dyn Fn(i64, String)>;
type LoginFn = Rc<dyn Fn()>;
type LikersFn = Rc<dyn Fn(&MsgRow, u64, u32)>;

/// Shell callbacks, connected right after construction.
#[derive(Default)]
struct Handlers {
    open: Option<OpenFn>,
    open_space: Option<SpaceFn>,
    login: Option<LoginFn>,
    likers: Option<LikersFn>,
    open_link: Option<LinkFn>,
}

/// One msgfeed tab's widgets and paging state (reply / @ / like).
struct Tab {
    kind: MsgKind,
    model: RefCell<MsgFeed>,
    items: gio::ListStore,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    vadj: gtk4::Adjustment,
    unread_limit: Cell<u32>,
    list_end: GridEndOverlay,
}

/// System notifications tab's widgets and paging state.
struct SysTab {
    model: RefCell<SysMsgFeed>,
    items: gio::ListStore,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    vadj: gtk4::Adjustment,
    unread_limit: Cell<u32>,
    pending_ack: Cell<Option<(u32, u64)>>,
    list_end: GridEndOverlay,
}

pub struct MessagesPage {
    nav_page: adw::NavigationPage,
    client: Client,
    toasts: adw::ToastOverlay,
    badge: Rc<MsgBadge>,
    handlers: Rc<RefCell<Handlers>>,
    /// Indexed by [`kind_index`].
    tabs: [Tab; 3],
    sys_tab: SysTab,
    whisper: Rc<WhisperView>,
    viewer: Rc<ImageViewer>,
    /// Indexed by [`MsgTab::index`].
    chips: [gtk4::ToggleButton; 5],
    chip_badges: [gtk4::Label; 5],
    login_btn: gtk4::Button,
    like_detail: Rc<LikeDetailPopover>,
    refresh_btn: gtk4::Button,
    /// Tab pages + `login`.
    outer: DetachedStack,
    current: Cell<MsgTab>,
    shown: Cell<bool>,
    logged_in: Cell<bool>,
    pending_tab: Cell<Option<MsgTab>>,
}

fn kind_index(kind: MsgKind) -> usize {
    match kind {
        MsgKind::Reply => 0,
        MsgKind::At => 1,
        MsgKind::Like => 2,
    }
}

fn tab_of(kind: MsgKind) -> MsgTab {
    match kind {
        MsgKind::Reply => MsgTab::Reply,
        MsgKind::At => MsgTab::At,
        MsgKind::Like => MsgTab::Like,
    }
}

fn empty_title(kind: MsgKind) -> &'static str {
    match kind {
        MsgKind::Reply => "还没有收到回复",
        MsgKind::At => "还没有人 @ 你",
        MsgKind::Like => "还没有收到赞",
    }
}

impl MessagesPage {
    /// Build the page (no request until it is shown while logged in).
    /// Every callback holds the page weakly; the shell owns it.
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        badge: Rc<MsgBadge>,
        open_link: LinkFn,
        logged_in: bool,
    ) -> Rc<Self> {
        theme::install();
        let handlers = Rc::new(RefCell::new(Handlers {
            open_link: Some(open_link),
            ..Handlers::default()
        }));
        let unread = badge.unread();

        let chips = MsgTab::ALL.map(|tab| group_chip(tab_title(tab)));
        let chip_badges = MsgTab::ALL.map(|tab| {
            let badge = unread_badge::new(theme::CHIP_BADGE);
            unread_badge::update(&badge, unread.count(tab));
            badge
        });
        for ((chip, badge), tab) in chips.iter().zip(&chip_badges).zip(MsgTab::ALL) {
            let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            content.append(&gtk4::Label::new(Some(tab_title(tab))));
            content.append(badge);
            chip.set_child(Some(&content));
            chip.update_property(&[gtk4::accessible::Property::Label(&tab_label(
                tab,
                unread.count(tab),
            ))]);
        }
        for chip in &chips[1..] {
            chip.set_group(Some(&chips[0]));
        }
        chips[0].set_active(true);
        let chip_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        for chip in &chips {
            chip_box.append(chip);
        }
        let refresh_btn = gtk4::Button::builder()
            .icon_name(crate::icons::REFRESH)
            .tooltip_text("刷新")
            .css_classes(["flat", theme::ICON_BTN])
            .build();
        let header = crate::widgets::page_chrome::header_bar();
        header.set_show_title(false);
        header.pack_start(&chip_box);
        header.pack_end(&refresh_btn);

        let outer = DetachedStack::new();
        let tabs = MsgKind::ALL.map(|kind| build_tab(kind, &cache, &handlers));
        for tab in &tabs {
            outer.add_named(&tab.stack, Some(tab_of(tab.kind).key()));
        }
        let sys_tab = build_sys_tab(&handlers);
        outer.add_named(&sys_tab.stack, Some(MsgTab::SysMsg.key()));
        let whisper = WhisperView::new(
            client.clone(),
            Rc::clone(&cache),
            toasts.clone(),
            Rc::clone(&badge),
            logged_in,
        );
        outer.add_named(whisper.widget(), Some(MsgTab::Whisper.key()));

        let login_btn = gtk4::Button::builder()
            .label("登录")
            .halign(gtk4::Align::Center)
            .css_classes(["pill", "suggested-action", theme::MSG_LOGIN_BTN])
            .build();
        let login = adw::StatusPage::builder()
            .icon_name(crate::widgets::rail::nav_icon_name(NavId::Messages, false))
            .title("登录后查看消息")
            .description("在「我的」页扫码登录")
            .css_classes([theme::STATUS_PAGE])
            .child(&login_btn)
            .vexpand(true)
            .build();
        outer.add_named(&login, Some("login"));

        let toolbar = crate::widgets::page_chrome::page_toolbar(&header, &[], outer.upcast_ref());
        let viewer = ImageViewer::new(client.clone());
        let overlay = crate::pages::home::host_viewer(toolbar.upcast_ref(), &viewer);
        let nav_page = adw::NavigationPage::with_tag(&overlay, "消息", NavId::Messages.id());

        let like_detail = LikeDetailPopover::new(client.clone(), &cache, &toasts);
        let this = Rc::new(Self {
            nav_page,
            client,
            toasts,
            badge,
            handlers,
            tabs,
            sys_tab,
            whisper,
            viewer,
            chips,
            chip_badges,
            login_btn,
            like_detail,
            refresh_btn,
            outer,
            current: Cell::new(MsgTab::Reply),
            shown: Cell::new(false),
            logged_in: Cell::new(logged_in),
            pending_tab: Cell::new(None),
        });
        this.bind_widgets();
        this.sync_login_view();
        this
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    /// Clicking a row: where its message points.
    pub fn connect_open(&self, f: OpenFn) {
        self.handlers.borrow_mut().open = Some(f);
    }

    /// Clicking a sender's avatar or name.
    pub fn connect_open_space(&self, f: SpaceFn) {
        self.handlers.borrow_mut().open_space = Some(f);
    }

    pub fn connect_login(&self, f: LoginFn) {
        self.handlers.borrow_mut().login = Some(f);
    }

    fn tab(&self, kind: MsgKind) -> &Tab {
        &self.tabs[kind_index(kind)]
    }

    fn bind_widgets(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.handlers.borrow_mut().likers = Some(Rc::new(move |row, card_id, total| {
            if let Some(this) = weak.upgrade()
                && this.active(MsgTab::Like)
            {
                this.like_detail
                    .open_on(row, row.likers_anchor(), card_id, total);
            }
        }));
        let weak = Rc::downgrade(self);
        self.like_detail
            .connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    let handler = this.handlers.borrow().open_space.clone();
                    if let Some(handler) = handler {
                        handler(mid, name);
                    }
                }
            }));
        {
            let weak = Rc::downgrade(self);
            self.whisper.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    let handler = this.handlers.borrow().open_space.clone();
                    if let Some(handler) = handler {
                        handler(mid, name);
                    }
                }
            }));
        }
        {
            let weak = Rc::downgrade(self);
            self.whisper.connect_open_link(Rc::new(move |target| {
                if let Some(this) = weak.upgrade() {
                    let handler = this.handlers.borrow().open_link.clone();
                    if let Some(handler) = handler {
                        handler(target);
                    }
                }
            }));
        }
        {
            let weak = Rc::downgrade(self);
            self.whisper.connect_open_image(Rc::new(move |pics, index| {
                if let Some(this) = weak.upgrade() {
                    this.viewer.open(pics, index);
                }
            }));
        }
        let weak = Rc::downgrade(self);
        self.login_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                let handler = this.handlers.borrow().login.clone();
                if let Some(handler) = handler {
                    handler();
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.nav_page.connect_map(move |_| {
            if let Some(this) = weak.upgrade() {
                if this.shown.get() {
                    this.on_tab(this.current.get());
                }
                this.sync_spinners();
            }
        });
        let weak = Rc::downgrade(self);
        self.nav_page.connect_unmap(move |_| {
            if let Some(this) = weak.upgrade() {
                this.stop_activity();
            }
        });
        for (chip, tab) in self.chips.iter().zip(MsgTab::ALL) {
            let this = Rc::downgrade(self);
            chip.connect_toggled(move |chip| {
                if chip.is_active()
                    && let Some(this) = this.upgrade()
                {
                    this.on_tab(tab);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.refresh_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.refresh();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            let last_whisper_unread = Cell::new(self.badge.unread().count(MsgTab::Whisper));
            self.badge.connect_changed(Rc::new(move |unread| {
                if let Some(this) = this.upgrade() {
                    this.sync_labels(unread);
                    let count = unread.count(MsgTab::Whisper);
                    if count > last_whisper_unread.replace(count) && this.active(MsgTab::Whisper) {
                        this.whisper.on_whisper_unread_increased();
                    }
                }
            }));
        }
        for tab in &self.tabs {
            let kind = tab.kind;
            let weak = Rc::downgrade(self);
            tab.status.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sync_spinners();
                }
            });
            let weak = Rc::downgrade(self);
            tab.status.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.tab(kind).spinner.stop();
                }
            });
            {
                let this = Rc::downgrade(self);
                tab.retry_btn.connect_clicked(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.load(kind);
                    }
                });
            }
            {
                let this = Rc::downgrade(self);
                tab.vadj.connect_value_changed(move |adj| {
                    let Some(this) = this.upgrade() else {
                        return;
                    };
                    if !this.active(tab_of(kind)) {
                        return;
                    }
                    let load = this.tab(kind).model.borrow_mut().scroll_should_load(
                        adj.upper(),
                        adj.value(),
                        adj.page_size(),
                    );
                    if load {
                        this.load(kind);
                    }
                });
            }
            {
                let this = Rc::downgrade(self);
                tab.vadj.connect_changed(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.autofill_if_short(kind);
                    }
                });
            }
        }
        // System notifications tab signals.
        {
            let weak = Rc::downgrade(self);
            self.sys_tab.status.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sync_spinners();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.sys_tab.status.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sys_tab.spinner.stop();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.sys_tab.retry_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.load_sys();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.sys_tab.vadj.connect_value_changed(move |adj| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                if !this.active(MsgTab::SysMsg) {
                    return;
                }
                let load = this.sys_tab.model.borrow_mut().scroll_should_load(
                    adj.upper(),
                    adj.value(),
                    adj.page_size(),
                );
                if load {
                    this.load_sys();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.sys_tab.vadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short_sys();
                }
            });
        }
    }

    fn sync_labels(&self, unread: &MsgUnread) {
        for ((badge, chip), tab) in self.chip_badges.iter().zip(&self.chips).zip(MsgTab::ALL) {
            if unread_badge::update(badge, unread.count(tab)) {
                chip.update_property(&[gtk4::accessible::Property::Label(&tab_label(
                    tab,
                    unread.count(tab),
                ))]);
            }
        }
    }

    pub fn visible_tab(&self) -> Option<MsgTab> {
        let tab = self.current.get();
        self.active(tab).then_some(tab)
    }

    fn active(&self, tab: MsgTab) -> bool {
        self.logged_in.get()
            && self.shown.get()
            && self.nav_page.is_mapped()
            && self.current.get() == tab
    }

    fn stop_activity(&self) {
        self.badge.leave_tab();
        self.like_detail.close();
        self.viewer.close();
        for tab in &self.tabs {
            tab.spinner.stop();
        }
        self.sys_tab.spinner.stop();
        self.whisper.stop_activity();
    }

    fn sync_spinners(&self) {
        for tab in &self.tabs {
            let loading = self.active(tab_of(tab.kind))
                && tab.status.is_mapped()
                && tab.stack.visible_child_name().as_deref() == Some("status")
                && tab.status.child().as_ref() == Some(tab.spinner.upcast_ref())
                && tab.model.borrow().loading();
            if loading {
                tab.spinner.start();
            } else {
                tab.spinner.stop();
            }
        }
        let sys = &self.sys_tab;
        let sys_loading = self.active(MsgTab::SysMsg)
            && sys.status.is_mapped()
            && sys.stack.visible_child_name().as_deref() == Some("status")
            && sys.status.child().as_ref() == Some(sys.spinner.upcast_ref())
            && sys.model.borrow().loading();
        if sys_loading {
            sys.spinner.start();
        } else {
            sys.spinner.stop();
        }
        self.whisper.sync_spinners();
    }

    /// Replace only the changed prefix with fresh immutable objects. GTK
    /// skips rebinding when items_changed refers to the same object identity.
    fn apply_unread_snapshot(&self, tab: MsgTab, count: u32) {
        match tab {
            MsgTab::Reply | MsgTab::At | MsgTab::Like => {
                let kind = tab.as_feed_kind().expect("msgfeed kind");
                let tab = self.tab(kind);
                let old = tab.unread_limit.replace(count);
                let extent = old.max(count).min(tab.items.n_items());
                let mut replacements = Vec::with_capacity(extent as usize);
                let mut changed_end = 0;
                for position in 0..extent {
                    let obj = tab
                        .items
                        .item(position)
                        .and_downcast::<MsgObject>()
                        .expect("message object");
                    let unread = position < count;
                    if obj.unread() != unread {
                        changed_end = position + 1;
                        replacements.push(obj.with_unread(unread));
                    } else {
                        replacements.push(obj);
                    }
                }
                if changed_end > 0 {
                    self.like_detail.close();
                    tab.items
                        .splice(0, changed_end, &replacements[..changed_end as usize]);
                }
            }
            MsgTab::SysMsg => {
                let sys = &self.sys_tab;
                let old = sys.unread_limit.replace(count);
                let extent = old.max(count).min(sys.items.n_items());
                let mut replacements = Vec::with_capacity(extent as usize);
                let mut changed_end = 0;
                for position in 0..extent {
                    let obj = sys
                        .items
                        .item(position)
                        .and_downcast::<SysMsgObject>()
                        .expect("sys msg object");
                    let unread = position < count;
                    if obj.unread() != unread {
                        changed_end = position + 1;
                        replacements.push(obj.with_unread(unread));
                    } else {
                        replacements.push(obj);
                    }
                }
                if changed_end > 0 {
                    sys.items
                        .splice(0, changed_end, &replacements[..changed_end as usize]);
                }
            }
            // Whisper uses per-session unread badges, not a prefix snapshot.
            MsgTab::Whisper => {}
        }
    }

    /// The shell switched destination. Entering selects the default tab.
    pub fn set_shown(self: &Rc<Self>, shown: bool) {
        if self.shown.replace(shown) == shown {
            return;
        }
        if !shown {
            self.whisper.set_active(false);
            self.stop_activity();
            for tab in MsgTab::ALL {
                self.apply_unread_snapshot(tab, 0);
            }
            return;
        }
        let tab = self
            .pending_tab
            .take()
            .unwrap_or_else(|| self.badge.unread().default_tab());
        self.select_tab(tab);
        self.sync_spinners();
    }

    /// Select before showing the destination so its default tab isn't read first.
    pub fn select_tab(self: &Rc<Self>, tab: MsgTab) {
        if !self.shown.get() {
            self.pending_tab.set(Some(tab));
            return;
        }
        let chip = &self.chips[tab.index()];
        if chip.is_active() {
            self.on_tab(tab);
        } else {
            // `toggled` runs `on_tab`.
            chip.set_active(true);
        }
    }

    /// Switch to the Whisper tab and open (or create ephemeral) conversation
    /// with `talker_id`.
    pub fn open_whisper_talker(self: &Rc<Self>, talker_id: u64, name: String, face: String) {
        if !self.logged_in.get() {
            return;
        }
        if !self.shown.get() {
            self.pending_tab.set(Some(MsgTab::Whisper));
        }
        let chip = &self.chips[MsgTab::Whisper.index()];
        if chip.is_active() {
            self.on_tab(MsgTab::Whisper);
        } else {
            chip.set_active(true);
        }
        self.whisper.open_talker(talker_id, name, face);
    }

    /// Login state from the shell; every call is an identity change
    /// (login, logout, guest, another account): the lists start over.
    pub fn set_logged_in(self: &Rc<Self>, logged_in: bool) {
        self.stop_activity();
        self.logged_in.set(logged_in);
        self.pending_tab.set(None);
        for tab in &self.tabs {
            tab.unread_limit.set(0);
            tab.list_end.set_end(false, false);
            tab.model.borrow_mut().restart();
            tab.items.remove_all();
            tab.vadj.set_value(0.0);
            tab.spinner.stop();
        }
        self.sys_tab.unread_limit.set(0);
        self.sys_tab.pending_ack.set(None);
        self.sys_tab.list_end.set_end(false, false);
        self.sys_tab.model.borrow_mut().restart();
        self.sys_tab.items.remove_all();
        self.sys_tab.vadj.set_value(0.0);
        self.sys_tab.spinner.stop();
        self.whisper.set_logged_in(logged_in);

        self.sync_login_view();
        if logged_in && self.shown.get() {
            self.on_tab(self.current.get());
        }
    }

    fn sync_login_view(&self) {
        let logged_in = self.logged_in.get();
        for chip in &self.chips {
            chip.set_sensitive(logged_in);
        }
        self.refresh_btn.set_sensitive(logged_in);
        if logged_in {
            self.outer.set_visible_child_name(self.current.get().key());
        } else {
            self.outer.set_visible_child_name("login");
        }
    }

    fn on_tab(self: &Rc<Self>, tab: MsgTab) {
        let previous = self.current.replace(tab);
        if previous != tab {
            self.stop_activity();
            self.apply_unread_snapshot(previous, 0);
            if previous == MsgTab::Whisper {
                self.whisper.set_active(false);
            }
        }
        if !self.logged_in.get() {
            return;
        }
        self.outer.set_visible_child_name(tab.key());
        if !self.active(tab) {
            return;
        }
        match tab {
            MsgTab::Reply | MsgTab::At | MsgTab::Like => {
                let kind = tab.as_feed_kind().expect("msgfeed kind");
                if !self.tab(kind).model.borrow().started() {
                    show_loading(self.tab(kind));
                }
                // The first GET advances last_view_at. A tab skipped before
                // paint must not send it or consume the local unread count.
                let weak = Rc::downgrade(self);
                after_message_paint(&self.outer, move || {
                    if let Some(this) = weak.upgrade()
                        && this.active(tab)
                    {
                        this.mark_seen(tab);
                        if !this.tab(kind).model.borrow().started() {
                            this.load(kind);
                        }
                    }
                });
            }
            MsgTab::SysMsg => {
                if !self.sys_tab.model.borrow().started() {
                    self.load_sys();
                } else {
                    self.schedule_sys_ack();
                }
            }
            MsgTab::Whisper => {
                self.badge.enter_tab(tab);
                self.whisper.set_active(true);
            }
        }
        self.sync_spinners();
        self.autofill_if_short_tab(tab);
    }

    fn mark_seen(&self, tab: MsgTab) {
        let snapshot = self.badge.enter_tab(tab);
        if snapshot > 0 {
            self.apply_unread_snapshot(tab, snapshot);
        }
    }

    pub fn refresh(self: &Rc<Self>) {
        if !self.active(self.current.get())
            || (self.current.get() == MsgTab::Whisper && self.whisper.blocks_refresh())
        {
            return;
        }
        let current = self.current.get();
        self.stop_activity();
        self.apply_unread_snapshot(current, 0);
        match current {
            MsgTab::Reply | MsgTab::At | MsgTab::Like => {
                let kind = current.as_feed_kind().expect("msgfeed kind");
                let tab = self.tab(kind);
                tab.list_end.set_end(false, false);
                tab.model.borrow_mut().restart();
                tab.items.remove_all();
                tab.vadj.set_value(0.0);
                self.on_tab(current);
            }
            MsgTab::SysMsg => {
                let sys = &self.sys_tab;
                sys.pending_ack.set(None);
                sys.list_end.set_end(false, false);
                sys.model.borrow_mut().restart();
                sys.items.remove_all();
                sys.vadj.set_value(0.0);
                self.load_sys();
            }
            MsgTab::Whisper => {
                self.whisper.refresh();
            }
        }
    }

    fn load(self: &Rc<Self>, kind: MsgKind) {
        if !self.logged_in.get() {
            return;
        }
        let tab = self.tab(kind);
        let Some(ticket) = tab.model.borrow_mut().begin_load() else {
            return;
        };
        if tab.items.n_items() == 0 {
            show_loading(tab);
        }
        self.sync_spinners();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !this
                .upgrade()
                .is_some_and(|this| this.tab(kind).model.borrow().accepts(ticket))
            {
                return;
            }
            let result =
                runtime::spawn(async move { client.msg_page(kind, ticket.cursor).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_loaded(kind, ticket, page),
                Ok(Err(e)) => this.on_failed(kind, ticket, &error_text(&e)),
                Err(e) => {
                    tracing::warn!(error = %e, "message page join failed");
                    this.on_failed(kind, ticket, "后台任务失败");
                }
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, kind: MsgKind, ticket: MsgTicket, page: MsgPage) {
        let tab = self.tab(kind);
        let Some(fresh) = tab.model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        append(tab, fresh);
        let end = tab.model.borrow().end();
        tab.list_end.set_end(end, tab.items.n_items() > 0);
        if tab.items.n_items() > 0 {
            tab.spinner.stop();
            tab.stack.set_visible_child_name("list");
        } else if tab.model.borrow().end() {
            show_empty(tab);
            return;
        } else {
            // Nothing new yet and the list is hidden behind the status
            // page, so its viewport cannot drive the autofill: pull the
            // next page directly (bounded by the feed's empty-page cap).
            self.load(kind);
            return;
        }
        self.sync_spinners();
        if tab.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short(kind);
                }
            });
        }
    }

    fn on_failed(&self, kind: MsgKind, ticket: MsgTicket, message: &str) {
        let tab = self.tab(kind);
        if !tab.model.borrow_mut().fail(ticket) {
            return;
        }
        tracing::debug!(?kind, "message page failed");
        if tab.items.n_items() == 0 {
            show_failed(tab, message);
        } else {
            crate::toasts::show(&self.toasts, message);
        }
        self.sync_spinners();
    }

    fn load_sys(self: &Rc<Self>) {
        if !self.logged_in.get() {
            return;
        }
        let sys = &self.sys_tab;
        let Some(ticket) = sys.model.borrow_mut().begin_load() else {
            return;
        };
        if sys.items.n_items() == 0 {
            show_sys_loading(sys);
        }
        self.sync_spinners();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !this
                .upgrade()
                .is_some_and(|this| this.sys_tab.model.borrow().accepts(ticket))
            {
                return;
            }
            let result =
                runtime::spawn(async move { client.sys_msg_page(ticket.cursor).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_sys_loaded(ticket, page),
                Ok(Err(e)) => this.on_sys_failed(ticket, &error_text(&e)),
                Err(e) => {
                    tracing::warn!(error = %e, "sys msg page join failed");
                    this.on_sys_failed(ticket, "后台任务失败");
                }
            }
        });
    }

    fn on_sys_loaded(self: &Rc<Self>, ticket: SysMsgTicket, page: SysMsgPage) {
        let first_cursor = (ticket.first_page && self.logged_in.get())
            .then(|| page.items.first().map(|it| it.cursor))
            .flatten()
            .filter(|&c| c > 0);
        let sys = &self.sys_tab;
        let Some(fresh) = sys.model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        append_sys(sys, fresh);
        let end = sys.model.borrow().end();
        sys.list_end.set_end(end, sys.items.n_items() > 0);

        if let Some(cursor) = first_cursor {
            sys.pending_ack.set(Some((ticket.generation, cursor)));
        }

        if sys.items.n_items() > 0 {
            sys.spinner.stop();
            sys.stack.set_visible_child_name("list");
            self.schedule_sys_ack();
        } else if sys.model.borrow().end() {
            show_sys_empty(sys);
            return;
        } else {
            self.load_sys();
            return;
        }
        self.sync_spinners();
        if sys.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short_sys();
                }
            });
        }
    }

    fn schedule_sys_ack(self: &Rc<Self>) {
        if !self.active(MsgTab::SysMsg) || self.sys_tab.items.n_items() == 0 {
            return;
        }
        let generation = self.sys_tab.model.borrow().generation();
        let weak = Rc::downgrade(self);
        after_message_paint(&self.sys_tab.stack, move || {
            let Some(this) = weak.upgrade() else { return };
            let sys = &this.sys_tab;
            if this.active(MsgTab::SysMsg)
                && sys.list_end.widget().is_mapped()
                && sys.model.borrow().generation() == generation
            {
                this.mark_seen(MsgTab::SysMsg);
                if let Some((pending, cursor)) = sys.pending_ack.take()
                    && pending == generation
                {
                    this.ack_sys_cursor(cursor);
                }
            }
        });
    }

    fn ack_sys_cursor(&self, cursor: u64) {
        let client = self.client.clone();
        crate::runtime::spawn_for_identity(async move {
            match runtime::spawn(async move { client.sys_msg_update_cursor(cursor).await }).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::debug!(error = %e, "sys msg update_cursor failed"),
                Err(e) => tracing::debug!(error = %e, "sys msg update_cursor join failed"),
            }
        });
    }

    fn on_sys_failed(&self, ticket: SysMsgTicket, message: &str) {
        let sys = &self.sys_tab;
        if !sys.model.borrow_mut().fail(ticket) {
            return;
        }
        tracing::debug!("sys msg page failed");
        if sys.items.n_items() == 0 {
            show_sys_failed(sys, message);
        } else {
            crate::toasts::show(&self.toasts, message);
        }
        self.sync_spinners();
    }

    fn autofill_if_short_tab(self: &Rc<Self>, tab: MsgTab) {
        match tab {
            MsgTab::Reply | MsgTab::At | MsgTab::Like => {
                self.autofill_if_short(tab.as_feed_kind().expect("msgfeed kind"));
            }
            MsgTab::SysMsg => self.autofill_if_short_sys(),
            MsgTab::Whisper => self.whisper.autofill_if_short(),
        }
    }

    fn autofill_if_short(self: &Rc<Self>, kind: MsgKind) {
        let tab = self.tab(kind);
        let fill = self.active(tab_of(kind))
            && tab.model.borrow().can_autofill()
            && content_shorter_than_viewport(tab.vadj.upper(), tab.vadj.page_size());
        if fill {
            self.load(kind);
        }
    }

    fn autofill_if_short_sys(self: &Rc<Self>) {
        let sys = &self.sys_tab;
        let fill = self.active(MsgTab::SysMsg)
            && sys.model.borrow().can_autofill()
            && content_shorter_than_viewport(sys.vadj.upper(), sys.vadj.page_size());
        if fill {
            self.load_sys();
        }
    }
}

fn append(tab: &Tab, fresh: Vec<MsgItem>) {
    if fresh.is_empty() {
        return;
    }
    let objs: Vec<MsgObject> = fresh
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            let obj = MsgObject::new(tab.kind, item);
            if u64::from(tab.items.n_items()) + (i as u64) < u64::from(tab.unread_limit.get()) {
                obj.with_unread(true)
            } else {
                obj
            }
        })
        .collect();
    tab.items.splice(tab.items.n_items(), 0, &objs);
}

fn append_sys(sys: &SysTab, fresh: Vec<SysMsgItem>) {
    if fresh.is_empty() {
        return;
    }
    let objs: Vec<SysMsgObject> = fresh
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            let obj = SysMsgObject::new(item);
            if u64::from(sys.items.n_items()) + (i as u64) < u64::from(sys.unread_limit.get()) {
                obj.with_unread(true)
            } else {
                obj
            }
        })
        .collect();
    sys.items.splice(sys.items.n_items(), 0, &objs);
}

fn show_loading(tab: &Tab) {
    tab.retry_btn.set_visible(false);
    tab.status.set_title("加载中");
    tab.status.set_description(None);
    tab.status.set_child(Some(&tab.spinner));
    tab.stack.set_visible_child_name("status");
}

fn show_failed(tab: &Tab, message: &str) {
    tab.spinner.stop();
    tab.status.set_title("加载失败");
    tab.status.set_description(Some(message));
    tab.status.set_child(Some(&tab.retry_btn));
    tab.retry_btn.set_visible(true);
    tab.stack.set_visible_child_name("status");
}

fn show_empty(tab: &Tab) {
    tab.spinner.stop();
    tab.status.set_title(empty_title(tab.kind));
    tab.status.set_description(None);
    tab.status.set_child(None::<&gtk4::Widget>);
    tab.stack.set_visible_child_name("status");
}

fn show_sys_loading(sys: &SysTab) {
    sys.retry_btn.set_visible(false);
    sys.status.set_title("加载中");
    sys.status.set_description(None);
    sys.status.set_child(Some(&sys.spinner));
    sys.stack.set_visible_child_name("status");
}

fn show_sys_failed(sys: &SysTab, message: &str) {
    sys.spinner.stop();
    sys.status.set_title("加载失败");
    sys.status.set_description(Some(message));
    sys.status.set_child(Some(&sys.retry_btn));
    sys.retry_btn.set_visible(true);
    sys.stack.set_visible_child_name("status");
}

fn show_sys_empty(sys: &SysTab) {
    sys.spinner.stop();
    sys.status.set_title("还没有系统通知");
    sys.status.set_description(None);
    sys.status.set_child(None::<&gtk4::Widget>);
    sys.stack.set_visible_child_name("status");
}

fn error_text(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::NotLoggedIn => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        e => e.to_string(),
    }
}

fn build_tab(kind: MsgKind, cache: &Rc<CoverCache>, handlers: &Rc<RefCell<Handlers>>) -> Tab {
    let items = gio::ListStore::new::<MsgObject>();
    let list = build_list(&items, cache, handlers);
    let (stack, status, spinner, retry_btn, vadj, list_end) = build_tab_shell(&list);
    Tab {
        kind,
        model: RefCell::new(MsgFeed::new()),
        items,
        stack,
        status,
        spinner,
        retry_btn,
        vadj,
        unread_limit: Cell::new(0),
        list_end,
    }
}

fn build_sys_tab(handlers: &Rc<RefCell<Handlers>>) -> SysTab {
    let items = gio::ListStore::new::<SysMsgObject>();
    let list = build_sys_list(&items, handlers);
    let (stack, status, spinner, retry_btn, vadj, list_end) = build_tab_shell(&list);
    SysTab {
        model: RefCell::new(SysMsgFeed::new()),
        items,
        stack,
        status,
        spinner,
        retry_btn,
        vadj,
        unread_limit: Cell::new(0),
        pending_ack: Cell::new(None),
        list_end,
    }
}

fn build_tab_shell(
    list: &VirtualListView,
) -> (
    gtk4::Stack,
    adw::StatusPage,
    gtk4::Spinner,
    gtk4::Button,
    gtk4::Adjustment,
    GridEndOverlay,
) {
    let clamp = adw::ClampScrollable::builder()
        .maximum_size(MAX_WIDTH)
        .tightening_threshold(MAX_WIDTH)
        .child(list)
        .build();
    let scrolled = gtk4::ScrolledWindow::new();
    crate::widgets::smooth_scroll::install(&scrolled);
    scrolled.set_child(Some(&clamp));
    scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    let vadj = scrolled.vadjustment().clone();

    let list_end = GridEndOverlay::for_widget(&scrolled, list);
    let spinner = gtk4::Spinner::builder()
        .width_request(32)
        .height_request(32)
        .halign(gtk4::Align::Center)
        .build();
    let retry_btn = gtk4::Button::builder()
        .label("重试")
        .css_classes([theme::STATUS_PILL])
        .build();
    let status = adw::StatusPage::builder()
        .title("加载中")
        .css_classes([theme::STATUS_PAGE])
        .child(&spinner)
        .build();
    let stack = gtk4::Stack::new();
    stack.set_transition_type(gtk4::StackTransitionType::None);
    stack.add_named(list_end.widget(), Some("list"));
    stack.add_named(&status, Some("status"));
    stack.set_visible_child_name("status");
    (stack, status, spinner, retry_btn, vadj, list_end)
}

fn build_list(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
) -> VirtualListView {
    let list = VirtualListView::new(
        items,
        HeightMode::Variable {
            estimated_height: 112,
        },
        true,
    );
    let cache = Rc::downgrade(cache);
    let callbacks = Rc::downgrade(handlers);
    list.set_factory(
        move |_| {
            let handlers = &callbacks;
            let row = MsgRow::new();
            let owners = handlers.clone();
            row.connect_owner_activated(move |mid, name| {
                if let Some(handlers) = owners.upgrade() {
                    let open = handlers.borrow().open_space.clone();
                    if let Some(open) = open {
                        open(mid, name);
                    }
                }
            });
            let handlers = handlers.clone();
            let weak_row = row.downgrade();
            row.connect_likers_activated(move |id, total| {
                if let (Some(handlers), Some(row)) = (handlers.upgrade(), weak_row.upgrade()) {
                    let open = handlers.borrow().likers.clone();
                    if let Some(open) = open {
                        open(&row, id, total);
                    }
                }
            });
            row
        },
        move |row, obj: &MsgObject, _| {
            if let Some(cache) = cache.upgrade() {
                row.bind(obj, &cache);
            }
        },
        MsgRow::unbind,
    );
    list.add_css_class(theme::MSG_LIST);
    {
        let items = items.downgrade();
        let handlers = Rc::downgrade(handlers);
        list.connect_activate(move |_, position| {
            let (Some(items), Some(handlers)) = (items.upgrade(), handlers.upgrade()) else {
                return;
            };
            let Some(obj) = items.item(position).and_downcast::<MsgObject>() else {
                return;
            };
            let open = handlers.borrow().open.clone();
            if let Some(open) = open {
                open(obj.item().open.clone());
            }
        });
    }
    list
}

fn build_sys_list(items: &gio::ListStore, handlers: &Rc<RefCell<Handlers>>) -> VirtualListView {
    let list = VirtualListView::new(
        items,
        HeightMode::Variable {
            estimated_height: 132,
        },
        false,
    );
    let handlers = Rc::downgrade(handlers);
    list.set_factory(
        |_| SysMsgRow::new(),
        move |row, obj: &SysMsgObject, _| {
            let on_link = handlers
                .upgrade()
                .and_then(|h| h.borrow().open_link.clone());
            row.bind(obj, on_link);
        },
        SysMsgRow::unbind,
    );
    list.set_menu(|row: &SysMsgRow| {
        row.popup_menu(f64::from(row.width()) / 2.0, f64::from(row.height()) / 2.0);
    });
    list.add_css_class(theme::MSG_LIST);
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::{
        ClientConfig, MsgCounts, MsgSubject, MsgUser, WhisperAccountInfo, WhisperBody, WhisperMsg,
        WhisperMsgPage, WhisperSession, WhisperSessionPage, parse_sys_msg_content,
    };

    fn fixture(id: u64, like: bool) -> MsgItem {
        MsgItem {
            id,
            time: 1,
            counts: if like { 8 } else { 1 },
            users: ["fixture-alice", "fixture-bob"]
                .into_iter()
                .enumerate()
                .take(if like { 2 } else { 1 })
                .map(|(i, name)| MsgUser {
                    mid: 2001 + i as i64,
                    name: name.to_owned(),
                    face: String::new(),
                })
                .collect(),
            item_type: "reply".to_owned(),
            business: "评论".to_owned(),
            business_id: 1,
            to_my_reply: true,
            content: if like {
                String::new()
            } else {
                "fixture-reply".to_owned()
            },
            subject: MsgSubject {
                reply_content: "fixture-subject".to_owned(),
                ..Default::default()
            },
            open: MsgOpen::Unsupported,
        }
    }

    fn sys_fixture(id: u64) -> SysMsgItem {
        let (text, spans) = parse_sys_msg_content(
            r#"{"web":"系统通知正文 #{查看视频}{\"https://www.bilibili.com/video/BV1GJ411x7h7\"}"}"#,
            "",
        );
        SysMsgItem {
            id,
            cursor: 1_705_288_500_000_000_000 - id * 1_000,
            title: format!("通知标题 {id}"),
            text,
            spans,
            time_at: "2026-12-22 10:00:00".to_owned(),
        }
    }

    fn drain() {
        let context = glib::MainContext::default();
        for _ in 0..200 {
            if !context.pending() {
                break;
            }
            context.iteration(false);
        }
    }

    fn tick_layout(ms: u64) {
        let context = glib::MainContext::default();
        let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < end {
            glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
            context.iteration(true);
        }
        drain();
    }

    fn rows(widget: &gtk4::Widget) -> Vec<MsgRow> {
        let mut found = Vec::new();
        if let Some(row) = widget.downcast_ref::<MsgRow>() {
            found.push(row.clone());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            found.extend(rows(&widget));
            child = widget.next_sibling();
        }
        found
    }

    fn sys_rows(widget: &gtk4::Widget) -> Vec<SysMsgRow> {
        let mut found = Vec::new();
        if let Some(row) = widget.downcast_ref::<SysMsgRow>() {
            found.push(row.clone());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            found.extend(sys_rows(&widget));
            child = widget.next_sibling();
        }
        found
    }

    fn whisper_session_rows(
        widget: &gtk4::Widget,
    ) -> Vec<crate::widgets::whisper_session_row::WhisperSessionRow> {
        let mut found = Vec::new();
        if let Some(row) =
            widget.downcast_ref::<crate::widgets::whisper_session_row::WhisperSessionRow>()
        {
            found.push(row.clone());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            found.extend(whisper_session_rows(&widget));
            child = widget.next_sibling();
        }
        found
    }

    fn whisper_msg_rows(
        widget: &gtk4::Widget,
    ) -> Vec<crate::widgets::whisper_msg_row::WhisperMsgRow> {
        let mut found = Vec::new();
        if let Some(row) = widget.downcast_ref::<crate::widgets::whisper_msg_row::WhisperMsgRow>() {
            found.push(row.clone());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            found.extend(whisper_msg_rows(&widget));
            child = widget.next_sibling();
        }
        found
    }

    fn list_from(end: &GridEndOverlay) -> VirtualListView {
        end.widget()
            .child()
            .and_downcast::<gtk4::ScrolledWindow>()
            .and_then(|s| s.child())
            .and_downcast::<adw::ClampScrollable>()
            .and_then(|c| {
                assert_eq!(c.maximum_size(), 860);
                c.child()
            })
            .and_downcast::<VirtualListView>()
            .expect("virtualized clamped list")
    }

    fn seed(page: &Rc<MessagesPage>, kind: MsgKind) {
        let ticket = page.tab(kind).model.borrow_mut().begin_load().unwrap();
        page.on_loaded(
            kind,
            ticket,
            MsgPage {
                items: (1..=3)
                    .map(|id| fixture(id, kind == MsgKind::Like))
                    .collect(),
                next: None,
            },
        );
    }

    fn seed_sys(page: &Rc<MessagesPage>) {
        let ticket = page.sys_tab.model.borrow_mut().begin_load().unwrap();
        page.on_sys_loaded(
            ticket,
            SysMsgPage {
                items: (1..=3).map(sys_fixture).collect(),
                next_cursor: None,
            },
        );
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn whisper_reentry_syncs_both_panes() {
        use crate::vod::playback::tests::{LocalMock, run};
        use crate::widgets::whisper_msg_row::WhisperMsgObject;
        use crate::widgets::whisper_session_row::WhisperSessionObject;
        use serde_json::json;

        adw::init().expect("display");
        gtk4::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        let message = |seq: u32| {
            json!({
                "msg_seqno": seq, "msg_key": seq, "sender_uid": 9001, "receiver_id": 2222,
                "msg_type": 1, "timestamp": 1_700_000_000 + seq,
                "content": json!({"content": format!("消息 {seq}")}).to_string()
            })
        };
        let sessions = (1..=4).map(|seq| json!({"code":0, "data":{"session_list":[{
            "talker_id":9001, "session_type":1, "system_msg_type":7, "account_info":{"name":"通知"},
            "max_seqno":seq, "last_msg":message(seq), "unread_count":u32::from(seq > 1),
            "session_ts":1_700_000_000_000_000_u64 + u64::from(seq)
        }]}})).collect();
        let messages = (1..=4)
            .map(|seq| {
                json!({"code":0,"data":{
                    "messages":[message(seq)], "max_seqno":seq, "min_seqno":seq
                }})
            })
            .collect();
        let ack = "/session_svr/v1/session_svr/update_ack";
        let (server, release_ack) = LocalMock::with_held_response(
            vec![
                ("/session_svr/v1/session_svr/get_sessions", sessions),
                ("/svr_sync/v1/svr_sync/fetch_session_msgs", messages),
                (ack, vec![json!({"code":0,"data":{}})]),
            ],
            ack,
        );
        let client = server.logged_in_client();
        let badge = MsgBadge::new(client.clone(), false);
        let toasts = adw::ToastOverlay::new();
        let page = MessagesPage::new(
            client.clone(),
            CoverCache::new(client.clone()),
            toasts.clone(),
            badge,
            Rc::new(|_| {}),
            true,
        );
        let nav = adw::NavigationView::new();
        nav.add(page.nav_page());
        toasts.set_child(Some(&nav));
        let window = gtk4::Window::builder()
            .default_width(1000)
            .default_height(700)
            .child(&toasts)
            .build();
        let view = &page.whisper;
        view.seed_chat_for_test(
            9001,
            run(client.whisper_messages(9001, bili_api::WhisperFetchCursor::Initial, 20)).unwrap(),
        );
        page.select_tab(MsgTab::Whisper);
        page.set_shown(true);
        window.present();
        let wait = |ready: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !ready() && std::time::Instant::now() < deadline {
                tick_layout(10);
            }
            assert!(ready(), "mock whisper response timed out");
        };
        let row = || {
            view.session_store()
                .item(0)
                .and_downcast::<WhisperSessionObject>()
                .unwrap()
        };
        wait(&|| view.session_store().n_items() == 1);
        assert_eq!(row().session().unread_count, 0);
        let initial = view.msg_store().item(0).unwrap();
        page.set_shown(false);
        page.select_tab(MsgTab::Whisper);
        page.set_shown(true);
        wait(&|| view.msg_store().n_items() == 2 && row().session().unread_count == 1);
        assert!(row().selected());
        let appended = view
            .msg_store()
            .item(1)
            .and_downcast::<WhisperMsgObject>()
            .unwrap();
        assert_eq!(appended.msg().msg_seqno, 2);
        assert_eq!(row().session().last_msg.as_ref(), Some(appended.msg()));
        assert_eq!(view.msg_store().item(0).unwrap(), initial);
        assert!(!view.spinners_spinning());
        wait(&|| server.requests().iter().any(|r| r.contains(ack)));
        release_ack.store(true, std::sync::atomic::Ordering::Release);
        wait(&|| row().session().unread_count == 0);

        // A pushed page hides the view while the Whisper tab stays active.
        let other = adw::NavigationPage::with_tag(&gtk4::Label::new(Some("空间")), "空间", "space");
        nav.push(&other);
        wait(&|| !view.widget().is_mapped());
        nav.pop();
        wait(&|| view.msg_store().n_items() == 3 && row().session().max_seqno == 3);
        wait(&|| {
            row().session().unread_count == 0
                && server.requests().iter().filter(|r| r.contains(ack)).count() == 2
        });
        page.badge.seed_whisper(2);
        wait(&|| view.msg_store().n_items() == 4 && row().session().max_seqno == 4);
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|r| r.contains("/get_sessions"))
                .count(),
            4
        );
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|r| r.contains("begin_seqno="))
                .count(),
            3
        );
        window.destroy();
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn messages_page_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        gtk4::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        theme::install();
        let client = Client::new(ClientConfig {
            api_base: "http://127.0.0.1:1".into(),
            message_base: "http://127.0.0.1:1".into(),
            vc_api_base: "http://127.0.0.1:1".into(),
            persist_session: false,
            ..Default::default()
        })
        .unwrap();
        let cache = CoverCache::new(client.clone());
        let badge = MsgBadge::new(client.clone(), false);
        let toasts = adw::ToastOverlay::new();
        let noop_link: LinkFn = Rc::new(|_| {});
        let page = MessagesPage::new(
            client,
            cache.clone(),
            toasts.clone(),
            badge,
            noop_link,
            false,
        );
        assert_eq!(page.outer.visible_child_name().as_deref(), Some("login"));
        assert_eq!(page.chips.len(), 5);
        assert!(page.chips.iter().all(|c| !c.is_sensitive()));
        assert!(!page.refresh_btn.is_sensitive());
        assert!(page.refresh_btn.has_css_class(theme::ICON_BTN));
        assert!(page.login_btn.has_css_class("suggested-action"));
        assert!(page.login_btn.has_css_class(theme::MSG_LOGIN_BTN));
        let logins = Rc::new(Cell::new(0));
        let weak = Rc::downgrade(&logins);
        page.connect_login(Rc::new(move || {
            if let Some(n) = weak.upgrade() {
                n.set(n.get() + 1);
            }
        }));
        page.login_btn.emit_clicked();
        assert_eq!(logins.get(), 1);
        let mut unread = MsgUnread::default();
        unread.apply_check(
            MsgCounts {
                reply: 3,
                at: 0,
                like: 120,
                sys_msg: 4,
            },
            None,
        );
        unread.apply_whisper(7);
        page.sync_labels(&unread);
        assert_eq!(page.chip_badges[0].label(), "3");
        assert!(!page.chip_badges[1].is_visible());
        assert_eq!(page.chip_badges[2].label(), "99+");
        assert_eq!(page.chip_badges[3].label(), "4");
        assert_eq!(page.chip_badges[4].label(), "7");
        assert!(
            page.chip_badges
                .iter()
                .all(|b| b.has_css_class(theme::CHIP_BADGE))
        );
        unread.mark_seen(MsgTab::Reply);
        unread.mark_seen(MsgTab::SysMsg);
        unread.mark_seen(MsgTab::Whisper);
        page.sync_labels(&unread);
        assert!(!page.chip_badges[0].is_visible());
        assert!(!page.chip_badges[3].is_visible());
        // Entering Whisper tab does not clear whisper_chat until session ack.
        assert_eq!(page.chip_badges[4].label(), "7");
        unread.consume_whisper(2);
        page.sync_labels(&unread);
        assert_eq!(page.chip_badges[4].label(), "5");

        page.set_logged_in(true);
        let navigation = adw::NavigationView::new();
        navigation.add(page.nav_page());
        toasts.set_child(Some(&navigation));
        let window = gtk4::Window::builder()
            .default_width(1000)
            .default_height(700)
            .child(&toasts)
            .build();
        window.present();
        // Switching away before the first paint must leave the feeds
        // untouched. Hidden tabs must not even start their models.
        page.set_shown(true);
        page.on_tab(MsgTab::At);
        page.on_tab(MsgTab::Like);
        page.set_shown(false);
        tick_layout(80);
        assert!(page.tabs.iter().all(|t| !t.model.borrow().started()));
        assert!(!page.sys_tab.model.borrow().started());
        assert!(!page.whisper.sessions_started_for_test());
        page.on_tab(MsgTab::Reply);
        for kind in MsgKind::ALL {
            seed(&page, kind);
            let list = list_from(&page.tab(kind).list_end);
            assert!(list.has_css_class(theme::MSG_LIST));
            assert_eq!(
                list.model(),
                page.tab(kind).items.upcast_ref::<gio::ListModel>()
            );
            assert!(list.is_single_click_activate());
            assert!(page.tab(kind).status.has_css_class(theme::STATUS_PAGE));
            assert!(page.tab(kind).retry_btn.has_css_class(theme::STATUS_PILL));
            assert_eq!(list.margin_bottom(), 0);
            assert_eq!(
                list.bottom_reserve(),
                crate::widgets::grid_end::END_FOOTER_RESERVE
            );
        }
        seed_sys(&page);
        let sys_list = list_from(&page.sys_tab.list_end);
        assert!(sys_list.has_css_class(theme::MSG_LIST));
        assert_eq!(
            sys_list.model(),
            page.sys_tab.items.upcast_ref::<gio::ListModel>()
        );
        assert!(!sys_list.is_single_click_activate());
        assert!(page.sys_tab.status.has_css_class(theme::STATUS_PAGE));
        assert!(page.sys_tab.retry_btn.has_css_class(theme::STATUS_PILL));
        assert_eq!(sys_list.margin_bottom(), 0);
        assert_eq!(
            sys_list.bottom_reserve(),
            crate::widgets::grid_end::END_FOOTER_RESERVE
        );

        page.set_shown(true);
        drain();
        assert!(page.nav_page.is_mapped());
        let original = page
            .tab(MsgKind::Reply)
            .items
            .item(0)
            .and_downcast::<MsgObject>()
            .unwrap();
        let tail = page.tab(MsgKind::Reply).items.item(2).unwrap();
        page.apply_unread_snapshot(MsgTab::Reply, 2);
        tick_layout(60);
        let marked = page
            .tab(MsgKind::Reply)
            .items
            .item(0)
            .and_downcast::<MsgObject>()
            .unwrap();
        assert_ne!(original, marked);
        assert!(!original.unread());
        assert!(marked.unread());
        assert_eq!(page.tab(MsgKind::Reply).items.item(2).unwrap(), tail);
        let reply_rows = rows(list_from(&page.tab(MsgKind::Reply).list_end).upcast_ref());
        assert_eq!(reply_rows.iter().filter(|r| r.unread_visible()).count(), 2);
        assert!(reply_rows.iter().all(|r| !r.has_css_class("card")));

        // A hidden response and a switch away before paint both defer the cursor.
        assert!(page.sys_tab.pending_ack.get().is_some());
        page.badge.seed_counts(MsgCounts {
            reply: 0,
            at: 1,
            like: 0,
            sys_msg: 2,
        });
        page.on_tab(MsgTab::At);
        page.on_tab(MsgTab::SysMsg);
        page.on_tab(MsgTab::Reply);
        tick_layout(60);
        assert!(page.sys_tab.pending_ack.get().is_some());
        assert_eq!(page.badge.unread().count(MsgTab::SysMsg), 2);
        assert_eq!(page.badge.unread().count(MsgTab::At), 1);
        page.on_tab(MsgTab::SysMsg);
        tick_layout(60);
        assert!(page.sys_tab.pending_ack.get().is_none());
        assert_eq!(page.badge.unread().count(MsgTab::SysMsg), 0);
        page.badge.seed_counts(MsgCounts::default());
        assert_eq!(page.outer.visible_child_name().as_deref(), Some("sys_msg"));
        assert_eq!(page.tab(MsgKind::Reply).unread_limit.get(), 0);
        page.apply_unread_snapshot(MsgTab::SysMsg, 0);
        let sys_orig = page
            .sys_tab
            .items
            .item(0)
            .and_downcast::<SysMsgObject>()
            .unwrap();
        let sys_tail = page.sys_tab.items.item(2).unwrap();
        page.apply_unread_snapshot(MsgTab::SysMsg, 2);
        tick_layout(60);
        let sys_marked = page
            .sys_tab
            .items
            .item(0)
            .and_downcast::<SysMsgObject>()
            .unwrap();
        assert_ne!(sys_orig, sys_marked);
        assert!(!sys_orig.unread());
        assert!(sys_marked.unread());
        assert_eq!(page.sys_tab.items.item(2).unwrap(), sys_tail);
        let bound_sys = sys_rows(sys_list.upcast_ref());
        assert_eq!(bound_sys.len(), 3);
        assert_eq!(bound_sys.iter().filter(|r| r.unread_visible()).count(), 2);
        assert!(bound_sys.iter().all(|r| !r.has_css_class("card")));
        assert_eq!(bound_sys[0].title_text(), "通知标题 1");
        assert_eq!(bound_sys[0].time_text(), "2026-12-22 10:00:00");
        bound_sys[0]
            .body()
            .select_range_for_test(0, "系统通知".len());
        assert_eq!(
            bound_sys[0].body().selected_text().as_deref(),
            Some("系统通知")
        );
        bound_sys[0].unbind();
        assert!(!bound_sys[0].body().has_selection());
        bound_sys[0].bind(&sys_marked, None);

        // Spinner gating for SysMsg tab too.
        page.sys_tab.model.borrow_mut().restart();
        let sys_ticket = page.sys_tab.model.borrow_mut().begin_load().unwrap();
        show_sys_loading(&page.sys_tab);
        page.sync_spinners();
        assert!(page.sys_tab.spinner.is_spinning());
        page.on_tab(MsgTab::Like);
        assert!(!page.sys_tab.spinner.is_spinning());
        assert_eq!(page.sys_tab.unread_limit.get(), 0);
        page.on_tab(MsgTab::SysMsg);
        assert!(page.sys_tab.spinner.is_spinning());
        page.on_sys_failed(sys_ticket, "fixture-sys-error");
        assert!(!page.sys_tab.spinner.is_spinning());

        page.on_tab(MsgTab::Like);
        tick_layout(60);
        assert!(
            !page
                .tab(MsgKind::Reply)
                .items
                .item(0)
                .and_downcast::<MsgObject>()
                .unwrap()
                .unread()
        );
        let like_rows = rows(list_from(&page.tab(MsgKind::Like).list_end).upcast_ref());
        let row = like_rows.first().expect("bound like row");
        let senders = Rc::new(RefCell::new(Vec::new()));
        let weak = Rc::downgrade(&senders);
        page.connect_open_space(Rc::new(move |mid, name| {
            if let Some(users) = weak.upgrade() {
                users.borrow_mut().push((mid, name));
            }
        }));
        row.activate_sender(0);
        row.activate_sender(1);
        assert_eq!(
            senders.borrow().as_slice(),
            &[
                (2001, "fixture-alice".to_owned()),
                (2002, "fixture-bob".to_owned())
            ]
        );
        tick_layout(60);
        let before = (row.likers_anchor().width(), row.likers_anchor().height());
        assert!(before.0 > 0);
        assert!(
            !row.likers_anchor()
                .compute_expand(gtk4::Orientation::Horizontal)
        );
        assert!(
            !row.likers_anchor()
                .compute_expand(gtk4::Orientation::Vertical)
        );
        row.emit_by_name::<()>("likers-activated", &[&1u64, &8u32]);
        tick_layout(60);
        assert!(
            !row.likers_anchor()
                .compute_expand(gtk4::Orientation::Horizontal)
        );
        assert!(
            !row.likers_anchor()
                .compute_expand(gtk4::Orientation::Vertical)
        );
        assert_eq!(
            (row.likers_anchor().width(), row.likers_anchor().height()),
            before
        );
        assert!(page.like_detail.popover().parent().is_some());
        assert!(row.has_css_class(theme::MSG_ROW_POPOVER_OPEN));
        page.like_detail.check_content_states();
        assert_eq!(
            senders.borrow().last(),
            Some(&(3001, "fixture-detail-user".to_owned()))
        );
        page.like_detail.close();
        tick_layout(60);
        assert_eq!(
            (row.likers_anchor().width(), row.likers_anchor().height()),
            before
        );
        assert!(page.like_detail.popover().parent().is_none());
        assert!(!page.like_detail.spinning());
        assert!(!row.has_css_class(theme::MSG_ROW_POPOVER_OPEN));
        page.like_detail.open_on(row, row.likers_anchor(), 1, 8);
        page.like_detail.popover().set_visible(false);
        assert!(page.like_detail.popover().parent().is_none());
        assert!(!row.has_css_class(theme::MSG_ROW_POPOVER_OPEN));
        page.like_detail.open_on(row, row.likers_anchor(), 1, 8);
        row.unbind();
        assert!(page.like_detail.popover().parent().is_none());
        assert!(!row.has_css_class(theme::MSG_ROW_POPOVER_OPEN));
        row.bind(&MsgObject::new(MsgKind::Like, fixture(1, true)), &cache);
        page.like_detail.open_on(row, row.likers_anchor(), 1, 8);
        page.on_tab(MsgTab::At);
        assert!(page.like_detail.popover().parent().is_none());
        page.on_tab(MsgTab::Reply);
        let tab = page.tab(MsgKind::Reply);
        tab.model.borrow_mut().restart();
        let ticket = tab.model.borrow_mut().begin_load().unwrap();
        show_loading(tab);
        page.sync_spinners();
        assert!(tab.spinner.is_spinning());
        page.on_tab(MsgTab::Like);
        assert!(!tab.spinner.is_spinning());
        page.on_tab(MsgTab::Reply);
        assert!(tab.spinner.is_spinning());
        page.set_shown(false);
        assert!(page.tabs.iter().all(|t| !t.spinner.is_spinning()));
        assert!(!page.sys_tab.spinner.is_spinning());
        assert!(page.tabs.iter().all(|t| t.unread_limit.get() == 0));
        assert_eq!(page.sys_tab.unread_limit.get(), 0);
        page.set_shown(true);
        assert!(tab.spinner.is_spinning());
        page.nav_page.set_visible(false);
        assert!(page.tabs.iter().all(|t| !t.spinner.is_spinning()));
        assert!(!page.sys_tab.spinner.is_spinning());
        page.nav_page.set_visible(true);
        page.sync_spinners();
        assert!(tab.spinner.is_spinning());
        page.on_failed(MsgKind::Reply, ticket, "fixture-error");
        assert!(!tab.spinner.is_spinning());
        page.on_tab(MsgTab::Like);
        tick_layout(60);
        let row = rows(list_from(&page.tab(MsgKind::Like).list_end).upcast_ref())
            .into_iter()
            .next()
            .unwrap();
        page.like_detail.open_on(&row, row.likers_anchor(), 1, 8);
        page.refresh();
        assert!(page.like_detail.popover().parent().is_none());
        assert_eq!(page.tab(MsgKind::Like).unread_limit.get(), 0);

        // Switch to the 5th tab (Whisper) and verify adaptive split-view mounting,
        // composer modes, send gating, recalled text, context/session menus, and idle 0 paints.
        page.on_tab(MsgTab::Whisper);
        drain();
        assert_eq!(page.outer.visible_child_name().as_deref(), Some("whisper"));
        assert!(!page.whisper.split_view().is_collapsed());
        assert!(!page.whisper.back_button().is_visible());
        page.whisper.seed_sessions_for_test(WhisperSessionPage {
            sessions: vec![
                WhisperSession {
                    talker_id: 9001,
                    session_type: 1,
                    top_ts: 1_700_000_000_000_000,
                    is_follow: true,
                    is_dnd: false,
                    session_ts: 1_700_000_000_000_000,
                    ack_seqno: 1,
                    max_seqno: 2,
                    unread_count: 1,
                    biz_msg_unread_count: 0,
                    system_msg_type: 5,
                    account_info: Some(WhisperAccountInfo {
                        name: "官方系统通知".into(),
                        pic_url: String::new(),
                    }),
                    last_msg: None,
                    live_status: 0,
                },
                WhisperSession {
                    talker_id: 9002,
                    session_type: 1,
                    top_ts: 0,
                    is_follow: true,
                    is_dnd: false,
                    session_ts: 1_699_999_000_000_000,
                    ack_seqno: 1,
                    max_seqno: 2,
                    unread_count: 0,
                    biz_msg_unread_count: 1,
                    system_msg_type: 0,
                    account_info: None,
                    last_msg: None,
                    live_status: 0,
                },
            ],
            has_more: false,
            next_end_ts: None,
        });
        assert_eq!(page.whisper.session_store().n_items(), 2);
        tick_layout(60);
        let bound_sessions = whisper_session_rows(page.whisper.widget().upcast_ref());
        assert_eq!(bound_sessions.len(), 2);
        assert_eq!(bound_sessions[0].name_text(), "官方系统通知");
        assert_eq!(bound_sessions[0].unread_badge_text().as_deref(), Some("1"));
        assert!(!bound_sessions[0].biz_dot_visible());
        // System pinned session: unpin + remove (no DND).
        assert_eq!(
            bound_sessions[0].action_menu_labels(),
            ["取消置顶", "移除会话"]
        );
        // Normal unpinned session: pin + DND + remove.
        assert_eq!(
            bound_sessions[1].action_menu_labels(),
            ["置顶会话", "消息免打扰", "移除会话"]
        );
        assert!(bound_sessions[1].biz_dot_visible());

        // Read-only system notification session (system_msg_type == 5).
        page.whisper.seed_chat_for_test(
            9001,
            WhisperMsgPage {
                messages: vec![WhisperMsg {
                    msg_key: 1001,
                    msg_seqno: 2,
                    sender_uid: 9001,
                    receiver_id: 1,
                    receiver_type: 1,
                    msg_type: 1,
                    msg_status: 0,
                    timestamp: 1_700_000_000,
                    msg_source: 0,
                    body: WhisperBody::Text {
                        text: "hello whisper".into(),
                        spans: vec![],
                    },
                }],
                has_more: false,
                min_seqno: Some(2),
                max_seqno: Some(2),
            },
        );
        page.on_tab(MsgTab::Reply);
        tick_layout(60);
        assert!(!page.whisper.ack_dispatched_for_test());
        page.on_tab(MsgTab::Whisper);
        tick_layout(80);
        assert!(page.whisper.ack_dispatched_for_test());
        assert_eq!(page.whisper.msg_store().n_items(), 1);
        assert!(page.whisper.composer().is_readonly());
        assert!(page.whisper.composer().readonly_bar_visible());
        assert!(!page.whisper.composer().editor_visible());
        assert!(!page.whisper.composer().send_sensitive());

        // Editable normal session: send gating + recalled self/peer + withdraw menu.
        let now_s = 1_700_000_100i64;
        page.whisper.seed_chat_for_test(
            9002,
            WhisperMsgPage {
                messages: vec![
                    WhisperMsg {
                        msg_key: 2001,
                        msg_seqno: 1,
                        sender_uid: 1,
                        receiver_id: 9002,
                        receiver_type: 1,
                        msg_type: 1,
                        msg_status: 0,
                        timestamp: now_s - 30,
                        msg_source: 0,
                        body: WhisperBody::Text {
                            text: "my recent message".into(),
                            spans: vec![],
                        },
                    },
                    WhisperMsg {
                        msg_key: 2002,
                        msg_seqno: 2,
                        sender_uid: 1,
                        receiver_id: 9002,
                        receiver_type: 1,
                        msg_type: 1,
                        msg_status: 1,
                        timestamp: now_s - 20,
                        msg_source: 0,
                        body: WhisperBody::Recalled,
                    },
                    WhisperMsg {
                        msg_key: 2003,
                        msg_seqno: 3,
                        sender_uid: 9002,
                        receiver_id: 1,
                        receiver_type: 1,
                        msg_type: 1,
                        msg_status: 1,
                        timestamp: now_s - 10,
                        msg_source: 0,
                        body: WhisperBody::Recalled,
                    },
                ],
                has_more: false,
                min_seqno: Some(1),
                max_seqno: Some(3),
            },
        );
        tick_layout(60);
        assert!(!page.whisper.composer().is_readonly());
        assert!(!page.whisper.composer().readonly_bar_visible());
        assert!(page.whisper.composer().editor_visible());
        assert!(!page.whisper.composer().send_sensitive());
        page.whisper.composer().set_text_for_test("你好");
        let sessions = page.whisper.session_store().n_items();
        assert!(sessions > 0);
        page.refresh();
        assert_eq!(page.whisper.session_store().n_items(), sessions);
        assert_eq!(page.whisper.composer().text(), "你好");
        assert!(page.whisper.composer().send_sensitive());
        page.whisper
            .composer()
            .set_text_for_test(&"a".repeat(bili_api::WHISPER_CONTENT_MAX_BYTES));
        assert!(!page.whisper.composer().send_sensitive());
        page.whisper.composer().set_text_for_test("");
        assert!(!page.whisper.composer().send_sensitive());

        let msg_rows: Vec<_> = whisper_msg_rows(page.whisper.widget().upcast_ref())
            .into_iter()
            .filter(|r| r.bound_msg_key().is_some())
            .collect();
        assert_eq!(msg_rows.len(), 3);
        let row_by_key = |k: u64| {
            msg_rows
                .iter()
                .find(|r| r.bound_msg_key() == Some(k))
                .expect("bound row for msg_key")
        };
        // Self recent text: copy-all + withdraw within 120s; expired after 121s.
        assert_eq!(
            row_by_key(2001).context_menu_labels_at(now_s),
            ["复制全文", "撤回"]
        );
        assert_eq!(
            row_by_key(2001).context_menu_labels_at(now_s + 200),
            ["复制全文"]
        );
        // Recalled self vs peer text.
        assert_eq!(row_by_key(2002).centered_text(), "你撤回了一条消息");
        assert_eq!(row_by_key(2003).centered_text(), "对方撤回了一条消息");
        assert!(row_by_key(2002).context_menu_labels_at(now_s).is_empty());
        assert!(!page.whisper.spinners_spinning());

        // Re-selecting a loaded session preserves the bound rows.
        let first = page.whisper.msg_store().item(0).unwrap();
        page.whisper.open_session_for_test(9002);
        assert_eq!(page.whisper.msg_store().item(0).unwrap(), first);

        // Switching between cached sessions restores instantly without flashing
        // the loading status view or spinner.
        page.whisper.open_session_for_test(9001);
        assert_eq!(page.whisper.msg_store().n_items(), 1);
        assert_eq!(
            page.whisper.chat_body_visible_name().as_deref(),
            Some("list")
        );
        assert!(!page.whisper.spinners_spinning());
        page.whisper.open_session_for_test(9002);
        assert_eq!(page.whisper.msg_store().n_items(), 3);
        assert_eq!(
            page.whisper.chat_body_visible_name().as_deref(),
            Some("list")
        );
        assert!(!page.whisper.spinners_spinning());
        drain();

        // Simulate narrow window collapse and back-button toggle.
        page.whisper.split_view().set_collapsed(true);
        drain();
        assert!(page.whisper.split_view().is_collapsed());
        assert!(page.whisper.back_button().is_visible());
        page.whisper.back_button().emit_clicked();
        assert!(!page.whisper.split_view().shows_content());

        // Re-opening the same already-loaded talker (e.g. returning from SpacePage
        // via "发私信") preserves rendered messages, does not flash the loading
        // state/spinner, updates the profile hint, and re-shows the content pane.
        page.whisper
            .open_talker(9002, "测试对方".into(), String::new());
        drain();
        assert_eq!(page.whisper.msg_store().n_items(), 3);
        assert_eq!(
            page.whisper.chat_body_visible_name().as_deref(),
            Some("list")
        );
        assert!(!page.whisper.spinners_spinning());
        assert_eq!(page.whisper.peer_name_text(), "测试对方");
        assert!(
            page.whisper
                .peer_name_label()
                .has_css_class(theme::WHISPER_CHAT_TITLE)
        );
        assert!(
            !page
                .whisper
                .peer_name_label()
                .has_css_class("bilinux-whisper-chat-title-link")
        );
        assert!(page.whisper.split_view().shows_content());

        page.whisper.split_view().set_collapsed(false);
        drain();
        assert!(!page.whisper.back_button().is_visible());

        // In-place message withdraw replacement on a scrollable chat with
        // `has_more: true` must guard `suppress_older_scroll`, never trigger
        // `load_older()`, and keep the viewport anchored (both at bottom and mid-list).
        {
            let scrollable_msgs: Vec<WhisperMsg> = (1u64..=30)
                .map(|i| WhisperMsg {
                    msg_key: 4000 + i,
                    msg_seqno: i,
                    sender_uid: if i % 2 == 0 { 1 } else { 9002 },
                    receiver_id: if i % 2 == 0 { 9002 } else { 1 },
                    receiver_type: 1,
                    msg_type: 1,
                    msg_status: 0,
                    timestamp: now_s - (30 - i as i64) * 2,
                    msg_source: 0,
                    body: WhisperBody::Text {
                        text: format!(
                            "message #{i}\nline two for height\nline three to ensure scroll"
                        ),
                        spans: vec![],
                    },
                })
                .collect();
            page.whisper.seed_chat_for_test(
                9002,
                WhisperMsgPage {
                    messages: scrollable_msgs,
                    has_more: true,
                    min_seqno: Some(1),
                    max_seqno: Some(30),
                },
            );
            tick_layout(150);
            let adj = page.whisper.msg_vadj();
            assert!(
                adj.upper() > adj.page_size() + 100.0,
                "seeded 30-message chat must be scrollable (upper={}, page={})",
                adj.upper(),
                adj.page_size()
            );
            assert!(page.whisper.chat_has_more_older());
            assert!(!page.whisper.chat_loading_older());
            assert!(!page.whisper.older_failed_for_test());
            // Ensure scrolled at bottom before withdrawing the latest message.
            let bottom_before = (adj.upper() - adj.page_size()).max(0.0);
            adj.set_value(bottom_before);
            tick_layout(60);
            assert!(page.whisper.apply_recalled_for_test(4030));
            assert!(page.whisper.suppress_older_scroll_for_test());
            tick_layout(150);
            assert!(!page.whisper.suppress_older_scroll_for_test());
            assert!(!page.whisper.chat_loading_older());
            assert!(!page.whisper.pending_older_load_for_test());
            assert!(!page.whisper.older_failed_for_test());
            assert!(!page.whisper.spinners_spinning());
            let dist_from_bottom = (adj.upper() - adj.page_size() - adj.value()).max(0.0);
            assert!(
                dist_from_bottom <= 48.0,
                "withdraw at bottom must stay anchored at bottom (dist={dist_from_bottom})"
            );
            let last_obj = page
                .whisper
                .msg_store()
                .item(29)
                .and_downcast::<crate::widgets::whisper_msg_row::WhisperMsgObject>()
                .unwrap();
            assert!(matches!(last_obj.msg().body, WhisperBody::Recalled));

            // Withdraw while scrolled mid-list preserves approximate scroll offset.
            let mid = ((adj.upper() - adj.page_size()) * 0.5).max(120.0);
            adj.set_value(mid);
            tick_layout(60);
            let mid_before = adj.value();
            assert!(page.whisper.apply_recalled_for_test(4028));
            assert!(page.whisper.suppress_older_scroll_for_test());
            tick_layout(150);
            assert!(!page.whisper.suppress_older_scroll_for_test());
            assert!(!page.whisper.chat_loading_older());
            assert!(!page.whisper.pending_older_load_for_test());
            assert!(!page.whisper.older_failed_for_test());
            let max_after = (adj.upper() - adj.page_size()).max(0.0);
            let expected_mid = mid_before.clamp(0.0, max_after);
            assert!(
                (adj.value() - expected_mid).abs() <= 48.0,
                "withdraw mid-list must stay anchored (before={mid_before}, expected={expected_mid}, actual={})",
                adj.value()
            );
        }

        // Verify WhisperView + WhisperComposer emits 0 idle paints in a clean window.
        {
            let idle_toasts = adw::ToastOverlay::new();
            let idle_client = Client::new(ClientConfig {
                api_base: "http://127.0.0.1:1".into(),
                message_base: "http://127.0.0.1:1".into(),
                vc_api_base: "http://127.0.0.1:1".into(),
                persist_session: false,
                ..Default::default()
            })
            .unwrap();
            let idle_badge = MsgBadge::new(idle_client.clone(), false);
            let idle_whisper = WhisperView::new(
                idle_client,
                cache.clone(),
                idle_toasts.clone(),
                idle_badge,
                true,
            );
            idle_whisper.seed_sessions_for_test(WhisperSessionPage {
                sessions: vec![WhisperSession {
                    talker_id: 9002,
                    session_type: 1,
                    top_ts: 0,
                    is_follow: true,
                    is_dnd: false,
                    session_ts: 1_700_000_000_000_000,
                    ack_seqno: 1,
                    max_seqno: 1,
                    unread_count: 0,
                    biz_msg_unread_count: 0,
                    system_msg_type: 0,
                    account_info: None,
                    last_msg: None,
                    live_status: 0,
                }],
                has_more: false,
                next_end_ts: None,
            });
            idle_whisper.seed_chat_for_test(
                9002,
                WhisperMsgPage {
                    messages: vec![WhisperMsg {
                        msg_key: 3001,
                        msg_seqno: 1,
                        sender_uid: 1,
                        receiver_id: 9002,
                        receiver_type: 1,
                        msg_type: 1,
                        msg_status: 0,
                        timestamp: now_s,
                        msg_source: 0,
                        body: WhisperBody::Text {
                            text: "idle check".into(),
                            spans: vec![],
                        },
                    }],
                    has_more: false,
                    min_seqno: Some(1),
                    max_seqno: Some(1),
                },
            );
            idle_toasts.set_child(Some(idle_whisper.widget()));
            let idle_win = gtk4::Window::builder()
                .default_width(1000)
                .default_height(700)
                .child(&idle_toasts)
                .build();
            idle_win.present();
            idle_whisper.set_active(true);
            GtkWindowExt::set_focus(&idle_win, None::<&gtk4::Widget>);
            tick_layout(200);
            let parts =
                crate::pages::settings::tests::descendants(idle_whisper.widget().upcast_ref());
            let filter = parts
                .iter()
                .find(|w| w.has_css_class(theme::WHISPER_FILTER_BAR))
                .unwrap();
            let header = parts
                .iter()
                .find(|w| w.has_css_class(theme::WHISPER_CHAT_HEADER))
                .unwrap();
            assert_eq!(filter.height(), header.height());
            let filter_bounds = filter.compute_bounds(idle_whisper.widget()).unwrap();
            let header_bounds = header.compute_bounds(idle_whisper.widget()).unwrap();
            assert!(
                (filter_bounds.y() + filter_bounds.height()
                    - header_bounds.y()
                    - header_bounds.height())
                .abs()
                    < 1.0
            );

            // Whisper composer footer controls are right-aligned both with and
            // without the byte counter visible.
            let composer = idle_whisper.composer();
            let (input_overlay, byte_label, pic_btn, send_btn) = composer.footer_widgets_for_test();
            assert!(!byte_label.is_visible());
            let input_b = input_overlay.compute_bounds(idle_whisper.widget()).unwrap();
            let pic_b_hidden = pic_btn.compute_bounds(idle_whisper.widget()).unwrap();
            let send_b_hidden = send_btn.compute_bounds(idle_whisper.widget()).unwrap();
            let input_right = input_b.x() + input_b.width();
            let input_mid = input_b.x() + input_b.width() / 2.0;
            assert!(pic_b_hidden.x() > input_mid);
            assert!(pic_b_hidden.x() + pic_b_hidden.width() <= send_b_hidden.x() + 1.0);
            assert!(
                (send_b_hidden.x() + send_b_hidden.width() - input_right).abs() <= 1.0,
                "send button right edge must align with composer input"
            );

            let long_text =
                "a".repeat(crate::widgets::whisper_composer::WHISPER_BYTE_WARN_THRESHOLD + 20);
            composer.set_text_for_test(&long_text);
            tick_layout(100);
            assert!(byte_label.is_visible());
            let byte_b = byte_label.compute_bounds(idle_whisper.widget()).unwrap();
            let pic_b_shown = pic_btn.compute_bounds(idle_whisper.widget()).unwrap();
            let send_b_shown = send_btn.compute_bounds(idle_whisper.widget()).unwrap();
            assert!(byte_b.x() + byte_b.width() <= pic_b_shown.x() + 1.0);
            assert!(pic_b_shown.x() + pic_b_shown.width() <= send_b_shown.x() + 1.0);
            assert!((pic_b_shown.x() - pic_b_hidden.x()).abs() <= 1.0);
            assert!((send_b_shown.x() - send_b_hidden.x()).abs() <= 1.0);

            composer.set_text_for_test("");
            GtkWindowExt::set_focus(&idle_win, None::<&gtk4::Widget>);
            tick_layout(100);
            assert!(!byte_label.is_visible());

            let paints = Rc::new(Cell::new(0u32));
            let paint_id = idle_win.frame_clock().map(|clock| {
                let paints = Rc::clone(&paints);
                clock.connect_after_paint(move |_| paints.set(paints.get() + 1))
            });
            tick_layout(400);
            if let (Some(clock), Some(id)) = (idle_win.frame_clock(), paint_id) {
                clock.disconnect(id);
            }
            assert_eq!(
                paints.get(),
                0,
                "idle WhisperView + WhisperComposer must emit 0 paints"
            );
            assert!(!idle_whisper.spinners_spinning());
            idle_whisper.set_active(false);
            assert!(!idle_whisper.spinners_spinning());
            idle_win.close();
            drain();
        }

        // Scrollable notification list and whisper session list keep full viewport
        // bounds after reaching "没有更多了" and scrolling back up.
        {
            page.on_tab(MsgTab::Reply);
            let reply_tab = page.tab(MsgKind::Reply);
            reply_tab.items.remove_all();
            reply_tab.model.borrow_mut().restart();
            let ticket = reply_tab.model.borrow_mut().begin_load().unwrap();
            page.on_loaded(
                MsgKind::Reply,
                ticket,
                MsgPage {
                    items: (1..=30).map(|id| fixture(id, false)).collect(),
                    next: None,
                },
            );
            tick_layout(160);
            let reply_list = list_from(&reply_tab.list_end);
            let reply_scroll = reply_tab
                .list_end
                .widget()
                .child()
                .and_downcast::<gtk4::ScrolledWindow>()
                .unwrap();
            let reply_max = (reply_tab.vadj.upper() - reply_tab.vadj.page_size()).max(0.0);
            assert!(reply_max > 200.0);
            reply_tab.vadj.set_value(reply_max);
            tick_layout(120);
            assert_eq!(reply_list.margin_bottom(), 0);
            assert!(reply_tab.list_end.footer().is_visible());
            let rb_bot = reply_list.compute_bounds(&reply_scroll).unwrap();
            assert!((rb_bot.y() + rb_bot.height() - reply_scroll.height() as f32).abs() <= 1.0);
            reply_tab.vadj.set_value(0.0);
            tick_layout(120);
            assert_eq!(reply_list.margin_bottom(), 0);
            assert!(!reply_tab.list_end.footer().is_visible());
            let rb_top = reply_list.compute_bounds(&reply_scroll).unwrap();
            assert!((rb_top.y() + rb_top.height() - reply_scroll.height() as f32).abs() <= 1.0);

            page.on_tab(MsgTab::Whisper);
            page.whisper.seed_sessions_for_test(WhisperSessionPage {
                sessions: (1..=30)
                    .map(|id| WhisperSession {
                        talker_id: 9500 + id,
                        session_type: 1,
                        top_ts: 0,
                        is_follow: true,
                        is_dnd: false,
                        session_ts: 1_700_000_000_000_000 - id,
                        ack_seqno: 1,
                        max_seqno: 1,
                        unread_count: 0,
                        biz_msg_unread_count: 0,
                        system_msg_type: 0,
                        account_info: None,
                        last_msg: None,
                        live_status: 0,
                    })
                    .collect(),
                has_more: false,
                next_end_ts: None,
            });
            tick_layout(160);
            let w_parts =
                crate::pages::settings::tests::descendants(page.whisper.widget().upcast_ref());
            let sess_list = w_parts
                .iter()
                .find(|w| w.has_css_class(theme::WHISPER_SESSION_LIST))
                .and_then(|w| w.downcast_ref::<VirtualListView>())
                .expect("whisper session list");
            let sess_scroll = sess_list
                .parent()
                .and_downcast::<gtk4::ScrolledWindow>()
                .expect("whisper session scroll");
            let sess_vadj = sess_scroll.vadjustment();
            let sess_max = (sess_vadj.upper() - sess_vadj.page_size()).max(0.0);
            assert!(sess_max > 200.0);
            let sess_overlay = sess_scroll
                .parent()
                .and_downcast::<gtk4::Overlay>()
                .expect("whisper session overlay");
            let sess_footer = {
                let mut found = None;
                let mut c = sess_overlay.first_child();
                while let Some(w) = c {
                    if w.has_css_class(theme::LIST_END) {
                        found = Some(w);
                        break;
                    }
                    c = w.next_sibling();
                }
                found.expect("whisper session end footer")
            };
            sess_vadj.set_value(sess_max);
            tick_layout(120);
            assert_eq!(sess_list.margin_bottom(), 0);
            assert!(sess_footer.is_visible());
            let sb_bot = sess_list.compute_bounds(&sess_scroll).unwrap();
            assert!((sb_bot.y() + sb_bot.height() - sess_scroll.height() as f32).abs() <= 1.0);
            sess_vadj.set_value(0.0);
            tick_layout(120);
            assert_eq!(sess_list.margin_bottom(), 0);
            assert!(!sess_footer.is_visible());
            let sb_top = sess_list.compute_bounds(&sess_scroll).unwrap();
            assert!((sb_top.y() + sb_top.height() - sess_scroll.height() as f32).abs() <= 1.0);
        }

        page.set_logged_in(false);
        assert!(
            page.tabs
                .iter()
                .all(|t| t.items.n_items() == 0 && !t.spinner.is_spinning())
        );
        assert_eq!(page.sys_tab.items.n_items(), 0);
        assert!(!page.sys_tab.spinner.is_spinning());
        assert_eq!(page.whisper.session_store().n_items(), 0);
        assert_eq!(page.whisper.msg_store().n_items(), 0);
        assert!(!page.whisper.spinners_spinning());
        assert!(!page.viewer.is_open());
        assert!(page.like_detail.popover().parent().is_none());
        window.close();
        drain();
        let weak_page = Rc::downgrade(&page);
        let weak_popover = page.like_detail.popover().downgrade();
        drop(page);
        drop(window);
        drop(toasts);
        drop(navigation);
        drain();
        assert!(
            weak_page.upgrade().is_none(),
            "page callbacks must not form an Rc cycle"
        );
        assert!(
            weak_popover.upgrade().is_none(),
            "popover must be detached and released"
        );
    }
}
