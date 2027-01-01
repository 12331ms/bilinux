//! Dynamics destination content (`home.rs` mounts it): the type chips
//! (全部 / 视频投稿 / 追番追剧 / 专栏) in the header title slot, the
//! "recently updated" UP strip ([`DynUpStrip`]) under the header, and five
//! independent lists — one per type plus one for the selected UP
//! (`feed_all_host`). Switching chips or going back from a UP keeps each
//! list's content and scroll position; a list loads on its first show.
//!
//! Every list has its own [`DynamicsModel`] (cursor, generation, dedup,
//! filtered-batch cap) and stack; loading is event-driven by its scroll
//! adjustment's `value-changed` / `changed` plus the post-load idle check
//! (see the home-feed contract). Only the list on screen (`active`) loads,
//! continues filtered batches, or toasts. No tick callbacks: the strip
//! collapses from the active list's `value-changed` only.
//!
//! New-dynamics check (`dyn_alert`): each type list keeps its first page's
//! `update_baseline`; while the destination is on screen in an active
//! window (and the setting is on, not filtering by UP) one one-shot
//! timeout asks `feed/all/update` every 30 s. A positive count shows the
//! 「有 N 条新动态」 banner above the lists and stops checking until the
//! banner (= refresh) reloads the list. This is the only timer here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use bili_api::{Client, DynFeedType, DynLiveUsers, DynUpItem, DynamicsPage};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::BreakpointBinExt;

use crate::appearance::AppearanceState;
use crate::cover_cache::CoverCache;
use crate::dyn_alert::{banner_text, page_check_delay, page_should_arm};
use crate::dyn_interact::{DynActions, DynStateStore};
use crate::feed_model::{
    DYNAMICS_CLAMP_MAX, DynTicket, DynamicsModel, GRID_MARGIN, content_shorter_than_viewport,
    dyn_clamp_max,
};
use crate::link_open::LinkFn;
use crate::pages::home::{DynGrid, DynOrigFn, DynPicFn, build_dyn_grid};
use crate::pages::search::tab::top_row_reveal;
use crate::runtime;
use crate::widgets::chips::group_chip;
use crate::widgets::dyn_card::DynObject;
use crate::widgets::dyn_live_sidebar::DynLiveSidebar;
use crate::widgets::dyn_up_strip::DynUpStrip;
use crate::widgets::grid_end::GridEndOverlay;

/// Viewport width at or below which the left live sidebar auto-hides.
const LIVE_SIDEBAR_BREAKPOINT: &str = "max-width: 900px";

/// How far `content`'s outer clamp margin (`GRID_MARGIN + FEED_CARD_MARGIN = 40 px`)
/// may overlap the left live sidebar's right edge while keeping a `24 px` visual gap
/// to feed cards (`40 - 24 = 16 px`, matching card-to-card spacing). `DynMasonryView`
/// still sits `12 px` clear and `DynUpStrip`'s scrolled viewport sits `16 px` clear of
/// the sidebar card.
const LIVE_SIDEBAR_MARGIN_OVERLAP: i32 = 16;

/// Whether the left live sidebar should be visible: enabled in settings,
/// non-empty, AND wider than the narrow breakpoint.
fn live_sidebar_visible(live_count: usize, narrow: bool, enabled: bool) -> bool {
    enabled && live_count > 0 && !narrow
}

/// Horizontal left inset for `content` inside a page of width `page_width` so
/// the clamped feed (`clamp_max`) centers relative to the full page whenever
/// room allows, and shifts right by the minimum continuous amount needed to
/// stay clear of the visible left live sidebar otherwise.
///
/// With `content` allocated at `[left_pad, page_width]`, whenever
/// `page_width - left_pad >= clamp_max`, `adw::Clamp(clamp_max)` places the
/// feed block at `x = left_pad + (page_width - left_pad - clamp_max) / 2
///   = (page_width - clamp_max + left_pad) / 2`.
/// Requiring `x >= safe_left` yields `left_pad >= 2 * safe_left - (page_width - clamp_max)`,
/// clamped to `0..=safe_left`. Because `page_width - left_pad - clamp_max` is
/// always even across the transition range `[clamp_max + safe_left, clamp_max + 2 * safe_left)`,
/// the clamp left edge stays pinned to `safe_left` with zero rounding jitter.
fn content_left_offset(
    page_width: i32,
    clamp_max: i32,
    sidebar_width: i32,
    sidebar_visible: bool,
) -> i32 {
    if !sidebar_visible || sidebar_width <= 0 || page_width <= 0 {
        return 0;
    }
    let safe_left = (sidebar_width - LIVE_SIDEBAR_MARGIN_OVERLAP).max(0);
    let surplus = page_width.saturating_sub(clamp_max);
    (2 * safe_left - surplus).clamp(0, safe_left)
}

mod split_imp {
    use std::cell::{Cell, OnceCell};

    use gtk4::glib;
    use gtk4::prelude::*;
    use gtk4::subclass::prelude::*;

    use super::{content_left_offset, dyn_clamp_max};

    pub(super) struct DynSplitLayout {
        pub(super) content: OnceCell<gtk4::Widget>,
        pub(super) sidebar: OnceCell<gtk4::Widget>,
        pub(super) columns: Cell<u8>,
    }

    impl Default for DynSplitLayout {
        fn default() -> Self {
            Self {
                content: OnceCell::new(),
                sidebar: OnceCell::new(),
                columns: Cell::new(1),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynSplitLayout {
        type ParentType = gtk4::Widget;
        type Type = super::DynSplitLayout;
        const NAME: &'static str = "BilinuxDynSplitLayout";
    }

    impl ObjectImpl for DynSplitLayout {
        fn dispose(&self) {
            if let Some(sidebar) = self.sidebar.get()
                && sidebar.parent().is_some()
            {
                sidebar.unparent();
            }
            if let Some(content) = self.content.get()
                && content.parent().is_some()
            {
                content.unparent();
            }
        }
    }

    impl WidgetImpl for DynSplitLayout {
        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (c_min, c_nat) =
                self.content
                    .get()
                    .filter(|w| w.should_layout())
                    .map_or((0, 0), |w| {
                        let (min, nat, _, _) = w.measure(orientation, for_size);
                        (min, nat)
                    });
            let (s_min, s_nat) =
                self.sidebar
                    .get()
                    .filter(|w| w.should_layout())
                    .map_or((0, 0), |w| {
                        let (min, nat, _, _) = w.measure(orientation, -1);
                        (min, nat)
                    });
            match orientation {
                // Keep horizontal minimum driven by `content` so the overlay
                // sidebar never resists shrinking toward the narrow breakpoint.
                gtk4::Orientation::Horizontal => (c_min, c_nat.max(s_nat).max(c_min), -1, -1),
                // Cap natural height to `content` so a long live list never
                // inflates an auto-sized window vertically.
                gtk4::Orientation::Vertical => {
                    let min = c_min.max(s_min);
                    (min, c_nat.max(min), -1, -1)
                }
                _ => (0, 0, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let vw = width.max(0);
            let vh = height.max(0);
            if vw == 0 || vh == 0 {
                return;
            }
            let sidebar = self.sidebar.get().filter(|w| w.should_layout());
            let sb_w = if let Some(sidebar) = sidebar {
                let (sb_min_w, sb_nat_w, _, _) = sidebar.measure(gtk4::Orientation::Horizontal, -1);
                let w = sb_nat_w.max(sb_min_w);
                let (sb_min_h, sb_nat_h, _, _) = sidebar.measure(gtk4::Orientation::Vertical, w);
                let h = sb_nat_h.min(vh).max(sb_min_h);
                sidebar.size_allocate(&gtk4::Allocation::new(0, 0, w, h), baseline);
                w
            } else {
                0
            };

            if let Some(content) = self.content.get().filter(|w| w.should_layout()) {
                let clamp_max = dyn_clamp_max(self.columns.get());
                let left_pad = content_left_offset(vw, clamp_max, sb_w, sidebar.is_some());
                let (c_min_w, _, _, _) = content.measure(gtk4::Orientation::Horizontal, -1);
                let c_w = (vw - left_pad).max(c_min_w);
                let c_x = left_pad.min((vw - c_w).max(0));
                let (c_min_h, _, _, _) = content.measure(gtk4::Orientation::Vertical, c_w);
                let c_h = vh.max(c_min_h);
                content.size_allocate(&gtk4::Allocation::new(c_x, 0, c_w, c_h), baseline);
            }
        }
    }
}

glib::wrapper! {
    struct DynSplitLayout(ObjectSubclass<split_imp::DynSplitLayout>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl DynSplitLayout {
    fn new(content: &impl IsA<gtk4::Widget>, sidebar: &impl IsA<gtk4::Widget>) -> Self {
        let this: Self = glib::Object::new();
        let imp = this.imp();
        // Child order matters: `content` first (underneath), `sidebar` second
        // (paints and receives pointer events on top within its own bounds).
        content.set_parent(&this);
        sidebar.set_parent(&this);
        let _ = imp.content.set(content.clone().upcast());
        let _ = imp.sidebar.set(sidebar.clone().upcast());
        this
    }

    fn set_columns(&self, columns: u8) {
        let clamped = columns.clamp(1, 3);
        if self.imp().columns.replace(clamped) != clamped {
            self.queue_allocate();
        }
    }
}

/// Type chips, in order (index = list index).
const KINDS: [(DynFeedType, &str); 4] = [
    (DynFeedType::All, "全部"),
    (DynFeedType::Video, "视频投稿"),
    (DynFeedType::Pgc, "追番追剧"),
    (DynFeedType::Article, "专栏"),
];
/// Index of the selected-UP list.
const UP_LIST: usize = 4;
const LIST_NAMES: [&str; 5] = ["all", "video", "pgc", "article", "up"];

fn kind_index(kind: DynFeedType) -> usize {
    KINDS.iter().position(|(k, _)| *k == kind).unwrap_or(0)
}

/// Which list is on screen: the selected UP's, or the type chip's.
fn current_index(kind: DynFeedType, host: Option<u64>) -> usize {
    if host.is_some() {
        UP_LIST
    } else {
        kind_index(kind)
    }
}

/// What a list requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DynSource {
    Type(DynFeedType),
    Host(u64),
}

/// UP strip fetch state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StripState {
    Idle,
    Loading,
    Loaded,
    Failed,
}

/// Grid activation, handed to the page owner (`Home`, which runs
/// `feed_model::dyn_action`).
pub(crate) type DynActivateFn = Rc<dyn Fn(&DynObject)>;

/// One cursor-paged dynamics list: grid + status in a stack.
struct DynList {
    source: Cell<DynSource>,
    client: Client,
    toasts: adw::ToastOverlay,
    store: Rc<DynStateStore>,
    items: gio::ListStore,
    model: RefCell<DynamicsModel>,
    grid: DynGrid,
    clamp: adw::ClampScrollable,
    end_overlay: GridEndOverlay,
    vadj: gtk4::Adjustment,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry: gtk4::Button,
    show_all: Option<gtk4::Button>,
    /// On screen: the only state in which it loads, continues, or toasts.
    active: Cell<bool>,
    /// First page's `update_baseline` (type lists only); cleared by reset.
    baseline: RefCell<Option<String>>,
    /// New dynamics announced by the last check; 0 = none.
    pending: Cell<u32>,
    /// Last new-dynamics check (or first-page load).
    last_check: Cell<Option<Instant>>,
    /// A first page landed with a baseline: the owner re-arms its check.
    on_baseline: RefCell<Option<Rc<dyn Fn()>>>,
}

/// Widgets shared by the five grids.
struct GridParts {
    cache: Rc<CoverCache>,
    on_owner: Option<Rc<dyn Fn(i64, String)>>,
    on_pic: Option<DynPicFn>,
    on_orig: DynOrigFn,
    on_link: LinkFn,
    actions: Rc<DynActions>,
    on_activate: DynActivateFn,
    tab_open: Option<crate::tab_open::TabOpenHooks>,
}

impl DynList {
    fn new(
        source: DynSource,
        client: &Client,
        toasts: &adw::ToastOverlay,
        store: &Rc<DynStateStore>,
        parts: &GridParts,
    ) -> Rc<Self> {
        let items = gio::ListStore::new::<DynObject>();
        let grid = build_dyn_grid(
            &items,
            &parts.cache,
            parts.on_owner.clone(),
            parts.on_pic.clone(),
            Some(Rc::clone(&parts.on_orig)),
            Some(Rc::clone(&parts.on_link)),
            Some(Rc::clone(&parts.actions)),
            parts.tab_open.clone(),
        );
        grid.view.set_margin_start(GRID_MARGIN);
        grid.view.set_margin_end(GRID_MARGIN);
        let clamp = adw::ClampScrollable::builder()
            .child(&grid.view)
            .maximum_size(DYNAMICS_CLAMP_MAX)
            .tightening_threshold(DYNAMICS_CLAMP_MAX)
            .hexpand(true)
            .vexpand(true)
            .unit(adw::LengthUnit::Px)
            .build();
        let scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&scrolled);
        scrolled.set_child(Some(&clamp));
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        let end_overlay = GridEndOverlay::for_widget(&scrolled, &grid.view);
        let vadj = scrolled.vadjustment().clone();

        let status_spinner = gtk4::Spinner::new();
        let retry = gtk4::Button::builder()
            .label("重试")
            .css_classes([crate::theme::STATUS_PILL])
            .build();
        let show_all = matches!(source, DynSource::Host(_)).then(|| {
            gtk4::Button::builder()
                .label("查看全部动态")
                .css_classes([crate::theme::STATUS_PILL])
                .build()
        });
        let status = adw::StatusPage::builder()
            .title("加载中")
            .child(&status_spinner)
            .css_classes([crate::theme::STATUS_PAGE])
            .build();
        status_spinner.set_size_request(32, 32);
        let stack = gtk4::Stack::new();
        stack.add_named(end_overlay.widget(), Some("grid"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let this = Rc::new(Self {
            source: Cell::new(source),
            client: client.clone(),
            toasts: toasts.clone(),
            store: Rc::clone(store),
            items,
            model: RefCell::new(DynamicsModel::new()),
            grid,
            clamp,
            end_overlay,
            vadj,
            stack,
            status,
            status_spinner,
            retry,
            show_all,
            active: Cell::new(false),
            baseline: RefCell::new(None),
            pending: Cell::new(0),
            last_check: Cell::new(None),
            on_baseline: RefCell::new(None),
        });
        this.bind(Rc::clone(&parts.on_activate));
        this
    }

    fn bind(self: &Rc<Self>, on_activate: DynActivateFn) {
        {
            let this = Rc::downgrade(self);
            self.retry.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.load_batch();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.grid.connect_activate(move |_, position| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                if let Some(object) = this.items.item(position).and_downcast::<DynObject>() {
                    on_activate(&object);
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

    /// Show existing content, the empty end-state, or start loading.
    fn ensure(self: &Rc<Self>) {
        if self.items.n_items() > 0 {
            self.status_spinner.stop();
            self.end_overlay
                .set_end(self.model.borrow().end(), self.items.n_items() > 0);
            self.stack.set_visible_child_name("grid");
            // A batch that landed while hidden skipped its auto-fill.
            self.autofill_if_short();
        } else if self.model.borrow().end() {
            self.show_empty();
        } else {
            self.show_loading();
            self.load_batch();
        }
    }

    /// Drop the content (in-flight answers are invalidated by the model's
    /// generation) without requesting.
    fn reset(&self) {
        self.baseline.replace(None);
        self.pending.set(0);
        self.model.borrow_mut().reset();
        self.items.remove_all();
        self.vadj.set_value(0.0);
        self.end_overlay.set_end(false, false);
        self.show_loading();
    }

    /// Request the next page (scroll trigger, retry, auto-fill,
    /// filtered-batch continuation).
    fn load_batch(self: &Rc<Self>) {
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_loading();
        }
        let client = self.client.clone();
        let offset = ticket.offset.clone();
        let source = self.source.get();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                match source {
                    DynSource::Type(kind) => client.feed_all(kind, offset.as_deref()).await,
                    DynSource::Host(mid) => client.feed_all_host(mid, offset.as_deref()).await,
                }
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_loaded(ticket, page),
                Ok(Err(e)) => {
                    let message = match &e {
                        bili_api::Error::RiskVerification { .. } => {
                            "触发 B 站风控，请稍后再试".to_owned()
                        }
                        bili_api::Error::NotLoggedIn => "登录状态已失效，请重新登录".to_owned(),
                        e => e.to_string(),
                    };
                    this.on_failed(ticket, &message);
                }
                Err(e) => this.on_failed(ticket, &format!("dynamics join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: DynTicket, page: DynamicsPage) {
        let first_page = ticket.offset.is_none();
        let baseline = page.update_baseline.clone();
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, page) else {
            return; // reset / UP switch happened mid-flight
        };
        if first_page && matches!(self.source.get(), DynSource::Type(_)) {
            // The first page itself is as fresh as a check: the next one
            // waits a full interval.
            self.last_check.set(Some(Instant::now()));
            let has = baseline.is_some();
            self.baseline.replace(baseline);
            if has {
                let cb = self.on_baseline.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            }
        }
        for entry in fresh {
            self.items.append(&DynObject::new(entry, &self.store));
        }
        self.end_overlay
            .set_end(self.model.borrow().end(), self.items.n_items() > 0);
        if self.items.n_items() == 0 {
            if self.model.borrow().end() {
                self.show_empty();
            } else if self.active.get() {
                // The whole batch was filtered (unsupported kinds / all
                // duplicates): keep pulling; the model caps the streak
                // (MAX_FILTERED_BATCHES) so this cannot storm the endpoint.
                self.load_batch();
            } else {
                self.status_spinner.stop();
            }
            return;
        }
        self.status_spinner.stop();
        self.stack.set_visible_child_name("grid");
        // A grid shorter than the viewport never fires `value-changed`; the
        // next page is pulled once layout has updated the adjustment (the
        // post-load idle check plus the adjustment `changed` handler, see
        // the home-feed spec).
        if self.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn autofill_if_short(self: &Rc<Self>) {
        if !self.active.get() {
            return; // hidden list: no background pulls
        }
        let fill = self.model.borrow().can_autofill()
            && content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size());
        if fill {
            self.load_batch();
        }
    }

    fn on_scroll(self: &Rc<Self>) {
        if !self.active.get() {
            return; // hidden list: its adjustment is stale
        }
        let adj = &self.vadj;
        // Bind the decision first: `load_batch` borrows the model again.
        let should_load =
            self.model
                .borrow_mut()
                .scroll_should_load(adj.upper(), adj.value(), adj.page_size());
        if should_load {
            self.load_batch();
        }
    }

    fn on_failed(&self, ticket: DynTicket, message: &str) {
        if !self.model.borrow_mut().failed(ticket) {
            return;
        }
        if self.items.n_items() == 0 {
            self.show_failed(message);
        } else if self.active.get() {
            crate::toasts::show(&self.toasts, message);
        }
    }

    fn show_loading(&self) {
        self.retry.set_visible(false);
        if let Some(button) = &self.show_all {
            button.set_visible(false);
        }
        self.status.set_icon_name(None);
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        if self.active.get() && self.items.n_items() == 0 && self.model.borrow().is_loading() {
            self.status_spinner.start();
        } else {
            self.status_spinner.stop();
        }
        self.stack.set_visible_child_name("status");
    }

    fn set_active(&self, active: bool) {
        self.active.set(active);
        if !active || self.items.n_items() > 0 || !self.model.borrow().is_loading() {
            self.status_spinner.stop();
        } else {
            self.status_spinner.start();
        }
    }

    fn show_failed(&self, message: &str) {
        self.status_spinner.stop();
        self.status.set_icon_name(Some(crate::icons::CLOUD_OFF));
        self.status.set_title("加载失败");
        self.status.set_description(Some(message));
        self.status.set_child(Some(&self.retry));
        self.retry.set_visible(true);
        if let Some(button) = &self.show_all {
            button.set_visible(false);
        }
        self.stack.set_visible_child_name("status");
    }

    /// Empty end state: no retry button (the end detection and the
    /// filtered-batch cap are both final; refresh starts over).
    fn show_empty(&self) {
        self.status_spinner.stop();
        self.status
            .set_icon_name(Some(if matches!(self.source.get(), DynSource::Host(_)) {
                crate::icons::PERSON
            } else {
                crate::icons::DYNAMICS
            }));
        self.status.set_title("暂无动态");
        self.status
            .set_description(Some(if matches!(self.source.get(), DynSource::Host(_)) {
                "这位 UP 主暂时还没有公开动态"
            } else {
                "关注 UP 主的新动态会出现在这里"
            }));
        if let Some(button) = &self.show_all {
            self.status.set_child(Some(button));
            button.set_visible(true);
        } else {
            self.status.set_child(None::<&gtk4::Widget>);
        }
        self.stack.set_visible_child_name("status");
    }
}

/// Callbacks from the page owner.
pub(crate) struct DynHomeCallbacks {
    pub on_activate: DynActivateFn,
    /// A forward's original block was clicked (`DynAction` of the original).
    pub on_orig: DynOrigFn,
    pub on_owner: Option<Rc<dyn Fn(i64, String)>>,
    pub on_pic: Option<DynPicFn>,
    /// An @ / link in a card body was clicked.
    pub on_link: LinkFn,
    /// Secondary click on a strip avatar or live sidebar menu: open the UP's space.
    pub on_space: Rc<dyn Fn(i64, String)>,
    /// Left click / keyboard activate on a live sidebar row: open live room.
    pub on_live: Rc<dyn Fn(u64)>,
    pub tab_open: Option<crate::tab_open::TabOpenHooks>,
}

pub struct DynHome {
    client: Client,
    cache: Rc<CoverCache>,
    root: adw::BreakpointBin,
    /// Full-page centered layout container hosting `content` underneath and
    /// `live_sidebar` as a top-left overlay with smooth narrow-width avoidance.
    split: DynSplitLayout,
    /// Main dynamics content column (UP strip + new banner + lists stack).
    #[cfg(test)]
    content: gtk4::Box,
    /// Left-side "直播中" followed-UP sidebar card (auto-hidden when disabled,
    /// empty, or <= 900px).
    live_sidebar: DynLiveSidebar,
    live_narrow: Cell<bool>,
    /// 「动态页显示直播中栏」 setting.
    live_sidebar_enabled: Cell<bool>,
    /// Header title slot: `chips` or `up` (the selected UP's name).
    title: gtk4::Stack,
    chips: [gtk4::ToggleButton; 4],
    up_label: gtk4::Label,
    strip: DynUpStrip,
    strip_revealer: gtk4::Revealer,
    lists_stack: gtk4::Stack,
    lists: [Rc<DynList>; 5],
    /// Destination on screen and logged in.
    shown: Cell<bool>,
    kind: Cell<DynFeedType>,
    /// Selected UP (the `up` list shows it).
    host: Cell<Option<u64>>,
    strip_state: Cell<StripState>,
    /// Invalidates in-flight strip fetches (refresh / logout).
    strip_gen: Cell<u32>,
    ups: RefCell<Vec<DynUpItem>>,
    /// 「有 N 条新动态」 between the strip and the lists (not scrolled).
    banner: gtk4::Button,
    banner_label: gtk4::Label,
    win_active: Cell<bool>,
    /// 「动态页提示新动态」 setting.
    alert_enabled: Cell<bool>,
    /// The one pending check timeout, if armed.
    check_source: RefCell<Option<glib::SourceId>>,
    /// Invalidates in-flight checks (a newer check, logout, switch off).
    check_gen: Cell<u64>,
}

impl DynHome {
    pub(crate) fn new(
        client: &Client,
        toasts: &adw::ToastOverlay,
        cache: &Rc<CoverCache>,
        store: &Rc<DynStateStore>,
        callbacks: DynHomeCallbacks,
    ) -> Rc<Self> {
        let tab_open = callbacks.tab_open;
        let parts = GridParts {
            cache: Rc::clone(cache),
            on_owner: callbacks.on_owner,
            on_pic: callbacks.on_pic,
            on_orig: callbacks.on_orig,
            on_link: callbacks.on_link,
            actions: DynActions::new(client.clone(), toasts),
            on_activate: callbacks.on_activate,
            tab_open: tab_open.clone(),
        };
        let sources = [
            DynSource::Type(DynFeedType::All),
            DynSource::Type(DynFeedType::Video),
            DynSource::Type(DynFeedType::Pgc),
            DynSource::Type(DynFeedType::Article),
            DynSource::Host(0),
        ];
        let lists = sources.map(|source| DynList::new(source, client, toasts, store, &parts));
        let lists_stack = gtk4::Stack::builder().vexpand(true).build();
        for (list, name) in lists.iter().zip(LIST_NAMES) {
            lists_stack.add_named(&list.stack, Some(name));
        }
        lists_stack.set_visible_child_name(LIST_NAMES[0]);

        let chips = KINDS.map(|(_, label)| group_chip(label));
        for chip in &chips[1..] {
            chip.set_group(Some(&chips[0]));
        }
        chips[0].set_active(true);
        let chip_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        for chip in &chips {
            chip_row.append(chip);
        }
        let up_label = gtk4::Label::builder()
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["title"])
            .build();
        let chip_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .overlay_scrolling(true)
            .child(&chip_row)
            .build();
        let up_title = adw::Clamp::builder()
            .maximum_size(320)
            .tightening_threshold(320)
            .unit(adw::LengthUnit::Px)
            .halign(gtk4::Align::Start)
            .child(&up_label)
            .build();
        up_label.add_css_class(crate::theme::DYN_UP_TITLE);
        let title = gtk4::Stack::builder().hhomogeneous(false).build();
        title.add_named(&chip_scroll, Some("chips"));
        title.add_named(&up_title, Some("up"));
        title.set_visible_child_name("chips");

        let strip = DynUpStrip::new();
        let strip_revealer = gtk4::Revealer::builder()
            .transition_type(gtk4::RevealerTransitionType::SlideDown)
            .child(&strip)
            .reveal_child(true)
            .visible(false)
            .build();
        let banner_icon = gtk4::Image::from_icon_name(crate::icons::ARROW_UP);
        banner_icon.set_pixel_size(14);
        let banner_label = gtk4::Label::new(None);
        let banner_content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .build();
        banner_content.append(&banner_icon);
        banner_content.append(&banner_label);
        let banner = gtk4::Button::builder()
            .child(&banner_content)
            .halign(gtk4::Align::Center)
            .margin_top(8)
            .margin_bottom(4)
            .css_classes(["flat", crate::theme::DYN_NEW_BANNER])
            .visible(false)
            .build();
        let live_sidebar = DynLiveSidebar::new(tab_open);
        live_sidebar.set_visible(false);
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .build();
        content.append(&strip_revealer);
        content.append(&banner);
        content.append(&lists_stack);
        let split = DynSplitLayout::new(&content, &live_sidebar);
        let root = adw::BreakpointBin::builder()
            .width_request(320)
            .height_request(240)
            .child(&split)
            .build();
        let condition = adw::BreakpointCondition::parse(LIVE_SIDEBAR_BREAKPOINT)
            .expect("static live sidebar breakpoint condition parses");
        root.add_breakpoint(adw::Breakpoint::new(condition));

        let this = Rc::new(Self {
            client: client.clone(),
            cache: Rc::clone(cache),
            root,
            split,
            #[cfg(test)]
            content,
            live_sidebar,
            live_narrow: Cell::new(false),
            live_sidebar_enabled: Cell::new(AppearanceState::get().dyn_live_sidebar()),
            title,
            chips,
            up_label,
            strip,
            strip_revealer,
            lists_stack,
            lists,
            shown: Cell::new(false),
            kind: Cell::new(DynFeedType::All),
            host: Cell::new(None),
            strip_state: Cell::new(StripState::Idle),
            strip_gen: Cell::new(0),
            ups: RefCell::new(Vec::new()),
            banner,
            banner_label,
            win_active: Cell::new(false),
            alert_enabled: Cell::new(AppearanceState::get().dyn_page_hint()),
            check_source: RefCell::new(None),
            check_gen: Cell::new(0),
        });
        this.bind(callbacks.on_space, callbacks.on_live);
        this
    }

    fn bind(self: &Rc<Self>, on_space: Rc<dyn Fn(i64, String)>, on_live: Rc<dyn Fn(u64)>) {
        {
            let this = Rc::downgrade(self);
            self.root.connect_current_breakpoint_notify(move |bin| {
                if let Some(this) = this.upgrade() {
                    this.live_narrow.set(bin.current_breakpoint().is_some());
                    this.sync_live_sidebar_visibility();
                }
            });
        }
        self.live_sidebar
            .connect_room_activated(move |_, room_id| on_live(room_id));
        {
            let on_space_live = Rc::clone(&on_space);
            self.live_sidebar
                .connect_space_activated(move |_, mid, name| on_space_live(mid, name.to_owned()));
        }
        for (chip, (kind, _)) in self.chips.iter().zip(KINDS) {
            let this = Rc::downgrade(self);
            chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.select_kind(kind);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.strip.connect_up_selected(move |_, mid| {
                if let Some(this) = this.upgrade() {
                    this.select_up(mid);
                }
            });
        }
        self.strip
            .connect_space_activated(move |_, mid, name| on_space(mid, name.to_owned()));
        {
            let this = Rc::downgrade(self);
            self.banner.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.refresh();
                }
            });
        }
        if let Some(button) = &self.lists[UP_LIST].show_all {
            let this = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.clear_up_filter();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            AppearanceState::get().connect_dyn_page_hint_while(&self.root, move |_, on| {
                if let Some(this) = this.upgrade() {
                    this.set_alert_enabled(on);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            AppearanceState::get().connect_dyn_live_sidebar_while(&self.root, move |_, on| {
                if let Some(this) = this.upgrade() {
                    this.set_live_sidebar_enabled(on);
                }
            });
        }
        for list in &self.lists[..UP_LIST] {
            let this = Rc::downgrade(self);
            *list.on_baseline.borrow_mut() = Some(Rc::new(move || {
                if let Some(this) = this.upgrade() {
                    this.rearm();
                }
            }));
        }
        for (i, list) in self.lists.iter().enumerate() {
            let this = Rc::downgrade(self);
            list.vadj.connect_value_changed(move |adj| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                if this.current() == i {
                    this.sync_reveal(adj.value());
                }
            });
        }
    }

    /// Page content (live sidebar + strip + lists), for the toolbar.
    pub fn widget(&self) -> &adw::BreakpointBin {
        &self.root
    }

    fn sync_live_sidebar_visibility(&self) {
        let show = live_sidebar_visible(
            self.live_sidebar.len(),
            self.live_narrow.get(),
            self.live_sidebar_enabled.get(),
        );
        if self.live_sidebar.is_visible() != show {
            self.live_sidebar.set_visible(show);
        }
    }

    /// 「动态页显示直播中栏」: immediately hides or shows the left sidebar.
    pub fn set_live_sidebar_enabled(&self, on: bool) {
        if self.live_sidebar_enabled.replace(on) == on {
            return;
        }
        self.sync_live_sidebar_visibility();
    }

    /// Header title widget (type chips / selected UP's name).
    pub fn title(&self) -> &gtk4::Stack {
        &self.title
    }

    fn current(&self) -> usize {
        current_index(self.kind.get(), self.host.get())
    }

    /// The destination is on screen and logged in; hidden lists never load.
    pub fn set_shown(self: &Rc<Self>, shown: bool) {
        self.shown.set(shown);
        self.sync_active();
        self.rearm();
    }

    /// Window focus: no checks while inactive; back after 30 s or more
    /// checks at once.
    pub fn set_window_active(self: &Rc<Self>, active: bool) {
        if self.win_active.replace(active) == active {
            return;
        }
        self.rearm();
    }

    /// 「动态页提示新动态」: off drops announced counts, the timer and any
    /// in-flight check; on re-arms.
    pub fn set_alert_enabled(self: &Rc<Self>, on: bool) {
        if self.alert_enabled.replace(on) == on {
            return;
        }
        if !on {
            self.cancel_checks();
            for list in &self.lists {
                list.pending.set(0);
            }
        }
        self.sync_banner();
        self.rearm();
    }

    /// Remove the timer and invalidate any in-flight check.
    fn cancel_checks(&self) {
        if let Some(id) = self.check_source.take() {
            id.remove();
        }
        self.check_gen.set(self.check_gen.get().wrapping_add(1));
    }

    /// Re-plan the single one-shot check for the visible list: removed when
    /// the conditions fail, otherwise due 30 s after its last check (at
    /// once when already due).
    fn rearm(self: &Rc<Self>) {
        if let Some(id) = self.check_source.take() {
            id.remove();
        }
        let current = self.current();
        let list = &self.lists[current];
        if !page_should_arm(
            self.shown.get(),
            self.win_active.get(),
            self.alert_enabled.get(),
            current == UP_LIST,
            list.baseline.borrow().is_some(),
            list.pending.get(),
        ) {
            return;
        }
        let delay = page_check_delay(list.last_check.get(), Instant::now());
        let this = Rc::downgrade(self);
        let fire = move || {
            if let Some(this) = this.upgrade() {
                // The source is gone once it fired: never `remove` it.
                let _fired = this.check_source.take();
                this.run_check();
            }
        };
        let id = if delay.is_zero() {
            glib::idle_add_local_once(fire)
        } else {
            glib::timeout_add_local_once(delay, fire)
        };
        *self.check_source.borrow_mut() = Some(id);
    }

    fn run_check(self: &Rc<Self>) {
        let current = self.current();
        let list = &self.lists[current];
        let baseline = list.baseline.borrow().clone();
        let (Some(baseline), DynSource::Type(kind)) = (baseline, list.source.get()) else {
            return;
        };
        if !page_should_arm(
            self.shown.get(),
            self.win_active.get(),
            self.alert_enabled.get(),
            current == UP_LIST,
            true,
            list.pending.get(),
        ) {
            return;
        }
        list.last_check.set(Some(Instant::now()));
        let generation = self.check_gen.get().wrapping_add(1);
        self.check_gen.set(generation);
        let client = self.client.clone();
        let sent = baseline.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.feed_update_num(kind, &sent).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.check_gen.get() != generation {
                return; // newer check, logout or switched off
            }
            let list = &this.lists[current];
            if list.baseline.borrow().as_deref() != Some(baseline.as_str()) {
                return; // the list was reset / reloaded meanwhile
            }
            match result {
                Ok(Ok(n)) if n > 0 => {
                    list.pending.set(n);
                    this.sync_banner();
                }
                Ok(Ok(_)) => this.rearm(),
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "dynamics update check failed");
                    this.rearm();
                }
                Err(e) => {
                    tracing::debug!(error = %e, "dynamics update check join failed");
                    this.rearm();
                }
            }
        });
    }

    /// Banner follows the visible list's announced count; only changed
    /// text / visibility reaches the widget.
    fn sync_banner(&self) {
        let current = self.current();
        let n = if self.alert_enabled.get() && current != UP_LIST {
            self.lists[current].pending.get()
        } else {
            0
        };
        if n > 0 {
            let text = banner_text(n);
            if self.banner_label.label() != text {
                self.banner_label.set_label(&text);
            }
        }
        if self.banner.is_visible() != (n > 0) {
            self.banner.set_visible(n > 0);
        }
    }

    /// Mark only the visible list active and show it and its title.
    fn sync_active(&self) {
        let current = self.current();
        for (i, list) in self.lists.iter().enumerate() {
            list.set_active(self.shown.get() && i == current);
        }
        self.lists_stack.set_visible_child_name(LIST_NAMES[current]);
        self.title
            .set_visible_child_name(if current == UP_LIST { "up" } else { "chips" });
        self.sync_banner();
    }

    /// On show: the visible list's content / empty state / first load, and
    /// the strip's first fetch.
    pub fn ensure(self: &Rc<Self>) {
        if !self.shown.get() {
            return;
        }
        self.lists[self.current()].ensure();
        if self.strip_state.get() == StripState::Idle {
            self.load_strip();
        }
    }

    /// Refresh button: the visible list from the top, and the strip.
    pub fn refresh(self: &Rc<Self>) {
        if !self.shown.get() {
            return;
        }
        let list = &self.lists[self.current()];
        list.reset();
        self.sync_banner();
        // No baseline until the first page lands: this only drops the timer.
        self.rearm();
        list.load_batch();
        self.load_strip();
    }

    /// Logout: drop everything without requesting; back to 全部.
    pub fn reset_all(&self) {
        self.cancel_checks();
        for list in &self.lists {
            list.reset();
            list.last_check.set(None);
        }
        self.strip_gen.set(self.strip_gen.get().wrapping_add(1));
        self.strip_state.set(StripState::Idle);
        self.ups.borrow_mut().clear();
        self.host.set(None);
        self.kind.set(DynFeedType::All);
        // Programmatic: the chip's `toggled` sees the kind already set.
        self.chips[0].set_active(true);
        self.strip.set_items(&[], None, &self.cache);
        self.strip_revealer.set_visible(false);
        self.strip_revealer.set_reveal_child(true);
        self.live_sidebar
            .set_items(&DynLiveUsers::default(), &self.cache);
        self.sync_live_sidebar_visibility();
        self.sync_active();
    }

    /// Column setting for every grid (no reload, no scroll reset).
    pub fn set_columns(&self, columns: u8) {
        self.split.set_columns(columns);
        for list in &self.lists {
            list.grid.apply_columns(&list.clamp, columns);
        }
        self.strip.set_columns(columns);
    }

    pub fn set_busy(&self, busy: bool) {
        for list in &self.lists {
            list.grid.set_sensitive(!busy);
        }
        self.strip.set_sensitive(!busy);
        self.live_sidebar.set_sensitive(!busy);
    }

    fn select_kind(self: &Rc<Self>, kind: DynFeedType) {
        if self.kind.replace(kind) == kind {
            return;
        }
        self.switched();
    }

    /// Strip selection: `Some(mid)` filters by that UP (a different UP
    /// restarts the UP list), `None` goes back to the type list as it was.
    fn select_up(self: &Rc<Self>, mid: Option<u64>) {
        if self.host.get() == mid {
            return;
        }
        if let Some(mid) = mid {
            let up_list = &self.lists[UP_LIST];
            up_list.reset();
            up_list.source.set(DynSource::Host(mid));
            let name = self
                .ups
                .borrow_mut()
                .iter_mut()
                .find(|u| u.mid == mid)
                .map(|u| {
                    // Opening the UP's first page clears it server-side too.
                    u.has_update = false;
                    u.uname.clone()
                })
                .unwrap_or_default();
            self.up_label.set_label(&name);
            self.strip.clear_dot(mid);
        }
        self.host.set(mid);
        self.switched();
    }

    fn clear_up_filter(self: &Rc<Self>) {
        self.strip.select(None);
        self.select_up(None);
    }

    /// After a chip / UP switch: show the new list, load it if needed, and
    /// re-check the strip's collapse against its scroll position (an
    /// already-at-top list never fires `value-changed`).
    fn switched(self: &Rc<Self>) {
        self.sync_active();
        if self.shown.get() {
            self.lists[self.current()].ensure();
        }
        self.sync_reveal(self.lists[self.current()].vadj.value());
        self.rearm();
    }

    fn sync_reveal(&self, value: f64) {
        let revealer = &self.strip_revealer;
        if !revealer.is_visible() {
            return;
        }
        let focus_within = self
            .strip
            .state_flags()
            .contains(gtk4::StateFlags::FOCUS_WITHIN);
        if let Some(reveal) = top_row_reveal(revealer.reveals_child(), value, focus_within) {
            revealer.set_reveal_child(reveal);
        }
    }

    /// Fetch the UP strip and live-following sidebar via a single `portal`
    /// request (first show, refresh). A failure leaves both widgets as they
    /// were and is retried by the next refresh; the feed is unaffected.
    fn load_strip(self: &Rc<Self>) {
        let generation = self.strip_gen.get().wrapping_add(1);
        self.strip_gen.set(generation);
        self.strip_state.set(StripState::Loading);
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.dyn_portal().await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.strip_gen.get() != generation {
                return; // refreshed / logged out meanwhile
            }
            match result {
                Ok(Ok(portal)) => {
                    this.strip_state.set(StripState::Loaded);
                    this.strip
                        .set_items(&portal.ups, this.host.get(), &this.cache);
                    // While filtering, the strip's 「全部」 is the only way
                    // back: keep it even when the reload came back empty.
                    this.strip_revealer
                        .set_visible(!portal.ups.is_empty() || this.host.get().is_some());
                    *this.ups.borrow_mut() = portal.ups;
                    this.live_sidebar.set_items(&portal.live_users, &this.cache);
                    this.sync_live_sidebar_visibility();
                    this.sync_reveal(this.lists[this.current()].vadj.value());
                }
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "dynamics portal failed");
                    this.strip_state.set(StripState::Failed);
                }
                Err(e) => {
                    tracing::debug!(error = %e, "dynamics portal join failed");
                    this.strip_state.set(StripState::Failed);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_index_prefers_the_selected_up() {
        assert_eq!(current_index(DynFeedType::All, None), 0);
        assert_eq!(current_index(DynFeedType::Pgc, None), 2);
        assert_eq!(current_index(DynFeedType::Article, None), 3);
        assert_eq!(current_index(DynFeedType::Video, Some(7)), UP_LIST);
    }

    #[test]
    fn chips_cover_every_type_once() {
        for kind in [
            DynFeedType::All,
            DynFeedType::Video,
            DynFeedType::Pgc,
            DynFeedType::Article,
        ] {
            assert_eq!(KINDS[kind_index(kind)].0, kind);
        }
        assert_eq!(LIST_NAMES.len(), KINDS.len() + 1);
    }

    #[test]
    fn live_sidebar_visibility_truth_table() {
        assert!(!live_sidebar_visible(0, false, true));
        assert!(!live_sidebar_visible(0, true, true));
        assert!(!live_sidebar_visible(0, false, false));
        assert!(!live_sidebar_visible(0, true, false));
        assert!(live_sidebar_visible(1, false, true));
        assert!(live_sidebar_visible(8, false, true));
        assert!(!live_sidebar_visible(1, true, true));
        assert!(!live_sidebar_visible(8, true, true));
        assert!(!live_sidebar_visible(1, false, false));
        assert!(!live_sidebar_visible(8, false, false));
        assert!(!live_sidebar_visible(1, true, false));
        assert!(!live_sidebar_visible(8, true, false));
    }

    #[test]
    fn content_left_offset_centers_wide_and_avoids_narrow() {
        let sb_w = 256; // 16px margin_start + 240px card
        let safe_left = sb_w - LIVE_SIDEBAR_MARGIN_OVERLAP; // 240

        // Hidden sidebar or degenerate inputs always yield 0 offset.
        assert_eq!(content_left_offset(1400, dyn_clamp_max(1), sb_w, false), 0);
        assert_eq!(content_left_offset(1000, dyn_clamp_max(1), sb_w, false), 0);
        assert_eq!(content_left_offset(1400, dyn_clamp_max(1), 0, true), 0);
        assert_eq!(content_left_offset(0, dyn_clamp_max(1), sb_w, true), 0);

        // Wide screens center relative to the full page (offset == 0):
        // 1 col >= 1040, 2 col >= 1544 (1080p), 3 col >= 2048 (1440p).
        assert_eq!(content_left_offset(1040, dyn_clamp_max(1), sb_w, true), 0);
        assert_eq!(content_left_offset(1400, dyn_clamp_max(1), sb_w, true), 0);
        assert_eq!(content_left_offset(1544, dyn_clamp_max(2), sb_w, true), 0);
        assert_eq!(content_left_offset(1840, dyn_clamp_max(2), sb_w, true), 0);
        assert_eq!(content_left_offset(2048, dyn_clamp_max(3), sb_w, true), 0);
        assert_eq!(content_left_offset(2480, dyn_clamp_max(3), sb_w, true), 0);

        // Transition range [M + safe_left, M + 2 * safe_left): every single
        // odd and even pixel pins clamp left edge to `safe_left` with 1px
        // continuity and zero overlap.
        for cols in 1..=3u8 {
            let m = dyn_clamp_max(cols);
            let mut prev = content_left_offset(m + safe_left - 1, m, sb_w, true);
            assert_eq!(prev, safe_left);
            for w in (m + safe_left)..=(m + 2 * safe_left + 4) {
                let left_pad = content_left_offset(w, m, sb_w, true);
                assert!(
                    (left_pad - prev).abs() <= 1,
                    "offset must be 1px-continuous at cols={cols} w={w}: prev={prev} cur={left_pad}"
                );
                let content_w = w - left_pad;
                let clamp_left = left_pad + (content_w - m).max(0) / 2;
                if w < m + 2 * safe_left {
                    assert_eq!(
                        clamp_left, safe_left,
                        "transition width must pin clamp left to safe_left (cols={cols} w={w})"
                    );
                } else {
                    assert_eq!(left_pad, 0);
                    assert!(clamp_left >= safe_left);
                }
                prev = left_pad;
            }
        }

        // Tight widths below M + safe_left cap offset at safe_left.
        assert_eq!(
            content_left_offset(780, dyn_clamp_max(1), sb_w, true),
            safe_left
        );
        assert_eq!(
            content_left_offset(1280, dyn_clamp_max(2), sb_w, true),
            safe_left
        );
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn dyn_home_widget_checks() {
        use std::time::{Duration, Instant};

        gtk4::init().expect("display");
        adw::init().expect("adw");
        crate::theme::install();
        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let toasts = adw::ToastOverlay::new();
        let store = DynStateStore::new();
        let opened_live = Rc::new(RefCell::new(Vec::<u64>::new()));
        let opened_space = Rc::new(RefCell::new(Vec::<(i64, String)>::new()));
        let callbacks = DynHomeCallbacks {
            on_activate: Rc::new(|_| {}),
            on_orig: Rc::new(|_| {}),
            on_owner: None,
            on_pic: None,
            on_link: Rc::new(|_| {}),
            on_space: {
                let opened_space = Rc::clone(&opened_space);
                Rc::new(move |mid, name| opened_space.borrow_mut().push((mid, name)))
            },
            on_live: {
                let opened_live = Rc::clone(&opened_live);
                Rc::new(move |room_id| opened_live.borrow_mut().push(room_id))
            },
            tab_open: None,
        };
        let home = DynHome::new(&client, &toasts, &cache, &store, callbacks);
        assert!(
            !home.live_sidebar.is_visible(),
            "empty live sidebar starts hidden"
        );
        home.set_columns(1);
        assert!(home.title().child_by_name("chips").is_some());
        home.set_columns(2);
        assert!(home.lists.iter().all(|list| list.grid.max_columns() == 2));
        assert!(
            home.lists[UP_LIST]
                .show_all
                .as_ref()
                .is_some_and(|button| button.label().as_deref() == Some("查看全部动态"))
        );
        for list in &home.lists {
            list.show_failed("err");
            assert_eq!(
                list.status.icon_name().as_deref(),
                Some(crate::icons::CLOUD_OFF)
            );
            list.model.borrow_mut().begin_load();
            list.set_active(true);
            list.show_loading();
            assert_eq!(list.status.icon_name(), None);
            assert!(list.status_spinner.is_spinning());
            list.set_active(false);
            assert!(!list.status_spinner.is_spinning());
            assert!(list.end_overlay.widget().child().is_some());
        }
        home.alert_enabled.set(true);
        home.lists[0].pending.set(3);
        home.sync_banner();
        assert!(home.banner.is_visible());
        assert_eq!(home.banner_label.label(), "有 3 条新动态");
        home.host.set(Some(7));
        home.sync_banner();
        assert!(
            !home.banner.is_visible(),
            "UP filter hides the new-dynamics pill"
        );
        home.lists[UP_LIST].source.set(DynSource::Host(7));
        home.lists[UP_LIST].show_empty();
        assert_eq!(
            home.lists[UP_LIST].status.icon_name().as_deref(),
            Some(crate::icons::PERSON)
        );
        home.lists[UP_LIST]
            .show_all
            .as_ref()
            .expect("up action")
            .emit_clicked();
        assert_eq!(home.host.get(), None);

        // Live sidebar breakpoint visibility, full-page centering, narrow
        // avoidance, busy sensitivity, 0-paint idle, and callbacks.
        let win = adw::Window::builder()
            .decorated(false)
            .default_width(1400)
            .default_height(700)
            .content(home.widget())
            .build();
        win.present();
        let pump = |ms: u64| {
            let ctx = glib::MainContext::default();
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let rect_in_page = |w: &gtk4::Widget| -> (f32, f32) {
            let pt = w
                .compute_point(home.widget(), &gtk4::graphene::Point::new(0.0, 0.0))
                .expect("point in page");
            (pt.x(), w.width() as f32)
        };
        // Show the grid of list 0 so we can measure real `DynMasonryView` geometry.
        home.set_columns(1);
        home.lists[0].stack.set_visible_child_name("grid");
        pump(120);
        assert!(!home.live_narrow.get(), "1400px window must not be narrow");
        assert!(
            !home.live_sidebar.is_visible(),
            "empty live sidebar stays hidden when wide"
        );
        let (grid_x_no_sidebar, grid_w_no_sidebar) =
            rect_in_page(home.lists[0].grid.view.upcast_ref());
        let page_w = home.widget().width() as f32;
        assert!(
            ((grid_x_no_sidebar + grid_w_no_sidebar / 2.0) - page_w / 2.0).abs() <= 1.0,
            "1-col grid must center on full page without sidebar: x={grid_x_no_sidebar} w={grid_w_no_sidebar} page_w={page_w}"
        );

        let live_users = DynLiveUsers {
            count: 2,
            items: vec![bili_api::DynLiveUser {
                mid: 4242,
                uname: "测试主播".into(),
                face: String::new(),
                room_id: 90001,
                title: "直播中标题".into(),
            }],
        };
        let saved_live_sidebar = AppearanceState::get().dyn_live_sidebar();
        AppearanceState::get().set_dyn_live_sidebar(true);
        home.set_live_sidebar_enabled(true);
        home.live_sidebar.set_items(&live_users, &home.cache);
        home.sync_live_sidebar_visibility();
        pump(100);
        assert!(
            home.live_sidebar.is_visible(),
            "non-empty live sidebar must be visible when wide and enabled"
        );

        // Wide 1400px, 1 column: content fills entire page, feed stays dead-center
        // with zero horizontal shift when sidebar appears, and short sidebar hugs
        // its content height so the blank area underneath stays open to content.
        let (content_x, content_w) = rect_in_page(home.content.upcast_ref());
        let (sb_x, sb_w) = rect_in_page(home.live_sidebar.upcast_ref());
        let (grid_x_with_sidebar, grid_w_with_sidebar) =
            rect_in_page(home.lists[0].grid.view.upcast_ref());
        assert_eq!(content_x, 0.0, "wide 1-col content must start at page x=0");
        assert_eq!(
            content_w, page_w,
            "wide 1-col content must span full page so scrollbar stays at right edge"
        );
        assert_eq!(sb_x, 0.0);
        assert!(
            home.live_sidebar.height() < 300,
            "short overlay live sidebar must hug its content height, got {}",
            home.live_sidebar.height()
        );
        assert!(
            (grid_x_with_sidebar - grid_x_no_sidebar).abs() <= 0.5
                && (grid_w_with_sidebar - grid_w_no_sidebar).abs() <= 0.5,
            "showing live sidebar on wide 1400px window must not shift centered feed: before=({grid_x_no_sidebar},{grid_w_no_sidebar}) after=({grid_x_with_sidebar},{grid_w_with_sidebar})"
        );
        assert!(
            grid_x_with_sidebar >= sb_x + sb_w,
            "centered 1-col grid must sit clear of sidebar: grid_x={grid_x_with_sidebar} sb_right={}",
            sb_x + sb_w
        );

        // Idle settle: wait for GTK's one-shot overlay-scrollbar fade, then
        // verify 0 paints over 1.2s with overlay sidebar active.
        pump(350);
        let paints = Rc::new(Cell::new(0u32));
        if let Some(fc) = win.frame_clock() {
            let paints = Rc::clone(&paints);
            fc.connect_after_paint(move |_| paints.set(paints.get() + 1));
        }
        pump(1200);
        assert_eq!(
            paints.get(),
            0,
            "idle DynHome with overlay live sidebar must produce 0 paints over 1.2s"
        );

        // Medium 960px, 1 column (> 900px breakpoint, < 1040px full-center threshold):
        // content shifts right just enough to keep the full-width card clear of sidebar,
        // while keeping its right edge flush with the page edge.
        win.set_default_size(960, 700);
        pump(140);
        assert!(!home.live_narrow.get(), "960px window must not be narrow");
        assert!(home.live_sidebar.is_visible());
        let page_w_med = home.widget().width() as f32;
        let (content_x_med, content_w_med) = rect_in_page(home.content.upcast_ref());
        let (sb_x_med, sb_w_med) = rect_in_page(home.live_sidebar.upcast_ref());
        let (grid_x_med, grid_w_med) = rect_in_page(home.lists[0].grid.view.upcast_ref());
        assert!(
            content_x_med > 0.0,
            "medium 960px window must apply smooth right avoidance offset"
        );
        assert!(
            (content_x_med + content_w_med - page_w_med).abs() <= 1.0,
            "content right edge must stay flush with page right edge"
        );
        assert!(
            grid_x_med >= sb_x_med + sb_w_med + 10.0,
            "medium 960px grid must clear sidebar with visual gap: grid_x={grid_x_med} sb_right={}",
            sb_x_med + sb_w_med
        );
        assert!(
            (grid_w_med - grid_w_no_sidebar).abs() <= 1.0,
            "medium 960px 1-col grid must preserve full card width: got {grid_w_med} expected {grid_w_no_sidebar}"
        );

        // 2 columns at 1400px (< 1544px full-center threshold for 2 cols):
        // avoidance offset activates so left column never overlaps sidebar.
        win.set_default_size(1400, 700);
        home.set_columns(2);
        pump(140);
        let (content_x_2c, content_w_2c) = rect_in_page(home.content.upcast_ref());
        let (sb_x_2c, sb_w_2c) = rect_in_page(home.live_sidebar.upcast_ref());
        let (grid_x_2c, _) = rect_in_page(home.lists[0].grid.view.upcast_ref());
        assert!(content_x_2c > 0.0);
        assert!((content_x_2c + content_w_2c - home.widget().width() as f32).abs() <= 1.0);
        assert!(
            grid_x_2c >= sb_x_2c + sb_w_2c + 10.0,
            "2-col grid at 1400px must stay clear of sidebar: grid_x={grid_x_2c} sb_right={}",
            sb_x_2c + sb_w_2c
        );
        home.set_columns(1);
        pump(100);

        // Settings toggle hides non-empty sidebar immediately and restores it when re-enabled.
        home.set_live_sidebar_enabled(false);
        assert!(
            !home.live_sidebar.is_visible(),
            "disabling setting must hide non-empty live sidebar immediately"
        );
        home.set_live_sidebar_enabled(true);
        assert!(
            home.live_sidebar.is_visible(),
            "re-enabling setting must restore live sidebar when wide and non-empty"
        );
        // Live broadcast from AppearanceState also updates visibility immediately.
        AppearanceState::get().set_dyn_live_sidebar(false);
        assert!(
            !home.live_sidebar.is_visible(),
            "AppearanceState off must hide live sidebar immediately"
        );
        AppearanceState::get().set_dyn_live_sidebar(true);
        assert!(
            home.live_sidebar.is_visible(),
            "AppearanceState on must restore live sidebar when wide and non-empty"
        );

        home.set_busy(true);
        assert!(!home.live_sidebar.is_sensitive());
        home.set_busy(false);
        assert!(home.live_sidebar.is_sensitive());

        home.live_sidebar.test_rows()[0].emit_clicked();
        assert_eq!(*opened_live.borrow(), vec![90001]);
        home.live_sidebar.test_open_menu_for_index(0);
        home.live_sidebar
            .activate_action("dyn-live.open-space", None)
            .expect("open-space");
        assert_eq!(*opened_space.borrow(), vec![(4242, "测试主播".to_owned())]);

        // Shrink to <= 900px: sidebar auto-hides, content returns to full-page x=0,
        // and toggling setting keeps sidebar hidden.
        win.set_default_size(840, 700);
        pump(140);
        assert!(home.live_narrow.get(), "840px window must match <= 900px");
        assert!(
            !home.live_sidebar.is_visible(),
            "narrow breakpoint must hide live sidebar"
        );
        let (content_x_narrow, content_w_narrow) = rect_in_page(home.content.upcast_ref());
        assert_eq!(content_x_narrow, 0.0);
        assert_eq!(content_w_narrow, home.widget().width() as f32);
        home.set_live_sidebar_enabled(false);
        home.set_live_sidebar_enabled(true);
        assert!(
            !home.live_sidebar.is_visible(),
            "enabling setting while narrow must keep live sidebar hidden"
        );

        // Widen back > 900px: sidebar reappears when enabled, stays hidden when disabled.
        win.set_default_size(1400, 700);
        pump(140);
        assert!(
            !home.live_narrow.get(),
            "1400px window must unapply <= 900px"
        );
        assert!(
            home.live_sidebar.is_visible(),
            "widening back must restore live sidebar"
        );

        // Logout clears and hides live sidebar; widening or toggling setting does not re-show it.
        home.reset_all();
        assert!(home.live_sidebar.is_empty());
        assert!(!home.live_sidebar.is_visible());
        home.set_live_sidebar_enabled(false);
        home.set_live_sidebar_enabled(true);
        assert!(
            !home.live_sidebar.is_visible(),
            "enabling setting while empty must keep live sidebar hidden"
        );
        assert!(
            home.lists
                .iter()
                .all(|list| !list.status_spinner.is_spinning()),
            "logout reset must leave every spinner stopped"
        );
        win.set_default_size(840, 700);
        pump(80);
        win.set_default_size(1100, 700);
        pump(80);
        assert!(
            !home.live_sidebar.is_visible(),
            "empty live sidebar must stay hidden after widening"
        );
        AppearanceState::get().set_dyn_live_sidebar(saved_live_sidebar);
        win.close();
        pump(40);
    }
}
