//! Article (专栏) reader: title, author (with follow button & view count),
//! collection strip, top image, body, copyright, interaction bar and a
//! comments column. Readable without login (`opus/detail` works anonymously).
//!
//! Ownership: the shell's `article_pages` slot is the only strong owner of
//! [`ArticlePage`]. The page owns the comments panel, which owns its small
//! [`ArticleCommentsHost`] (no reference back to the page). Every widget
//! and async callback holds a `Weak<ArticlePage>` and compares
//! `generation`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{
    ArticleCollection, ArticleDetail, ArticleRef, Client, DynPic, LinkTarget, ReplyTarget,
    ThreadAnchor, VideoId,
};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::article_interact::{ArticleInteract, ArticleOp, ArticleSubscriber};
use crate::article_render::{self, BodyCtx, LazyLoads, MarkupLabel};
use crate::cover_cache::CoverCache;
use crate::dyn_interact::{DynActions, DynStateStore};
use crate::feed_model::format_views;
use crate::follow_button::FollowButton;
use crate::link_open::{LinkRouter, RichLink};
use crate::panels::Panel;
use crate::panels::comments::{CommentsHost, CommentsPanel};
use crate::rich_text::push_escaped;
use crate::runtime;
use crate::theme;
use crate::vod::{self, VodRequest};
use crate::widgets::article_bar::ArticleBar;
use crate::widgets::dyn_pics;
use crate::widgets::image_viewer::ImageViewer;
use crate::widgets::reply_composer::BackGuard;

/// Below this logical window width the two columns stack vertically.
const NARROW_BREAKPOINT: &str = "max-width: 859px";
/// Default width of the comments pane when side-by-side.
const COMMENTS_DEFAULT_WIDTH: i32 = 400;
/// Default height of the comments pane when stacked vertically.
const COMMENTS_DEFAULT_HEIGHT: i32 = 300;
/// Minimum body split position in horizontal / vertical layouts.
const BODY_MIN_WIDTH: i32 = 320;
const BODY_MIN_HEIGHT: i32 = 200;

/// Shell callbacks the page needs (all weak on the shell side).
pub struct ArticleHooks {
    pub open_space: Rc<dyn Fn(i64, String)>,
    /// The opus id named a plain picture / text dynamic: open its detail
    /// page instead (toasts when logged out).
    pub open_dynamic: Rc<dyn Fn(String)>,
    /// A body video link / card resolved to a playable stream.
    pub open_prepared: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>,
    /// A body article link / card.
    pub open_article: Rc<dyn Fn(ArticleRef)>,
    /// The article's collection (文集) list page: `(collection_id, name, current_cv)`.
    pub open_article_list: Rc<dyn Fn(i64, String, u64)>,
    /// Comment @ / links.
    pub router: Rc<LinkRouter>,
    pub tab_open: Option<crate::tab_open::TabOpenHooks>,
}

/// Comments panel host for an article: the target (`{cv, 12}`) arrives
/// with the article. Shares the page's generation counter.
struct ArticleCommentsHost {
    client: Client,
    cache: Rc<CoverCache>,
    toasts: adw::ToastOverlay,
    generation: Rc<Cell<u32>>,
    target: Cell<Option<ReplyTarget>>,
    open_space: Rc<dyn Fn(i64, String)>,
    router: Rc<LinkRouter>,
    tab_open: Option<crate::tab_open::TabOpenHooks>,
}

impl CommentsHost for ArticleCommentsHost {
    fn client(&self) -> &Client {
        &self.client
    }

    fn cache(&self) -> &Rc<CoverCache> {
        &self.cache
    }

    fn generation(&self) -> u32 {
        self.generation.get()
    }

    fn target(&self) -> Option<ReplyTarget> {
        self.target.get()
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    fn toast_with_button(&self, message: &str, label: &str, on_click: Box<dyn Fn()>) {
        crate::toasts::show_with_button(&self.toasts, message, label, on_click);
    }

    fn open_space(&self, mid: i64, name: String) {
        (self.open_space)(mid, name);
    }

    fn open_link(&self, link: &RichLink) {
        match link {
            RichLink::User { mid, name } => (self.open_space)(*mid, name.clone()),
            _ => self.router.open(link),
        }
    }

    fn supports_link_background(&self) -> bool {
        self.tab_open.is_some()
    }

    fn open_link_background(&self, spec: crate::player_tabs::TabSpec) {
        if let Some(hooks) = &self.tab_open {
            hooks.open_background(spec);
        }
    }
}

pub struct ArticlePage {
    nav_page: adw::NavigationPage,
    client: Client,
    cache: Rc<CoverCache>,
    own_mid: i64,
    article: ArticleRef,
    /// Bumped by every `load` and by `teardown`; shared with the comments
    /// host and the pictures.
    generation: Rc<Cell<u32>>,
    stack: gtk4::Stack,
    spinner: gtk4::Spinner,
    status: adw::StatusPage,
    retry_btn: gtk4::Button,
    #[cfg(test)]
    paned: gtk4::Paned,
    /// Left column (title … copyright … interaction bar); refilled on each
    /// success.
    body: gtk4::Box,
    /// Holds the interaction bar; hidden until an article is shown.
    interact_slot: gtk4::Box,
    /// Like · coin · favourite · forward + trailing "更多" menu. Holds the
    /// shared like / forward state while bound (released on reload and
    /// teardown).
    bar: Rc<ArticleBar>,
    /// Coin / favourite state, read count and requests.
    interact: Rc<ArticleInteract>,
    /// Strong half of our `ArticleInteract` subscription (updates the author
    /// meta line when `viewinfo` resolves).
    view_sub: RefCell<Option<Rc<ArticleSubscriber>>>,
    /// Current header meta label (`"{time} · {views}阅读"`), updated in place.
    meta_label: RefCell<Option<glib::WeakRef<gtk4::Label>>>,
    /// Current header publish time text, kept so late `view` updates merge it.
    pub_time_text: RefCell<String>,
    /// Author row follow button (hidden for self / invalid mid; released on
    /// reload and teardown).
    follow: RefCell<Option<Rc<FollowButton>>>,
    /// Like / repost requests (the repost dialog).
    actions: Rc<DynActions>,
    /// The window's shared like / forward states.
    dyn_store: Rc<DynStateStore>,
    host: Rc<ArticleCommentsHost>,
    /// Dropped by `teardown`: the panel's model is left idle, and nothing
    /// may restart it after the page is popped.
    comments: RefCell<Option<Rc<CommentsPanel>>>,
    viewer: Rc<ImageViewer>,
    /// Every picture the viewer can page through, in reading order (top
    /// image, then the body's).
    pics: RefCell<Rc<[DynPic]>>,
    /// Body pictures / covers / formulas not requested yet (by viewport).
    lazy: Rc<LazyLoads>,
    /// Body text labels with both markups (theme switch).
    labels: RefCell<Vec<MarkupLabel>>,
    /// `adw::StyleManager` `dark` handler; disconnected by `teardown`.
    dark_handler: RefCell<Option<glib::SignalHandlerId>>,
    /// A body video is being prepared (`vod::prepare`): ignore more clicks.
    opening: Cell<bool>,
    /// Header spinner while a body video is being prepared.
    open_spinner: gtk4::Spinner,
    hooks: ArticleHooks,
    /// A message's comment thread, expanded once the first load sets the
    /// comments target; then (or on teardown) cleared.
    anchor: Cell<Option<ThreadAnchor>>,
}

impl ArticlePage {
    /// Build the page and fire the article request. `tag` must be unique in
    /// the navigation view (the same article can be stacked twice).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        dyn_store: Rc<DynStateStore>,
        own_mid: i64,
        article: ArticleRef,
        tag: &str,
        hooks: ArticleHooks,
    ) -> Rc<Self> {
        Self::build(
            client, cache, toasts, dyn_store, own_mid, article, tag, hooks, true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        dyn_store: Rc<DynStateStore>,
        own_mid: i64,
        article: ArticleRef,
        tag: &str,
        hooks: ArticleHooks,
        auto_load: bool,
    ) -> Rc<Self> {
        theme::install();
        crate::pages::home::install_css();
        let generation = Rc::new(Cell::new(0u32));
        let actions = DynActions::new(client.clone(), &toasts);
        let interact = ArticleInteract::new(client.clone(), toasts.clone());
        let bar = ArticleBar::new(&interact, Rc::clone(&actions), toasts.clone());
        let host = Rc::new(ArticleCommentsHost {
            client: client.clone(),
            cache: Rc::clone(&cache),
            toasts,
            generation: Rc::clone(&generation),
            target: Cell::new(None),
            open_space: Rc::clone(&hooks.open_space),
            router: Rc::clone(&hooks.router),
            tab_open: hooks.tab_open.clone(),
        });
        let comments = CommentsPanel::new(host.clone());
        let viewer = ImageViewer::new(client.clone());

        // Loading / error.
        let spinner = gtk4::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::STATUS_PILL])
            .halign(gtk4::Align::Center)
            .build();
        let status = adw::StatusPage::builder()
            .css_classes([theme::STATUS_PAGE])
            .child(&retry_btn)
            .build();

        // Content: left column (scrolls) | comments.
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .margin_top(24)
            .margin_bottom(32)
            .margin_start(24)
            .margin_end(24)
            .build();
        let interact_slot = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .visible(false)
            .css_classes([theme::ARTICLE_ACTIONS])
            .build();
        interact_slot.append(bar.widget());
        let clamp = adw::Clamp::builder()
            .maximum_size(dyn_pics::COLUMN_MAX_WIDTH)
            .tightening_threshold(dyn_pics::COLUMN_MAX_WIDTH)
            .child(&body)
            .build();
        let left = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_width(true)
            .min_content_height(160)
            .child(&clamp)
            .build();
        crate::widgets::smooth_scroll::install(&left);
        let lazy = LazyLoads::new(&left, &clamp);
        let comments_widget = comments.widget();
        comments_widget.set_size_request(360, 200);
        let paned = gtk4::Paned::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .resize_start_child(true)
            .resize_end_child(false)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .start_child(&left)
            .end_child(&comments_widget)
            .build();
        paned.add_css_class(theme::DYN_PANED);
        {
            let positioned = Rc::new(Cell::new(false));
            let positioned_map = Rc::clone(&positioned);
            paned.connect_map(move |p| {
                if !positioned_map.get() {
                    schedule_paned_position(p, Some(Rc::clone(&positioned_map)));
                }
            });
            paned.connect_orientation_notify(move |p| {
                schedule_paned_position(p, Some(Rc::clone(&positioned)));
            });
        }
        let bin = adw::BreakpointBin::builder()
            .width_request(360)
            .height_request(300)
            .child(&paned)
            .build();
        let condition = adw::BreakpointCondition::parse(NARROW_BREAKPOINT)
            .expect("static breakpoint condition parses");
        let breakpoint = adw::Breakpoint::new(condition);
        breakpoint.add_setter(
            &paned,
            "orientation",
            Some(&gtk4::Orientation::Vertical.to_value()),
        );
        bin.add_breakpoint(breakpoint);

        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.add_named(&spinner, Some("loading"));
        stack.add_named(&status, Some("error"));
        stack.add_named(&bin, Some("content"));

        let open_spinner = gtk4::Spinner::builder().visible(false).build();
        let header = crate::widgets::page_chrome::header_bar();
        header.pack_end(&open_spinner);
        let toolbar = crate::widgets::page_chrome::page_toolbar(&header, &[], stack.upcast_ref());

        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&toolbar));
        overlay.add_overlay(viewer.widget());

        let nav_page = adw::NavigationPage::builder()
            .tag(tag)
            .title("专栏")
            .child(&overlay)
            .build();

        let this = Rc::new(Self {
            nav_page,
            client,
            cache,
            own_mid,
            article,
            generation,
            stack,
            spinner,
            status,
            retry_btn,
            #[cfg(test)]
            paned,
            body,
            interact_slot,
            bar,
            interact,
            view_sub: RefCell::new(None),
            meta_label: RefCell::new(None),
            pub_time_text: RefCell::new(String::new()),
            follow: RefCell::new(None),
            actions,
            dyn_store,
            host,
            comments: RefCell::new(Some(comments)),
            viewer,
            pics: RefCell::new(Rc::from(Vec::new())),
            lazy,
            labels: RefCell::new(Vec::new()),
            dark_handler: RefCell::new(None),
            opening: Cell::new(false),
            open_spinner,
            hooks,
            anchor: Cell::new(None),
        });
        {
            let weak = Rc::downgrade(&this);
            let sub: Rc<ArticleSubscriber> = Rc::new(move |model| {
                if let Some(this) = weak.upgrade() {
                    this.update_view_count(model.view());
                }
            });
            this.interact.subscribe(&sub);
            *this.view_sub.borrow_mut() = Some(sub);
        }
        {
            // Theme switch: only re-set the body labels' markup.
            let weak = Rc::downgrade(&this);
            let handler = adw::StyleManager::default().connect_dark_notify(move |manager| {
                if let Some(this) = weak.upgrade() {
                    article_render::restyle(&this.labels.borrow(), manager.is_dark());
                }
            });
            *this.dark_handler.borrow_mut() = Some(handler);
        }
        {
            let weak = Rc::downgrade(&this);
            this.retry_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.load();
                }
            });
        }
        {
            // Capture phase: the viewer's arrows / Esc win over focus
            // navigation and the navigation view's Esc-to-pop.
            let keys = gtk4::EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let viewer = Rc::downgrade(&this.viewer);
            keys.connect_key_pressed(move |_, key, _, state| match viewer.upgrade() {
                Some(viewer) => viewer.on_key(key, state),
                None => glib::Propagation::Proceed,
            });
            overlay.add_controller(keys);
        }
        if auto_load {
            this.load();
        }
        this
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    /// Mouse back-button guard from this page's comments panel.
    pub fn comment_back_guard(&self) -> BackGuard {
        self.comments
            .borrow()
            .as_ref()
            .map_or(BackGuard::Allow, |panel| panel.back_guard())
    }

    /// Expand `anchor` (a message's comment thread) once the first load
    /// sets the comments target. Call right after `new`: the load is async.
    pub fn set_anchor(&self, anchor: Option<ThreadAnchor>) {
        self.anchor.set(anchor);
    }

    /// The page was popped: drop late results, close the viewer, stop the
    /// comments panel and release it. Idempotent.
    pub fn teardown(&self) {
        self.bump();
        self.viewer.close();
        self.spinner.set_spinning(false);
        self.anchor.take();
        if let Some(panel) = self.comments.borrow_mut().take() {
            panel.teardown();
        }
        *self.pics.borrow_mut() = Rc::from(Vec::new());
        self.lazy.clear();
        self.labels.borrow_mut().clear();
        self.follow.borrow_mut().take();
        self.meta_label.borrow_mut().take();
        self.pub_time_text.borrow_mut().clear();
        self.view_sub.borrow_mut().take();
        if let Some(handler) = self.dark_handler.borrow_mut().take() {
            adw::StyleManager::default().disconnect(handler);
        }
        self.set_opening(false);
        self.detach_interactions();
        self.interact.teardown();
    }

    /// Drop the bar's shared state, late coin / favourite answers and any
    /// open coin / repost dialog (reload, teardown).
    fn detach_interactions(&self) {
        self.interact_slot.set_visible(false);
        self.bar.set_article(0, "");
        self.bar.unbind();
        self.interact.detach();
        self.actions.close_dialog();
    }

    fn torn_down(&self) -> bool {
        self.comments.borrow().is_none()
    }

    fn bump(&self) -> u32 {
        let next = self.generation.get().wrapping_add(1);
        self.generation.set(next);
        next
    }

    pub fn refresh(self: &Rc<Self>) {
        let model = self.interact.model();
        if self.opening.get()
            || self.spinner.is_spinning()
            || self.viewer.is_open()
            || model.is_busy(ArticleOp::Coin)
            || model.is_busy(ArticleOp::Fav)
        {
            return;
        }
        self.load();
    }

    fn load(self: &Rc<Self>) {
        if self.torn_down() {
            return;
        }
        let generation = self.bump();
        self.set_opening(false);
        self.follow.borrow_mut().take();
        self.meta_label.borrow_mut().take();
        self.pub_time_text.borrow_mut().clear();
        self.detach_interactions();
        self.spinner.set_spinning(true);
        self.stack.set_visible_child_name("loading");
        let client = self.client.clone();
        let article = self.article.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.article(&article).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.generation.get() != generation {
                return;
            }
            this.spinner.set_spinning(false);
            match result {
                Ok(Ok(detail)) => this.show_detail(detail),
                Ok(Err(bili_api::Error::NotArticle { dyn_id })) => this.redirect_to_dynamic(dyn_id),
                Ok(Err(bili_api::Error::Unsupported { .. })) => {
                    this.show_error("暂不支持查看此专栏", None, false);
                }
                Ok(Err(e)) => this.show_error("加载失败", Some(&e.to_string()), true),
                Err(e) => this.show_error("加载失败", Some(&format!("article join: {e}")), true),
            }
        });
    }

    fn show_error(&self, title: &str, description: Option<&str>, retry: bool) {
        self.status.set_title(title);
        self.status.set_icon_name(Some(if retry {
            crate::icons::CLOUD_OFF
        } else {
            crate::icons::BLOCK
        }));
        self.status.set_description(description);
        self.retry_btn.set_visible(retry);
        self.stack.set_visible_child_name("error");
    }

    /// An `opus/N` link that is a plain dynamic: replace this page with the
    /// dynamic detail page. Only while this page is the one on screen —
    /// otherwise the dynamic would be pushed onto whatever the user moved
    /// to; then the page just says what it is.
    fn redirect_to_dynamic(self: &Rc<Self>, dyn_id: String) {
        let nav = self
            .nav_page
            .ancestor(adw::NavigationView::static_type())
            .and_downcast::<adw::NavigationView>();
        let on_screen = nav.as_ref().is_some_and(|nav| {
            nav.is_mapped() && nav.visible_page().as_ref() == Some(&self.nav_page)
        });
        tracing::debug!(on_screen, "article link is a plain dynamic");
        let Some(nav) = nav.filter(|_| on_screen) else {
            self.show_error("这是一条图文动态", Some("返回后从动态列表打开"), false);
            return;
        };
        // Pop first (the shell tears this page down on `popped`), then
        // push the dynamic onto the same, still visible, navigation view.
        let open_dynamic = Rc::clone(&self.hooks.open_dynamic);
        nav.pop();
        open_dynamic(dyn_id);
    }

    fn show_detail(self: &Rc<Self>, detail: ArticleDetail) {
        self.follow.borrow_mut().take();
        self.meta_label.borrow_mut().take();
        self.pub_time_text.borrow_mut().clear();
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        if !detail.title.trim().is_empty() {
            let title = gtk4::Label::builder()
                .label(&detail.title)
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .selectable(true)
                .xalign(0.0)
                .margin_bottom(16)
                .css_classes([theme::ARTICLE_TITLE])
                .build();
            self.body.append(&title);
        }
        self.body.append(&self.author_row(&detail));

        if let Some(col) = detail
            .collection
            .as_ref()
            .filter(|c| !c.name.trim().is_empty())
        {
            let on_open = (col.id > 0).then(|| {
                let open = Rc::clone(&self.hooks.open_article_list);
                let id = col.id;
                let name = col.name.trim().to_owned();
                let cv = detail.cv;
                Rc::new(move || open(id, name.clone(), cv)) as Rc<dyn Fn()>
            });
            self.body.append(&collection_row(col, on_open));
        }

        self.lazy.clear();
        let top: Vec<DynPic> = detail.top.iter().cloned().collect();
        let on_open: dyn_pics::OpenFn = {
            let weak = Rc::downgrade(self);
            Rc::new(move |index| {
                if let Some(this) = weak.upgrade() {
                    let pics = Rc::clone(&this.pics.borrow());
                    this.viewer.open(pics, index);
                }
            })
        };
        if let Some(top_pic) = detail.top.as_ref() {
            let top_widget = article_render::build_single_pic(
                top_pic,
                &self.cache,
                &self.generation,
                &self.lazy,
                on_open.clone(),
            );
            top_widget.set_margin_top(16);
            top_widget.set_margin_bottom(24);
            self.body.append(&top_widget);
        }

        let ctx = BodyCtx {
            client: self.client.clone(),
            cache: Rc::clone(&self.cache),
            generation: Rc::clone(&self.generation),
            lazy: Rc::clone(&self.lazy),
            on_link: {
                let weak = Rc::downgrade(self);
                Rc::new(move |target| {
                    if let Some(this) = weak.upgrade() {
                        this.follow_link(target);
                    }
                })
            },
            on_open_pic: on_open,
            tab_open: self.hooks.tab_open.clone(),
        };
        let rendered = article_render::render(&detail.paras, &ctx, top.len());
        if detail.top.is_none() {
            rendered.widget.set_margin_top(24);
        }
        self.body.append(&rendered.widget);
        let mut pics = top;
        pics.extend(rendered.pics);
        *self.pics.borrow_mut() = Rc::from(pics);
        *self.labels.borrow_mut() = rendered.labels;

        if let Some(text) = detail.copyright.as_deref()
            && let Some(widget) = copyright_block(text)
        {
            self.body.append(&widget);
        }
        self.body.append(&self.interact_slot);
        // An empty opus id (fallback article) gets a fresh, unshared state;
        // the bar keeps like / favourite / forward insensitive then.
        self.interact.reset(&detail);
        self.bar.set_article(detail.cv, &detail.opus_id);
        self.bar
            .bind(self.dyn_store.state(&detail.opus_id, &detail.stat));
        self.interact_slot.set_visible(true);

        // Target first, then restart: the panel reads the target when it
        // loads (now if already mapped, otherwise on its first map).
        self.host.target.set(detail.comment);
        if let Some(panel) = self.comments.borrow().clone() {
            panel.reload_target();
            if let Some(anchor) = self.anchor.take() {
                panel.open_anchor(anchor);
            }
        }
        self.stack.set_visible_child_name("content");
        // The new body's first pictures: once it has been laid out.
        self.lazy.schedule();
    }

    fn update_view_count(&self, view: u64) {
        let Some(label) = self.meta_label.borrow().as_ref().and_then(|w| w.upgrade()) else {
            return;
        };
        let text = format_author_meta(&self.pub_time_text.borrow(), view);
        label.set_label(&text);
        label.set_visible(!text.is_empty());
    }

    /// A body link / card: play a video, or stack another article.
    fn follow_link(self: &Rc<Self>, target: LinkTarget) {
        match target {
            LinkTarget::Video(id) => {
                let input = match id {
                    VideoId::Bvid(bvid) => bvid,
                    VideoId::Aid(aid) => format!("av{aid}"),
                };
                self.start_open(input);
            }
            LinkTarget::Article(article) => {
                // Bind first: the shell pushes a page synchronously.
                let open = Rc::clone(&self.hooks.open_article);
                open(article);
            }
        }
    }

    /// `vod::prepare` on tokio with a header spinner; success hands the
    /// stream to the shell (pushes the player page). One at a time.
    fn start_open(self: &Rc<Self>, input: String) {
        if self.torn_down() || self.opening.get() {
            return;
        }
        self.set_opening(true);
        let req = VodRequest::in_app(input);
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::open_timing::begin();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { vod::prepare_on(client, &req).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.opening.get() {
                return; // torn down meanwhile
            }
            this.set_opening(false);
            match result {
                Ok(Ok(prepared)) => {
                    let open = Rc::clone(&this.hooks.open_prepared);
                    if let Err(e) = open(prepared) {
                        tracing::error!(error = %e, "cannot open player page");
                        this.host.toast(&format!("{e:#}"));
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "vod prepare failed");
                    this.host.toast(&format!("{e:#}"));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "vod prepare join failed");
                    this.host.toast("后台任务失败");
                }
            }
        });
    }

    fn set_opening(&self, opening: bool) {
        self.opening.set(opening);
        self.open_spinner.set_visible(opening);
        self.open_spinner.set_spinning(opening);
    }

    fn author_row(self: &Rc<Self>, detail: &ArticleDetail) -> gtk4::Widget {
        let author = &detail.author;
        let avatar = adw::Avatar::new(40, Some(&author.name), true);
        let name = gtk4::Label::builder()
            .label(&author.name)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes([theme::ARTICLE_AUTHOR_NAME])
            .build();
        let pub_time = article_time(&detail.pub_time, author.pub_ts);
        let meta_text = format_author_meta(&pub_time, 0);
        let meta = gtk4::Label::builder()
            .label(&meta_text)
            .visible(!meta_text.is_empty())
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build();
        *self.pub_time_text.borrow_mut() = pub_time;
        *self.meta_label.borrow_mut() = Some(meta.downgrade());

        let lines = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .valign(gtk4::Align::Center)
            .hexpand(true)
            .build();
        lines.append(&name);
        lines.append(&meta);

        let author_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(12)
            .hexpand(true)
            .css_classes([theme::ARTICLE_AUTHOR])
            .build();
        author_box.append(&avatar);
        author_box.append(&lines);

        if !author.face.is_empty() {
            let url = crate::cover_cache::avatar_url(&author.face);
            let weak = avatar.downgrade();
            let generation = Rc::downgrade(&self.generation);
            let built = self.generation.get();
            self.cache.request_once(&url, move |texture| {
                if generation.upgrade().map(|g| g.get()) != Some(built) {
                    return;
                }
                if let (Some(avatar), Some(texture)) = (weak.upgrade(), texture) {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
            });
        }
        if author.mid > 0 {
            author_box.set_cursor_from_name(Some("pointer"));
            let click = gtk4::GestureClick::new();
            let weak = Rc::downgrade(self);
            let (mid, uname) = (author.mid, author.name.clone());
            click.connect_released(move |gesture, _, _, _| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(this) = weak.upgrade() {
                    (this.hooks.open_space)(mid, uname.clone());
                }
            });
            author_box.add_controller(click);
        }

        let row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(12)
            .valign(gtk4::Align::Center)
            .build();
        row.append(&author_box);

        if shows_author_follow(author.mid, self.own_mid) {
            let content = crate::follow_button::follow_content();
            let btn = gtk4::Button::builder()
                .child(&content)
                .valign(gtk4::Align::Center)
                .css_classes(["pill", theme::ARTICLE_FOLLOW_BTN])
                .build();
            let toasts = self.host.toasts.clone();
            let follow = FollowButton::attach_with_icons(
                btn,
                content,
                self.client.clone(),
                author.mid,
                Rc::new(move |msg: &str| crate::toasts::show(&toasts, msg)),
                None,
            );
            row.append(follow.button());
            *self.follow.borrow_mut() = Some(follow);
        }

        row.upcast()
    }
}

/// Collection strip shown directly under the author row: clickable button with
/// a trailing chevron when `col.id > 0`, non-clickable container otherwise.
fn collection_row(col: &ArticleCollection, on_open: Option<Rc<dyn Fn()>>) -> gtk4::Widget {
    let row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .build();
    let icon = gtk4::Image::builder()
        .icon_name(crate::icons::BOOK)
        .pixel_size(16)
        .valign(gtk4::Align::Center)
        .css_classes(["dim-label"])
        .build();
    let mut markup =
        String::from("<span fgalpha=\"65%\">收录于文集 · </span><span weight=\"600\">");
    push_escaped(&mut markup, col.name.trim());
    markup.push_str("</span>");
    let title = gtk4::Label::builder()
        .use_markup(true)
        .label(&markup)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();
    row.append(&icon);
    row.append(&title);
    let count_text = format_collection_count(&col.count);
    if !count_text.is_empty() {
        let count = gtk4::Label::builder()
            .label(&count_text)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Center)
            .single_line_mode(true)
            .css_classes(["dim-label"])
            .build();
        row.append(&count);
    }
    if col.id > 0
        && let Some(on_open) = on_open
    {
        let arrow = gtk4::Image::builder()
            .icon_name(crate::icons::CHEVRON_RIGHT)
            .pixel_size(16)
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label"])
            .build();
        row.append(&arrow);
        let btn = gtk4::Button::builder()
            .child(&row)
            .margin_top(16)
            .css_classes([
                "flat",
                theme::ARTICLE_COLLECTION,
                theme::ARTICLE_COLLECTION_CLICKABLE,
            ])
            .build();
        btn.set_cursor_from_name(Some("pointer"));
        btn.connect_clicked(move |_| on_open());
        btn.upcast()
    } else {
        row.set_margin_top(16);
        row.add_css_class(theme::ARTICLE_COLLECTION);
        row.upcast()
    }
}

/// Copyright notice lines at the end of the body, each prefixed with a 12 px
/// symbolic icon.
fn copyright_block(text: &str) -> Option<gtk4::Widget> {
    let lines = split_copyright_lines(text);
    if lines.is_empty() {
        return None;
    }
    let column = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .margin_top(32)
        .build();
    for line in lines {
        let icon_name = if line.contains("原创") {
            crate::icons::VERIFIED_USER
        } else {
            crate::icons::INFO
        };
        let row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .build();
        let icon = gtk4::Image::builder()
            .icon_name(icon_name)
            .pixel_size(12)
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label"])
            .build();
        let label = gtk4::Label::builder()
            .label(line)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build();
        row.append(&icon);
        row.append(&label);
        column.append(&row);
    }
    Some(column.upcast())
}

/// Apply the default split position once the paned has been allocated
/// (one-shot idle, no timers or tick callbacks).
fn schedule_paned_position(paned: &gtk4::Paned, positioned: Option<Rc<Cell<bool>>>) {
    let weak = paned.downgrade();
    glib::idle_add_local_once(move || {
        let Some(paned) = weak.upgrade() else {
            return;
        };
        if !paned.is_mapped() {
            return;
        }
        if let Some(pos) =
            default_paned_position(paned.orientation(), paned.width(), paned.height())
        {
            paned.set_position(pos);
            if let Some(flag) = positioned {
                flag.set(true);
            }
        }
    });
}

/// Default `Paned` divider position: side-by-side reserves 400 px for
/// comments (body floor 320 px); stacked reserves 300 px (body floor 200 px).
fn default_paned_position(orientation: gtk4::Orientation, width: i32, height: i32) -> Option<i32> {
    match orientation {
        gtk4::Orientation::Horizontal => {
            (width > 0).then(|| (width - COMMENTS_DEFAULT_WIDTH).max(BODY_MIN_WIDTH))
        }
        gtk4::Orientation::Vertical => {
            (height > 0).then(|| (height - COMMENTS_DEFAULT_HEIGHT).max(BODY_MIN_HEIGHT))
        }
        _ => None,
    }
}

/// Whether the author row shows a follow button (`mid <= 0` or own article
/// hides it).
fn shows_author_follow(author_mid: i64, own_mid: i64) -> bool {
    author_mid > 0 && author_mid != own_mid
}

/// Author subtitle line: publish time and (when known) read count.
fn format_author_meta(time: &str, view: u64) -> String {
    let time = time.trim();
    let views = (view > 0).then(|| format!("{}阅读", format_views(view)));
    match (time.is_empty(), views) {
        (false, Some(v)) => format!("{time} · {v}"),
        (false, None) => time.to_owned(),
        (true, Some(v)) => v,
        (true, None) => String::new(),
    }
}

/// Normalize a collection article count (`"5篇"` / `"5"` → `"共 5 篇"`;
/// strings already starting with `"共"` stay intact; blank stays empty).
fn format_collection_count(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return String::new();
    }
    if text.starts_with('共') {
        return text.to_owned();
    }
    let num = text.strip_suffix('篇').unwrap_or(text).trim();
    if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
        return format!("共 {num} 篇");
    }
    text.to_owned()
}

/// Split a copyright notice by newlines or Chinese commas into trimmed
/// non-empty lines.
fn split_copyright_lines(text: &str) -> Vec<&str> {
    text.split(['\n', '，'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// The server's publish-time text (`"2025年04月16日 15:52"`, `"编辑于 …"`);
/// fallback articles have none, so format `pub_ts` (local
/// `YYYY-MM-DD HH:MM`). Empty when neither is known.
fn article_time(pub_time: &str, pub_ts: i64) -> String {
    let text = pub_time.trim();
    if !text.is_empty() {
        return text.to_owned();
    }
    if pub_ts > 0
        && let Some(s) = glib::DateTime::from_unix_local(pub_ts)
            .ok()
            .and_then(|d| d.format("%Y-%m-%d %H:%M").ok())
    {
        return s.to_string();
    }
    String::new()
}

/// Navigation tag id part: `cv<N>` or the opus id.
pub fn tag_id(article: &ArticleRef) -> String {
    match article {
        ArticleRef::Cv(cv) => format!("cv{cv}"),
        ArticleRef::Opus(id) => id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link_open::LinkHooks;
    use crate::widgets::article_embed_card::ArticleEmbedCard;

    #[test]
    fn article_time_prefers_server_text() {
        assert_eq!(
            article_time("编辑于 2025年01月15日 19:06", 1),
            "编辑于 2025年01月15日 19:06"
        );
        assert_eq!(article_time("  ", 0), "");
        assert_eq!(article_time("", 0), "");
        let formatted = article_time("", 1_700_000_000);
        assert_eq!(formatted.len(), "2023-11-14 22:13".len(), "{formatted}");
        assert!(formatted.starts_with("2023-11-1"), "{formatted}");
    }

    #[test]
    fn tag_ids() {
        assert_eq!(tag_id(&ArticleRef::Cv(2)), "cv2");
        assert_eq!(tag_id(&ArticleRef::Opus("1056".into())), "1056");
    }

    #[test]
    fn format_author_meta_joins_time_and_views() {
        assert_eq!(
            format_author_meta("编辑于 2025年01月15日 19:06", 18_000),
            "编辑于 2025年01月15日 19:06 · 1.8万阅读"
        );
        assert_eq!(
            format_author_meta("2025年04月16日 15:52", 0),
            "2025年04月16日 15:52"
        );
        assert_eq!(format_author_meta("  ", 952), "952阅读");
        assert_eq!(format_author_meta("", 0), "");
    }

    #[test]
    fn format_collection_count_normalizes_variants() {
        assert_eq!(format_collection_count(""), "");
        assert_eq!(format_collection_count("   "), "");
        assert_eq!(format_collection_count("5篇"), "共 5 篇");
        assert_eq!(format_collection_count("5"), "共 5 篇");
        assert_eq!(format_collection_count(" 12 篇 "), "共 12 篇");
        assert_eq!(format_collection_count("共 5 篇"), "共 5 篇");
        assert_eq!(format_collection_count("共5篇"), "共5篇");
        assert_eq!(format_collection_count("连载中"), "连载中");
    }

    #[test]
    fn split_copyright_lines_splits_comma_and_newline() {
        assert_eq!(
            split_copyright_lines("本文为我原创，未经授权禁止转载"),
            vec!["本文为我原创", "未经授权禁止转载"]
        );
        assert_eq!(
            split_copyright_lines("禁止转载\n来源：官方"),
            vec!["禁止转载", "来源：官方"]
        );
        assert_eq!(
            split_copyright_lines("  本文为我原创 ， \n ， 禁止转载  "),
            vec!["本文为我原创", "禁止转载"]
        );
        assert!(split_copyright_lines("  \n ， ").is_empty());
    }

    #[test]
    fn shows_author_follow_hides_invalid_and_self() {
        assert!(shows_author_follow(42, 0));
        assert!(shows_author_follow(42, 999));
        assert!(!shows_author_follow(999, 999));
        assert!(!shows_author_follow(0, 0));
        assert!(!shows_author_follow(0, 999));
        assert!(!shows_author_follow(-5, 999));
    }

    #[test]
    fn default_paned_position_clamps_both_orientations() {
        assert_eq!(
            default_paned_position(gtk4::Orientation::Horizontal, 1200, 800),
            Some(800)
        );
        assert_eq!(
            default_paned_position(gtk4::Orientation::Horizontal, 600, 800),
            Some(320)
        );
        assert_eq!(
            default_paned_position(gtk4::Orientation::Horizontal, 0, 800),
            None
        );
        assert_eq!(
            default_paned_position(gtk4::Orientation::Vertical, 700, 900),
            Some(600)
        );
        assert_eq!(
            default_paned_position(gtk4::Orientation::Vertical, 700, 400),
            Some(200)
        );
        assert_eq!(
            default_paned_position(gtk4::Orientation::Vertical, 700, 0),
            None
        );
    }

    fn drain() {
        let ctx = glib::MainContext::default();
        while ctx.pending() {
            ctx.iteration(false);
        }
    }

    fn walk(root: &gtk4::Widget, out: &mut Vec<gtk4::Widget>) {
        out.push(root.clone());
        let mut child = root.first_child();
        while let Some(c) = child {
            walk(&c, out);
            child = c.next_sibling();
        }
    }

    fn direct_children(parent: &impl IsA<gtk4::Widget>) -> Vec<gtk4::Widget> {
        let mut out = Vec::new();
        let mut child = parent.upcast_ref().first_child();
        while let Some(c) = child {
            out.push(c.clone());
            child = c.next_sibling();
        }
        out
    }

    fn sample_pic(n: usize) -> bili_api::ArticlePic {
        bili_api::ArticlePic {
            pic: DynPic {
                url: format!("https://i0.hdslb.com/bfs/article/sample-{n}.jpg"),
                width: 800,
                height: 600,
            },
            caption: String::new(),
            warning: String::new(),
        }
    }

    fn sample_detail(author_mid: i64) -> ArticleDetail {
        use bili_api::{
            Align, ArticleCard, ArticlePara, ArticleSpan, AuthorColor, DynAuthor, DynStat,
            FontLevel, Rgba, WordStyle,
        };
        ArticleDetail {
            cv: 0,
            opus_id: "1056789".into(),
            title: "专栏排版测试".into(),
            author: DynAuthor {
                mid: author_mid,
                name: "测试作者".into(),
                ..DynAuthor::default()
            },
            pub_time: "编辑于 2025年01月15日 19:06".into(),
            top: Some(DynPic {
                url: "https://i0.hdslb.com/bfs/article/top.jpg".into(),
                width: 1200,
                height: 675,
            }),
            collection: Some(ArticleCollection {
                id: 326_286,
                name: "系统工程笔记".into(),
                count: "5篇".into(),
            }),
            copyright: Some("本文为我原创，未经授权禁止转载".into()),
            paras: vec![
                ArticlePara::Heading {
                    level: 1,
                    nodes: vec![ArticleSpan::Word {
                        text: "一级标题".into(),
                        style: WordStyle::default(),
                    }],
                    align: Align::Left,
                },
                ArticlePara::Text {
                    nodes: vec![
                        ArticleSpan::Word {
                            text: "主题色正文".into(),
                            style: WordStyle {
                                font_level: FontLevel::Regular,
                                color: Some(AuthorColor::Theme {
                                    light: Some(Rgba {
                                        r: 0x2F,
                                        g: 0x32,
                                        b: 0x38,
                                        a: 255,
                                    }),
                                    alpha: 255,
                                }),
                                dark_color: Some(Rgba {
                                    r: 0xD0,
                                    g: 0xD3,
                                    b: 0xD7,
                                    a: 255,
                                }),
                                ..WordStyle::default()
                            },
                        },
                        ArticleSpan::Word {
                            text: "小字".into(),
                            style: WordStyle {
                                font_level: FontLevel::Small,
                                ..WordStyle::default()
                            },
                        },
                    ],
                    align: Align::Left,
                    indent: 0,
                },
                ArticlePara::Pics {
                    pics: vec![bili_api::ArticlePic {
                        pic: DynPic {
                            url: "https://i0.hdslb.com/bfs/article/single.jpg".into(),
                            width: 1000,
                            height: 500,
                        },
                        caption: "单图图注".into(),
                        warning: "该内容疑似人工智能生成".into(),
                    }],
                    gallery: false,
                },
                ArticlePara::Pics {
                    pics: (1..=4).map(sample_pic).collect(),
                    gallery: true,
                },
                ArticlePara::Pics {
                    pics: (5..=7).map(sample_pic).collect(),
                    gallery: true,
                },
                ArticlePara::Card(ArticleCard::Video {
                    bvid: "BV1xx411c7mD".into(),
                    title: "嵌入视频卡".into(),
                    cover: String::new(),
                    desc: String::new(),
                    duration: "03:20".into(),
                    author: "视频作者".into(),
                    play: "1.2万".into(),
                    danmaku: "300".into(),
                }),
                ArticlePara::Card(ArticleCard::Article {
                    opus_id: "2000001".into(),
                    title: "嵌入专栏卡".into(),
                    cover: None,
                    author: "专栏作者".into(),
                    view: "8千阅读".into(),
                }),
                ArticlePara::Text {
                    nodes: vec![ArticleSpan::Formula {
                        latex: "E = mc^2".into(),
                    }],
                    align: Align::Center,
                    indent: 0,
                },
                ArticlePara::Text {
                    nodes: vec![ArticleSpan::Formula {
                        latex: "\\color{red} F = ma".into(),
                    }],
                    align: Align::Center,
                    indent: 0,
                },
            ],
            stat: DynStat {
                forward: 3,
                comment: 12,
                like: 88,
                liked: false,
            },
            coin_count: 10,
            fav_count: 25,
            comment: None,
        }
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn article_page_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        gtk4::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        theme::install();

        let style = adw::StyleManager::default();
        style.set_color_scheme(adw::ColorScheme::ForceLight);
        drain();

        let client = Client::new(bili_api::ClientConfig {
            persist_session: false,
            ..Default::default()
        })
        .expect("client");
        let cache = CoverCache::new(client.clone());
        let toasts = adw::ToastOverlay::new();
        let store = DynStateStore::new();
        let nav = adw::NavigationView::new();
        toasts.set_child(Some(&nav));
        let window = gtk4::Window::builder()
            .default_width(1200)
            .default_height(800)
            .child(&toasts)
            .build();
        let router = LinkRouter::new(
            client.clone(),
            &window,
            LinkHooks {
                open_space: Rc::new(|_, _| {}),
                open_search: Rc::new(|_| {}),
                open_dynamic: Rc::new(|_| {}),
                open_article: Rc::new(|_| {}),
                open_prepared: Rc::new(|_| Ok(())),
                open_live: Rc::new(|_| Ok(())),
                toast: Rc::new(|_| {}),
            },
        );
        let opened_lists: Rc<RefCell<Vec<(i64, String, u64)>>> = Rc::new(RefCell::new(Vec::new()));
        let page = ArticlePage::build(
            client,
            cache,
            toasts.clone(),
            Rc::clone(&store),
            999,
            ArticleRef::Opus("1056789".into()),
            "article-test",
            ArticleHooks {
                open_space: Rc::new(|_, _| {}),
                open_dynamic: Rc::new(|_| {}),
                open_prepared: Rc::new(|_| Ok(())),
                open_article: Rc::new(|_| {}),
                open_article_list: {
                    let opened_lists = Rc::clone(&opened_lists);
                    Rc::new(move |id, name, cv| opened_lists.borrow_mut().push((id, name, cv)))
                },
                router,
                tab_open: None,
            },
            false,
        );
        nav.add(page.nav_page());
        window.present();
        drain();

        // Loading hides header open_spinner.
        assert!(!page.open_spinner.is_visible());

        // Paned contract.
        assert!(page.paned.has_css_class(theme::DYN_PANED));
        assert!(!page.paned.is_wide_handle());
        assert!(page.paned.resizes_start_child());
        assert!(!page.paned.resizes_end_child());
        assert!(!page.paned.shrinks_start_child());
        assert!(!page.paned.shrinks_end_child());

        // Error state classes.
        page.show_error("加载失败", Some("err"), true);
        assert!(page.status.has_css_class(theme::STATUS_PAGE));
        assert!(page.retry_btn.has_css_class(theme::STATUS_PILL));
        assert!(page.retry_btn.is_visible());
        page.show_error("暂不支持", None, false);
        assert!(!page.retry_btn.is_visible());

        // Render another UP's article (author_mid 42 != own_mid 999).
        page.show_detail(sample_detail(42));
        drain();

        assert_eq!(page.body.margin_top(), 24);
        assert_eq!(page.body.margin_bottom(), 32);
        assert_eq!(page.body.margin_start(), 24);
        assert_eq!(page.body.margin_end(), 24);
        assert!(page.interact_slot.has_css_class(theme::ARTICLE_ACTIONS));

        // Header order: title -> author row -> collection row -> top image -> body -> copyright -> interact_slot.
        let top_children = direct_children(&page.body);
        assert_eq!(top_children.len(), 7, "expected 7 sections in body");
        assert!(top_children[0].has_css_class(theme::ARTICLE_TITLE));
        assert!(
            top_children[2].has_css_class(theme::ARTICLE_COLLECTION),
            "collection row sits directly under author row"
        );
        assert!(
            top_children[3].is::<gtk4::Overlay>(),
            "top image sits below collection row"
        );

        // Follow button present for another UP and styled at 32 px height.
        assert!(page.follow.borrow().is_some());
        let mut author_tree = Vec::new();
        walk(&top_children[1], &mut author_tree);
        let follow_btn = author_tree
            .iter()
            .find(|w| w.has_css_class(theme::ARTICLE_FOLLOW_BTN))
            .expect("follow button");
        assert!(
            author_tree
                .iter()
                .any(|w| w.has_css_class(theme::ARTICLE_AUTHOR))
        );
        let (min_h, nat_h, _, _) = follow_btn.measure(gtk4::Orientation::Vertical, -1);
        assert_eq!((min_h, nat_h), (32, 32), "follow pill height must be 32 px");
        if follow_btn.height() > 0 {
            assert_eq!(follow_btn.height(), 32);
        }

        // Paned default split reserves 400 px horizontally or 300 px vertically.
        if let Some(expected) = default_paned_position(
            page.paned.orientation(),
            page.paned.width(),
            page.paned.height(),
        ) {
            assert_eq!(page.paned.position(), expected);
        }

        // Collection row with id > 0 is a clickable button with trailing CHEVRON_RIGHT.
        let col_btn = top_children[2]
            .downcast_ref::<gtk4::Button>()
            .expect("collection row with id > 0 must be a Button");
        assert!(col_btn.has_css_class(theme::ARTICLE_COLLECTION_CLICKABLE));
        assert_eq!(
            col_btn.cursor().and_then(|c| c.name()).as_deref(),
            Some("pointer")
        );
        let mut col_tree = Vec::new();
        walk(&top_children[2], &mut col_tree);
        let col_texts: Vec<String> = col_tree
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk4::Label>().map(|l| l.text().into()))
            .collect();
        assert!(col_texts.iter().any(|t| t.contains("系统工程笔记")));
        assert!(col_texts.iter().any(|t| t == "共 5 篇"));
        assert!(
            col_tree.iter().any(|w| {
                w.downcast_ref::<gtk4::Image>()
                    .and_then(|i| i.icon_name())
                    .as_deref()
                    == Some(crate::icons::CHEVRON_RIGHT)
            }),
            "clickable collection row must show CHEVRON_RIGHT"
        );
        col_btn.emit_clicked();
        assert_eq!(
            *opened_lists.borrow(),
            vec![(326_286, "系统工程笔记".to_owned(), 0)]
        );

        // Collection row with id == 0 stays a non-clickable Box without arrow or pointer cursor.
        let non_click_col = collection_row(
            &ArticleCollection {
                id: 0,
                name: "无ID文集".into(),
                count: "2篇".into(),
            },
            None,
        );
        assert!(non_click_col.is::<gtk4::Box>());
        assert!(!non_click_col.has_css_class(theme::ARTICLE_COLLECTION_CLICKABLE));
        assert!(non_click_col.cursor().is_none());
        let mut non_click_tree = Vec::new();
        walk(&non_click_col, &mut non_click_tree);
        assert!(
            !non_click_tree.iter().any(|w| {
                w.downcast_ref::<gtk4::Image>()
                    .and_then(|i| i.icon_name())
                    .as_deref()
                    == Some(crate::icons::CHEVRON_RIGHT)
            }),
            "non-clickable collection row must omit CHEVRON_RIGHT"
        );

        // Reading count updates meta_label in place via ArticleInteract subscription.
        let meta = page
            .meta_label
            .borrow()
            .as_ref()
            .and_then(|w| w.upgrade())
            .expect("meta label");
        assert_eq!(meta.text().as_str(), "编辑于 2025年01月15日 19:06");
        page.interact.apply_view_for_test(18_420);
        assert_eq!(
            meta.text().as_str(),
            "编辑于 2025年01月15日 19:06 · 1.8万阅读"
        );

        // Walk rendered body for placeholders, galleries, embed cards, labels & formulas.
        let mut body_tree = Vec::new();
        walk(page.body.upcast_ref(), &mut body_tree);

        // Static placeholder icons (top image + body single pic + 2 embed cards).
        let ph_icons: Vec<_> = body_tree
            .iter()
            .filter(|w| w.has_css_class(theme::ARTICLE_PIC_PH))
            .collect();
        assert_eq!(ph_icons.len(), 4);
        assert!(ph_icons.iter().all(|w| w.is_visible()));

        // Interaction bar has 4 article pill buttons and trailing MenuButton.
        let act_btns: Vec<_> = body_tree
            .iter()
            .filter(|w| w.has_css_class(theme::ARTICLE_ACT_BTN))
            .collect();
        assert_eq!(act_btns.len(), 4);
        let (act_min_h, act_nat_h, _, _) = act_btns[0].measure(gtk4::Orientation::Vertical, -1);
        assert_eq!(
            (act_min_h, act_nat_h),
            (36, 36),
            "article action pill height must be 36 px"
        );
        assert!(
            body_tree
                .iter()
                .any(|w| w.is::<gtk4::MenuButton>() && w.has_css_class(theme::ICON_BTN))
        );

        // Galleries: 4 images -> 2 columns, 3 images -> 3 columns, with 6 px gallery class.
        let grids: Vec<gtk4::Grid> = body_tree
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk4::Grid>().cloned())
            .collect();
        assert_eq!(grids.len(), 2);
        assert!(
            grids
                .iter()
                .all(|g| g.has_css_class(theme::ARTICLE_GALLERY))
        );
        let max_col = |grid: &gtk4::Grid| -> i32 {
            direct_children(grid)
                .iter()
                .map(|c| grid.query_child(c).0)
                .max()
                .unwrap_or(-1)
        };
        assert_eq!(
            max_col(&grids[0]),
            1,
            "4-pic gallery uses 2 columns (0..=1)"
        );
        assert_eq!(
            max_col(&grids[1]),
            2,
            "3-pic gallery uses 3 columns (0..=2)"
        );

        // Embedded cards (video + article) use ArticleEmbedCard.
        let embeds: Vec<ArticleEmbedCard> = body_tree
            .iter()
            .filter_map(|w| w.downcast_ref::<ArticleEmbedCard>().cloned())
            .collect();
        assert_eq!(embeds.len(), 2);

        // Formula slots: apply monochrome and coloured textures and assert CSS classes.
        let formula_slots: Vec<gtk4::Box> = body_tree
            .iter()
            .filter_map(|w| {
                let b = w.downcast_ref::<gtk4::Box>()?;
                let first = b.first_child()?.downcast::<gtk4::Label>().ok()?;
                first.has_css_class("monospace").then(|| b.clone())
            })
            .collect();
        assert_eq!(formula_slots.len(), 2);
        let tex = gtk4::gdk::MemoryTexture::new(
            1,
            1,
            gtk4::gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[0, 0, 0, 255]),
            4,
        )
        .upcast::<gtk4::gdk::Texture>();
        let mono_svg = br#"<svg><path fill="currentColor" d="M0 0"/></svg>"#;
        let color_svg = br#"<svg><path fill="red" d="M0 0"/></svg>"#;
        assert!(!article_render::is_colored_formula_svg(mono_svg));
        assert!(article_render::is_colored_formula_svg(color_svg));
        article_render::apply_formula_picture(&formula_slots[0], &tex, false);
        article_render::apply_formula_picture(&formula_slots[1], &tex, true);
        let mono_pic = formula_slots[0]
            .first_child()
            .and_downcast::<gtk4::Picture>()
            .expect("monochrome formula picture");
        assert!(mono_pic.has_css_class(theme::ARTICLE_FORMULA_INVERT));
        assert!(!formula_slots[0].has_css_class(theme::ARTICLE_FORMULA_COLORED));
        assert!(formula_slots[1].has_css_class(theme::ARTICLE_FORMULA_COLORED));

        // Dark mode switch updates markup in place without rebuilding the body label.
        let body_label = body_tree
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk4::Label>().cloned())
            .find(|l| l.has_css_class(theme::ARTICLE_BODY) && l.text().contains("主题色正文"))
            .expect("body text label");
        assert!(body_label.label().contains("#2f3238"));
        style.set_color_scheme(adw::ColorScheme::ForceDark);
        drain();
        assert!(
            body_label.parent().is_some(),
            "label must stay mounted (not rebuilt)"
        );
        assert!(body_label.label().contains("#d0d3d7"));
        style.set_color_scheme(adw::ColorScheme::ForceLight);
        drain();
        assert!(body_label.label().contains("#2f3238"));
        style.set_color_scheme(adw::ColorScheme::Default);
        drain();

        // Own article (author_mid == own_mid 999) hides the follow button.
        page.show_detail(sample_detail(999));
        drain();
        assert!(page.follow.borrow().is_none());
        let mut own_author_tree = Vec::new();
        walk(&direct_children(&page.body)[1], &mut own_author_tree);
        assert!(
            !own_author_tree
                .iter()
                .any(|w| w.has_css_class(theme::ARTICLE_FOLLOW_BTN))
        );

        // Teardown cleans up all subscriptions / handles (idempotent) and leaves no Rc cycle.
        page.teardown();
        page.teardown();
        assert!(page.follow.borrow().is_none());
        assert!(page.labels.borrow().is_empty());
        assert!(page.dark_handler.borrow().is_none());
        assert!(page.comments.borrow().is_none());
        assert!(page.view_sub.borrow().is_none());
        assert!(page.meta_label.borrow().is_none());

        window.close();
        drain();
        let weak_page = Rc::downgrade(&page);
        drop(page);
        drop(window);
        drop(toasts);
        drop(nav);
        drain();
        assert!(
            weak_page.upgrade().is_none(),
            "ArticlePage callbacks must not form an Rc cycle"
        );
    }
}
