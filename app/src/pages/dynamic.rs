//! Picture / text / forward dynamic detail page: author, title, rich-text
//! body (`ReplyText`: emoji images, clickable @ / links,「复制正文」menu), thumbnails (with the in-page image viewer), a forward's original
//! block, and a comments column.
//!
//! Ownership: the shell's `dynamic_pages` slot is the only strong owner of
//! [`DynPage`]. The page owns the comments panel, which owns its small
//! [`DynCommentsHost`] (no reference back to the page). Every widget and
//! async callback holds a `Weak<DynPage>` and compares `generation` (or,
//! for [`DynPage::start_open`], the `opening` flag `teardown` clears).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{ArticleRef, Client, DynDetail, DynForward, DynPic, ReplyTarget, ThreadAnchor};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::dyn_interact::{DynActions, DynState, DynStateStore, RepostTarget};
use crate::feed_model::{DynAction, orig_action};
use crate::link_open::{LinkFn, LinkRouter, RichLink};
use crate::panels::Panel;
use crate::panels::comments::{CommentsHost, CommentsPanel};
use crate::rich_text;
use crate::runtime;
use crate::vod::{self, VodRequest};
use crate::widgets::dyn_action_row::DynActionRow;
use crate::widgets::dyn_orig_block::DynOrigBlock;
use crate::widgets::dyn_pics;
use crate::widgets::image_viewer::ImageViewer;
use crate::widgets::reply_composer::BackGuard;
use crate::widgets::reply_text::ReplyText;
use crate::widgets::stats_row::local_now;

/// Below this logical window width the two columns stack vertically.
const NARROW_BREAKPOINT: &str = "max-width: 859px";

/// Shell callbacks the page needs (all weak on the shell side). Everything
/// but `open_space` serves a forward's original block.
pub struct DynHooks {
    pub open_space: Rc<dyn Fn(i64, String)>,
    /// Another picture / text / forward dynamic's detail page.
    pub open_dynamic: Rc<dyn Fn(String)>,
    pub open_article: Rc<dyn Fn(ArticleRef)>,
    /// A favourite folder's contents (medialist original).
    pub open_fav: Rc<dyn Fn(i64, String)>,
    /// A video original resolved to a playable stream.
    pub open_prepared: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>,
    /// A live-room original resolved to a session.
    pub open_live: Rc<dyn Fn(crate::live::LiveSession) -> anyhow::Result<()>>,
    /// Body and comment @ / links.
    pub router: Rc<LinkRouter>,
    pub tab_open: Option<crate::tab_open::TabOpenHooks>,
}

/// Comments panel host for a dynamic: the target arrives with the detail
/// response. Shares the page's generation counter.
struct DynCommentsHost {
    client: Client,
    cache: Rc<CoverCache>,
    toasts: adw::ToastOverlay,
    generation: Rc<Cell<u32>>,
    target: Cell<Option<ReplyTarget>>,
    open_space: Rc<dyn Fn(i64, String)>,
    router: Rc<LinkRouter>,
    tab_open: Option<crate::tab_open::TabOpenHooks>,
}

impl CommentsHost for DynCommentsHost {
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

pub struct DynPage {
    nav_page: adw::NavigationPage,
    client: Client,
    cache: Rc<CoverCache>,
    dyn_id: String,
    /// Bumped by every `load` and by `teardown`; shared with the comments
    /// host and the thumbnails.
    generation: Rc<Cell<u32>>,
    stack: gtk4::Stack,
    spinner: gtk4::Spinner,
    status: adw::StatusPage,
    retry_btn: gtk4::Button,
    /// Left column body (author … counts); refilled on each success.
    body: gtk4::Box,
    host: Rc<DynCommentsHost>,
    /// Dropped by `teardown`: the panel's model is left idle, and nothing
    /// may restart it after the page is popped.
    comments: RefCell<Option<Rc<CommentsPanel>>>,
    viewer: Rc<ImageViewer>,
    /// The viewer's pictures: the post's own, or a forward's original's.
    pics: RefCell<Rc<[DynPic]>>,
    hooks: DynHooks,
    /// A forward's original is being prepared (`vod::prepare_input_on`):
    /// ignore more clicks. Cleared by `teardown` (late results dropped).
    opening: Cell<bool>,
    /// Header spinner while an original is being prepared.
    open_spinner: gtk4::Spinner,
    /// Like / forward buttons under the body; bound on each success.
    action_row: DynActionRow,
    dyn_store: Rc<DynStateStore>,
    actions: Rc<DynActions>,
    /// This page's hold on the shared state (released by `teardown`).
    state: RefCell<Option<DynState>>,
    /// A message's comment thread, expanded once the first load sets the
    /// comments target; then (or on teardown) cleared.
    anchor: Cell<Option<ThreadAnchor>>,
}

impl DynPage {
    /// Build the page and fire the detail request. `tag` must be unique in
    /// the navigation view (the same dynamic can be stacked twice).
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        dyn_store: Rc<DynStateStore>,
        dyn_id: String,
        tag: &str,
        hooks: DynHooks,
    ) -> Rc<Self> {
        let generation = Rc::new(Cell::new(0u32));
        let actions = DynActions::new(client.clone(), &toasts);
        let action_row = DynActionRow::new_detail();
        let host = Rc::new(DynCommentsHost {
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
            .css_classes([crate::theme::STATUS_PILL])
            .halign(gtk4::Align::Center)
            .build();
        let status = adw::StatusPage::builder().child(&retry_btn).build();
        status.add_css_class(crate::theme::STATUS_PAGE);

        // Content: left column (scrolls) | comments.
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(16)
            .margin_top(24)
            .margin_bottom(32)
            .margin_start(28)
            .margin_end(28)
            .css_classes([crate::theme::DYN_DETAIL])
            .build();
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
        let comments_widget = comments.widget();
        comments_widget.set_size_request(320, 200);
        let paned = gtk4::Paned::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .resize_start_child(true)
            .resize_end_child(true)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .start_child(&left)
            .end_child(&comments_widget)
            .build();
        paned.add_css_class(crate::theme::DYN_PANED);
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
            .title("动态")
            .child(&overlay)
            .build();

        let this = Rc::new(Self {
            nav_page,
            client,
            cache,
            dyn_id,
            generation,
            stack,
            spinner,
            status,
            retry_btn,
            body,
            host,
            comments: RefCell::new(Some(comments)),
            viewer,
            pics: RefCell::new(Rc::from(Vec::new())),
            hooks,
            opening: Cell::new(false),
            open_spinner,
            action_row,
            dyn_store,
            actions,
            state: RefCell::new(None),
            anchor: Cell::new(None),
        });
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
        this.load();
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

    /// The page was popped: drop late results (including an original being
    /// prepared), close the viewer and any repost dialog, stop the comments
    /// panel and release it, release the shared like / forward state.
    /// Idempotent.
    pub fn teardown(&self) {
        self.bump();
        self.set_opening(false);
        self.viewer.close();
        self.spinner.set_spinning(false);
        self.anchor.take();
        if let Some(panel) = self.comments.borrow_mut().take() {
            panel.teardown();
        }
        *self.pics.borrow_mut() = Rc::from(Vec::new());
        self.actions.close_dialog();
        self.action_row.unbind();
        self.state.borrow_mut().take();
    }

    fn bump(&self) -> u32 {
        let next = self.generation.get().wrapping_add(1);
        self.generation.set(next);
        next
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.opening.get()
            || self.spinner.is_spinning()
            || self.viewer.is_open()
            || self
                .state
                .borrow()
                .as_ref()
                .is_some_and(|state| state.like_busy() || state.repost_busy())
        {
            return;
        }
        self.load();
    }

    fn load(self: &Rc<Self>) {
        if self.comments.borrow().is_none() {
            return; // torn down
        }
        let generation = self.bump();
        self.spinner.set_spinning(true);
        self.stack.set_visible_child_name("loading");
        let client = self.client.clone();
        let dyn_id = self.dyn_id.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.dynamic_detail(&dyn_id).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.generation.get() != generation {
                return;
            }
            this.spinner.set_spinning(false);
            match result {
                Ok(Ok(detail)) => this.show_detail(detail),
                Ok(Err(bili_api::Error::Unsupported { .. })) => {
                    this.show_error("暂不支持查看此动态", None, false);
                }
                Ok(Err(e)) => this.show_error("加载失败", Some(&e.to_string()), true),
                Err(e) => this.show_error("加载失败", Some(&format!("dynamic join: {e}")), true),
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

    fn show_detail(self: &Rc<Self>, detail: DynDetail) {
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        let author = self.author_row(&detail);
        author.set_margin_start(12);
        author.set_margin_end(12);
        self.body.append(&author);
        if let Some(topic) = detail.topic.as_ref().filter(|t| !t.name.trim().is_empty()) {
            let btn =
                crate::widgets::dyn_content_view::build_topic_button(topic, self.link_handler());
            btn.set_margin_start(12);
            btn.set_margin_end(12);
            self.body.append(&btn);
        }
        if let Some(title) = detail.title.as_deref() {
            let label = gtk4::Label::builder()
                .label(title)
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .selectable(true)
                .xalign(0.0)
                .css_classes([crate::theme::DYN_DETAIL_TITLE])
                .build();
            label.set_margin_start(12);
            label.set_margin_end(12);
            self.body.append(&label);
        }
        if !detail.nodes.is_empty() {
            let text = self.body_text(&detail.nodes);
            text.set_margin_start(12);
            text.set_margin_end(12);
            self.body.append(&text);
        }
        if detail.truncated {
            let more = gtk4::Label::builder()
                .label("正文未完整显示")
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .build();
            more.set_margin_start(12);
            more.set_margin_end(12);
            self.body.append(&more);
        }
        let pics: Rc<[DynPic]> = Rc::from(detail.pics);
        *self.pics.borrow_mut() = Rc::clone(&pics);
        let on_open: dyn_pics::OpenFn = {
            let weak = Rc::downgrade(self);
            Rc::new(move |index| {
                if let Some(this) = weak.upgrade() {
                    let pics = Rc::clone(&this.pics.borrow());
                    this.viewer.open(pics, index);
                }
            })
        };
        if let Some(grid) = dyn_pics::build(&pics, &self.cache, &self.generation, on_open) {
            grid.set_margin_start(12);
            grid.set_margin_end(12);
            self.body.append(&grid);
        }
        // A forward's original (its pictures replace the post's own, which
        // a forward never has); reposting a forward chains its comment.
        let target = match &detail.forward {
            Some(forward) => {
                let block = self.orig_block(forward);
                block.set_margin_start(12);
                block.set_margin_end(12);
                self.body.append(&block);
                RepostTarget::forward_chain(&detail.author, &detail.nodes)
            }
            None => RepostTarget::default(),
        };
        let state = self.dyn_store.state(&self.dyn_id, &detail.stat);
        self.action_row.bind(
            &state,
            detail.stat.comment,
            Some(Rc::clone(&self.actions)),
            target,
        );
        self.action_row.set_margin_start(0);
        self.action_row.set_margin_end(12);
        *self.state.borrow_mut() = Some(state);
        self.body.append(&self.action_row);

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
    }

    /// Link handler for the detail body, topic tag and forwarded original:
    /// `VIEW_PICTURE` opens the page's own image viewer; everything else goes
    /// to `LinkRouter`.
    fn link_handler(self: &Rc<Self>) -> LinkFn {
        let weak = Rc::downgrade(self);
        let router = Rc::clone(&self.hooks.router);
        Rc::new(move |link: &RichLink| {
            if let RichLink::Open(bili_api::RichTarget::Pictures(pics)) = link {
                if !pics.is_empty()
                    && let Some(this) = weak.upgrade()
                {
                    this.viewer.open(Rc::from(pics.as_slice()), 0);
                }
                return;
            }
            router.open(link);
        })
    }

    /// The rich-text body (unfolded): emoji images, @ / links through the
    /// router, drag selection, and right click / long press「复制选中」/「复制正文」
    /// (the source text).
    fn body_text(self: &Rc<Self>, nodes: &[bili_api::RichNode]) -> gtk4::Widget {
        let text = ReplyText::new();
        text.add_css_class(crate::theme::DYN_DETAIL_BODY);
        text.set_line_height(Some(24));
        text.set_small_emote(22);
        text.set_cursor_from_name(Some("text"));
        text.set_cache(&self.cache);
        text.set_on_link(Some(self.link_handler()));
        text.set_spans(&rich_text::to_spans(nodes), "");

        // The holder parents the menu (a native child is not laid out) and
        // takes it along when the body is rebuilt.
        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        holder.append(&text);
        let menu = gtk4::gio::Menu::new();
        let copy_sel_item =
            gtk4::gio::MenuItem::new(Some("复制选中"), Some("dyn-body.copy-selection"));
        copy_sel_item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
        menu.append_item(&copy_sel_item);
        menu.append(Some("复制正文"), Some("dyn-body.copy"));
        let popover = gtk4::PopoverMenu::from_model(Some(&menu));
        popover.set_has_arrow(false);
        popover.set_halign(gtk4::Align::Start);
        popover.set_parent(&holder);
        let group = gtk4::gio::SimpleActionGroup::new();
        let copy_selection = gtk4::gio::SimpleAction::new("copy-selection", None);
        copy_selection.set_enabled(false);
        {
            let weak_text = text.downgrade();
            copy_selection.connect_activate(move |_, _| {
                if let Some(text) = weak_text.upgrade() {
                    text.copy_selection();
                }
            });
        }
        group.add_action(&copy_selection);
        let copy = gtk4::gio::SimpleAction::new("copy", None);
        {
            let source = rich_text::copy_text(nodes);
            let holder = holder.downgrade();
            copy.connect_activate(move |_, _| {
                if let Some(holder) = holder.upgrade() {
                    holder.clipboard().set_text(&source);
                }
            });
        }
        group.add_action(&copy);
        holder.insert_action_group("dyn-body", Some(&group));
        let popup = {
            let popover = popover.downgrade();
            let weak_text = text.downgrade();
            let weak_action = copy_selection.downgrade();
            move |x: f64, y: f64| {
                if let (Some(text), Some(action)) = (weak_text.upgrade(), weak_action.upgrade()) {
                    action.set_enabled(text.has_selection());
                }
                if let Some(popover) = popover.upgrade() {
                    popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(
                        x as i32, y as i32, 1, 1,
                    )));
                    popover.popup();
                    popover.present();
                }
            }
        };
        let right = gtk4::GestureClick::new();
        right.set_button(gtk4::gdk::BUTTON_SECONDARY);
        {
            let popup = popup.clone();
            right.connect_pressed(move |gesture, _, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                popup(x, y);
            });
        }
        holder.add_controller(right);
        let long = gtk4::GestureLongPress::new();
        long.set_touch_only(true);
        long.connect_pressed(move |gesture, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            popup(x, y);
        });
        holder.add_controller(long);
        holder.upcast()
    }

    fn author_row(self: &Rc<Self>, detail: &DynDetail) -> gtk4::Widget {
        let author = &detail.author;
        let avatar = adw::Avatar::new(40, Some(&author.name), true);
        let name = gtk4::Label::builder()
            .label(&author.name)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes(["bilinux-feed-title"])
            .build();
        let time = gtk4::Label::builder()
            .label(publish_time(author.pub_ts, &author.pub_time))
            .xalign(0.0)
            .css_classes(["bilinux-feed-caption", "dim-label"])
            .build();
        let lines = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .valign(gtk4::Align::Center)
            .build();
        lines.append(&name);
        lines.append(&time);
        let row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(12)
            .halign(gtk4::Align::Start)
            .build();
        row.append(&avatar);
        row.append(&lines);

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
            // Avatar and name both open the space.
            for target in [avatar.upcast_ref::<gtk4::Widget>(), name.upcast_ref()] {
                target.set_cursor_from_name(Some("pointer"));
                let click = gtk4::GestureClick::new();
                let weak = Rc::downgrade(self);
                let (mid, uname) = (author.mid, author.name.clone());
                click.connect_released(move |gesture, _, _, _| {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    if let Some(this) = weak.upgrade() {
                        let open = Rc::clone(&this.hooks.open_space);
                        open(mid, uname.clone());
                    }
                });
                target.add_controller(click);
            }
        }
        row.upcast()
    }

    /// The forward's original, built per load: "@author" opens the space,
    /// pictures open the viewer, the rest runs the original's card action
    /// (an unavailable original does not respond).
    fn orig_block(self: &Rc<Self>, forward: &DynForward) -> DynOrigBlock {
        let block = DynOrigBlock::new();
        block.set_on_link(Some(self.link_handler()));
        if let Some(hooks) = &self.hooks.tab_open {
            block.set_tab_open(hooks.clone());
        }
        let (now, offset) = local_now();
        block.bind(forward, &self.cache, now, offset);
        if let DynForward::Orig { content, .. } = forward
            && let bili_api::DynBody::Pics(pics) = &content.body
        {
            *self.pics.borrow_mut() = Rc::from(pics.as_slice());
        }
        let weak = Rc::downgrade(self);
        block.connect_owner_activated(move |_, mid, name| {
            if let Some(this) = weak.upgrade() {
                let open = Rc::clone(&this.hooks.open_space);
                open(mid, name.to_owned());
            }
        });
        let weak = Rc::downgrade(self);
        block.connect_pic_activated(move |_, index| {
            if let Some(this) = weak.upgrade() {
                let pics = Rc::clone(&this.pics.borrow());
                let index = index as usize;
                if index < pics.len() {
                    this.viewer.open(pics, index);
                }
            }
        });
        if let Some(action) = orig_action(forward) {
            let weak = Rc::downgrade(self);
            block.connect_orig_activated(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.run_dyn_action(action.clone());
                }
            });
        }
        block
    }

    /// A forward's original: the same rule as its card in the feed. Pushed
    /// pages stack above this one.
    fn run_dyn_action(self: &Rc<Self>, action: DynAction) {
        if self.comments.borrow().is_none() {
            return; // torn down
        }
        match action {
            DynAction::Play(input) | DynAction::Open(input) => self.start_open(input),
            DynAction::Pgc(id) => self.start_open_pgc(bili_api::PgcRef { id, start: None }),
            DynAction::Toast(message) => self.host.toast(message),
            DynAction::Detail(dyn_id) => {
                // Bind first: the shell pushes a page synchronously.
                let open = Rc::clone(&self.hooks.open_dynamic);
                open(dyn_id);
            }
            DynAction::Article(opus_id) => {
                let open = Rc::clone(&self.hooks.open_article);
                open(ArticleRef::Opus(opus_id));
            }
            DynAction::Fav { media_id, title } => {
                let open = Rc::clone(&self.hooks.open_fav);
                open(media_id, title);
            }
        }
    }

    /// `vod::prepare_input_on` on tokio (bvid, `av` id, live room URL) with
    /// a header spinner; success hands the result to the shell. One at a
    /// time; `teardown` clears `opening`, so a late result is dropped.
    fn start_open(self: &Rc<Self>, input: String) {
        if self.opening.get() {
            return;
        }
        self.set_opening(true);
        let req = VodRequest::in_app(input);
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::open_timing::begin();
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { vod::prepare_input_on(client, &req).await }).await;
            if let Some(this) = weak.upgrade() {
                this.finish_open(result);
            }
        });
    }

    fn start_open_pgc(self: &Rc<Self>, intent: bili_api::PgcRef) {
        if self.opening.get() {
            return;
        }
        self.set_opening(true);
        let pref = vod::saved_preference();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        crate::open_timing::begin();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                vod::prepare_pgc_on(client, intent, pref)
                    .await
                    .map(|p| vod::Opened::Vod(Box::new(p)))
            })
            .await;
            if let Some(this) = weak.upgrade() {
                this.finish_open(result);
            }
        });
    }

    fn finish_open(
        self: &Rc<Self>,
        result: std::result::Result<anyhow::Result<vod::Opened>, tokio::task::JoinError>,
    ) {
        if !self.opening.get() {
            return; // torn down meanwhile
        }
        self.set_opening(false);
        let opened = match result {
            Ok(Ok(vod::Opened::Vod(prepared))) => {
                let open = Rc::clone(&self.hooks.open_prepared);
                open(*prepared)
            }
            Ok(Ok(vod::Opened::Live(session))) => {
                let open = Rc::clone(&self.hooks.open_live);
                open(*session)
            }
            Ok(Ok(vod::Opened::Article(article))) => {
                let open = Rc::clone(&self.hooks.open_article);
                open(article);
                Ok(())
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "open prepare failed");
                self.host.toast(&format!("{e:#}"));
                return;
            }
            Err(e) => {
                tracing::warn!(error = %e, "open prepare join failed");
                self.host.toast("后台任务失败");
                return;
            }
        };
        if let Err(e) = opened {
            tracing::error!(error = %e, "cannot open player page");
            self.host.toast(&format!("{e:#}"));
        }
    }

    fn set_opening(&self, opening: bool) {
        self.opening.set(opening);
        self.open_spinner.set_visible(opening);
        self.open_spinner.set_spinning(opening);
    }
}

/// Local `YYYY-MM-DD HH:MM` from unix seconds; the server's display string
/// when the timestamp is missing.
fn publish_time(ts: i64, fallback: &str) -> String {
    if ts > 0
        && let Some(s) = glib::DateTime::from_unix_local(ts)
            .ok()
            .and_then(|d| d.format("%Y-%m-%d %H:%M").ok())
    {
        return s.to_string();
    }
    fallback.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link_open::LinkHooks;

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn dynamic_page_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        crate::theme::install();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let toasts = adw::ToastOverlay::new();
        let store = DynStateStore::new();
        let window = gtk4::Window::new();
        let searched: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let router = LinkRouter::new(
            client.clone(),
            &window,
            LinkHooks {
                open_space: Rc::new(|_, _| {}),
                open_search: {
                    let searched = Rc::clone(&searched);
                    Rc::new(move |kw| searched.borrow_mut().push(kw))
                },
                open_dynamic: Rc::new(|_| {}),
                open_article: Rc::new(|_| {}),
                open_prepared: Rc::new(|_| Ok(())),
                open_live: Rc::new(|_| Ok(())),
                toast: Rc::new(|_| {}),
            },
        );
        let page = DynPage::new(
            client,
            cache,
            toasts,
            Rc::clone(&store),
            "42".into(),
            "dyn-test",
            DynHooks {
                open_space: Rc::new(|_, _| {}),
                open_dynamic: Rc::new(|_| {}),
                open_article: Rc::new(|_| {}),
                open_fav: Rc::new(|_, _| {}),
                open_prepared: Rc::new(|_| Ok(())),
                open_live: Rc::new(|_| Ok(())),
                router,
                tab_open: None,
            },
        );
        // Cancel the initial async fetch before asserting local widget states.
        page.teardown();

        page.show_error("加载失败", Some("err"), true);
        assert!(page.status.has_css_class(crate::theme::STATUS_PAGE));
        assert_eq!(
            page.status.icon_name().as_deref(),
            Some(crate::icons::CLOUD_OFF)
        );
        assert!(page.retry_btn.is_visible());
        assert!(page.retry_btn.has_css_class(crate::theme::STATUS_PILL));

        page.show_error("暂不支持", None, false);
        assert_eq!(
            page.status.icon_name().as_deref(),
            Some(crate::icons::BLOCK)
        );
        assert!(!page.retry_btn.is_visible());

        let detail = DynDetail {
            dyn_id: "42".into(),
            author: bili_api::DynAuthor {
                mid: 7,
                name: "作者".into(),
                ..Default::default()
            },
            topic: Some(bili_api::DynTopic {
                id: 99,
                name: "详情话题".into(),
                jump_url: String::new(),
            }),
            title: Some("标题".into()),
            nodes: vec![bili_api::RichNode::Text("正文内容".into())],
            truncated: false,
            pics: Vec::new(),
            stat: bili_api::DynStat {
                forward: 0,
                comment: 3,
                like: 0,
                liked: false,
            },
            comment: None,
            forward: None,
        };
        page.show_detail(detail);
        assert_eq!(page.body.margin_top(), 24);
        assert_eq!(page.body.margin_bottom(), 32);
        assert_eq!(page.body.margin_start(), 28);
        assert_eq!(page.body.margin_end(), 28);
        assert!(page.body.has_css_class(crate::theme::DYN_DETAIL));

        let mut children = Vec::new();
        let mut child = page.body.first_child();
        while let Some(widget) = child {
            children.push(widget.clone());
            child = widget.next_sibling();
        }
        assert!(children.len() >= 5);
        for regular in &children[..children.len() - 1] {
            assert_eq!(regular.margin_start(), 12);
            assert_eq!(regular.margin_end(), 12);
        }
        // Topic button sits directly below author row and routes empty jump_url to Search.
        let topic_btn = children[1]
            .downcast_ref::<gtk4::Button>()
            .expect("detail topic button");
        assert!(topic_btn.has_css_class(crate::theme::DYN_TOPIC));
        topic_btn.emit_clicked();
        assert_eq!(*searched.borrow(), vec!["详情话题".to_owned()]);

        // Body holder wraps ReplyText with default I-beam ("text") cursor.
        let body_text = children[3]
            .first_child()
            .and_then(|w| w.downcast::<ReplyText>().ok())
            .expect("detail body ReplyText");
        assert_eq!(
            body_text.cursor().and_then(|c| c.name()).as_deref(),
            Some("text")
        );
        // VIEW_PICTURE link opens the page's own ImageViewer overlay.
        assert!(!page.viewer.widget().is_visible());
        let handler = page.link_handler();
        handler(&RichLink::Open(bili_api::RichTarget::Pictures(vec![
            DynPic {
                url: "https://i0.hdslb.com/bfs/new_dyn/vp.gif".into(),
                width: 320,
                height: 240,
            },
        ])));
        assert!(page.viewer.widget().is_visible());
        page.viewer.close();
        assert!(!page.viewer.widget().is_visible());
        assert_eq!(page.action_row.margin_start(), 0);
        assert_eq!(page.action_row.margin_end(), 12);

        // Unliked with 0 count hides the count label and keeps outline thumb.
        assert!(page.action_row.buttons_have_interact_base());
        assert_eq!(
            page.action_row.detail_parts(),
            ("点赞".to_owned(), String::new(), false, true)
        );
        assert!(!page.action_row.like_filled());

        // Liked state switches label to 「已赞」, shows count without dim-label,
        // and fills the thumb glyph.
        let liked_state = store.state(
            "43",
            &bili_api::DynStat {
                forward: 1,
                comment: 2,
                like: 5,
                liked: true,
            },
        );
        page.action_row
            .bind(&liked_state, 2, None, RepostTarget::default());
        assert_eq!(
            page.action_row.detail_parts(),
            ("已赞".to_owned(), "5".to_owned(), true, false)
        );
        assert!(page.action_row.like_filled());
        page.action_row.unbind();
        assert!(!page.action_row.like_filled());
        window.destroy();
    }
}
