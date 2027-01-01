//! Related archives. Clicking replaces the current detail video.

use std::cell::Cell;
use std::rc::Rc;

use crate::vod::VodContent;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::panels::read_job::ReadJob;
use crate::panels::{DetailCtx, Panel, hide_header_in_tabs, on_first_map, panel_header};
use crate::runtime;
use crate::theme;
use crate::widgets::related_row::{RelatedData, RelatedObject, RelatedRow};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Resource {
    Archive(String),
    Pgc(u64),
}

impl Resource {
    fn for_content(content: &VodContent) -> Self {
        match content {
            VodContent::Archive(info) => Self::Archive(info.bvid.clone()),
            VodContent::Pgc { season, .. } => Self::Pgc(season.season_id),
        }
    }
}

pub struct RelatedPanel {
    widget: gtk4::Widget,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    items: gio::ListStore,
    mapped: Cell<bool>,
    alive: Cell<bool>,
    generation: Cell<u64>,
    resource: std::cell::RefCell<Resource>,
    job: ReadJob,
    ctx: Rc<DetailCtx>,
    slf: std::cell::RefCell<Option<std::rc::Weak<Self>>>,
}

impl RelatedPanel {
    #[cfg(test)]
    pub(crate) fn test_state(&self) -> (u64, Option<tokio::task::AbortHandle>, gio::ListStore) {
        (
            self.generation.get(),
            self.job.test_handle(),
            self.items.clone(),
        )
    }

    pub fn new(ctx: Rc<DetailCtx>) -> Rc<Self> {
        let items = gio::ListStore::new::<RelatedObject>();
        let handlers = Rc::new(std::cell::RefCell::new(None::<ActivateFn>));
        let list = build_list(&items, &ctx, &handlers);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&list)
            .build();
        crate::widgets::smooth_scroll::install(&scroll);
        let status = adw::StatusPage::builder()
            .title("相关推荐")
            .css_classes([theme::STATUS_PAGE])
            .build();
        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.set_vhomogeneous(false);
        stack.set_hhomogeneous(false);
        stack.set_vexpand(true);
        stack.set_hexpand(true);
        stack.add_named(&scroll, Some("list"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");
        status.set_description(Some("加载中…"));

        let header = panel_header("相关推荐", None, None::<&gtk4::Widget>);
        hide_header_in_tabs(&header);
        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .css_classes([theme::PANEL_SURFACE])
            .build();
        root.append(&header);
        root.append(&stack);

        let resource = Resource::for_content(&ctx.content.borrow());
        let this = Rc::new(Self {
            widget: root.upcast(),
            stack,
            status,
            items,
            mapped: Cell::new(false),
            alive: Cell::new(true),
            generation: Cell::new(0),
            resource: std::cell::RefCell::new(resource),
            job: ReadJob::default(),
            ctx,
            slf: std::cell::RefCell::new(None),
        });
        *this.slf.borrow_mut() = Some(Rc::downgrade(&this));
        {
            let weak = Rc::downgrade(&this);
            *handlers.borrow_mut() = Some(Rc::new(move |row| {
                if let Some(this) = weak.upgrade() {
                    this.on_activate(row);
                }
            }));
        }
        {
            let weak = Rc::downgrade(&this);
            on_first_map(&this.widget, move || {
                if let Some(this) = weak.upgrade() {
                    this.mapped.set(true);
                    this.reload();
                }
            });
        }
        this
    }

    fn reload(self: &Rc<Self>) {
        if !self.alive.get() || !self.mapped.get() {
            return;
        }
        self.job.cancel();
        self.generation.set(self.generation.get().wrapping_add(1));
        self.ctx.park_panel_focus(&self.widget);
        self.items.remove_all();
        self.status.set_title("相关推荐");
        self.status.set_description(Some("加载中…"));
        self.stack.set_visible_child_name("status");
        let client = self.ctx.client.clone();
        let resource = self.resource.borrow().clone();
        let requested = resource.clone();
        let ticket_gen = self.generation.get();
        let task = runtime::spawn(async move {
            match requested {
                Resource::Archive(bvid) => client
                    .related(&bvid)
                    .await
                    .map(|items| items.into_iter().map(RelatedData::Archive).collect()),
                Resource::Pgc(ss) => client
                    .pgc_related(ss)
                    .await
                    .map(|items| items.into_iter().map(RelatedData::Pgc).collect()),
            }
        });
        let instance = self.job.start(task.abort_handle());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if !this.job.finish(instance)
                || !this.alive.get()
                || this.generation.get() != ticket_gen
                || *this.resource.borrow() != resource
            {
                return;
            }
            match result {
                Ok(Ok(items)) => this.on_loaded(items),
                Ok(Err(e)) => this.on_failed(&e.to_string()),
                Err(e) => this.on_failed(&format!("related join: {e}")),
            }
        });
    }

    fn on_loaded(&self, items: Vec<RelatedData>) {
        for item in items {
            self.items.append(&RelatedObject::new(item));
        }
        if self.items.n_items() == 0 {
            self.status.set_title("暂无相关推荐");
            self.status.set_description(None);
            self.stack.set_visible_child_name("status");
        } else {
            self.stack.set_visible_child_name("list");
        }
    }

    fn on_failed(&self, message: &str) {
        self.status.set_title("相关推荐加载失败");
        self.status.set_description(Some(message));
        self.stack.set_visible_child_name("status");
    }

    fn on_activate(&self, row: &RelatedRow) {
        let Some(item) = row.bound_item() else {
            return;
        };
        self.ctx.switch(item.target());
    }
}

type ActivateFn = Rc<dyn Fn(&RelatedRow)>;

fn build_list(
    items: &gio::ListStore,
    ctx: &Rc<DetailCtx>,
    handlers: &Rc<std::cell::RefCell<Option<ActivateFn>>>,
) -> gtk4::ListView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    let has_tab_bg = ctx.open_tab_bg.is_some();
    let open_tab_bg = ctx.open_tab_bg.clone();
    factory.connect_setup({
        let handlers = Rc::clone(handlers);
        move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let row = RelatedRow::new();
            row.set_open_tab_bg(open_tab_bg.clone());
            {
                let handlers = Rc::clone(&handlers);
                row.connect_activated(move |row| {
                    if let Some(f) = handlers.borrow().clone() {
                        f(row);
                    }
                });
            }
            list_item.set_child(Some(&row));
        }
    });
    {
        let cache = Rc::clone(&ctx.cache);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(row) = list_item.child().and_downcast::<RelatedRow>() else {
                return;
            };
            let Some(obj) = list_item.item().and_downcast::<RelatedObject>() else {
                return;
            };
            row.bind(&obj, &cache);
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(row) = list_item.child().and_downcast::<RelatedRow>() {
            row.unbind();
        }
    });
    let list = gtk4::ListView::new(Some(selection), Some(factory));
    list.add_css_class(theme::RELATED_LIST);
    if has_tab_bg {
        crate::tab_open::install_list_menu_keys::<RelatedRow>(&list, |row| {
            row.popup_menu(None);
        });
    }
    list
}

impl Panel for RelatedPanel {
    fn preserves_view(&self, content: &VodContent) -> bool {
        let next = Resource::for_content(content);
        matches!(next, Resource::Pgc(_)) && *self.resource.borrow() == next
    }

    fn widget(&self) -> gtk4::Widget {
        self.widget.clone()
    }

    fn on_video_changed(&self, content: &VodContent) {
        if !self.alive.get() {
            return;
        }
        let resource = Resource::for_content(content);
        if matches!(&resource, Resource::Pgc(_)) && *self.resource.borrow() == resource {
            return;
        }
        self.job.cancel();
        self.generation.set(self.generation.get().wrapping_add(1));
        *self.resource.borrow_mut() = resource;
        if !self.mapped.get() {
            self.ctx.park_panel_focus(&self.widget);
            self.items.remove_all();
            self.status.set_description(Some("加载中…"));
            self.stack.set_visible_child_name("status");
        }
        if self.mapped.get()
            && let Some(this) = self.slf.borrow().as_ref().and_then(std::rc::Weak::upgrade)
        {
            this.reload();
        }
    }

    fn teardown(&self) {
        self.alive.set(false);
        self.job.cancel();
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}
