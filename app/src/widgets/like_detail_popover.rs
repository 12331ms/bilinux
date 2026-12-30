//! One anchored, virtualized liker list. Closing invalidates pending pages,
//! stops the spinner and detaches from the recycled message row immediately.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{Client, LikeDetailItem, LikeDetailPage};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;

use super::grid_end::GridEndOverlay;
use super::msg_row::{MsgRow, unix_now};
use crate::cover_cache::CoverCache;
use crate::feed_model::content_shorter_than_viewport;
use crate::msg_model::{LikeDetailFeed, LikeDetailTicket};
use crate::reply_model::relative_time;
use crate::{runtime, theme};

type SpaceFn = Rc<dyn Fn(i64, String)>;

/// Lightweight row parts; the ListItem owns the widget tree.
struct LikeUserRow {
    root: gtk4::Box,
    avatar: adw::Avatar,
    name: gtk4::Label,
    time: gtk4::Label,
}

impl LikeUserRow {
    fn new() -> Self {
        let root = gtk4::Box::builder()
            .spacing(8)
            .css_classes([theme::MSG_LIKE_ROW])
            .build();
        let avatar = adw::Avatar::new(32, None, true);
        avatar.set_valign(gtk4::Align::Center);
        let name = gtk4::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let time = gtk4::Label::builder()
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build();
        let text = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .build();
        text.append(&name);
        text.append(&time);
        root.append(&avatar);
        root.append(&text);
        Self {
            root,
            avatar,
            name,
            time,
        }
    }

    fn from_item(item: &gtk4::ListItem) -> Option<Self> {
        let root = item.child()?.downcast::<gtk4::Box>().ok()?;
        let avatar = root.first_child()?.downcast::<adw::Avatar>().ok()?;
        let text = avatar.next_sibling()?.downcast::<gtk4::Box>().ok()?;
        let name = text.first_child()?.downcast::<gtk4::Label>().ok()?;
        let time = name.next_sibling()?.downcast::<gtk4::Label>().ok()?;
        Some(Self {
            root,
            avatar,
            name,
            time,
        })
    }
}

pub struct LikeDetailPopover {
    popover: gtk4::Popover,
    title: gtk4::Label,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    spinner: gtk4::Spinner,
    retry: gtk4::Button,
    list: gtk4::ListView,
    list_end: GridEndOverlay,
    vadj: gtk4::Adjustment,
    items: gio::ListStore,
    feed: RefCell<LikeDetailFeed>,
    anchor: RefCell<Option<glib::WeakRef<MsgRow>>>,
    opened: Cell<bool>,
    closing: Cell<bool>,
    client: Client,
    toasts: glib::WeakRef<adw::ToastOverlay>,
    on_space: RefCell<Option<SpaceFn>>,
}

impl LikeDetailPopover {
    pub fn new(client: Client, cache: &Rc<CoverCache>, toasts: &adw::ToastOverlay) -> Rc<Self> {
        theme::install();
        let items = gio::ListStore::new::<glib::BoxedAnyObject>();
        let list = build_list(&items, cache);
        let scrolled = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .child(&list)
            .build();
        let vadj = scrolled.vadjustment();
        let list_end = GridEndOverlay::for_widget(&scrolled, &list);
        let spinner = gtk4::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk4::Align::Center)
            .build();
        let retry = gtk4::Button::builder()
            .label("重试")
            .halign(gtk4::Align::Center)
            .css_classes([theme::STATUS_PILL])
            .build();
        let status = adw::StatusPage::builder()
            .title("加载中")
            .css_classes([theme::STATUS_PAGE])
            .child(&spinner)
            .build();
        let stack = gtk4::Stack::builder()
            .vexpand(true)
            .transition_type(gtk4::StackTransitionType::None)
            .build();
        stack.add_named(list_end.widget(), Some("list"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");
        let title = gtk4::Label::builder()
            .xalign(0.0)
            .css_classes([theme::MSG_LIKE_TITLE])
            .build();
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .width_request(320)
            .height_request(400)
            .build();
        content.append(&title);
        content.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));
        content.append(&stack);
        let popover = gtk4::Popover::builder()
            .position(gtk4::PositionType::Bottom)
            .has_arrow(true)
            .autohide(true)
            .hexpand(false)
            .vexpand(false)
            .child(&content)
            .css_classes([theme::MSG_LIKE_POPOVER])
            .build();
        let this = Rc::new(Self {
            popover,
            title,
            stack,
            status,
            spinner,
            retry,
            list,
            list_end,
            vadj,
            items,
            feed: RefCell::new(LikeDetailFeed::default()),
            anchor: RefCell::new(None),
            opened: Cell::new(false),
            closing: Cell::new(false),
            client,
            toasts: toasts.downgrade(),
            on_space: RefCell::new(None),
        });
        this.connect_widgets();
        this
    }

    pub fn connect_open_space(&self, f: SpaceFn) {
        *self.on_space.borrow_mut() = Some(f);
    }

    #[cfg(test)]
    pub(crate) fn popover(&self) -> &gtk4::Popover {
        &self.popover
    }

    pub fn open_on(self: &Rc<Self>, row: &MsgRow, anchor: &gtk4::Widget, card_id: u64, total: u32) {
        self.close();
        if card_id == 0 || !anchor.is_mapped() {
            return;
        }
        self.feed.borrow_mut().open(card_id);
        self.items.remove_all();
        self.list_end.set_end(false, false);
        self.vadj.set_value(0.0);
        self.title.set_label(&format!("{total} 人赞了"));
        *self.anchor.borrow_mut() = Some(row.downgrade());
        row.set_detail(Some(Rc::downgrade(self)));
        row.add_css_class(theme::MSG_ROW_POPOVER_OPEN);
        self.opened.set(true);
        self.popover.set_parent(anchor);
        self.popover.popup();
        self.load_page();
    }

    /// Idempotent, including synchronous closed/unmap callbacks from popdown.
    pub fn close(&self) {
        if self.closing.replace(true) {
            return;
        }
        self.opened.set(false);
        self.feed.borrow_mut().open(0);
        self.spinner.stop();
        let anchor = self
            .anchor
            .borrow_mut()
            .take()
            .and_then(|weak| weak.upgrade());
        if let Some(row) = anchor {
            row.set_detail(None);
            row.remove_css_class(theme::MSG_ROW_POPOVER_OPEN);
        }
        if self.popover.parent().is_some() {
            self.popover.popdown();
            if self.popover.parent().is_some() {
                self.popover.unparent();
            }
        }
        self.closing.set(false);
    }

    fn connect_widgets(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.popover.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.close();
            }
        });
        let weak = Rc::downgrade(self);
        self.popover.connect_unmap(move |_| {
            if let Some(this) = weak.upgrade() {
                this.close();
            }
        });
        let weak = Rc::downgrade(self);
        self.popover.connect_map(move |_| {
            if let Some(this) = weak.upgrade() {
                this.sync_spinner();
            }
        });
        let weak = Rc::downgrade(self);
        self.status.connect_map(move |_| {
            if let Some(this) = weak.upgrade() {
                this.sync_spinner();
            }
        });
        let weak = Rc::downgrade(self);
        self.status.connect_unmap(move |_| {
            if let Some(this) = weak.upgrade() {
                this.spinner.stop();
            }
        });
        let weak = Rc::downgrade(self);
        self.retry.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.load_page();
            }
        });
        let weak = Rc::downgrade(self);
        self.vadj.connect_value_changed(move |adj| {
            if let Some(this) = weak.upgrade()
                && this.opened.get()
            {
                let load = this.feed.borrow_mut().scroll_should_load(
                    adj.upper(),
                    adj.value(),
                    adj.page_size(),
                );
                if load {
                    this.load_page();
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.vadj.connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.autofill();
            }
        });
        let weak = Rc::downgrade(self);
        self.list.connect_activate(move |_, position| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let Some(object) = this
                .items
                .item(position)
                .and_downcast::<glib::BoxedAnyObject>()
            else {
                return;
            };
            let user = object.borrow::<LikeDetailItem>().user.clone();
            let handler = this.on_space.borrow().clone();
            this.close();
            if user.mid > 0
                && let Some(handler) = handler
            {
                handler(user.mid, user.name);
            }
        });
    }

    fn sync_spinner(&self) {
        let loading = self.opened.get()
            && self.popover.is_mapped()
            && self.status.is_mapped()
            && self.stack.visible_child_name().as_deref() == Some("status")
            && self.status.child().as_ref() == Some(self.spinner.upcast_ref())
            && self.feed.borrow().loading();
        if loading {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    fn load_page(self: &Rc<Self>) {
        if !self.opened.get() {
            return;
        }
        let Some(ticket) = self.feed.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.status.set_title("加载中");
            self.status.set_description(None);
            self.status.set_child(Some(&self.spinner));
            self.stack.set_visible_child_name("status");
        }
        self.sync_spinner();
        let client = self.client.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !weak
                .upgrade()
                .is_some_and(|this| this.feed.borrow().accepts(ticket))
            {
                return;
            }
            let result = runtime::spawn(async move {
                client
                    .msg_like_detail(ticket.card_id, ticket.pn, ticket.last_mid)
                    .await
            })
            .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.loaded(ticket, page),
                Ok(Err(error)) => this.failed(ticket, &error_text(&error)),
                Err(_) => this.failed(ticket, "后台任务失败"),
            }
        });
    }

    fn loaded(self: &Rc<Self>, ticket: LikeDetailTicket, page: LikeDetailPage) {
        let Some(fresh) = self.feed.borrow_mut().loaded(ticket, page) else {
            return;
        };
        let objects: Vec<_> = fresh.into_iter().map(glib::BoxedAnyObject::new).collect();
        if !objects.is_empty() {
            self.items.splice(self.items.n_items(), 0, &objects);
        }
        let end = self.feed.borrow().end();
        self.list_end.set_end(end, self.items.n_items() > 0);
        if self.items.n_items() > 0 {
            self.stack.set_visible_child_name("list");
        } else if end {
            self.status.set_title("暂无点赞详情");
            self.status.set_description(None);
            self.status.set_child(None::<&gtk4::Widget>);
            self.stack.set_visible_child_name("status");
        } else {
            self.load_page();
            return;
        }
        self.sync_spinner();
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(this) = weak.upgrade() {
                this.autofill();
            }
        });
    }

    fn failed(&self, ticket: LikeDetailTicket, message: &str) {
        if !self.feed.borrow_mut().fail(ticket) {
            return;
        }
        if self.items.n_items() == 0 {
            self.status.set_title("加载失败");
            self.status.set_description(Some(message));
            self.status.set_child(Some(&self.retry));
            self.stack.set_visible_child_name("status");
        } else if let Some(toasts) = self.toasts.upgrade() {
            crate::toasts::show(&toasts, message);
        }
        self.sync_spinner();
    }

    fn autofill(self: &Rc<Self>) {
        if self.opened.get()
            && self.popover.is_mapped()
            && self.feed.borrow().can_autofill()
            && content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size())
        {
            self.load_page();
        }
    }

    #[cfg(test)]
    pub(crate) fn spinning(&self) -> bool {
        self.spinner.is_spinning()
    }

    /// Exercise content states without dispatching a network request.
    #[cfg(test)]
    pub(crate) fn check_content_states(self: &Rc<Self>) {
        use bili_api::MsgUser;
        assert_eq!(self.title.label(), "8 人赞了");
        let content = self.popover.child().unwrap();
        assert_eq!(
            (content.width_request(), content.height_request()),
            (320, 400)
        );
        assert!(self.list.model().unwrap().is::<gtk4::NoSelection>());
        assert!(self.list.has_css_class(theme::MSG_LIKE_LIST));
        assert!(self.status.has_css_class(theme::STATUS_PAGE));
        assert!(self.retry.has_css_class(theme::STATUS_PILL));
        self.feed.borrow_mut().open(1);
        let ticket = self.feed.borrow_mut().begin_load().unwrap();
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.spinner));
        self.stack.set_visible_child_name("status");
        self.sync_spinner();
        assert!(self.spinning());
        self.failed(ticket, "fixture-error");
        assert!(!self.spinning());
        assert_eq!(self.status.title(), "加载失败");
        assert_eq!(self.status.child().as_ref(), Some(self.retry.upcast_ref()));
        let retry = self.feed.borrow_mut().begin_load().unwrap();
        assert_eq!(retry, ticket);
        self.loaded(
            retry,
            LikeDetailPage {
                is_end: true,
                ..Default::default()
            },
        );
        assert_eq!(self.status.title(), "暂无点赞详情");
        assert!(!self.spinning());
        self.feed.borrow_mut().open(1);
        let ticket = self.feed.borrow_mut().begin_load().unwrap();
        self.loaded(
            ticket,
            LikeDetailPage {
                items: vec![LikeDetailItem {
                    user: MsgUser {
                        mid: 3001,
                        name: "fixture-detail-user".to_owned(),
                        face: String::new(),
                    },
                    like_time: 1,
                }],
                is_end: true,
                last_mid: 3001,
            },
        );
        assert_eq!(self.stack.visible_child_name().as_deref(), Some("list"));
        assert_eq!(self.items.n_items(), 1);
        assert_eq!(
            self.list.margin_bottom(),
            super::grid_end::END_FOOTER_RESERVE
        );
        assert!(!self.spinning());
        self.list.emit_by_name::<()>("activate", &[&0u32]);
        assert!(self.popover.parent().is_none());
        assert!(!self.spinning());
    }
}

impl Drop for LikeDetailPopover {
    fn drop(&mut self) {
        self.close();
    }
}

fn error_text(error: &bili_api::Error) -> String {
    match error {
        bili_api::Error::NotLoggedIn => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        error => error.to_string(),
    }
}

fn build_list(items: &gio::ListStore, cache: &Rc<CoverCache>) -> gtk4::ListView {
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        if let Some(item) = object.downcast_ref::<gtk4::ListItem>() {
            item.set_child(Some(&LikeUserRow::new().root));
        }
    });
    let cache = Rc::downgrade(cache);
    factory.connect_bind(move |_, object| {
        let Some(item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let Some(row) = LikeUserRow::from_item(item) else {
            return;
        };
        let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let data = object.borrow::<LikeDetailItem>();
        row.avatar.set_text(Some(&data.user.name));
        row.avatar.set_custom_image(None::<&gdk::Texture>);
        row.name.set_label(&data.user.name);
        row.time
            .set_label(&relative_time(data.like_time, unix_now()));
        if !data.user.face.is_empty()
            && let Some(cache) = cache.upgrade()
        {
            let url = crate::cover_cache::avatar_url(&data.user.face);
            let expected = object.downgrade();
            let weak_item = item.downgrade();
            let avatar = row.avatar.downgrade();
            cache.request_once(&url, move |texture| {
                if let Some(item) = weak_item.upgrade()
                    && item.item().as_ref() == expected.upgrade().as_ref().map(|o| o.upcast_ref())
                    && let (Some(avatar), Some(texture)) = (avatar.upgrade(), texture)
                {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
            });
        }
    });
    factory.connect_unbind(|_, object| {
        if let Some(item) = object.downcast_ref::<gtk4::ListItem>()
            && let Some(row) = LikeUserRow::from_item(item)
        {
            row.avatar.set_custom_image(None::<&gdk::Texture>);
        }
    });
    gtk4::ListView::builder()
        .model(&gtk4::NoSelection::new(Some(items.clone())))
        .factory(&factory)
        .single_click_activate(true)
        .hexpand(true)
        .vexpand(true)
        .css_classes([theme::MSG_LIKE_LIST])
        .build()
}
