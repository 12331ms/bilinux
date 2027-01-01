//! Article collection (文集) list page: collection header (cover, title,
//! clickable author, optional summary, total/read/word stats) above a
//! virtualised `gtk4::ListView` of all articles in the collection.
//!
//! Readable without login (`/x/article/list/articles` works anonymously and
//! returns the full article list in one shot). Multiple collection pages can
//! be stacked in the navigation view; the shell's `article_list_pages` slot is
//! the only strong owner and calls [`ArticleListPage::teardown`] on `popped`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{ArticleList, ArticleListItem, ArticleRef, Client};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::feed_model::format_views;
use crate::runtime;
use crate::theme;
use crate::widgets::cover_picture::CoverPicture;

const CONTENT_CLAMP_MAX: i32 = 720;
const HEADER_COVER_PX: i32 = 88;
const ROW_THUMB_W: i32 = 112;
const ROW_THUMB_H: i32 = 70;

/// Shell callbacks the page needs (weak on the shell side).
pub struct ArticleListHooks {
    pub open_article: Rc<dyn Fn(ArticleRef)>,
    pub open_space: Rc<dyn Fn(i64, String)>,
}

// ---- list model item ----

mod item_imp {
    use super::*;

    #[derive(Default)]
    pub struct ArticleListItemObject {
        pub(super) index: Cell<usize>,
        pub(super) item: RefCell<Option<ArticleListItem>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ArticleListItemObject {
        const NAME: &'static str = "BilinuxArticleListItemObject";
        type Type = super::ArticleListItemObject;
        type ParentType = glib::Object;
    }

    impl ObjectImpl for ArticleListItemObject {}
}

glib::wrapper! {
    pub struct ArticleListItemObject(ObjectSubclass<item_imp::ArticleListItemObject>);
}

impl ArticleListItemObject {
    fn new(index: usize, item: ArticleListItem) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().index.set(index);
        *obj.imp().item.borrow_mut() = Some(item);
        obj
    }

    fn index(&self) -> usize {
        self.imp().index.get()
    }

    fn item(&self) -> ArticleListItem {
        self.imp()
            .item
            .borrow()
            .clone()
            .expect("ArticleListItemObject initialised with item")
    }
}

// ---- recycled list row ----

mod row_imp {
    use super::*;

    pub struct ArticleListRow {
        pub(super) index_label: gtk4::Label,
        pub(super) title_label: gtk4::Label,
        pub(super) current_badge: gtk4::Label,
        pub(super) summary_label: gtk4::Label,
        pub(super) meta_label: gtk4::Label,
        pub(super) thumb: CoverPicture,
        pub(super) cover_url: RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ArticleListRow {
        const NAME: &'static str = "BilinuxArticleListRow";
        type Type = super::ArticleListRow;
        type ParentType = gtk4::Box;

        fn new() -> Self {
            let thumb = CoverPicture::new();
            thumb.set_fixed_size(ROW_THUMB_W, ROW_THUMB_H);
            thumb.set_radius(8.0);
            thumb.set_valign(gtk4::Align::Center);
            thumb.add_css_class(theme::ARTICLE_LIST_THUMB);
            thumb.set_visible(false);
            Self {
                index_label: gtk4::Label::builder()
                    .single_line_mode(true)
                    .valign(gtk4::Align::Center)
                    .css_classes(["caption", "dim-label"])
                    .build(),
                title_label: gtk4::Label::builder()
                    .wrap(true)
                    .wrap_mode(gtk4::pango::WrapMode::WordChar)
                    .lines(2)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .hexpand(true)
                    .css_classes([theme::ARTICLE_LIST_ROW_TITLE])
                    .build(),
                current_badge: gtk4::Label::builder()
                    .label("当前阅读")
                    .single_line_mode(true)
                    .valign(gtk4::Align::Center)
                    .visible(false)
                    .css_classes([theme::ARTICLE_LIST_ROW_CURRENT])
                    .build(),
                summary_label: gtk4::Label::builder()
                    .wrap(true)
                    .wrap_mode(gtk4::pango::WrapMode::WordChar)
                    .lines(2)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .visible(false)
                    .css_classes(["caption", "dim-label"])
                    .build(),
                meta_label: gtk4::Label::builder()
                    .single_line_mode(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes(["caption", "dim-label"])
                    .build(),
                thumb,
                cover_url: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for ArticleListRow {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_spacing(16);
            obj.set_cursor_from_name(Some("pointer"));
            obj.add_css_class(theme::ARTICLE_LIST_ROW);

            let title_row = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(6)
                .build();
            title_row.append(&self.index_label);
            title_row.append(&self.title_label);
            title_row.append(&self.current_badge);

            let left = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .hexpand(true)
                .valign(gtk4::Align::Center)
                .build();
            left.append(&title_row);
            left.append(&self.summary_label);
            left.append(&self.meta_label);

            obj.append(&left);
            obj.append(&self.thumb);
        }
    }

    impl WidgetImpl for ArticleListRow {}
    impl BoxImpl for ArticleListRow {}
}

glib::wrapper! {
    pub struct ArticleListRow(ObjectSubclass<row_imp::ArticleListRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl ArticleListRow {
    fn new() -> Self {
        glib::Object::new()
    }

    fn bind(
        &self,
        index: usize,
        item: &ArticleListItem,
        current_cv: u64,
        cache: &Rc<CoverCache>,
        generation: &Rc<Cell<u32>>,
    ) {
        let imp = self.imp();
        imp.index_label.set_label(&format!("{}.", index + 1));
        imp.title_label.set_label(if item.title.is_empty() {
            "无标题专栏"
        } else {
            item.title.as_str()
        });
        imp.current_badge
            .set_visible(current_cv > 0 && item.cv == current_cv);
        if item.summary.is_empty() {
            imp.summary_label.set_label("");
            imp.summary_label.set_visible(false);
        } else {
            imp.summary_label.set_label(&item.summary);
            imp.summary_label.set_visible(true);
        }
        let meta = format_article_meta(item.publish_time, item.words);
        imp.meta_label.set_label(&meta);
        imp.meta_label.set_visible(!meta.is_empty());

        imp.thumb.set_texture(None);
        *imp.cover_url.borrow_mut() = None;
        if item.cover.is_empty() {
            imp.thumb.set_visible(false);
        } else {
            imp.thumb.set_visible(true);
            let url = bili_api::cover_url(
                &item.cover,
                (ROW_THUMB_W * 2) as u32,
                (ROW_THUMB_H * 2) as u32,
            );
            *imp.cover_url.borrow_mut() = Some(url.clone());
            let built = generation.get();
            let gen_alive = Rc::downgrade(generation);
            let gen_cb = Rc::downgrade(generation);
            let alive_weak = self.downgrade();
            let alive_guard = url.clone();
            let weak = self.downgrade();
            let guard = url.clone();
            cache.request_while(
                &url,
                move || {
                    gen_alive.upgrade().is_some_and(|g| g.get() == built)
                        && alive_weak.upgrade().is_some_and(|row| {
                            row.imp().cover_url.borrow().as_deref() == Some(alive_guard.as_str())
                        })
                },
                move |texture| {
                    if gen_cb.upgrade().is_none_or(|g| g.get() != built) {
                        return;
                    }
                    if let Some(row) = weak.upgrade()
                        && row.imp().cover_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        row.imp().thumb.set_texture(Some(texture));
                    }
                },
            );
        }
    }

    fn unbind(&self) {
        let imp = self.imp();
        *imp.cover_url.borrow_mut() = None;
        imp.thumb.set_texture(None);
        imp.thumb.set_visible(false);
        imp.index_label.set_label("");
        imp.title_label.set_label("");
        imp.current_badge.set_visible(false);
        imp.summary_label.set_label("");
        imp.summary_label.set_visible(false);
        imp.meta_label.set_label("");
    }
}

// ---- page ----

pub struct ArticleListPage {
    nav_page: adw::NavigationPage,
    client: Client,
    cache: Rc<CoverCache>,
    collection_id: i64,
    generation: Rc<Cell<u32>>,
    torn_down: Cell<bool>,
    stack: gtk4::Stack,
    spinner: gtk4::Spinner,
    error_status: adw::StatusPage,
    retry_btn: gtk4::Button,
    empty_status: adw::StatusPage,
    header_cover: CoverPicture,
    header_cover_ph: gtk4::Image,
    header_title: gtk4::Label,
    header_author_row: gtk4::Box,
    header_avatar: adw::Avatar,
    header_author_name: gtk4::Label,
    header_author: RefCell<(i64, String)>,
    header_summary: gtk4::Label,
    header_stats: gtk4::Label,
    store: gio::ListStore,
    #[cfg(test)]
    list_view: gtk4::ListView,
    hooks: ArticleListHooks,
}

impl ArticleListPage {
    /// Build the page and immediately fetch the collection articles. `tag`
    /// must be unique in the navigation view.
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        collection_id: i64,
        initial_title: String,
        current_cv: u64,
        tag: &str,
        hooks: ArticleListHooks,
    ) -> Rc<Self> {
        Self::build(
            client,
            cache,
            collection_id,
            initial_title,
            current_cv,
            tag,
            hooks,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        client: Client,
        cache: Rc<CoverCache>,
        collection_id: i64,
        initial_title: String,
        current_cv: u64,
        tag: &str,
        hooks: ArticleListHooks,
        auto_load: bool,
    ) -> Rc<Self> {
        theme::install();
        let generation = Rc::new(Cell::new(0u32));

        // Loading state.
        let spinner = gtk4::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();
        let loading_status = adw::StatusPage::builder()
            .title("加载中")
            .child(&spinner)
            .css_classes([theme::STATUS_PAGE])
            .build();

        // Error state.
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .halign(gtk4::Align::Center)
            .css_classes([theme::STATUS_PILL])
            .build();
        let error_status = adw::StatusPage::builder()
            .child(&retry_btn)
            .css_classes([theme::STATUS_PAGE])
            .build();

        // Empty state.
        let empty_status = adw::StatusPage::builder()
            .icon_name(crate::icons::BOOK)
            .title("文集暂无专栏")
            .css_classes([theme::STATUS_PAGE])
            .build();

        // Collection header.
        let header_cover = CoverPicture::new();
        header_cover.set_fixed_size(HEADER_COVER_PX, HEADER_COVER_PX);
        header_cover.set_radius(10.0);
        let header_cover_ph = gtk4::Image::builder()
            .icon_name(crate::icons::BOOK)
            .pixel_size(32)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label"])
            .build();
        let cover_overlay = gtk4::Overlay::builder()
            .width_request(HEADER_COVER_PX)
            .height_request(HEADER_COVER_PX)
            .valign(gtk4::Align::Start)
            .overflow(gtk4::Overflow::Hidden)
            .css_classes([theme::ARTICLE_LIST_COVER])
            .child(&header_cover)
            .build();
        cover_overlay.add_overlay(&header_cover_ph);

        let header_title = gtk4::Label::builder()
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes([theme::ARTICLE_LIST_TITLE])
            .build();
        let header_avatar = adw::Avatar::new(24, None, true);
        let header_author_name = gtk4::Label::builder()
            .single_line_mode(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes([theme::ARTICLE_AUTHOR_NAME])
            .build();
        let header_author_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk4::Align::Start)
            .visible(false)
            .css_classes([theme::ARTICLE_AUTHOR])
            .build();
        header_author_row.append(&header_avatar);
        header_author_row.append(&header_author_name);

        let header_summary = gtk4::Label::builder()
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .visible(false)
            .css_classes(["caption", "dim-label"])
            .build();
        let header_stats = gtk4::Label::builder()
            .single_line_mode(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .visible(false)
            .css_classes(["caption", "dim-label"])
            .build();

        let header_info = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(6)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .build();
        header_info.append(&header_title);
        header_info.append(&header_author_row);
        header_info.append(&header_summary);
        header_info.append(&header_stats);

        let header_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(16)
            .css_classes([theme::ARTICLE_LIST_HEADER])
            .build();
        header_box.append(&cover_overlay);
        header_box.append(&header_info);

        let header_clamp = adw::Clamp::builder()
            .maximum_size(CONTENT_CLAMP_MAX)
            .tightening_threshold(CONTENT_CLAMP_MAX)
            .child(&header_box)
            .build();
        let header_wrap = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .css_classes([theme::ARTICLE_LIST_HEADER_WRAP])
            .build();
        header_wrap.append(&header_clamp);

        // Virtualised list of articles.
        let store = gio::ListStore::new::<ArticleListItemObject>();
        let selection = gtk4::NoSelection::new(Some(store.clone()));
        let factory = gtk4::SignalListItemFactory::new();
        factory.connect_setup(|_, list_item| {
            let Some(list_item) = list_item.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            list_item.set_child(Some(&ArticleListRow::new()));
        });
        {
            let cache = Rc::clone(&cache);
            let generation = Rc::clone(&generation);
            factory.connect_bind(move |_, list_item| {
                let Some(list_item) = list_item.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let Some(obj) = list_item.item().and_downcast::<ArticleListItemObject>() else {
                    return;
                };
                let Some(row) = list_item.child().and_downcast::<ArticleListRow>() else {
                    return;
                };
                row.bind(obj.index(), &obj.item(), current_cv, &cache, &generation);
            });
        }
        factory.connect_unbind(|_, list_item| {
            let Some(list_item) = list_item.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            if let Some(row) = list_item.child().and_downcast::<ArticleListRow>() {
                row.unbind();
            }
        });

        let list_view = gtk4::ListView::builder()
            .model(&selection)
            .factory(&factory)
            .single_click_activate(true)
            .css_classes([theme::ARTICLE_LIST_LIST])
            .build();
        let list_clamp = adw::ClampScrollable::builder()
            .maximum_size(CONTENT_CLAMP_MAX)
            .tightening_threshold(CONTENT_CLAMP_MAX)
            .child(&list_view)
            .hexpand(true)
            .vexpand(true)
            .build();
        let scrolled = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .child(&list_clamp)
            .build();
        crate::widgets::smooth_scroll::install(&scrolled);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .build();
        content.append(&header_wrap);
        content.append(&scrolled);

        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.add_named(&loading_status, Some("loading"));
        stack.add_named(&error_status, Some("error"));
        stack.add_named(&empty_status, Some("empty"));
        stack.add_named(&content, Some("content"));

        let header = crate::widgets::page_chrome::header_bar();
        let toolbar = crate::widgets::page_chrome::page_toolbar(&header, &[], stack.upcast_ref());

        let page_title = {
            let trimmed = initial_title.trim();
            if trimmed.is_empty() {
                "专栏文集"
            } else {
                trimmed
            }
        };
        let nav_page = adw::NavigationPage::builder()
            .tag(tag)
            .title(page_title)
            .child(&toolbar)
            .build();

        let this = Rc::new(Self {
            nav_page,
            client,
            cache,
            collection_id,
            generation,
            torn_down: Cell::new(false),
            stack,
            spinner,
            error_status,
            retry_btn,
            empty_status,
            header_cover,
            header_cover_ph,
            header_title,
            header_author_row,
            header_avatar,
            header_author_name,
            header_author: RefCell::new((0, String::new())),
            header_summary,
            header_stats,
            store,
            #[cfg(test)]
            list_view: list_view.clone(),
            hooks,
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
            let weak = Rc::downgrade(&this);
            let click = gtk4::GestureClick::new();
            click.connect_released(move |gesture, _, _, _| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.torn_down.get() {
                    return;
                }
                let (mid, name) = this.header_author.borrow().clone();
                if mid > 0 {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    let open = Rc::clone(&this.hooks.open_space);
                    open(mid, name);
                }
            });
            this.header_author_row.add_controller(click);
        }
        {
            let weak = Rc::downgrade(&this);
            list_view.connect_activate(move |_, pos| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.torn_down.get() {
                    return;
                }
                if let Some(obj) = this.store.item(pos).and_downcast::<ArticleListItemObject>() {
                    let target = obj.item().article_ref();
                    let open = Rc::clone(&this.hooks.open_article);
                    open(target);
                }
            });
        }

        if auto_load {
            this.load();
        }
        this
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    /// The page was popped: cancel pending fetches, stop the spinner, and
    /// release list items and textures. Idempotent.
    pub fn teardown(&self) {
        self.torn_down.set(true);
        self.bump();
        self.spinner.set_spinning(false);
        self.store.remove_all();
        self.header_cover.set_texture(None);
        self.header_avatar.set_custom_image(None::<&gdk::Texture>);
        *self.header_author.borrow_mut() = (0, String::new());
    }

    fn bump(&self) -> u32 {
        let next = self.generation.get().wrapping_add(1);
        self.generation.set(next);
        next
    }

    pub fn refresh(self: &Rc<Self>) {
        if !self.spinner.is_spinning() {
            self.load();
        }
    }

    fn load(self: &Rc<Self>) {
        if self.torn_down.get() {
            return;
        }
        let generation = self.bump();
        self.spinner.set_spinning(true);
        self.stack.set_visible_child_name("loading");
        let client = self.client.clone();
        let id = self.collection_id;
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.article_list_articles(id).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.generation.get() != generation || this.torn_down.get() {
                return;
            }
            this.spinner.set_spinning(false);
            match result {
                Ok(Ok(list)) => this.show_list(list),
                Ok(Err(e)) => {
                    let (title, desc, retry) = error_presentation(&e);
                    this.show_error(title, desc.as_deref(), retry);
                }
                Err(e) => {
                    this.show_error("加载失败", Some(&format!("article list join: {e}")), true)
                }
            }
        });
    }

    fn show_error(&self, title: &str, description: Option<&str>, retry: bool) {
        self.error_status.set_title(title);
        self.error_status.set_icon_name(Some(if retry {
            crate::icons::CLOUD_OFF
        } else {
            crate::icons::BLOCK
        }));
        self.error_status.set_description(description);
        self.retry_btn.set_visible(retry);
        self.stack.set_visible_child_name("error");
    }

    fn show_list(&self, list: ArticleList) {
        if !list.name.is_empty() {
            self.nav_page.set_title(&list.name);
        }
        self.store.remove_all();

        if list.articles.is_empty() {
            let desc = if list.name.is_empty() {
                None
            } else {
                Some(list.name.as_str())
            };
            self.empty_status.set_description(desc);
            self.stack.set_visible_child_name("empty");
            return;
        }

        // Collection header.
        let built = self.generation.get();
        self.header_cover.set_texture(None);
        self.header_cover_ph.set_visible(true);
        if !list.image_url.is_empty() {
            let url = bili_api::cover_url(
                &list.image_url,
                (HEADER_COVER_PX * 2) as u32,
                (HEADER_COVER_PX * 2) as u32,
            );
            let weak_cover = self.header_cover.downgrade();
            let weak_ph = self.header_cover_ph.downgrade();
            let gen_alive = Rc::downgrade(&self.generation);
            let gen_cb = Rc::downgrade(&self.generation);
            self.cache.request_while(
                &url,
                move || gen_alive.upgrade().is_some_and(|g| g.get() == built),
                move |texture| {
                    if gen_cb.upgrade().is_none_or(|g| g.get() != built) {
                        return;
                    }
                    if let (Some(cover), Some(texture)) = (weak_cover.upgrade(), texture) {
                        cover.set_texture(Some(texture));
                        if let Some(ph) = weak_ph.upgrade() {
                            ph.set_visible(false);
                        }
                    }
                },
            );
        }

        self.header_title.set_label(if list.name.is_empty() {
            "专栏文集"
        } else {
            list.name.as_str()
        });

        let has_author = !list.author.name.is_empty() || list.author.mid > 0;
        self.header_author_row.set_visible(has_author);
        self.header_avatar.set_custom_image(None::<&gdk::Texture>);
        if has_author {
            let display_name = if list.author.name.is_empty() {
                format!("UID {}", list.author.mid)
            } else {
                list.author.name.clone()
            };
            self.header_avatar.set_text(Some(&display_name));
            self.header_author_name.set_label(&display_name);
            *self.header_author.borrow_mut() = (list.author.mid, display_name);
            self.header_author_row
                .set_cursor_from_name((list.author.mid > 0).then_some("pointer"));
            if !list.author.face.is_empty() {
                let url = crate::cover_cache::avatar_url(&list.author.face);
                let weak_avatar = self.header_avatar.downgrade();
                let gen_alive = Rc::downgrade(&self.generation);
                let gen_cb = Rc::downgrade(&self.generation);
                self.cache.request_while(
                    &url,
                    move || gen_alive.upgrade().is_some_and(|g| g.get() == built),
                    move |texture| {
                        if gen_cb.upgrade().is_none_or(|g| g.get() != built) {
                            return;
                        }
                        if let (Some(avatar), Some(texture)) = (weak_avatar.upgrade(), texture) {
                            crate::cover_cache::set_avatar_image(&avatar, texture);
                        }
                    },
                );
            }
        } else {
            *self.header_author.borrow_mut() = (0, String::new());
            self.header_author_row.set_cursor_from_name(None);
        }

        if list.summary.is_empty() {
            self.header_summary.set_label("");
            self.header_summary.set_visible(false);
        } else {
            self.header_summary.set_label(&list.summary);
            self.header_summary.set_visible(true);
        }

        let stats = format_collection_stats(list.total, list.read, list.words);
        self.header_stats.set_label(&stats);
        self.header_stats.set_visible(!stats.is_empty());

        let objects: Vec<ArticleListItemObject> = list
            .articles
            .into_iter()
            .enumerate()
            .map(|(i, item)| ArticleListItemObject::new(i, item))
            .collect();
        self.store.splice(0, 0, &objects);
        self.stack.set_visible_child_name("content");
    }
}

/// Map an API error to `(title, description, show_retry)`.
fn error_presentation(err: &bili_api::Error) -> (&'static str, Option<String>, bool) {
    match err {
        bili_api::Error::Api { code: -404, .. } | bili_api::Error::Unsupported { .. } => {
            ("文集不存在或无法查看", None, false)
        }
        other => ("加载失败", Some(other.to_string()), true),
    }
}

/// Format collection stats (`"N 篇 · M 阅读 · K 字"`), omitting zero read/word
/// parts when absent.
fn format_collection_stats(total: u64, read: u64, words: u64) -> String {
    let mut parts = Vec::with_capacity(3);
    if total > 0 {
        parts.push(format!("{total} 篇"));
    }
    if read > 0 {
        parts.push(format!("{}阅读", format_views(read)));
    }
    if words > 0 {
        parts.push(format!("{}字", format_views(words)));
    }
    parts.join(" · ")
}

/// Format per-article row meta (`"YYYY-MM-DD · N 字"`).
fn format_article_meta(publish_time: i64, words: u64) -> String {
    let mut parts = Vec::with_capacity(2);
    if publish_time > 0
        && let Some(date) = glib::DateTime::from_unix_local(publish_time)
            .ok()
            .and_then(|d| d.format("%Y-%m-%d").ok())
    {
        parts.push(date.to_string());
    }
    if words > 0 {
        parts.push(format!("{} 字", format_views(words)));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::DynAuthor;

    #[test]
    fn format_collection_stats_omits_zero_parts() {
        assert_eq!(format_collection_stats(0, 0, 0), "");
        assert_eq!(format_collection_stats(5, 0, 0), "5 篇");
        assert_eq!(
            format_collection_stats(280, 125_000, 45_000),
            "280 篇 · 12.5万阅读 · 4.5万字"
        );
        assert_eq!(format_collection_stats(3, 980, 0), "3 篇 · 980阅读");
    }

    #[test]
    fn format_article_meta_formats_date_and_words() {
        assert_eq!(format_article_meta(0, 0), "");
        assert_eq!(format_article_meta(0, 1_200), "1200 字");
        assert_eq!(format_article_meta(0, 15_000), "1.5万 字");
        let full = format_article_meta(1_744_789_924, 3_400);
        assert!(full.contains("2025-04-1"), "{full}");
        assert!(full.ends_with(" · 3400 字"), "{full}");
    }

    #[test]
    fn error_presentation_hides_retry_for_404_and_unsupported() {
        let not_found = bili_api::Error::Api {
            op: "article_list_articles",
            code: -404,
            message: "啥都木有".into(),
        };
        assert_eq!(
            error_presentation(&not_found),
            ("文集不存在或无法查看", None, false)
        );
        let unsupported = bili_api::Error::Unsupported {
            op: "article_list_articles",
        };
        assert_eq!(
            error_presentation(&unsupported),
            ("文集不存在或无法查看", None, false)
        );
        let network = bili_api::Error::Http {
            op: "article_list_articles",
            status: 503,
        };
        let (title, desc, retry) = error_presentation(&network);
        assert_eq!(title, "加载失败");
        assert!(desc.is_some());
        assert!(retry);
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

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn article_list_page_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        gtk4::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        theme::install();

        let client = Client::new(bili_api::ClientConfig {
            persist_session: false,
            ..Default::default()
        })
        .expect("client");
        let cache = CoverCache::new(client.clone());
        let opened_articles: Rc<RefCell<Vec<ArticleRef>>> = Rc::new(RefCell::new(Vec::new()));
        let opened_spaces: Rc<RefCell<Vec<(i64, String)>>> = Rc::new(RefCell::new(Vec::new()));

        let page = ArticleListPage::build(
            client,
            cache,
            326_286,
            "初始文集名".into(),
            41_000_002,
            "article-list-326286-1",
            ArticleListHooks {
                open_article: {
                    let log = Rc::clone(&opened_articles);
                    Rc::new(move |r| log.borrow_mut().push(r))
                },
                open_space: {
                    let log = Rc::clone(&opened_spaces);
                    Rc::new(move |mid, name| log.borrow_mut().push((mid, name)))
                },
            },
            false,
        );

        let nav = adw::NavigationView::new();
        nav.add(page.nav_page());
        let window = gtk4::Window::builder()
            .default_width(960)
            .default_height(720)
            .child(&nav)
            .build();
        window.present();
        drain();

        // Initial page title from caller before network loads.
        assert_eq!(page.nav_page().title().as_str(), "初始文集名");

        // Error state: -404 hides retry; network error shows retry.
        let (t, d, r) = error_presentation(&bili_api::Error::Api {
            op: "article_list_articles",
            code: -404,
            message: "啥都木有".into(),
        });
        page.show_error(t, d.as_deref(), r);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("error"));
        assert!(!page.retry_btn.is_visible());
        assert_eq!(
            page.error_status.icon_name().as_deref(),
            Some(crate::icons::BLOCK)
        );

        page.show_error("加载失败", Some("timeout"), true);
        assert!(page.retry_btn.is_visible());
        assert_eq!(
            page.error_status.icon_name().as_deref(),
            Some(crate::icons::CLOUD_OFF)
        );

        // Empty state.
        page.show_list(ArticleList {
            id: 326_286,
            name: "空文集".into(),
            summary: String::new(),
            image_url: String::new(),
            total: 0,
            read: 0,
            words: 0,
            update_time: 0,
            author: DynAuthor::default(),
            articles: Vec::new(),
        });
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("empty"));

        // Populated content state with current article badge.
        page.show_list(ArticleList {
            id: 326_286,
            name: "系统工程文集".into(),
            summary: "Linux 性能优化记录".into(),
            image_url: String::new(),
            total: 2,
            read: 25_000,
            words: 18_000,
            update_time: 1_744_800_000,
            author: DynAuthor {
                mid: 42,
                name: "测试作者".into(),
                ..DynAuthor::default()
            },
            articles: vec![
                ArticleListItem {
                    cv: 41_000_001,
                    opus_id: "1100000000000000101".into(),
                    title: "第一篇".into(),
                    summary: "摘要一".into(),
                    cover: String::new(),
                    publish_time: 1_744_789_924,
                    words: 1200,
                },
                ArticleListItem {
                    cv: 41_000_002,
                    opus_id: String::new(),
                    title: "第二篇无opus".into(),
                    summary: String::new(),
                    cover: String::new(),
                    publish_time: 1_744_789_000,
                    words: 800,
                },
            ],
        });
        drain();

        assert_eq!(page.stack.visible_child_name().as_deref(), Some("content"));
        assert_eq!(page.nav_page().title().as_str(), "系统工程文集");
        assert_eq!(page.header_title.text().as_str(), "系统工程文集");
        assert!(page.header_summary.is_visible());
        assert_eq!(
            page.header_stats.text().as_str(),
            "2 篇 · 2.5万阅读 · 1.8万字"
        );
        assert_eq!(
            page.header_author_row
                .cursor()
                .and_then(|c| c.name())
                .as_deref(),
            Some("pointer")
        );
        assert_eq!(page.store.n_items(), 2);

        // Current reading badge only visible on the matching cv row.
        let mut tree = Vec::new();
        walk(page.list_view.upcast_ref(), &mut tree);
        let badges: Vec<&gtk4::Widget> = tree
            .iter()
            .filter(|w| w.has_css_class(theme::ARTICLE_LIST_ROW_CURRENT) && w.is_visible())
            .collect();
        assert_eq!(
            badges.len(),
            1,
            "exactly one row shows current reading badge"
        );

        // Activating items invokes open_article with Opus (when present) or Cv.
        page.list_view.emit_by_name::<()>("activate", &[&0u32]);
        page.list_view.emit_by_name::<()>("activate", &[&1u32]);
        assert_eq!(
            *opened_articles.borrow(),
            vec![
                ArticleRef::Opus("1100000000000000101".into()),
                ArticleRef::Cv(41_000_002),
            ]
        );

        // Clicking author opens space.
        let (mid, name) = page.header_author.borrow().clone();
        assert_eq!((mid, name.as_str()), (42, "测试作者"));
        (page.hooks.open_space)(mid, name);
        assert_eq!(*opened_spaces.borrow(), vec![(42, "测试作者".to_owned())]);

        // Teardown is idempotent, clears store, stops spinner, and keeps idle paints == 0.
        page.teardown();
        page.teardown();
        assert_eq!(page.store.n_items(), 0);
        assert!(!page.spinner.is_spinning());

        // Let the single teardown redraw flush, then verify 0 idle paints.
        let ctx = glib::MainContext::default();
        let settle = std::time::Instant::now() + std::time::Duration::from_millis(80);
        while std::time::Instant::now() < settle {
            while ctx.pending() {
                ctx.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let paints = Rc::new(Cell::new(0u32));
        if let Some(clock) = window.frame_clock() {
            let p = Rc::clone(&paints);
            clock.connect_paint(move |_| p.set(p.get() + 1));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            while ctx.pending() {
                ctx.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            paints.get(),
            0,
            "idle page after teardown must emit 0 paints"
        );

        window.destroy();
    }
}
