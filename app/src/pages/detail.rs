//! Video detail page: layout tree around the existing `PlayerPage`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gtk4::glib;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::Args;
use crate::controls::InteractKey;
use crate::cover_cache::CoverCache;
use crate::interact::Interactions;
use crate::layout_build::{self, Built, PanelFactory};
use crate::layout_config::{self, DetailKind, LayoutStore, OrientedDetail, PanelId, TreeSlot};
use crate::pages::player::{OwnerRow, PageOptions, PlayerPage};
use crate::panels::comments::CommentsPanel;
use crate::panels::intro::IntroPanel;
use crate::panels::parts::PartsPanel;
use crate::panels::read_job::ReadJob;
use crate::panels::related::RelatedPanel;
use crate::panels::{DetailCtx, Panel, PlayTarget};
use crate::play_queue::PlayQueue;
use crate::playback_mode::{
    self, EndAction, PlaybackMode, PlaybackSettings, SwitchDecision, SwitchOrigin, SwitchResume,
    VideoAspectMode,
};
use crate::runtime;
use crate::stats::Stats;
use crate::video_layout::{self, FitFamily, VideoLayoutHost, VideoLayoutOpen};
use crate::vod::{self, PreparedVod, ProgressMode, ResumeNote, VodContent};
use crate::watch_progress::{self, Reporter};
use crate::widgets::page_chrome::PlayerChrome;

pub type OnContentChanged = Rc<dyn Fn(&VodContent, u64)>;
pub type OnBeforeSwitch = Rc<dyn Fn(&PlayTarget) -> bool>;
pub type OnExpanded = Rc<dyn Fn(bool)>;

pub struct DetailPage {
    nav_page: adw::NavigationPage,
    chrome: Option<PlayerChrome>,
    on_expanded: RefCell<Option<OnExpanded>>,
    player_page: Rc<PlayerPage>,
    ctx: Rc<DetailCtx>,
    store: Rc<LayoutStore>,
    autosave: bool,
    window: glib::WeakRef<adw::ApplicationWindow>,
    kind: Cell<DetailKind>,
    /// Target orientation recorded while expanded; flushed on return to normal layout.
    pending_kind: Cell<Option<DetailKind>>,
    panels: RefCell<Vec<Rc<dyn Panel>>>,
    layout: RefCell<Rc<VideoLayoutHost>>,
    sidebar_transition: Cell<Option<i32>>,
    torn_down: Cell<bool>,
    /// Resume / report watch progress on in-page switches too (as opened).
    /// Also gates autoplay and persistent playback settings: `false`
    /// (CLI-style opens) always holds the end and never writes `playback.json`.
    progress: bool,
    switch_seq: Cell<u64>,
    switch_worker: RefCell<Option<tokio::task::AbortHandle>>,
    switch_resume: Cell<SwitchResume>,
    mapped: Cell<bool>,
    subtitle_target: RefCell<Option<(bili_api::PgcMediaTarget, u32)>>,
    subtitle_job: ReadJob,
    watching_job: ReadJob,
    watching_target: RefCell<Option<(bili_api::VideoId, u64)>>,
    watching_requested: Cell<bool>,
    watching_text: RefCell<Option<String>>,
    watching_timer: RefCell<Option<glib::SourceId>>,
    /// Autoplay countdown or related fetch in flight (at most one).
    autoplay: RefCell<Option<Pending>>,
    /// Bumped by every cancel / take; late callbacks compare and drop.
    autoplay_seq: Cell<u64>,
    /// Kept alive here: cancels a countdown when the mode stops switching.
    mode_listener: RefCell<Option<playback_mode::Listener>>,
    /// Kept alive here: refreshes prev/next episode tooltips when shortcuts change.
    shortcut_listener: RefCell<Option<crate::shortcuts::Listener>>,
    /// The layout's comments panel (`None`: not in the tree) and its tab
    /// page when it sits in a tabs group; for anchored opens.
    comments: RefCell<Option<Rc<CommentsPanel>>>,
    comments_tab: RefCell<Option<adw::ViewStackPage>>,
    /// Host hook fired after an in-page content switch updates `ctx.content` / `cid`.
    on_content_changed: RefCell<Option<OnContentChanged>>,
    /// Host hook consulted before an in-page cross-work switch; returning `true`
    /// intercepts the switch (e.g. `PlayerWindow` activates an existing tab).
    on_before_switch: RefCell<Option<OnBeforeSwitch>>,
    #[cfg(test)]
    related: RefCell<Option<Rc<RelatedPanel>>>,
}

/// A pending end-of-file switch: the 「即将播放」 countdown toast, or the
/// related request it waits on.
struct Pending {
    toast: Option<adw::Toast>,
    related: Option<tokio::task::AbortHandle>,
}

/// Delay between 「即将播放：…」 and the switch (milliseconds).
const AUTOPLAY_DELAY_MS: u64 = 3_000;

struct RealFactory {
    player_widget: gtk4::Widget,
    ctx: Rc<DetailCtx>,
    panels: Rc<RefCell<Vec<Rc<dyn Panel>>>>,
    comments: RefCell<Option<Rc<CommentsPanel>>>,
    #[cfg(test)]
    related: RefCell<Option<Rc<RelatedPanel>>>,
}

impl PanelFactory for RealFactory {
    fn create(&self, id: PanelId) -> gtk4::Widget {
        match id {
            PanelId::Video => self.player_widget.clone(),
            PanelId::Intro => {
                let panel = IntroPanel::new(Rc::clone(&self.ctx));
                let widget = panel.widget();
                self.panels.borrow_mut().push(panel);
                widget
            }
            PanelId::Parts => {
                let panel = PartsPanel::new(Rc::clone(&self.ctx));
                let widget = panel.widget();
                self.panels.borrow_mut().push(panel);
                widget
            }
            PanelId::Comments => {
                let panel = CommentsPanel::new(self.ctx.clone());
                let widget = panel.widget();
                self.comments
                    .borrow_mut()
                    .get_or_insert_with(|| Rc::clone(&panel));
                self.panels.borrow_mut().push(panel);
                widget
            }
            PanelId::Related => {
                let panel = RelatedPanel::new(Rc::clone(&self.ctx));
                #[cfg(test)]
                self.related
                    .borrow_mut()
                    .get_or_insert_with(|| panel.clone());
                let widget = panel.widget();
                self.panels.borrow_mut().push(panel);
                widget
            }
            // normalize and edits keep live panels out of detail trees; a
            // hidden child lets the split's sibling fill the space.
            PanelId::LiveInfo | PanelId::LiveChat => {
                tracing::warn!(panel = id.id(), "live panel in a detail tree, hiding it");
                let empty = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
                empty.set_visible(false);
                empty.upcast()
            }
        }
    }
}

pub struct DetailOpen {
    pub player: Arc<player::Player>,
    pub prepared: PreparedVod,
    /// 「播放全部」 queue whose item 0 `prepared` is; `None` for a single
    /// video.
    pub queue: Option<PlayQueue>,
    pub args: Args,
    pub stats: Arc<Stats>,
    pub cache: Rc<CoverCache>,
    pub layout: OrientedDetail,
    /// Drag-end write-back target; `layout` is still the snapshot used to
    /// build this page.
    pub store: Rc<LayoutStore>,
    pub autosave: bool,
    pub toasts: adw::ToastOverlay,
    pub open_space: Rc<dyn Fn(i64, String)>,
    /// Keyword search in the search destination (tag click).
    pub open_search: Rc<dyn Fn(String)>,
    /// Comment @ / links that leave this page.
    pub router: Rc<crate::link_open::LinkRouter>,
    pub show_back: bool,
    pub on_back: Option<Box<dyn Fn()>>,
    /// Keep header-bar window controls permanently enabled without binding to
    /// the main window's `ShellChromeState` (`RailSide::Top`).
    pub independent_window_controls: bool,
    /// When `true`, the outer host (`PlayerWindow`) owns the full-width
    /// `HeaderBar` and `PLAYER_SURFACE`, so `DetailPage` wraps the layout root
    /// directly in `adw::NavigationPage` with zero inner header or surface.
    pub external_header: bool,
    /// Optional host expansion callback run synchronously before
    /// `VideoLayoutHost` arms `set_on_next_allocate` (used with `external_header`).
    pub on_expanded: Option<Rc<dyn Fn(bool)>>,
    /// Optional "return to main window" button on the header bar start
    /// (ignored when `external_header == true`).
    pub on_focus_main: Option<Rc<dyn Fn()>>,
    pub window: adw::ApplicationWindow,
    /// Logged-in mid (0: logged out); hides the season subscribe button
    /// on one's own season.
    pub own_mid: i64,
    /// A season subscription changed from the parts panel.
    pub on_subscription_changed: crate::subscribe_button::OnSubscriptionChanged,
    /// Shared window-level PGC follow state.
    pub pgc_follow: Rc<crate::pgc_follow::PgcFollowStore>,
    /// Start paused (when returning from Live to a previously paused VOD tab).
    pub initial_paused: bool,
    /// Optional per-tab saved playback speed (does not overwrite `playback.json`).
    pub initial_speed: Option<crate::playback_mode::Speed>,
    /// Fired after an in-page switch commits new content/cid (syncs active tab metadata).
    pub on_content_changed: Option<OnContentChanged>,
    /// Consulted before an in-page switch; return `true` to intercept and
    /// activate another tab instead of switching in place.
    pub on_before_switch: Option<OnBeforeSwitch>,
    /// Open a playable related item or comment link in a background tab
    /// (`None` in CLI single-window mode).
    pub open_tab_bg: Option<Rc<dyn Fn(crate::player_tabs::TabSpec)>>,
}

impl DetailPage {
    pub fn new(open: DetailOpen) -> Rc<Self> {
        let DetailOpen {
            player,
            mut prepared,
            queue,
            args,
            stats,
            cache,
            layout,
            store,
            autosave,
            toasts,
            open_space,
            open_search,
            router,
            show_back,
            on_back,
            independent_window_controls,
            external_header,
            on_expanded,
            on_focus_main,
            window,
            own_mid,
            on_subscription_changed,
            pgc_follow,
            initial_paused,
            initial_speed,
            on_content_changed,
            on_before_switch,
            open_tab_bg,
        } = open;
        let reporter = Reporter::for_prepared(&prepared);
        let resume = prepared.resume;
        let progress = prepared.progress;
        let qns = prepared.qns.clone();
        let subtitles = std::mem::take(&mut prepared.subtitles);
        let chapters = std::mem::take(&mut prepared.chapters);
        let session = Rc::new(std::cell::RefCell::new(prepared.session));
        let cid = session.borrow().cid();
        let pref = session.borrow().pref();
        let client = session.borrow().client();
        let title = prepared.content.title();
        let kind = kind_for_content(&prepared.content, cid, session.borrow().dimensions());
        let tree = layout.tree(kind).clone();
        let bind = crate::pages::player::VodBind {
            quality_line: prepared.quality_line,
            session: Rc::clone(&session),
            dm_first: prepared.dm_first,
            reporter,
        };
        let player_page = PlayerPage::new(
            Arc::clone(&player),
            &args,
            &stats,
            crate::pages::player::PageSource::Vod(bind),
            PageOptions {
                show_back,
                has_external_header: true,
                title: title.clone(),
                on_back,
                owner_row: Some(OwnerRow {
                    owner: prepared.owner.clone(),
                    cache: Rc::clone(&cache),
                    open: Rc::clone(&open_space),
                }),
                toasts: Some(toasts.clone()),
            },
        );
        let initial_aspect = if progress {
            playback_mode::settings().aspect
        } else {
            VideoAspectMode::Auto
        };
        player_page.add_aspect_menu(initial_aspect, progress);

        {
            // Danmaku entry in the OSD bar; toasts go to this page.
            let toasts = toasts.downgrade();
            let toast: Rc<dyn Fn(&str)> = Rc::new(move |message: &str| {
                if let Some(toasts) = toasts.upgrade() {
                    crate::toasts::show(&toasts, message);
                }
            });
            let sender_aid = match &prepared.content {
                VodContent::Archive(info) => info.aid,
                VodContent::Pgc { .. } if progress => {
                    prepared.content.pgc_target().map_or(0, |t| t.aid())
                }
                VodContent::Pgc { .. } => 0,
            };
            player_page.add_danmaku_sender(
                sender_aid,
                std::mem::replace(
                    &mut prepared.dm_rights,
                    crate::danmaku_send::RightsSource::LoggedOut,
                ),
                toast,
            );
        }
        let interactions = Interactions::new(client.clone(), toasts.clone());
        reset_interactions(&interactions, &prepared.content);
        if let VodContent::Pgc { season, .. } = &prepared.content {
            pgc_follow.seed_status(season.season_id, prepared.pgc_user_followed);
        }
        let ctx = Rc::new(DetailCtx {
            generation: std::cell::Cell::new(0),
            content: RefCell::new(prepared.content),
            media_dimensions: {
                let session = Rc::downgrade(&session);
                Rc::new(move || session.upgrade()?.borrow().dimensions())
            },
            playback_status: {
                let session = Rc::downgrade(&session);
                Rc::new(move || {
                    session
                        .upgrade()
                        .map_or_else(String::new, |s| s.borrow().status_text())
                })
            },
            park_focus: {
                let page = Rc::downgrade(&player_page);
                Rc::new(move || {
                    if let Some(page) = page.upgrade() {
                        page.park_focus();
                    }
                })
            },
            current_cid: std::cell::Cell::new(cid),
            client,
            cache,
            toasts,
            pref,
            open_space,
            open_search,
            position: {
                // Weak: the ctx must not keep mpv alive past teardown.
                let player = Arc::downgrade(&player);
                Rc::new(move || {
                    player
                        .upgrade()?
                        .get::<f64>("time-pos")
                        .ok()
                        .filter(|p| p.is_finite())
                })
            },
            switch: RefCell::new(None),
            seek: RefCell::new(None),
            router,
            interactions,
            queue: RefCell::new(queue),
            jump_queue: RefCell::new(None),
            own_mid,
            on_subscription_changed,
            pgc_follow,
            open_tab_bg,
        });
        let panels = Rc::new(RefCell::new(Vec::new()));
        let factory = RealFactory {
            player_widget: player_page.widget().clone(),
            ctx: Rc::clone(&ctx),
            panels: Rc::clone(&panels),
            comments: RefCell::new(None),
            #[cfg(test)]
            related: RefCell::new(None),
        };
        let Built {
            root,
            video_path,
            mut tab_pages,
            paneds,
        } = layout_build::build(&tree.root, &factory, None);
        let comments = factory.comments.take();
        #[cfg(test)]
        let related = factory.related.take();
        let comments_tab = tab_pages.remove(&PanelId::Comments);

        let (chrome, nav_page) = if external_header {
            let nav_page = adw::NavigationPage::with_tag(&root, &title, "detail");
            (None, nav_page)
        } else {
            let header = if independent_window_controls {
                crate::widgets::page_chrome::player_header_bar()
            } else {
                crate::widgets::page_chrome::header_bar()
            };
            header.set_show_back_button(show_back);
            if let Some(on_focus_main) = on_focus_main {
                let btn = crate::widgets::page_chrome::focus_main_button(on_focus_main);
                header.pack_start(&btn);
            }
            let chrome = crate::widgets::page_chrome::player_toolbar(&header, &root);
            let nav_page = adw::NavigationPage::with_tag(&chrome.toolbar, &title, "detail");
            (Some(chrome), nav_page)
        };
        let family = match kind {
            DetailKind::Landscape => FitFamily::Landscape,
            DetailKind::Portrait => FitFamily::Portrait,
        };
        let fit_available = video_layout::fit_available(family, &tree.root);
        tracing::debug!(kind = ?kind, fit = fit_available, "detail page tree built");
        let layout_host = VideoLayoutHost::new(VideoLayoutOpen {
            player_page: Rc::clone(&player_page),
            layout_root: tree.root,
            paneds,
            video_path,
            family,
            fit_available,
            autosave,
            persist_fit: progress,
            initial_fit_user_off: None,
            save_ratios: {
                let store = Rc::clone(&store);
                Box::new(
                    move |ratios| match store.save_ratios(TreeSlot::Detail(kind), ratios) {
                        Ok(true) => tracing::debug!(kind = ?kind, ?ratios, "detail ratios saved"),
                        Ok(false) => {}
                        Err(e) => tracing::warn!("saving detail ratios failed: {e}"),
                    },
                )
            },
            fallback_dar: {
                let ctx = Rc::downgrade(&ctx);
                Box::new(move || {
                    let ctx = ctx.upgrade()?;
                    api_dar(
                        &ctx.content.borrow(),
                        ctx.current_cid.get(),
                        (ctx.media_dimensions)(),
                    )
                })
            },
            toast: {
                let ctx = Rc::downgrade(&ctx);
                Box::new(move |message| {
                    if let Some(ctx) = ctx.upgrade() {
                        ctx.toast(message);
                    }
                })
            },
            on_expanded: None,
            on_picture_dar: None,
        });
        let page = Rc::new(Self {
            nav_page,
            chrome,
            on_expanded: RefCell::new(on_expanded),
            player_page,
            ctx,
            store,
            autosave,
            window: window.downgrade(),
            kind: Cell::new(kind),
            pending_kind: Cell::new(None),
            panels: RefCell::new(std::mem::take(&mut *panels.borrow_mut())),
            layout: RefCell::new(Rc::clone(&layout_host)),
            sidebar_transition: Cell::new(None),
            torn_down: Cell::new(false),
            progress,
            switch_seq: Cell::new(0),
            switch_worker: RefCell::new(None),
            switch_resume: Cell::new(SwitchResume::default()),
            mapped: Cell::new(false),
            subtitle_target: RefCell::new(None),
            subtitle_job: ReadJob::default(),
            watching_job: ReadJob::default(),
            watching_target: RefCell::new(None),
            watching_requested: Cell::new(false),
            watching_text: RefCell::new(None),
            watching_timer: RefCell::new(None),
            autoplay: RefCell::new(None),
            autoplay_seq: Cell::new(0),
            mode_listener: RefCell::new(None),
            shortcut_listener: RefCell::new(None),
            comments: RefCell::new(comments),
            comments_tab: RefCell::new(comments_tab),
            on_content_changed: RefCell::new(on_content_changed),
            on_before_switch: RefCell::new(on_before_switch),
            #[cfg(test)]
            related: RefCell::new(related),
        });
        page.bind_layout_callbacks(&layout_host);
        {
            // Q / W / E work in any layout (also without the intro panel)
            // and in fullscreen; the controller lives on `DetailCtx`.
            let ctx = Rc::downgrade(&page.ctx);
            page.player_page
                .set_on_interact_key(Some(Rc::new(move |key: InteractKey| {
                    let Some(ctx) = ctx.upgrade() else {
                        return false;
                    };
                    let ix = &ctx.interactions;
                    if ix.aid() == 0 {
                        return true;
                    }
                    if !ix.logged_in() {
                        ix.toast("请先登录");
                        return true;
                    }
                    match key {
                        InteractKey::Like => ix.like(true),
                        InteractKey::Coin => ix.open_coin(),
                        InteractKey::Fav => ix.open_fav(),
                    }
                    true
                })));
        }
        page.arm_fit_from_api();
        page.arm_resume_toast(resume);
        {
            let weak = Rc::downgrade(&page);
            page.player_page
                .set_on_user_pause(Some(Rc::new(move |paused| {
                    if let Some(page) = weak.upgrade() {
                        page.on_user_pause(paused);
                    }
                })));
        }
        page.arm_autoplay();
        page.arm_stream_menus(&qns, subtitles);
        if progress {
            page.player_page
                .set_chapters_cache(Rc::clone(&page.ctx.cache));
            page.player_page.install_chapters(chapters);
            page.arm_episode_nav();
        }
        if let Some(speed) = initial_speed {
            page.player_page.apply_tab_speed(speed);
        }
        if initial_paused {
            page.player_page.ensure_paused();
        }
        {
            let weak = Rc::downgrade(&page);
            crate::panels::on_first_map(&page.nav_page, move || {
                if let Some(page) = weak.upgrade() {
                    page.mapped.set(true);
                    page.refresh_subtitle_metadata();
                }
            });
        }
        {
            let weak = Rc::downgrade(&page);
            page.nav_page.connect_map(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.mapped.set(true);
                    page.refresh_subtitle_metadata();
                    if !page.watching_requested.get() {
                        page.fetch_watching();
                    }
                }
            });
            let weak = Rc::downgrade(&page);
            page.nav_page.connect_unmap(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.mapped.set(false);
                }
            });
        }
        {
            // Park focus on the player root whenever this page becomes the
            // active navigation page (initial push or returning from an overlay
            // page like a UP space page) so playback shortcuts work immediately.
            let weak = Rc::downgrade(&page);
            page.nav_page.connect_shown(move |_| {
                if let Some(page) = weak.upgrade()
                    && !page.torn_down.get()
                {
                    page.player_page.park_focus();
                }
            });
        }
        {
            let weak = Rc::downgrade(&page);
            *page.ctx.switch.borrow_mut() = Some(Rc::new(move |target| {
                if let Some(page) = weak.upgrade() {
                    page.switch(target);
                }
            }));
            let weak = Rc::downgrade(&page);
            *page.ctx.jump_queue.borrow_mut() = Some(Rc::new(move |index| {
                if let Some(page) = weak.upgrade() {
                    page.jump_queue(index);
                }
            }));
            let weak = Rc::downgrade(&page);
            *page.ctx.seek.borrow_mut() = Some(Rc::new(move |pos| {
                if let Some(page) = weak.upgrade()
                    && !page.torn_down.get()
                {
                    page.player_page.seek_to(pos);
                }
            }));
        }
        layout_host.connect_expansion(window);
        let info = page.ctx.content.borrow().clone();
        for panel in page.panels.borrow().iter() {
            panel.on_video_changed(&info);
        }
        let weak = Rc::downgrade(&page);
        page.player_page.set_on_selection_changed(Rc::new(move || {
            if let Some(page) = weak.upgrade() {
                page.refresh_content_state();
            }
        }));
        page.reset_watching_target();
        if page.progress {
            let weak = Rc::downgrade(&page);
            *page.watching_timer.borrow_mut() =
                Some(glib::timeout_add_seconds_local(60, move || {
                    let Some(page) = weak.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    if page.torn_down.get() {
                        return glib::ControlFlow::Break;
                    }
                    page.refresh_watching();
                    glib::ControlFlow::Continue
                }));
        }
        page
    }

    fn clear_watching(&self) {
        self.watching_job.cancel();
        self.watching_target.borrow_mut().take();
        self.watching_requested.set(false);
        self.set_watching_text(None);
    }

    fn reset_watching_target(self: &Rc<Self>) {
        self.clear_watching();
        if self.progress {
            *self.watching_target.borrow_mut() =
                watching_identity(&self.ctx.content.borrow(), self.ctx.current_cid.get());
            self.fetch_watching();
        }
    }

    fn set_watching_text(&self, text: Option<String>) {
        if *self.watching_text.borrow() == text {
            return;
        }
        self.player_page.set_watching_count(text.as_deref());
        for panel in self.panels.borrow().iter() {
            panel.on_watching_changed(text.as_deref());
        }
        *self.watching_text.borrow_mut() = text;
    }

    fn refresh_watching(self: &Rc<Self>) {
        if !self.player_page.is_user_paused() {
            self.fetch_watching();
        }
    }

    fn fetch_watching(self: &Rc<Self>) {
        if self.torn_down.get() || !self.mapped.get() || self.watching_job.is_active() {
            return;
        }
        let Some(target) = self.watching_target.borrow().clone() else {
            return;
        };
        let generation = self.ctx.generation.get();
        let client = self.ctx.client.clone();
        let requested = target.clone();
        let task =
            runtime::spawn(
                async move { client.video_online_total(&requested.0, requested.1).await },
            );
        self.watching_requested.set(true);
        let instance = self.watching_job.start(task.abort_handle());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(page) = weak.upgrade() else {
                return;
            };
            if !page.watching_job.finish(instance)
                || !page.is_current(generation)
                || page.watching_target.borrow().as_ref() != Some(&target)
                || watching_identity(&page.ctx.content.borrow(), page.ctx.current_cid.get())
                    .as_ref()
                    != Some(&target)
            {
                return;
            }
            let total = match result {
                Ok(Ok(total)) => total,
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "online watching count unavailable");
                    return;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "online watching count join failed");
                    return;
                }
            };
            page.set_watching_text(watching_text(total.as_deref()));
        });
    }

    fn refresh_content_state(self: &Rc<Self>) {
        if self.torn_down.get() {
            return;
        }
        let content = self.ctx.content.borrow().clone();
        for panel in self.panels.borrow().iter() {
            // Only intro consumes access/extent changes; do not reload UGC
            // comments/recommendations on a same-identity media refresh.
            panel.on_playback_changed(&content);
        }
        self.player_page.sync_playback_mode();
        if self.progress {
            self.sync_episode_nav();
        }
        if !self.player_page.allows_autoplay() {
            self.cancel_autoplay();
        }
        if !self.player_page.subtitle_media_available() {
            self.subtitle_job.cancel();
        }
    }

    fn refresh_subtitle_metadata(self: &Rc<Self>) {
        let target = self.ctx.content.borrow().pgc_target();
        let generation = self.ctx.generation.get();
        let key = target.clone().map(|t| (t, generation));
        if *self.subtitle_target.borrow() != key {
            self.subtitle_job.cancel();
            *self.subtitle_target.borrow_mut() = None;
        }
        if !self.progress
            || !self.mapped.get()
            || self.torn_down.get()
            || !self.player_page.subtitle_media_available()
        {
            return;
        }
        let Some(target) = target else {
            return;
        };
        if *self.subtitle_target.borrow() == key {
            return;
        }
        *self.subtitle_target.borrow_mut() = key;
        let client = self.ctx.client.clone();
        let requested = target.clone();
        let task = runtime::spawn(async move { client.pgc_player_info(&requested).await });
        let instance = self.subtitle_job.start(task.abort_handle());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(page) = weak.upgrade() else {
                return;
            };
            if !page.subtitle_job.finish(instance)
                || !page.is_current(generation)
                || page.ctx.content.borrow().pgc_target().as_ref() != Some(&target)
            {
                return;
            }
            match result {
                Ok(Ok(info)) if info.target == target => {
                    page.player_page.resolve_pgc_danmaku_rights(
                        target.aid(),
                        target.cid(),
                        Some(crate::danmaku_send::DmRights::from_pgc_player_info(&info)),
                    );
                    page.player_page.install_subtitle_tracks(info.tracks);
                    page.player_page.install_chapters(info.chapters);
                }
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "PGC player info unavailable");
                    page.player_page
                        .resolve_pgc_danmaku_rights(target.aid(), target.cid(), None);
                }
                Err(e) if !e.is_cancelled() => {
                    tracing::debug!(error = %e, "PGC player info join failed");
                    page.player_page
                        .resolve_pgc_danmaku_rights(target.aid(), target.cid(), None);
                }
                _ => {}
            }
        });
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn player_page(&self) -> &Rc<PlayerPage> {
        &self.player_page
    }

    /// Capture local playback state before leaving this VOD/PGC tab.
    pub fn capture_snapshot(&self) -> crate::player_tabs::VodSnapshot {
        let cid = self.ctx.current_cid.get();
        let ep_id = match &*self.ctx.content.borrow() {
            VodContent::Pgc { current, .. } if current.ep_id > 0 => Some(current.ep_id),
            _ => None,
        };
        crate::player_tabs::VodSnapshot {
            time_pos: self.player_page.snapshot_position(),
            at_eof: self.player_page.is_at_eof(),
            cid: (cid > 0).then_some(cid),
            ep_id,
            paused: self.player_page.is_user_paused(),
            queue: self.ctx.queue.borrow().clone(),
            speed: self.player_page.current_speed(),
        }
    }

    /// Defer video buffer reallocations and anchor the horizontal sibling
    /// width while `PlayerWindow`'s vertical tab bar animates; releasing
    /// synchronizes buffer size once and runs one final grid-snapped refit pass.
    pub fn set_sidebar_transition(&self, active: bool, sidebar_width: i32) {
        if self.torn_down.get() {
            self.sidebar_transition.set(None);
            return;
        }
        self.sidebar_transition.set(active.then_some(sidebar_width));
        self.player_page.set_video_resize_deferred(active);
        let layout = Rc::clone(&self.layout.borrow());
        layout.set_sidebar_transition(active, sidebar_width);
    }

    pub fn on_sidebar_width_step(&self, sidebar_width: i32) {
        if self.torn_down.get() {
            return;
        }
        if self.sidebar_transition.get().is_some() {
            self.sidebar_transition.set(Some(sidebar_width));
        }
        let layout = Rc::clone(&self.layout.borrow());
        layout.on_sidebar_width_step(sidebar_width);
    }

    /// In-place VOD/PGC tab switch reusing the active `DetailPage`,
    /// `PlayerPage`, and single libmpv `Player` core. Returns `true` when the
    /// prepared stream passed validation and was loaded.
    pub fn switch_to_prepared(
        self: &Rc<Self>,
        prepared: PreparedVod,
        decision: SwitchDecision,
        queue: Option<PlayQueue>,
        speed: Option<crate::playback_mode::Speed>,
        thread: Option<bili_api::ThreadAnchor>,
    ) -> bool {
        if self.torn_down.get() {
            return false;
        }
        self.switch_seq.set(self.switch_seq.get().wrapping_add(1));
        if let Some(worker) = self.switch_worker.borrow_mut().take() {
            worker.abort();
        }
        let mut resume = self.switch_resume.get();
        resume.clear();
        self.switch_resume.set(resume);
        self.cancel_autoplay();
        let ok = self.apply_prepared_inner(
            prepared,
            decision,
            QueueUpdate::Replace(queue),
            speed,
            false,
        );
        if ok {
            if let Some(anchor) = thread {
                self.open_anchor(anchor);
            }
            self.player_page.park_focus();
        }
        ok
    }

    /// Expand a message's comment thread: bring the comments tab forward
    /// (when the panel is in a tabs group) and open the thread there. A
    /// layout without a comments panel only toasts; the video plays on.
    pub fn open_anchor(&self, anchor: bili_api::ThreadAnchor) {
        let Some(panel) = self.comments.borrow().clone() else {
            self.ctx.toast("布局里没有评论面板");
            return;
        };
        let comments_tab = self.comments_tab.borrow().clone();
        if let Some(page) = comments_tab {
            let child = page.child();
            if let Some(stack) = child
                .ancestor(adw::ViewStack::static_type())
                .and_downcast::<adw::ViewStack>()
            {
                stack.set_visible_child(&child);
            }
        }
        panel.open_anchor(anchor);
    }

    fn bind_layout_callbacks(self: &Rc<Self>, host: &Rc<VideoLayoutHost>) {
        let expanded_chrome = self.chrome.as_ref().map(|c| c.expansion_callback());
        let weak = Rc::downgrade(self);
        host.set_on_expanded(Some(Box::new(move |expanded| {
            if let Some(cb) = &expanded_chrome {
                cb(expanded);
            }
            if let Some(page) = weak.upgrade() {
                if let Some(host_cb) = page.on_expanded.borrow().clone() {
                    host_cb(expanded);
                }
                if !expanded {
                    page.flush_pending_orientation();
                }
            }
        })));
        let weak = Rc::downgrade(self);
        host.set_on_picture_dar(Some(Box::new(move |dar| {
            let Some(page) = weak.upgrade() else {
                return false;
            };
            page.on_natural_dar(dar)
        })));
    }

    fn on_natural_dar(self: &Rc<Self>, dar: f64) -> bool {
        let Some(target) = kind_for_dar(dar) else {
            return false;
        };
        if self.torn_down.get() {
            return false;
        }
        if target == self.kind.get() {
            self.pending_kind.set(None);
            return false;
        }
        if self.layout.borrow().is_expanded() {
            self.pending_kind.set(Some(target));
            return false;
        }
        self.rebuild_layout(target, Some(dar), Some(dar));
        true
    }

    fn maybe_switch_orientation(
        self: &Rc<Self>,
        target: DetailKind,
        known_dar: Option<f64>,
    ) -> bool {
        if self.torn_down.get() {
            return false;
        }
        if target == self.kind.get() {
            self.pending_kind.set(None);
            return false;
        }
        if self.layout.borrow().is_expanded() {
            self.pending_kind.set(Some(target));
            return false;
        }
        self.rebuild_layout(target, known_dar, None);
        true
    }

    fn flush_pending_orientation(self: &Rc<Self>) {
        let Some(target) = self.pending_kind.take() else {
            return;
        };
        if self.torn_down.get() || target == self.kind.get() {
            return;
        }
        let mpv_dar = self.player_page.video_display_aspect();
        let dar = mpv_dar.or_else(|| self.current_api_dar());
        self.rebuild_layout(target, dar, mpv_dar);
    }

    /// Rebuilds the detail layout tree for `target_kind` while reusing the
    /// exact same `PlayerPage` (and active mpv core / render thread / danmaku
    /// clock). Safe to invoke on orientation changes during part/related
    /// switches, mpv natural DAR corrections, or expansion exit.
    fn rebuild_layout(
        self: &Rc<Self>,
        target_kind: DetailKind,
        known_dar: Option<f64>,
        mpv_dar: Option<f64>,
    ) {
        if self.torn_down.get() || self.kind.get() == target_kind {
            return;
        }
        tracing::info!(
            from = ?self.kind.get(),
            to = ?target_kind,
            "rebuilding detail layout tree for new orientation"
        );
        self.pending_kind.set(None);
        // Park focus out of panels that are about to be destroyed.
        let old_panels: Vec<_> = self.panels.borrow_mut().drain(..).collect();
        for panel in &old_panels {
            self.ctx.park_panel_focus(&panel.widget());
        }
        let old_layout = Rc::clone(&self.layout.borrow());
        let old_fit_user_off = old_layout.fit_user_off();
        old_layout.teardown();
        for panel in old_panels {
            panel.teardown();
        }
        *self.comments.borrow_mut() = None;
        *self.comments_tab.borrow_mut() = None;
        #[cfg(test)]
        {
            *self.related.borrow_mut() = None;
        }

        // Guarded synchronous reparent of `player_page.widget()`: keeps
        // `VideoView`'s render thread / mpv playback alive across unparent.
        let guard = self.player_page.begin_reparent();
        let player_widget = self.player_page.widget().clone();
        detach_from_parent(&player_widget);
        if let Some(chrome) = &self.chrome {
            while let Some(child) = chrome.surface.first_child() {
                chrome.surface.remove(&child);
            }
        } else {
            self.nav_page.set_child(None::<&gtk4::Widget>);
        }

        let tree = self.store.current().detail.tree(target_kind).clone();
        let panels = Rc::new(RefCell::new(Vec::new()));
        let factory = RealFactory {
            player_widget,
            ctx: Rc::clone(&self.ctx),
            panels: Rc::clone(&panels),
            comments: RefCell::new(None),
            #[cfg(test)]
            related: RefCell::new(None),
        };
        let Built {
            root,
            video_path,
            mut tab_pages,
            paneds,
        } = layout_build::build(&tree.root, &factory, None);
        let comments = factory.comments.take();
        #[cfg(test)]
        let related = factory.related.take();
        let comments_tab = tab_pages.remove(&PanelId::Comments);

        self.kind.set(target_kind);
        *self.panels.borrow_mut() = std::mem::take(&mut *panels.borrow_mut());
        *self.comments.borrow_mut() = comments;
        *self.comments_tab.borrow_mut() = comments_tab;
        #[cfg(test)]
        {
            *self.related.borrow_mut() = related;
        }

        // Populate panels before appending (and mapping) `root` so `on_first_map`
        // issues a single initial request instead of fetching twice.
        let info = self.ctx.content.borrow().clone();
        for panel in self.panels.borrow().iter() {
            panel.on_video_changed(&info);
            panel.on_watching_changed(self.watching_text.borrow().as_deref());
        }

        if let Some(chrome) = &self.chrome {
            chrome.surface.append(&root);
        } else {
            self.nav_page.set_child(Some(&root));
        }
        drop(guard);
        if !self.player_page.editable_focused() {
            self.player_page.park_focus();
        }

        let family = match target_kind {
            DetailKind::Landscape => FitFamily::Landscape,
            DetailKind::Portrait => FitFamily::Portrait,
        };
        let fit_available = video_layout::fit_available(family, &tree.root);
        let new_layout = VideoLayoutHost::new(VideoLayoutOpen {
            player_page: Rc::clone(&self.player_page),
            layout_root: tree.root,
            paneds,
            video_path,
            family,
            fit_available,
            autosave: self.autosave,
            persist_fit: self.progress,
            // For CLI pages (`persist_fit == false`), preserve the in-page
            // manual toggle across rebuild; in-app pages read `playback.json`.
            initial_fit_user_off: (!self.progress).then_some(old_fit_user_off),
            save_ratios: {
                let store = Rc::clone(&self.store);
                Box::new(move |ratios| {
                    match store.save_ratios(TreeSlot::Detail(target_kind), ratios) {
                        Ok(true) => {
                            tracing::debug!(kind = ?target_kind, ?ratios, "detail ratios saved")
                        }
                        Ok(false) => {}
                        Err(e) => tracing::warn!("saving detail ratios failed: {e}"),
                    }
                })
            },
            fallback_dar: {
                let ctx = Rc::downgrade(&self.ctx);
                Box::new(move || {
                    let ctx = ctx.upgrade()?;
                    api_dar(
                        &ctx.content.borrow(),
                        ctx.current_cid.get(),
                        (ctx.media_dimensions)(),
                    )
                })
            },
            toast: {
                let ctx = Rc::downgrade(&self.ctx);
                Box::new(move |message| {
                    if let Some(ctx) = ctx.upgrade() {
                        ctx.toast(message);
                    }
                })
            },
            on_expanded: None,
            on_picture_dar: None,
        });
        self.bind_layout_callbacks(&new_layout);
        *self.layout.borrow_mut() = Rc::clone(&new_layout);
        if let Some(width) = self.sidebar_transition.get() {
            new_layout.set_sidebar_transition(true, width);
        }
        if let Some(window) = self.window.upgrade() {
            new_layout.connect_expansion(window);
            if !new_layout.is_expanded() {
                self.player_page.set_fit_visible(true);
            }
        } else {
            self.player_page.set_fit_visible(true);
        }
        new_layout.set_picture_dar(mpv_dar);
        new_layout.arm(known_dar.or_else(|| self.current_api_dar()));
    }

    fn current_api_dar(&self) -> Option<f64> {
        api_dar(
            &self.ctx.content.borrow(),
            self.ctx.current_cid.get(),
            (self.ctx.media_dimensions)(),
        )
    }

    #[cfg(test)]
    pub(crate) fn test_kind(&self) -> DetailKind {
        self.kind.get()
    }

    #[cfg(test)]
    pub(crate) fn test_pending_kind(&self) -> Option<DetailKind> {
        self.pending_kind.get()
    }

    #[cfg(test)]
    pub(crate) fn test_apply_prepared(self: &Rc<Self>, prepared: PreparedVod) {
        self.apply_prepared(prepared, SwitchDecision::Keep, None);
    }

    #[cfg(test)]
    pub(crate) fn test_set_fullscreen(self: &Rc<Self>, on: bool) {
        let layout = Rc::clone(&self.layout.borrow());
        layout.test_apply_expanded(on);
    }

    fn on_user_pause(&self, paused: bool) {
        if self.torn_down.get() {
            return;
        }
        if paused {
            self.cancel_autoplay();
        }
        let mut resume = self.switch_resume.get();
        resume.on_user_pause(paused);
        self.switch_resume.set(resume);
    }

    fn switch(self: &Rc<Self>, target: PlayTarget) {
        self.switch_to(target, false, None);
    }

    /// Queue row click: open item `index` (its archive, last-watched part)
    /// keeping the pause state. The current item only moves the position.
    fn jump_queue(self: &Rc<Self>, index: usize) {
        let bvid = {
            let queue = self.ctx.queue.borrow();
            let Some(item) = queue.as_ref().and_then(|q| q.items.get(index)) else {
                return;
            };
            item.bvid.clone()
        };
        self.switch_to(PlayTarget::Video { bvid, cid: None }, false, Some(index));
    }

    /// Moves the queue position (no switch) and refreshes the queue rows.
    fn set_queue_pos(&self, index: usize) {
        {
            let mut queue = self.ctx.queue.borrow_mut();
            let Some(queue) = queue.as_mut() else {
                return;
            };
            if index >= queue.items.len() || queue.pos == index {
                return;
            }
            queue.pos = index;
        }
        for panel in self.panels.borrow().iter() {
            panel.on_queue_pos_changed();
        }
        if self.progress {
            self.sync_episode_nav();
        }
    }

    /// `autoplay`: started by the end-of-file countdown. Both autoplay switches
    /// and manual switches initiated while resting at EOF unpause the new
    /// stream unless the user explicitly paused before or during the switch
    /// request. Mid-video manual switches keep mpv's current pause state unless
    /// the user toggles pause in flight. `queue_index`: the queue item this
    /// switch opens; the position moves only once the switch succeeded (or
    /// right away when the target is already playing).
    fn switch_to(self: &Rc<Self>, target: PlayTarget, autoplay: bool, queue_index: Option<usize>) {
        if self.torn_down.get() {
            return;
        }
        let ticket_gen = self.switch_seq.get().wrapping_add(1);
        self.switch_seq.set(ticket_gen);
        if let Some(worker) = self.switch_worker.borrow_mut().take() {
            worker.abort();
        }
        let mut resume = self.switch_resume.get();
        resume.clear();
        self.switch_resume.set(resume);
        self.cancel_autoplay();
        let playing = target_is_playing(
            &self.ctx.content.borrow(),
            self.ctx.current_cid.get(),
            &target,
        );
        if playing {
            if self.watching_target.borrow().is_none() {
                self.reset_watching_target();
            }
            if let Some(index) = queue_index {
                self.set_queue_pos(index);
            }
            return;
        }
        if queue_index.is_none()
            && let Some(hook) = self.on_before_switch.borrow().clone()
            && hook(&target)
        {
            return;
        }
        self.clear_watching();
        let origin = if autoplay {
            SwitchOrigin::Autoplay
        } else {
            SwitchOrigin::Manual {
                was_at_eof: self.player_page.is_at_eof(),
                user_paused: self.player_page.is_user_paused(),
            }
        };
        let mut resume = SwitchResume::default();
        resume.begin(origin);
        self.switch_resume.set(resume);
        let client = self.ctx.client.clone();
        // In-app pages follow the saved quality / codec as it is now (the
        // settings page or the quality menu may have changed it).
        let pref = if self.progress {
            vod::saved_preference()
        } else {
            self.ctx.pref.clone()
        };
        let content = self.ctx.content.borrow().clone();
        let progress = self.progress;
        let worker = runtime::spawn(async move {
            match target {
                PlayTarget::Cid(cid) => {
                    let info = content.archive().cloned().ok_or_else(|| {
                        anyhow::anyhow!("PGC selection requires an episode identity")
                    })?;
                    vod::prepare_cid(
                        client,
                        info,
                        cid,
                        pref,
                        ProgressMode::switch(progress, true),
                    )
                    .await
                }
                PlayTarget::Video { bvid, cid } => {
                    vod::prepare_bvid(
                        client,
                        &bvid,
                        cid,
                        pref,
                        ProgressMode::switch(progress, cid.is_some()),
                    )
                    .await
                }
                PlayTarget::Pgc { season_id, intent } => {
                    let prepared =
                        vod::prepare_pgc_page(client, &intent, pref, progress, true).await?;
                    if season_id.is_some_and(|expected| !matches!(&prepared.content, VodContent::Pgc { season, .. } if season.season_id == expected))
                    {
                        anyhow::bail!("PGC episode belongs to another season");
                    }
                    Ok(prepared)
                }
            }
        });
        *self.switch_worker.borrow_mut() = Some(worker.abort_handle());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = worker.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.torn_down.get() || this.switch_seq.get() != ticket_gen {
                return;
            }
            this.switch_worker.borrow_mut().take();
            let mut resume = this.switch_resume.get();
            let decision = resume.take();
            this.switch_resume.set(resume);
            match result {
                Ok(Ok(prepared)) => this.apply_prepared(prepared, decision, queue_index),
                Ok(Err(e)) => {
                    this.ctx.toast(&format!("无法切换视频：{e}"));
                    this.reset_watching_target();
                }
                Err(e) => {
                    this.ctx.toast(&format!("无法切换视频：{e}"));
                    this.reset_watching_target();
                }
            }
        });
    }

    fn apply_prepared(
        self: &Rc<Self>,
        prepared: PreparedVod,
        decision: SwitchDecision,
        queue_index: Option<usize>,
    ) {
        let _ = self.apply_prepared_inner(
            prepared,
            decision,
            QueueUpdate::InPage(queue_index),
            None,
            true,
        );
    }

    fn apply_prepared_inner(
        self: &Rc<Self>,
        prepared: PreparedVod,
        decision: SwitchDecision,
        queue_update: QueueUpdate,
        tab_speed: Option<crate::playback_mode::Speed>,
        notify_content_changed: bool,
    ) -> bool {
        if self.torn_down.get() {
            return false;
        }
        if let Err(e) = prepared.session.playback_source() {
            self.ctx.toast(&format!("无法切换视频：{e}"));
            self.reset_watching_target();
            return false;
        }
        self.cancel_autoplay();
        self.clear_watching();
        for panel in self.panels.borrow().iter() {
            if !panel.preserves_view(&prepared.content) {
                self.ctx.park_panel_focus(&panel.widget());
            }
        }
        self.ctx
            .generation
            .set(self.ctx.generation.get().wrapping_add(1));
        // Drop the old DAR's drag limits before the new picture is fitted
        // (fit_user_off is kept).
        self.layout.borrow().clear_fit();
        self.ctx.current_cid.set(prepared.session.cid());
        let media_dims = prepared.session.dimensions();
        let pgc_user_followed = prepared.pgc_user_followed;
        let info = prepared.content.clone();
        // A new archive (related / season) resets like / coin / fav; a part
        // change of the same archive keeps them.
        let old_season_id = match &*self.ctx.content.borrow() {
            VodContent::Pgc { season, .. } => Some(season.season_id),
            VodContent::Archive(_) => None,
        };
        let new_archive = match (&*self.ctx.content.borrow(), &info) {
            (VodContent::Archive(old), VodContent::Archive(new)) => {
                old.aid != new.aid || old.bvid != new.bvid
            }
            _ => true,
        };
        *self.ctx.content.borrow_mut() = info.clone();
        if let VodContent::Pgc { season, .. } = &info
            && (old_season_id != Some(season.season_id)
                || self.ctx.pgc_follow.state_of(season.season_id).is_none())
        {
            self.ctx
                .pgc_follow
                .seed_status(season.season_id, pgc_user_followed);
        }
        if new_archive {
            reset_interactions(&self.ctx.interactions, &info);
        }
        self.nav_page.set_title(&info.title());
        let resume = prepared.resume.clone();
        // If the old file reached EOF while a mid-video manual switch was in
        // flight and the user never paused, clear the `keep-open` pause too.
        let effective_decision = match decision {
            SwitchDecision::Keep
                if self.player_page.is_at_eof() && !self.player_page.is_user_paused() =>
            {
                SwitchDecision::Resume
            }
            other => other,
        };
        // Pause before `loadfile` when targeting a paused tab so audio never
        // flashes before pausing.
        if effective_decision == SwitchDecision::Pause {
            self.player_page.ensure_paused();
        }
        // Only once the new `loadfile` is out: unpausing without it would
        // act on the old file at its end.
        if self.player_page.restream(prepared) {
            match effective_decision {
                SwitchDecision::Resume => self.player_page.resume_playing(),
                SwitchDecision::Pause => self.player_page.ensure_paused(),
                SwitchDecision::Keep => {}
            }
        }
        // Apply per-tab speed (on tab switch, restore snapshot speed or global
        // default so one tab's custom speed does not leak into a fresh tab).
        if !notify_content_changed && self.progress {
            let speed = tab_speed.unwrap_or_else(|| playback_mode::settings().speed);
            self.player_page.apply_tab_speed(speed);
        }
        // Moves the queue position, leaves the queue on a non-queue archive,
        // or swaps the whole queue on a tab switch.
        match queue_update {
            QueueUpdate::InPage(queue_index) => {
                crate::play_queue::after_switch(
                    &mut self.ctx.queue.borrow_mut(),
                    new_archive,
                    queue_index,
                );
            }
            QueueUpdate::Replace(next_queue) => {
                *self.ctx.queue.borrow_mut() = next_queue;
            }
        }
        let new_cid = self.ctx.current_cid.get();
        let known_dar = api_dar(&info, new_cid, media_dims);
        let rebuilt = match known_kind_for_content(&info, new_cid, media_dims) {
            Some(target) => self.maybe_switch_orientation(target, known_dar),
            None => {
                self.pending_kind.set(None);
                false
            }
        };
        if !rebuilt {
            // Rebinds the parts panel, queue rows included.
            for panel in self.panels.borrow().iter() {
                panel.on_video_changed(&info);
            }
            self.arm_fit_from_api();
        }
        if self.progress {
            self.sync_episode_nav();
        }
        self.arm_resume_toast(resume);
        self.refresh_subtitle_metadata();
        self.reset_watching_target();
        if notify_content_changed && let Some(cb) = self.on_content_changed.borrow().clone() {
            cb(&info, new_cid);
        }
        true
    }

    /// 「从 mm:ss 继续」 with 「从头播放」 once the resumed stream loads, or
    /// 「继续看 P4」 without a button when the last-watched part opened from
    /// its start. A later switch (new generation) disarms both the toast and
    /// its button.
    fn arm_resume_toast(self: &Rc<Self>, note: Option<ResumeNote>) {
        let Some(note) = note else {
            return;
        };
        let generation = self.ctx.generation.get();
        let weak = Rc::downgrade(self);
        self.player_page.on_next_file_loaded(Box::new(move || {
            let Some(page) = weak.upgrade() else {
                return;
            };
            if !page.is_current(generation) {
                return;
            }
            let label = watch_progress::resume_label(&note);
            if note.pos.is_none() {
                crate::toasts::show(&page.ctx.toasts, &label);
                return;
            }
            let weak = Rc::downgrade(&page);
            crate::toasts::show_with_button(&page.ctx.toasts, &label, "从头播放", move || {
                if let Some(page) = weak.upgrade()
                    && page.is_current(generation)
                {
                    page.player_page.seek_to(0.0);
                }
            });
        }));
    }

    /// End-of-file handling, only for in-app opens (`progress`): CLI-style
    /// opens keep 「播完暂停」 so measurements stay reproducible.
    fn arm_autoplay(self: &Rc<Self>) {
        if !self.progress {
            return;
        }
        self.player_page.add_playback_mode_menu();
        let weak = Rc::downgrade(self);
        self.player_page.set_on_eof(Some(Rc::new(move |on| {
            if let Some(page) = weak.upgrade() {
                page.on_eof(on);
            }
        })));
        let weak = Rc::downgrade(self);
        // Any settings change: cancelling with nothing pending is a no-op,
        // and nothing is pending in a mode that does not switch.
        let listener: playback_mode::Listener = Rc::new(move |s: &PlaybackSettings| {
            if !s.mode.switches()
                && let Some(page) = weak.upgrade()
            {
                page.cancel_autoplay();
            }
        });
        playback_mode::subscribe(&listener);
        *self.mode_listener.borrow_mut() = Some(listener);
    }

    /// Speed, subtitle and quality pickers, only for in-app opens
    /// (`progress`): CLI-style opens keep 1.0×, no subtitles and the
    /// command-line quality and never write `playback.json`. Applies the
    /// saved speed (`speed` is a global mpv option, so part switches and
    /// autoplay keep it).
    fn arm_stream_menus(self: &Rc<Self>, qns: &[u32], subtitles: Vec<bili_api::SubtitleTrack>) {
        if !self.progress {
            return;
        }
        let toast: Rc<dyn Fn(&str)> = {
            let ctx = Rc::downgrade(&self.ctx);
            Rc::new(move |message: &str| {
                if let Some(ctx) = ctx.upgrade() {
                    ctx.toast(message);
                }
            })
        };
        // The `[` / `]` speed toast replaces its predecessor instead of
        // queueing behind it (quick presses would pop toasts for seconds).
        let speed_toast: Rc<dyn Fn(&str)> = {
            let ctx = Rc::downgrade(&self.ctx);
            let slot: RefCell<Option<adw::Toast>> = RefCell::new(None);
            Rc::new(move |message: &str| {
                if let Some(ctx) = ctx.upgrade() {
                    crate::toasts::show_replacing(&ctx.toasts, message, &slot);
                }
            })
        };
        self.player_page.add_speed_menu(speed_toast);
        self.player_page
            .add_subtitle_menu(subtitles, Rc::clone(&toast));
        self.player_page.add_vod_quality_menu(qns, toast);
    }

    fn current_episode_nav(&self) -> playback_mode::EpisodeNav {
        let content = self.ctx.content.borrow();
        match &*content {
            VodContent::Archive(info) => {
                let cid = self.ctx.current_cid.get();
                match self.ctx.queue.borrow().as_ref() {
                    Some(queue) => playback_mode::queue_nav(info, cid, queue),
                    None => playback_mode::archive_nav(info, cid),
                }
            }
            VodContent::Pgc { season, current } => {
                playback_mode::pgc_nav(season, current.ep_id, self.player_page.vod_access())
            }
        }
    }

    fn sync_episode_nav(&self) {
        crate::shortcuts::with(|s| self.sync_episode_nav_with(s));
    }

    fn sync_episode_nav_with(&self, shortcuts: &crate::shortcuts::ShortcutSettings) {
        if !self.progress || self.torn_down.get() {
            return;
        }
        let nav = self.current_episode_nav();
        let prev_hint = crate::shortcuts::format_hint_parens(
            shortcuts.binding(crate::shortcuts::ShortcutAction::PrevEpisode),
        );
        let next_hint = crate::shortcuts::format_hint_parens(
            shortcuts.binding(crate::shortcuts::ShortcutAction::NextEpisode),
        );
        let (prev_enabled, prev_tooltip) = match nav.prev {
            Some(playback_mode::EpisodeStep::Switch { title, .. }) => {
                (true, format!("上一集：{title}{prev_hint}"))
            }
            Some(playback_mode::EpisodeStep::Related) => {
                (true, format!("上一集：相关推荐{prev_hint}"))
            }
            None => (false, "没有上一集".to_owned()),
        };
        let (next_enabled, next_tooltip) = match nav.next {
            Some(playback_mode::EpisodeStep::Switch { title, .. }) => {
                (true, format!("下一集：{title}{next_hint}"))
            }
            Some(playback_mode::EpisodeStep::Related) => {
                (true, format!("下一集：相关推荐{next_hint}"))
            }
            None => (false, "没有下一集".to_owned()),
        };
        self.player_page
            .set_episode_nav(&crate::controls::EpisodeNavView {
                prev_enabled,
                prev_tooltip,
                next_enabled,
                next_tooltip,
            });
    }

    fn arm_episode_nav(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.player_page
            .set_on_episode_step(Some(Rc::new(move |next| {
                if let Some(page) = weak.upgrade() {
                    page.step_episode(next);
                }
            })));
        let weak = Rc::downgrade(self);
        let listener: crate::shortcuts::Listener = Rc::new(move |s| {
            if let Some(page) = weak.upgrade() {
                page.sync_episode_nav_with(s);
            }
        });
        crate::shortcuts::subscribe(&listener);
        *self.shortcut_listener.borrow_mut() = Some(listener);
        self.sync_episode_nav();
    }

    fn step_episode(self: &Rc<Self>, next: bool) {
        if self.torn_down.get() {
            return;
        }
        let nav = self.current_episode_nav();
        let step = if next { nav.next } else { nav.prev };
        match step {
            Some(playback_mode::EpisodeStep::Switch {
                target,
                queue_index,
                ..
            }) => self.switch_to(target, false, queue_index),
            Some(playback_mode::EpisodeStep::Related) => self.step_to_related(),
            None => {}
        }
    }

    fn step_to_related(self: &Rc<Self>) {
        if self.torn_down.get() {
            return;
        }
        let ticket_gen = self.switch_seq.get().wrapping_add(1);
        self.switch_seq.set(ticket_gen);
        if let Some(worker) = self.switch_worker.borrow_mut().take() {
            worker.abort();
        }
        let mut resume = self.switch_resume.get();
        resume.clear();
        self.switch_resume.set(resume);
        self.cancel_autoplay();

        let generation = self.ctx.generation.get();
        let client = self.ctx.client.clone();
        enum RelatedFetch {
            Archive(String),
            Pgc(u64),
        }
        let fetch = match &*self.ctx.content.borrow() {
            VodContent::Archive(info) => RelatedFetch::Archive(info.bvid.clone()),
            VodContent::Pgc { season, .. } if season.season_id > 0 => {
                RelatedFetch::Pgc(season.season_id)
            }
            VodContent::Pgc { .. } => {
                self.ctx.toast("暂无相关推荐");
                return;
            }
        };
        let task = runtime::spawn(async move {
            match fetch {
                RelatedFetch::Archive(bvid) => client.related(&bvid).await.map(|items| {
                    items.into_iter().next().map(|first| PlayTarget::Video {
                        bvid: first.bvid,
                        cid: None,
                    })
                }),
                RelatedFetch::Pgc(season_id) => client.pgc_related(season_id).await.map(|items| {
                    items.into_iter().next().map(|first| PlayTarget::Pgc {
                        season_id: Some(first.season_id),
                        intent: bili_api::pgc::PgcRef {
                            id: bili_api::pgc::PgcId::Season(first.season_id),
                            start: None,
                        },
                    })
                }),
            }
        });
        *self.switch_worker.borrow_mut() = Some(task.abort_handle());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(page) = weak.upgrade() else {
                return;
            };
            if page.torn_down.get()
                || page.switch_seq.get() != ticket_gen
                || !page.is_current(generation)
            {
                return;
            }
            page.switch_worker.borrow_mut().take();
            match result {
                Ok(Ok(Some(target))) => page.switch_to(target, false, None),
                Ok(Ok(None)) => page.ctx.toast("暂无相关推荐"),
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "manual related step failed");
                    page.ctx.toast("无法获取相关推荐");
                }
                Err(e) if !e.is_cancelled() => {
                    tracing::debug!(error = %e, "manual related step join failed");
                    page.ctx.toast("无法获取相关推荐");
                }
                _ => {}
            }
        });
    }

    fn mode(&self) -> PlaybackMode {
        if self.progress && self.player_page.allows_autoplay() {
            playback_mode::get()
        } else {
            PlaybackMode::PauseAtEnd
        }
    }

    /// `on`: the current file just reached its end (the end beat is out);
    /// `!on`: playback left the end (seek back, new file), which cancels a
    /// pending switch.
    fn on_eof(self: &Rc<Self>, on: bool) {
        if self.torn_down.get() {
            return;
        }
        self.cancel_autoplay();
        if !on || !self.player_page.allows_autoplay() || self.switch_worker.borrow().is_some() {
            return;
        }
        let mode = self.mode();
        let action = {
            let content = self.ctx.content.borrow();
            match &*content {
                VodContent::Archive(info) => {
                    let cid = self.ctx.current_cid.get();
                    match self.ctx.queue.borrow().as_ref() {
                        Some(queue) => playback_mode::next_in_queue(mode, info, cid, queue),
                        None => playback_mode::next_target(mode, info, cid),
                    }
                }
                VodContent::Pgc { season, current } => {
                    let Some(access) = self.player_page.vod_access() else {
                        return;
                    };
                    playback_mode::next_pgc_target(mode, season, current.ep_id, access)
                }
            }
        };
        tracing::debug!(mode = ?mode, action = ?action, "vod reached its end");
        match action {
            EndAction::Nothing => {}
            EndAction::Restart => self.player_page.restart_from_zero(),
            EndAction::Switch { target, title } => self.start_countdown(target, &title, None),
            EndAction::Related => self.fetch_related(),
            EndAction::QueueNext {
                index,
                target,
                title,
            } => self.start_countdown(target, &title, Some(index)),
            EndAction::QueueRestart { index } => {
                self.set_queue_pos(index);
                self.player_page.restart_from_zero();
            }
        }
    }

    /// The first related item of the current archive or PGC season (asked for
    /// now: the related panel may be absent or not loaded). Empty / failed → stay.
    fn fetch_related(self: &Rc<Self>) {
        let seq = self.autoplay_seq.get();
        let generation = self.ctx.generation.get();
        let client = self.ctx.client.clone();
        enum RelatedFetch {
            Archive(String),
            Pgc(u64),
        }
        let fetch = match &*self.ctx.content.borrow() {
            VodContent::Archive(info) => RelatedFetch::Archive(info.bvid.clone()),
            VodContent::Pgc { season, .. } if season.season_id > 0 => {
                RelatedFetch::Pgc(season.season_id)
            }
            VodContent::Pgc { .. } => return,
        };
        let expected_season_id = match &fetch {
            RelatedFetch::Pgc(season_id) => Some(*season_id),
            RelatedFetch::Archive(_) => None,
        };
        let task = runtime::spawn(async move {
            match fetch {
                RelatedFetch::Archive(bvid) => client.related(&bvid).await.map(|items| {
                    items.into_iter().next().map(|first| {
                        (
                            PlayTarget::Video {
                                bvid: first.bvid,
                                cid: None,
                            },
                            first.title,
                        )
                    })
                }),
                RelatedFetch::Pgc(season_id) => client.pgc_related(season_id).await.map(|items| {
                    items.into_iter().next().map(|first| {
                        (
                            PlayTarget::Pgc {
                                season_id: Some(first.season_id),
                                intent: bili_api::pgc::PgcRef {
                                    id: bili_api::pgc::PgcId::Season(first.season_id),
                                    start: None,
                                },
                            },
                            first.title,
                        )
                    })
                }),
            }
        });
        *self.autoplay.borrow_mut() = Some(Pending {
            toast: None,
            related: Some(task.abort_handle()),
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(page) = weak.upgrade() else {
                return;
            };
            if page.autoplay_seq.get() != seq || !page.is_current(generation) {
                return;
            }
            *page.autoplay.borrow_mut() = None;
            let first = match result {
                Ok(Ok(first)) => first,
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "autoplay related request failed");
                    None
                }
                Err(e) => {
                    tracing::debug!(error = %e, "autoplay related join failed");
                    None
                }
            };
            let Some((target, title)) = first else {
                tracing::debug!("autoplay: no related video, holding the end");
                return;
            };
            if !page.player_page.allows_autoplay() || page.mode() != PlaybackMode::AutoNext {
                return;
            }
            let still_matches = match (expected_season_id, &*page.ctx.content.borrow()) {
                (Some(id), VodContent::Pgc { season, .. }) => season.season_id == id,
                (None, VodContent::Archive(_)) => true,
                _ => false,
            };
            if !still_matches {
                return;
            }
            page.start_countdown(target, &title, None);
        });
    }

    /// 「即将播放：<title>」 with 「取消」 and a 3 s countdown ring, then
    /// `switch`. Hover pauses the countdown; cancelling or closing stops it.
    /// `queue_index`: a queue step.
    fn start_countdown(
        self: &Rc<Self>,
        target: PlayTarget,
        title: &str,
        queue_index: Option<usize>,
    ) {
        let seq = self.autoplay_seq.get();
        let generation = self.ctx.generation.get();
        let weak_cancel = Rc::downgrade(self);
        let weak_finish = Rc::downgrade(self);
        let toast = crate::toasts::show_countdown_action(
            &self.ctx.toasts,
            &format!("即将播放：{title}"),
            AUTOPLAY_DELAY_MS,
            "取消",
            move || {
                if let Some(page) = weak_cancel.upgrade()
                    && page.autoplay_seq.get() == seq
                {
                    tracing::debug!("autoplay cancelled by the user");
                    // The toast is already being dismissed (button click or close).
                    page.stop_autoplay(false);
                }
            },
            move || {
                let Some(page) = weak_finish.upgrade() else {
                    return;
                };
                if page.autoplay_seq.get() != seq {
                    return;
                }
                let _ = page.take_autoplay();
                if page.is_current(generation) && page.player_page.allows_autoplay() {
                    page.switch_to(target, true, queue_index);
                }
            },
        );
        *self.autoplay.borrow_mut() = Some(Pending {
            toast: Some(toast),
            related: None,
        });
    }

    /// Takes the pending autoplay (if any) and invalidates its callbacks.
    fn take_autoplay(&self) -> Option<Pending> {
        self.autoplay_seq
            .set(self.autoplay_seq.get().wrapping_add(1));
        let mut pending = self.autoplay.borrow_mut().take();
        if let Some(related) = pending.as_mut().and_then(|p| p.related.take()) {
            related.abort();
        }
        pending
    }

    /// Drops a pending countdown or related wait: stays on the last frame.
    fn cancel_autoplay(&self) {
        self.stop_autoplay(true);
    }

    /// `dismiss = false` when the toast is already going away (its button
    /// or close was used).
    fn stop_autoplay(&self, dismiss: bool) {
        // Bound first: `dismiss` emits `dismissed` synchronously.
        let Some(pending) = self.take_autoplay() else {
            return;
        };
        if dismiss && let Some(toast) = pending.toast {
            toast.dismiss();
        }
    }

    fn is_current(&self, generation: u32) -> bool {
        !self.torn_down.get() && self.ctx.generation.get() == generation
    }

    fn arm_fit_from_api(self: &Rc<Self>) {
        if self.torn_down.get() {
            return;
        }
        let dar = self.current_api_dar();
        let layout = Rc::clone(&self.layout.borrow());
        layout.arm(dar);
    }

    pub fn teardown(&self) {
        if self.torn_down.replace(true) {
            return;
        }
        if self.sidebar_transition.replace(None).is_some() {
            self.player_page.set_video_resize_deferred(false);
        }
        self.pending_kind.set(None);
        self.subtitle_job.cancel();
        self.clear_watching();
        if let Some(timer) = self.watching_timer.borrow_mut().take() {
            timer.remove();
        }
        // Drop in-flight panel requests before widgets go away.
        self.ctx
            .generation
            .set(self.ctx.generation.get().wrapping_add(1));
        self.switch_seq.set(self.switch_seq.get().wrapping_add(1));
        if let Some(worker) = self.switch_worker.borrow_mut().take() {
            worker.abort();
        }
        let mut resume = self.switch_resume.get();
        resume.clear();
        self.switch_resume.set(resume);
        self.cancel_autoplay();
        *self.mode_listener.borrow_mut() = None;
        *self.shortcut_listener.borrow_mut() = None;
        self.player_page.set_on_user_pause(None);
        self.player_page.set_on_eof(None);
        let layout = Rc::clone(&self.layout.borrow());
        layout.teardown();
        self.ctx.interactions.teardown();
        for panel in self.panels.borrow().iter() {
            panel.teardown();
        }
        *self.comments.borrow_mut() = None;
        *self.comments_tab.borrow_mut() = None;
        *self.on_expanded.borrow_mut() = None;
        *self.on_content_changed.borrow_mut() = None;
        *self.on_before_switch.borrow_mut() = None;
        #[cfg(test)]
        {
            *self.related.borrow_mut() = None;
        }
        self.player_page.teardown();
        *self.ctx.switch.borrow_mut() = None;
        *self.ctx.jump_queue.borrow_mut() = None;
    }
}

fn watching_identity(content: &VodContent, cid: u64) -> Option<(bili_api::VideoId, u64)> {
    if cid == 0 {
        return None;
    }
    let id = match content {
        VodContent::Archive(info) if !info.bvid.is_empty() => {
            bili_api::VideoId::Bvid(info.bvid.clone())
        }
        VodContent::Archive(info) if info.aid > 0 => bili_api::VideoId::Aid(info.aid),
        VodContent::Pgc { .. } => {
            let target = content.pgc_target()?;
            if target.cid() != cid {
                return None;
            }
            bili_api::VideoId::Aid(target.aid())
        }
        _ => return None,
    };
    Some((id, cid))
}

fn watching_text(total: Option<&str>) -> Option<String> {
    let total = total?.trim();
    (!matches!(total, "" | "-" | "0")).then(|| format!("{total} 人在看"))
}

enum QueueUpdate {
    InPage(Option<usize>),
    Replace(Option<PlayQueue>),
}

fn reset_interactions(interactions: &Rc<Interactions>, content: &VodContent) {
    match content {
        VodContent::Archive(info) => interactions.reset(info),
        VodContent::Pgc { season, .. } => {
            let Some(target) = content.pgc_target() else {
                interactions.suspend();
                return;
            };
            let fallback = season
                .stat
                .map(|s| bili_api::VideoStat {
                    view: s.views,
                    danmaku: s.danmakus,
                    reply: s.reply,
                    favorite: s.favorite,
                    coin: s.coins,
                    share: s.share,
                    like: s.likes,
                })
                .unwrap_or_default();
            interactions.reset_pgc(target.ep_id(), target.aid(), &fallback);
        }
    }
}

fn target_is_playing(content: &VodContent, cid: u64, target: &PlayTarget) -> bool {
    match (content, target) {
        (VodContent::Archive(_), PlayTarget::Cid(want)) => *want == cid,
        (VodContent::Archive(info), PlayTarget::Video { bvid, cid: want }) => {
            bvid == &info.bvid && want.unwrap_or(cid) == cid
        }
        (VodContent::Pgc { season, current }, PlayTarget::Pgc { season_id, intent }) => {
            season_id.is_none_or(|expected| expected == season.season_id)
                && intent.start.is_none()
                && matches!(intent.id, bili_api::pgc::PgcId::Episode(ep) if ep == current.ep_id)
        }
        _ => false,
    }
}

fn detach_from_parent(widget: &gtk4::Widget) {
    let Some(parent) = widget.parent() else {
        return;
    };
    if let Ok(paned) = parent.clone().downcast::<gtk4::Paned>() {
        if paned.start_child().as_ref() == Some(widget) {
            paned.set_start_child(None::<&gtk4::Widget>);
        } else if paned.end_child().as_ref() == Some(widget) {
            paned.set_end_child(None::<&gtk4::Widget>);
        }
    } else if let Ok(box_w) = parent.clone().downcast::<gtk4::Box>() {
        box_w.remove(widget);
    } else if let Ok(stack) = parent.clone().downcast::<adw::ViewStack>() {
        stack.remove(widget);
    } else {
        widget.unparent();
    }
}

fn kind_for_content(content: &VodContent, cid: u64, dimensions: Option<(u32, u32)>) -> DetailKind {
    let (width, height) = content.dimensions(cid, dimensions).unwrap_or((0, 0));
    layout_config::choose_detail_kind(width, height)
}

/// Orientation when API / media dimensions are actually known (`w > 0 && h > 0`);
/// `None` when missing so an orientation rebuild waits for mpv's natural DAR.
fn known_kind_for_content(
    content: &VodContent,
    cid: u64,
    dimensions: Option<(u32, u32)>,
) -> Option<DetailKind> {
    let (width, height) = content.dimensions(cid, dimensions)?;
    (width > 0 && height > 0).then(|| layout_config::choose_detail_kind(width, height))
}

/// Natural DAR → layout orientation (`dar < 1.0` → `Portrait`, else `Landscape`),
/// matching `choose_detail_kind(w, h)`'s `h > w` boundary.
fn kind_for_dar(dar: f64) -> Option<DetailKind> {
    (dar.is_finite() && dar > 0.0).then_some(if dar < 1.0 {
        DetailKind::Portrait
    } else {
        DetailKind::Landscape
    })
}

fn api_dar(content: &VodContent, cid: u64, dimensions: Option<(u32, u32)>) -> Option<f64> {
    let (width, height) = content.dimensions(cid, dimensions)?;
    if width == 0 || height == 0 {
        return None;
    }
    let dar = f64::from(width) / f64::from(height);
    (dar.is_finite() && dar > 0.0).then_some(dar)
}

#[cfg(test)]
mod tests;
