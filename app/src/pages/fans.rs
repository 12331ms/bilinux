//! Own fans list: paginated user rows pushed from the mine overview's
//! follower count. Browse-only: a row opens the existing space page; there
//! is no follow-back or remove-fan control.
//!
//! Loading mirrors the followings list (see `pages/follow.rs` and the
//! home-feed spec): scroll-driven pages behind the shared [`ScrollTrigger`]
//! hysteresis, idle autofill for short content, global mid dedup, and a
//! generation counter that discards in-flight responses. No group chips
//! and no write path. No timers drive anything. `hidden` does not cancel
//! loads — covering this page with a space page must not empty it.
//!
//! End detection is total-first: `data.total` from the first response tells
//! the last page, so requests never run past the end. An empty `list` and a
//! three-empty-batch streak are defensive fallbacks.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{Client, FOLLOWINGS_PS, FollowUser};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{ScrollTrigger, content_shorter_than_viewport};
use crate::runtime;
use crate::theme;
use crate::widgets::fans_card::{FansCard, FansObject};
use crate::widgets::grid_end::GridEndOverlay;

const CLAMP_MAX: i32 = 880;

/// Consecutive all-duplicate (or empty) batches after which pagination
/// stops. The total precheck is the primary end detector.
const MAX_EMPTY_BATCHES: u32 = 3;

/// Identifies one in-flight page request so a late answer from a previous
/// generation can be discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FansTicket {
    pub generation: u32,
    pub page: u32,
}

/// Fans batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FansPhase {
    Idle,
    Loading,
    Failed,
}

/// Pagination state machine for one vmid. The page owns the widgets; this
/// struct owns every decision, so the rules are testable without a main
/// loop. Past-the-end requests are never sent (`total` math and `end`).
#[derive(Debug)]
pub struct FansModel {
    phase: FansPhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<i64>,
    /// Total fan count from the first response; `None` until then
    /// (the first request always goes out).
    total: Option<i64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for FansModel {
    fn default() -> Self {
        Self::new()
    }
}

impl FansModel {
    pub fn new() -> Self {
        Self {
            phase: FansPhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            total: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    fn restart(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::new()
        };
    }

    /// Page `p` exists iff its first slot `(p-1)*ps` is below `total`.
    fn past_last_page(&self) -> bool {
        self.total.is_some_and(|t| {
            let t = u64::try_from(t.max(0)).unwrap_or(0);
            u64::from(self.next_page.saturating_sub(1)) * u64::from(FOLLOWINGS_PS) >= t
        })
    }

    /// Begin loading the next page. Returns the ticket to hand back on
    /// completion, or `None` while a request is already in flight or the
    /// list is known to have ended (never request past the end).
    pub fn begin_load(&mut self) -> Option<FansTicket> {
        if self.phase == FansPhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = FansPhase::Loading;
        Some(FansTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    /// Merge a page: global mid dedup; the total math, an empty list, or a
    /// third consecutive all-duplicate batch marks the end. `None` means the
    /// ticket's generation no longer matches.
    pub fn loaded(
        &mut self,
        ticket: FansTicket,
        page: bili_api::FollowingsPage,
    ) -> Option<Vec<FollowUser>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = FansPhase::Idle;
        self.total = Some(page.total);
        self.next_page = self.next_page.saturating_add(1);
        let server_empty = page.users.is_empty();
        let mut fresh = Vec::new();
        for user in page.users {
            if self.seen.insert(user.mid) {
                fresh.push(user);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let total = u64::try_from(page.total.max(0)).unwrap_or(0);
        let last = u64::from(ticket.page) * u64::from(FOLLOWINGS_PS) >= total;
        self.end = last || server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: FansTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = FansPhase::Failed;
        true
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether an unfilled viewport may pull the next page: false while a
    /// request is in flight or after the end was detected.
    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != FansPhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

/// Shell callbacks, connected right after construction.
#[derive(Default)]
struct Handlers {
    open_space: Option<Rc<dyn Fn(i64, String)>>,
}

pub struct FansPage {
    nav_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    client: Client,
    vmid: i64,
    model: RefCell<FansModel>,
    handlers: Rc<RefCell<Handlers>>,
    stack: gtk4::Stack,
    list_end: GridEndOverlay,
    #[cfg(test)]
    list_view: gtk4::ListView,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    items: gio::ListStore,
    vadj: gtk4::Adjustment,
}

impl FansPage {
    /// Build the page and fire the first request. Every widget callback
    /// holds a weak reference: the shell's slot is the only strong owner,
    /// so popping the page finalizes the whole subtree (see the widgets
    /// spec). Loads are not cancelled on `hidden`.
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        vmid: i64,
    ) -> Rc<Self> {
        let this = Self::build_page(client, cache, toasts, vmid);
        this.load_page();
        this
    }

    #[cfg(test)]
    pub(crate) fn new_offline(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        vmid: i64,
    ) -> Rc<Self> {
        Self::build_page(client, cache, toasts, vmid)
    }

    fn build_page(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        vmid: i64,
    ) -> Rc<Self> {
        theme::install();

        let header = crate::widgets::page_chrome::header_bar();
        header.set_title_widget(Some(&gtk4::Label::new(Some("粉丝"))));

        let items = gio::ListStore::new::<FansObject>();
        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let list_view = build_fans_list(&items, &cache, &handlers);
        let list_clamp = adw::ClampScrollable::builder()
            .maximum_size(CLAMP_MAX)
            .tightening_threshold(CLAMP_MAX)
            .child(&list_view)
            .build();
        let scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&scrolled);
        scrolled.set_child(Some(&list_clamp));
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        let vadj = scrolled.vadjustment().clone();
        let list_end = GridEndOverlay::for_widget(&scrolled, &list_view);

        let status_spinner = gtk4::Spinner::new();
        status_spinner.set_size_request(32, 32);
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::STATUS_PILL])
            .build();
        let status = adw::StatusPage::builder()
            .title("加载中")
            .css_classes([theme::STATUS_PAGE])
            .child(&status_spinner)
            .build();

        let stack = gtk4::Stack::new();
        stack.add_named(list_end.widget(), Some("list"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let toolbar = crate::widgets::page_chrome::page_toolbar(&header, &[], stack.upcast_ref());

        let this = Rc::new(Self {
            nav_page: adw::NavigationPage::with_tag(&toolbar, "粉丝", "fans"),
            toasts,
            client,
            vmid,
            model: RefCell::new(FansModel::new()),
            handlers,
            stack,
            list_end,
            #[cfg(test)]
            list_view,
            status,
            status_spinner,
            retry_btn: retry_btn.clone(),
            items,
            vadj,
        });

        this.bind_widgets(retry_btn);
        this
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn teardown(&self) {
        self.status_spinner.stop();
    }

    pub fn connect_open_space(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_space = Some(f);
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    fn bind_widgets(self: &Rc<Self>, retry_btn: gtk4::Button) {
        {
            let this = Rc::downgrade(self);
            self.nav_page.connect_map(move |_| {
                if let Some(this) = this.upgrade()
                    && this.stack.visible_child_name().as_deref() == Some("status")
                    && this
                        .status
                        .child()
                        .is_some_and(|child| child.is::<gtk4::Spinner>())
                {
                    this.status_spinner.start();
                }
            });
        }
        {
            let spinner = self.status_spinner.downgrade();
            self.nav_page.connect_unmap(move |_| {
                if let Some(spinner) = spinner.upgrade() {
                    spinner.stop();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            retry_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.load_page();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.vadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_scroll();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.vadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    pub fn refresh(self: &Rc<Self>) {
        self.model.borrow_mut().restart();
        self.items.remove_all();
        self.list_end.set_end(false, false);
        self.vadj.set_value(0.0);
        self.load_page();
    }

    fn load_page(self: &Rc<Self>) {
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let vmid = self.vmid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.fans(vmid, ticket.page).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_failed(ticket, &fans_error_message(e)),
                Err(e) => this.on_failed(ticket, &format!("fans join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: FansTicket, page: bili_api::FollowingsPage) {
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        for user in fresh {
            self.items.append(&FansObject::new(user));
        }
        self.list_end
            .set_end(self.model.borrow().end(), self.items.n_items() > 0);
        if self.items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name("list");
        } else if self.model.borrow().end() {
            self.show_status_empty();
            return;
        }
        if self.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn on_failed(self: &Rc<Self>, ticket: FansTicket, message: &str) {
        if !self.model.borrow_mut().failed(ticket) {
            return;
        }
        if self.items.n_items() == 0 {
            self.show_status_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn on_scroll(self: &Rc<Self>) {
        let adj = &self.vadj;
        let should_load =
            self.model
                .borrow_mut()
                .scroll_should_load(adj.upper(), adj.value(), adj.page_size());
        if should_load {
            self.load_page();
        }
    }

    fn autofill_if_short(self: &Rc<Self>) {
        let fill = self.model.borrow().can_autofill()
            && content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size());
        if fill {
            self.load_page();
        }
    }

    fn show_status_loading(&self) {
        self.retry_btn.set_visible(false);
        self.status.set_icon_name(None);
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        if self.nav_page.is_mapped() {
            self.status_spinner.start();
        } else {
            self.status_spinner.stop();
        }
        self.stack.set_visible_child_name("status");
    }

    fn show_status_failed(&self, message: &str) {
        self.status_spinner.stop();
        self.status.set_icon_name(Some(crate::icons::CLOUD_OFF));
        self.status.set_title("加载失败");
        self.status.set_description(Some(message));
        self.status.set_child(Some(&self.retry_btn));
        self.retry_btn.set_visible(true);
        self.stack.set_visible_child_name("status");
    }

    fn show_status_empty(&self) {
        self.status_spinner.stop();
        self.status.set_icon_name(Some(crate::icons::GROUP));
        self.status.set_title("还没有粉丝");
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }
}

fn fans_error_message(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        e => e.to_string(),
    }
}

fn build_fans_list(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
) -> gtk4::ListView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        list_item.set_child(Some(&FansCard::new()));
    });
    {
        let cache = Rc::clone(cache);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(card) = list_item.child().and_downcast::<FansCard>() else {
                return;
            };
            let Some(fans_object) = list_item.item().and_downcast::<FansObject>() else {
                return;
            };
            card.bind(&fans_object, &cache);
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(card) = list_item.child().and_downcast::<FansCard>() {
            card.unbind();
        }
    });
    let list_view = gtk4::ListView::builder()
        .model(&selection)
        .factory(&factory)
        .single_click_activate(true)
        .hexpand(true)
        .vexpand(true)
        .css_classes([theme::LIBRARY_LIST])
        .build();
    {
        let handlers = Rc::clone(handlers);
        list_view.connect_activate(move |view, position| {
            let Some(item) = view
                .model()
                .and_then(|m| m.item(position))
                .and_downcast::<FansObject>()
            else {
                return;
            };
            if let Some(open) = handlers.borrow().open_space.clone() {
                let user = item.item();
                open(user.mid, user.uname.clone());
            }
        });
    }
    list_view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(mid: i64) -> FollowUser {
        FollowUser {
            mid,
            uname: String::new(),
            face: String::new(),
            sign: String::new(),
            tags: None,
            special: false,
        }
    }

    fn page(total: i64, mids: &[i64]) -> bili_api::FollowingsPage {
        bili_api::FollowingsPage {
            users: mids.iter().copied().map(user).collect(),
            total,
        }
    }

    #[test]
    fn refresh_discards_old_fans_and_restarts_at_page_one() {
        let mut model = FansModel::new();
        let old = model.begin_load().unwrap();
        model.restart();
        let fresh = model.begin_load().unwrap();
        assert_eq!(fresh.page, 1);
        assert!(model.loaded(old, page(1, &[1])).is_none());
        assert!(model.loaded(fresh, page(1, &[1])).is_some());
        assert!(model.end());
        model.restart();
        assert_eq!(model.begin_load().unwrap().page, 1);
    }

    #[test]
    fn begin_load_pages_and_blocks_in_flight() {
        let mut m = FansModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1, page(41, &[1])).expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn loaded_dedups_mids_across_pages() {
        let mut m = FansModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[1, 2, 1])).expect("fresh");
        assert_eq!(fresh.iter().map(|u| u.mid).collect::<Vec<_>>(), [1, 2]);
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[2, 3])).expect("fresh");
        assert_eq!(fresh.iter().map(|u| u.mid).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn total_ends_the_list_and_blocks_requests_past_it() {
        // total=41, ps=20: pages 1..=3 exist; after page 3 nothing follows.
        let mut m = FansModel::new();
        for p in 1..=2 {
            let t = m.begin_load().expect("page exists");
            assert_eq!(t.page, p);
            m.loaded(t, page(41, &[i64::from(p)])).expect("fresh");
            assert!(!m.end(), "page {p} is not the last");
            assert!(m.can_autofill());
        }
        let t = m.begin_load().expect("page 3 exists");
        assert_eq!(t.page, 3);
        m.loaded(t, page(41, &[3])).expect("fresh");
        assert!(m.end(), "3*20 >= 41: last page reached");
        assert!(!m.can_autofill());
        assert!(
            m.begin_load().is_none(),
            "total says nothing exists past the last page"
        );
    }

    #[test]
    fn zero_total_ends_after_first_page() {
        let mut m = FansModel::new();
        let t = m.begin_load().expect("first page always loads");
        let fresh = m.loaded(t, page(0, &[])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end(), "total 0: nothing to load");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn exact_multiple_total_ends_on_last_page() {
        // total=40, ps=20: page 2 is the last (2*20 >= 40).
        let mut m = FansModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[1])).expect("fresh");
        assert!(!m.end());
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[2])).expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn empty_page_ends_even_if_total_says_more() {
        let mut m = FansModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(100, &[])).expect("fresh");
        assert!(m.end(), "empty list is the end");
        assert!(
            m.begin_load().is_none(),
            "must not probe past an empty page"
        );
    }

    #[test]
    fn three_duplicate_batches_end() {
        let mut m = FansModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
            assert!(m.can_autofill(), "chain continues before three empties {i}");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
        assert!(m.end(), "third duplicate batch ends");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn failed_allows_retry_of_same_page() {
        let mut m = FansModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1, "failed page is retried");
        m.loaded(t, page(20, &[1])).expect("fresh");
    }

    #[test]
    fn loaded_drops_mismatched_generation() {
        let mut m = FansModel::new();
        let t = m.begin_load().expect("idle");
        let stale = FansTicket {
            generation: t.generation.wrapping_add(1),
            page: t.page,
        };
        assert!(m.loaded(stale, page(40, &[1])).is_none(), "stale dropped");
        assert!(!m.failed(stale));
        let fresh = m.loaded(t, page(40, &[1])).expect("matching generation");
        assert_eq!(fresh.len(), 1);
    }

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = FansModel::new();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, page(40, &[1])).expect("fresh");
        assert!(m.can_autofill());
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux fans_page_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn fans_page_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let view = FansPage::new_offline(client, cache, adw::ToastOverlay::new(), 42);

        assert!(
            !view.status_spinner.is_spinning(),
            "unmapped page stops spinner"
        );
        assert!(view.list_view.has_css_class(theme::LIBRARY_LIST));
        assert!(
            view.list_view
                .parent()
                .expect("clamp")
                .is::<adw::ClampScrollable>()
        );
        let ticket = view.model.borrow_mut().begin_load().expect("ticket");
        view.on_loaded(ticket, page(1, &[202]));
        assert_eq!(view.stack.visible_child_name().as_deref(), Some("list"));
        view.teardown();
        assert!(!view.status_spinner.is_spinning());
    }
}
