//! Parts / season list, under a 「播放列表 n / N」 section while a
//! 「播放全部」 queue plays. Hidden when the archive is a single P with no
//! collection and there is no queue. The season title row carries a small
//! 「订阅」 / 「已订阅」 button for someone else's season; its state comes
//! from the detail page's one relation read (`Interactions`).

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use crate::vod::VodContent;
use bili_api::VideoInfo;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gio, pango};

use crate::feed_model::format_duration;
use crate::interact::{SeasonSub, Subscriber};
use crate::layout_build;
use crate::panels::{
    DetailCtx, Panel, PlayTarget, hide_header_in_tabs, panel_header, parts_is_empty,
};
use crate::subscribe_button::{SubscribeModel, subscribe_label};
use crate::theme;

/// Widget names of a row's trailing children: bind finds them by name, not
/// by position, so they cannot be confused.
const TRAILING_NAME: &str = "parts-trailing";
const LOCATE_NAME: &str = "parts-locate";
const SUBSCRIBE_NAME: &str = "parts-subscribe";

/// Position of a row within its visual group (`boxed-list` edge rounding for
/// entries, top margin suppression for the first group header).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct RowPosition {
    first: bool,
    last: bool,
}

pub struct PartsPanel {
    widget: gtk4::Widget,
    list: gtk4::ListView,
    scroll: gtk4::ScrolledWindow,
    floating_locate: gtk4::Button,
    /// Cached row index of the primary currently playing entry, keyed by the
    /// `current_cid` it was computed for so scroll events stay O(1) while
    /// out-of-band cid changes still invalidate the cache.
    cached_target: Cell<Option<u32>>,
    cached_target_cid: Cell<u64>,
    items: gio::ListStore,
    ctx: Rc<DetailCtx>,
    /// Queue position the rows were last bound with (refresh only the rows
    /// that change).
    shown_pos: Cell<Option<usize>>,
    /// Index of the season title row, if the list has one.
    season_row: Cell<Option<u32>>,
    /// Season subscription state the rows were last bound with: another
    /// interaction (like, coin) does not rebind the row.
    shown_season: Cell<Option<SeasonSub>>,
    /// Keeps the `Interactions` subscription alive (it holds a weak one).
    season_watch: RefCell<Option<Rc<Subscriber>>>,
    /// Pending one-shot idle that scrolls to the current entry when mapped.
    auto_locate_idle: RefCell<Option<glib::SourceId>>,
}

/// Row index of queue item `pos` (row 0 is the queue header).
fn queue_row(pos: usize) -> u32 {
    u32::try_from(pos.saturating_add(1)).unwrap_or(u32::MAX)
}

glib::wrapper! {
    pub struct PartsObject(ObjectSubclass<imp::PartsObjectImp>);
}

mod imp {
    use super::*;

    pub struct PartsObjectImp {
        pub(super) row: OnceCell<PartsRow>,
        pub(super) pos: Cell<RowPosition>,
        pub(super) target: Cell<Option<u32>>,
        pub(super) count: RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PartsObjectImp {
        type ParentType = glib::Object;
        type Type = super::PartsObject;
        const NAME: &'static str = "BilinuxPartsObject";

        fn new() -> Self {
            Self {
                row: OnceCell::new(),
                pos: Cell::new(RowPosition::default()),
                target: Cell::new(None),
                count: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for PartsObjectImp {}
}

impl PartsObject {
    fn new(row: PartsRow) -> Self {
        let this: Self = glib::Object::new();
        this.imp().row.set(row).expect("parts row set once");
        this
    }

    fn row(&self) -> &PartsRow {
        self.imp().row.get().expect("parts row set in constructor")
    }

    fn pos(&self) -> RowPosition {
        self.imp().pos.get()
    }

    fn set_pos(&self, pos: RowPosition) {
        self.imp().pos.set(pos);
    }

    fn count(&self) -> Option<String> {
        self.imp().count.borrow().clone()
    }

    fn set_count(&self, count: Option<String>) {
        *self.imp().count.borrow_mut() = count;
    }
}

#[derive(Debug, Clone)]
enum PartsRow {
    Header(String),
    /// The season's title row: carries the subscribe button.
    SeasonHeader {
        title: String,
        season_id: i64,
        owner_mid: i64,
    },
    /// 「播放列表 n / N」 with the locate button; the label is read from
    /// the queue at bind time.
    QueueHeader,
    QueueItem {
        index: usize,
        title: String,
        duration: u32,
    },
    Part {
        cid: u64,
        title: String,
        duration: u32,
    },
    PgcEpisode {
        season_id: u64,
        ep_id: u64,
        title: String,
        duration: Option<f64>,
        playable: bool,
    },
    Episode {
        bvid: String,
        cid: u64,
        title: String,
        duration: u32,
    },
}

impl PartsPanel {
    pub fn new(ctx: Rc<DetailCtx>) -> Rc<Self> {
        let items = gio::ListStore::new::<PartsObject>();
        let selection = gtk4::NoSelection::new(Some(items.clone()));
        let factory = gtk4::SignalListItemFactory::new();
        factory.connect_setup({
            let ctx = Rc::clone(&ctx);
            move |_, object| {
                let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let row = build_row();
                if let Some(locate) = named_child(&row, LOCATE_NAME).and_downcast::<gtk4::Button>()
                {
                    let ctx = Rc::clone(&ctx);
                    let item = list_item.downgrade();
                    locate.connect_clicked(move |btn| {
                        let Some(obj) = item
                            .upgrade()
                            .and_then(|i| i.item())
                            .and_downcast::<PartsObject>()
                        else {
                            return;
                        };
                        let target = if matches!(obj.row(), PartsRow::QueueHeader) {
                            ctx.queue.borrow().as_ref().map(|q| queue_row(q.pos))
                        } else {
                            obj.imp().target.get()
                        };
                        let Some(target) = target else {
                            return;
                        };
                        if let Some(list) = btn
                            .ancestor(gtk4::ListView::static_type())
                            .and_downcast::<gtk4::ListView>()
                        {
                            list.scroll_to(target, gtk4::ListScrollFlags::NONE, None);
                        }
                    });
                }
                if let Some(subscribe) =
                    named_child(&row, SUBSCRIBE_NAME).and_downcast::<gtk4::Button>()
                {
                    let list_item = list_item.downgrade();
                    let ctx = Rc::clone(&ctx);
                    subscribe.connect_clicked(move |_| {
                        let Some(obj) = list_item
                            .upgrade()
                            .and_then(|item| item.item())
                            .and_downcast::<PartsObject>()
                        else {
                            return;
                        };
                        let PartsRow::SeasonHeader { season_id, .. } = obj.row() else {
                            return;
                        };
                        if ctx.interactions.season_sub().id() != *season_id {
                            return;
                        }
                        ctx.interactions.toggle_season_subscription(Some(Rc::clone(
                            &ctx.on_subscription_changed,
                        )));
                    });
                }
                let click = gtk4::GestureClick::new();
                {
                    let list_item = list_item.downgrade();
                    let ctx = Rc::clone(&ctx);
                    click.connect_released(move |_, _, _, _| {
                        let Some(obj) = list_item
                            .upgrade()
                            .and_then(|item| item.item())
                            .and_downcast::<PartsObject>()
                        else {
                            return;
                        };
                        activate(&ctx, obj.row());
                    });
                }
                row.add_controller(click);
                list_item.set_child(Some(&row));
            }
        });
        factory.connect_bind({
            let ctx = Rc::clone(&ctx);
            move |_, object| {
                let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let Some(row) = list_item.child().and_downcast::<gtk4::Box>() else {
                    return;
                };
                let Some(obj) = list_item.item().and_downcast::<PartsObject>() else {
                    return;
                };
                let queue = ctx.queue.borrow();
                let queue = queue.as_ref().map(|q| (q.header_label(), q.pos));
                let pgc_current = pgc_row_is_current(obj.row(), &ctx.content.borrow());
                bind_row(
                    &row,
                    obj.row(),
                    obj.pos(),
                    obj.count().as_deref(),
                    obj.imp().target.get(),
                    ctx.current_cid.get(),
                    queue,
                    ctx.own_mid,
                    ctx.interactions.season_sub(),
                    pgc_current,
                );
            }
        });
        let list = gtk4::ListView::new(Some(selection), Some(factory));
        list.add_css_class(theme::PARTS_LIST);
        let weak = Rc::downgrade(&ctx);
        list.connect_activate(move |list, position| {
            if let Some(ctx) = weak.upgrade()
                && let Some(obj) = list
                    .model()
                    .and_then(|m| m.item(position))
                    .and_downcast::<PartsObject>()
                && matches!(obj.row(), PartsRow::PgcEpisode { .. })
            {
                activate(&ctx, obj.row());
            }
        });
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&list)
            .build();
        crate::widgets::smooth_scroll::install(&scroll);
        let header = panel_header("分 P", None, None::<&gtk4::Widget>);
        hide_header_in_tabs(&header);
        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .css_classes([theme::PANEL_SURFACE])
            .build();
        root.append(&header);
        let overlay = gtk4::Overlay::new();
        overlay.set_vexpand(true);
        overlay.set_child(Some(&scroll));
        let floating_locate = gtk4::Button::builder()
            .icon_name(crate::icons::MY_LOCATION)
            .tooltip_text("定位到当前播放")
            .css_classes([theme::PARTS_LOCATE])
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::End)
            .margin_end(12)
            .margin_bottom(12)
            .width_request(36)
            .height_request(36)
            .visible(false)
            .build();
        floating_locate.update_property(&[gtk4::accessible::Property::Label("定位到当前播放")]);
        overlay.add_overlay(&floating_locate);
        root.append(&overlay);
        let this = Rc::new(Self {
            widget: root.upcast(),
            list,
            scroll,
            floating_locate,
            cached_target: Cell::new(None),
            cached_target_cid: Cell::new(0),
            items,
            ctx,
            shown_pos: Cell::new(None),
            season_row: Cell::new(None),
            shown_season: Cell::new(None),
            season_watch: RefCell::new(None),
            auto_locate_idle: RefCell::new(None),
        });
        this.widget.connect_map({
            let weak = Rc::downgrade(&this);
            move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.schedule_auto_locate();
                }
            }
        });
        this.widget.connect_unmap({
            let weak = Rc::downgrade(&this);
            move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.cancel_auto_locate();
                }
            }
        });
        this.scroll.vadjustment().connect_value_changed({
            let weak = Rc::downgrade(&this);
            move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.update_floating_locate();
                }
            }
        });
        this.floating_locate.connect_clicked({
            let weak = Rc::downgrade(&this);
            move |_| {
                if let Some(panel) = weak.upgrade()
                    && let Some(target) = panel.current_target_row()
                {
                    panel
                        .list
                        .scroll_to(target, gtk4::ListScrollFlags::NONE, None);
                }
            }
        });
        let content = this.ctx.content.borrow().clone();
        this.bind_content(&content);
        let watch: Rc<Subscriber> = {
            let this = Rc::downgrade(&this);
            Rc::new(move |_| {
                if let Some(this) = this.upgrade() {
                    this.refresh_season_row();
                }
            })
        };
        this.ctx.interactions.subscribe(&watch);
        *this.season_watch.borrow_mut() = Some(watch);
        this
    }

    fn schedule_auto_locate(self: &Rc<Self>) {
        self.cancel_auto_locate();
        let weak = Rc::downgrade(self);
        let id = glib::idle_add_local_once(move || {
            let Some(panel) = weak.upgrade() else {
                return;
            };
            panel.auto_locate_idle.borrow_mut().take();
            if !panel.widget.is_mapped() || !panel.list.is_mapped() {
                return;
            }
            if let Some(target) = panel.current_target_row() {
                panel
                    .list
                    .scroll_to(target, gtk4::ListScrollFlags::NONE, None);
                panel.update_floating_locate();
            }
        });
        *self.auto_locate_idle.borrow_mut() = Some(id);
    }

    fn cancel_auto_locate(&self) {
        if let Some(id) = self.auto_locate_idle.borrow_mut().take() {
            id.remove();
        }
    }

    fn refresh_target_cache(&self) {
        let cid = self.ctx.current_cid.get();
        let content = self.ctx.content.borrow();
        let rows: Vec<_> = (0..self.items.n_items())
            .filter_map(|i| self.items.item(i).and_downcast::<PartsObject>())
            .collect();
        self.cached_target.set(primary_target(
            &rows,
            cid,
            &content,
            self.ctx.queue.borrow().as_ref().map(|q| q.pos),
        ));
        self.cached_target_cid.set(cid);
    }

    fn current_target_row(&self) -> Option<u32> {
        if self.ctx.current_cid.get() != self.cached_target_cid.get() {
            self.refresh_target_cache();
        }
        self.cached_target.get()
    }

    fn update_floating_locate(&self) {
        let visible =
            self.scroll.vadjustment().value() > 48.0 && self.current_target_row().is_some();
        if visible != self.floating_locate.is_visible() {
            self.floating_locate.set_visible(visible);
        }
    }

    /// The season subscription state changed: rebind the season title row
    /// only.
    fn refresh_season_row(&self) {
        let season = self.ctx.interactions.season_sub();
        if self.shown_season.replace(Some(season)) == Some(season) {
            return;
        }
        if let Some(row) = self.season_row.get() {
            self.rebind_row(row);
        }
    }

    /// Rebind row `row` by swapping in a fresh object carrying the same
    /// `PartsRow`. `items_changed(row, 1, 1)` with the same object is not
    /// enough: the list view keeps the existing row widget for an item it
    /// already shows and does not run `bind` again.
    ///
    /// A focused row (its locate / subscribe button) loses focus with the
    /// swap; focus then goes back to that row so Tab stays in the list.
    fn rebind_row(&self, row: u32) {
        let Some(obj) = self.items.item(row).and_downcast::<PartsObject>() else {
            return;
        };
        let had_focus = self.focus_in_list();
        let fresh = PartsObject::new(obj.row().clone());
        fresh.set_pos(obj.pos());
        fresh.imp().target.set(obj.imp().target.get());
        fresh.set_count(obj.count());
        self.items.splice(row, 1, &[fresh]);
        if had_focus && !self.focus_in_list() {
            self.list.scroll_to(row, gtk4::ListScrollFlags::FOCUS, None);
        }
    }

    fn focus_in_list(&self) -> bool {
        self.list
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus.is_mapped() && focus.is_ancestor(&self.list))
    }

    /// Rebuilds every row in one `splice` (a queue can hold 1000 items).
    fn bind_content(&self, content: &VodContent) {
        self.ctx.park_panel_focus(&self.widget);
        match content {
            VodContent::Archive(info) => self.bind(info, content),
            VodContent::Pgc { season, .. } => {
                let rows = pgc_rows(season)
                    .into_iter()
                    .map(PartsObject::new)
                    .collect::<Vec<_>>();
                decorate_rows(&rows, 0, content);
                self.shown_pos.set(None);
                self.season_row.set(None);
                self.shown_season.set(None);
                layout_build::set_panel_visible(&self.widget, true);
                self.items.splice(0, self.items.n_items(), &rows);
            }
        }
        self.refresh_target_cache();
        self.update_floating_locate();
    }

    fn bind(&self, info: &VideoInfo, content: &VodContent) {
        let mut rows: Vec<PartsObject> = Vec::new();
        {
            let queue = self.ctx.queue.borrow();
            self.shown_pos.set(queue.as_ref().map(|q| q.pos));
            if let Some(queue) = queue.as_ref() {
                rows.push(PartsObject::new(PartsRow::QueueHeader));
                for (index, item) in queue.items.iter().enumerate() {
                    rows.push(PartsObject::new(PartsRow::QueueItem {
                        index,
                        title: item.title.clone(),
                        duration: item.duration,
                    }));
                }
            }
        }
        let visible = !parts_is_empty(info) || !rows.is_empty();
        layout_build::set_panel_visible(&self.widget, visible);
        append_parts(&mut rows, info);
        decorate_rows(&rows, self.ctx.current_cid.get(), content);
        self.season_row.set(
            rows.iter()
                .position(|obj| matches!(obj.row(), PartsRow::SeasonHeader { .. }))
                .and_then(|i| u32::try_from(i).ok()),
        );
        self.shown_season
            .set(Some(self.ctx.interactions.season_sub()));
        self.items.splice(0, self.items.n_items(), &rows);
    }

    /// Queue position moved without a switch: rebind the header and the
    /// old / new current rows only.
    fn refresh_queue_pos(&self) {
        self.refresh_target_cache();
        self.update_floating_locate();
        let pos = self.ctx.queue.borrow().as_ref().map(|q| q.pos);
        let old = self.shown_pos.replace(pos);
        if old == pos {
            return;
        }
        let mut rows = vec![0u32];
        rows.extend(old.map(queue_row));
        rows.extend(pos.map(queue_row));
        rows.dedup();
        for row in rows {
            self.rebind_row(row);
        }
    }
}

fn activate(ctx: &DetailCtx, row: &PartsRow) {
    match row {
        PartsRow::Header(_) | PartsRow::SeasonHeader { .. } | PartsRow::QueueHeader => {}
        PartsRow::PgcEpisode {
            season_id,
            ep_id,
            playable,
            ..
        } => {
            if *playable {
                ctx.switch(PlayTarget::Pgc {
                    season_id: Some(*season_id),
                    intent: bili_api::pgc::PgcRef {
                        id: bili_api::pgc::PgcId::Episode(*ep_id),
                        start: None,
                    },
                });
            } else {
                ctx.toast("此目录项没有可用媒体");
            }
        }
        PartsRow::QueueItem { index, .. } => ctx.jump_queue(*index),
        PartsRow::Part { cid, .. } => ctx.switch(PlayTarget::Cid(*cid)),
        PartsRow::Episode { bvid, cid, .. } => ctx.switch(PlayTarget::Video {
            bvid: bvid.clone(),
            cid: Some(*cid),
        }),
    }
}

fn append_parts(rows: &mut Vec<PartsObject>, info: &VideoInfo) {
    if parts_is_empty(info) {
        return;
    }
    if info.pages.len() > 1 {
        rows.push(PartsObject::new(PartsRow::Header("分P".into())));
        for page in &info.pages {
            let title = if page.part.is_empty() {
                format!("P{}", page.page)
            } else {
                format!("P{} {}", page.page, page.part)
            };
            rows.push(PartsObject::new(PartsRow::Part {
                cid: page.cid,
                title,
                duration: page.duration,
            }));
        }
    }
    if let Some(season) = &info.season {
        // The uploader owns the season when the payload has no owner.
        let owner_mid = if season.mid > 0 {
            season.mid
        } else {
            info.owner_mid
        };
        rows.push(PartsObject::new(PartsRow::SeasonHeader {
            title: season.title.clone(),
            season_id: season.id,
            owner_mid,
        }));
        for section in &season.sections {
            if !section.title.is_empty() && season.sections.len() > 1 {
                rows.push(PartsObject::new(PartsRow::Header(section.title.clone())));
            }
            for ep in &section.episodes {
                rows.push(PartsObject::new(PartsRow::Episode {
                    bvid: ep.bvid.clone(),
                    cid: ep.cid,
                    title: ep.title.clone(),
                    duration: ep.duration,
                }));
            }
        }
    }
}

/// Directory order is preserved, including rows with no validated media.
fn pgc_rows(season: &bili_api::pgc::PgcSeason) -> Vec<PartsRow> {
    let mut rows = vec![PartsRow::Header("正片".into())];
    let append = |rows: &mut Vec<PartsRow>, episodes: &[bili_api::pgc::PgcEpisode]| {
        rows.extend(episodes.iter().map(|ep| PartsRow::PgcEpisode {
            season_id: season.season_id,
            ep_id: ep.ep_id,
            title: if ep.badge.is_empty() {
                crate::vod::episode_title(ep)
            } else {
                format!("{} · {}", crate::vod::episode_title(ep), ep.badge)
            },
            duration: ep.duration_s(),
            playable: ep.is_playable(),
        }));
    };
    append(&mut rows, &season.episodes);
    for section in &season.sections {
        rows.push(PartsRow::Header(if section.title.is_empty() {
            "附加剧集".into()
        } else {
            section.title.clone()
        }));
        append(&mut rows, &section.episodes);
    }
    rows
}

fn pgc_row_is_current(row: &PartsRow, content: &VodContent) -> bool {
    matches!((row, content),
        (PartsRow::PgcEpisode { season_id, ep_id, .. }, VodContent::Pgc { season, current })
            if *season_id == season.season_id && *ep_id == current.ep_id)
}

fn is_header(row: &PartsRow) -> bool {
    matches!(
        row,
        PartsRow::Header(_) | PartsRow::SeasonHeader { .. } | PartsRow::QueueHeader
    )
}

fn row_is_current(row: &PartsRow, cid: u64, content: &VodContent) -> bool {
    match row {
        PartsRow::Part { cid: row_cid, .. } | PartsRow::Episode { cid: row_cid, .. } => {
            *row_cid == cid
        }
        PartsRow::PgcEpisode { .. } => pgc_row_is_current(row, content),
        _ => false,
    }
}

fn primary_target(
    rows: &[PartsObject],
    cid: u64,
    content: &VodContent,
    queue_pos: Option<usize>,
) -> Option<u32> {
    rows.iter().position(|obj| row_is_current(obj.row(), cid, content))
        .or_else(|| rows.iter().position(|obj| matches!(obj.row(), PartsRow::QueueItem { index, .. } if Some(*index) == queue_pos)))
        .map(|i| i as u32)
}

/// Tag each row with its group-edge flags (`boxed-list` top/bottom rounding)
/// and each section header with its `"current/total"` or `"total"` count.
fn decorate_rows(rows: &[PartsObject], current_cid: u64, content: &VodContent) {
    let len = rows.len();
    for (idx, obj) in rows.iter().enumerate() {
        if is_header(obj.row()) {
            obj.set_pos(RowPosition {
                first: idx == 0,
                last: false,
            });
            if matches!(obj.row(), PartsRow::QueueHeader) {
                obj.set_count(None);
                continue;
            }
            let mut total = 0usize;
            let mut current_pos = None;
            obj.imp().target.set(None);
            for (offset, entry) in rows[idx + 1..].iter().enumerate() {
                if is_header(entry.row()) {
                    if matches!(obj.row(), PartsRow::SeasonHeader { .. })
                        && matches!(entry.row(), PartsRow::Header(_))
                    {
                        continue;
                    }
                    break;
                }
                total += 1;
                if row_is_current(entry.row(), current_cid, content) && current_pos.is_none() {
                    current_pos = Some(total);
                    obj.imp().target.set(Some((idx + 1 + offset) as u32));
                }
            }
            let count = match (current_pos, total) {
                (Some(cur), n) if n > 0 => Some(format!("{cur}/{n}")),
                (None, n) if n > 0 => Some(format!("{n}")),
                _ => None,
            };
            obj.set_count(count);
        } else {
            let first = idx == 0 || is_header(rows[idx - 1].row());
            let last = idx + 1 == len || is_header(rows[idx + 1].row());
            obj.set_pos(RowPosition { first, last });
            obj.set_count(None);
        }
    }
}

/// One row: the title label, trailing count/duration label, then the (hidden)
/// season subscribe button, then the (hidden) section locate button.
fn build_row() -> gtk4::Box {
    let label = gtk4::Label::builder()
        .xalign(0.0)
        .valign(gtk4::Align::Center)
        .ellipsize(pango::EllipsizeMode::End)
        .wrap(true)
        .lines(2)
        .hexpand(true)
        .build();
    let trailing = gtk4::Label::builder()
        .name(TRAILING_NAME)
        .xalign(1.0)
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    let row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .build();
    row.append(&label);
    row.append(&trailing);
    let subscribe = gtk4::Button::builder()
        .name(SUBSCRIBE_NAME)
        .label(subscribe_label(
            crate::subscribe_button::SubscribeState::Off,
        ))
        .css_classes(["flat", "caption"])
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    row.append(&subscribe);
    let locate = gtk4::Button::builder()
        .name(LOCATE_NAME)
        .icon_name(crate::icons::MY_LOCATION)
        .tooltip_text("定位到当前播放")
        .css_classes(["flat"])
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    locate.update_property(&[gtk4::accessible::Property::Label("定位到当前播放")]);
    row.append(&locate);
    row
}

fn named_child(row: &gtk4::Box, name: &str) -> Option<gtk4::Widget> {
    let mut child = row.first_child();
    while let Some(widget) = child {
        if widget.widget_name() == name {
            return Some(widget);
        }
        child = widget.next_sibling();
    }
    None
}

/// The subscribe button's state on `row`, or `None` when it is hidden:
/// only on the season title row, with a session, on someone else's season,
/// once the state of that very season is known.
fn season_button(row: &PartsRow, own_mid: i64, season: SeasonSub) -> Option<SubscribeModel> {
    let PartsRow::SeasonHeader {
        season_id,
        owner_mid,
        ..
    } = row
    else {
        return None;
    };
    let shown = *season_id > 0
        && own_mid > 0
        && *owner_mid != own_mid
        && season.id() == *season_id
        && season.model().known();
    shown.then(|| season.model())
}

/// Fill a row built by [`build_row`].
#[allow(clippy::too_many_arguments)]
fn bind_row(
    row: &gtk4::Box,
    parts_row: &PartsRow,
    pos: RowPosition,
    count: Option<&str>,
    target: Option<u32>,
    current_cid: u64,
    queue: Option<(String, usize)>,
    own_mid: i64,
    season: SeasonSub,
    pgc_current: bool,
) {
    let is_current = match parts_row {
        PartsRow::QueueItem { index, .. } => queue.as_ref().is_some_and(|(_, p)| *p == *index),
        PartsRow::Part { cid, .. } | PartsRow::Episode { cid, .. } => *cid == current_cid,
        PartsRow::PgcEpisode { .. } => pgc_current,
        PartsRow::Header(_) | PartsRow::SeasonHeader { .. } | PartsRow::QueueHeader => false,
    };
    let mut row_classes = Vec::with_capacity(4);
    if is_header(parts_row) {
        row_classes.push(theme::PARTS_GROUP_HEAD);
        if pos.first {
            row_classes.push(theme::PARTS_GROUP_FIRST);
        }
    } else {
        row_classes.push(theme::PARTS_ROW);
        if pos.first {
            row_classes.push(theme::PARTS_ROW_FIRST);
        }
        if pos.last {
            row_classes.push(theme::PARTS_ROW_LAST);
        }
        if is_current {
            row_classes.push(theme::PARTS_CURRENT);
        }
    }
    row.set_css_classes(&row_classes);

    let trailing = named_child(row, TRAILING_NAME).and_downcast::<gtk4::Label>();
    if let Some(label) = row.first_child().and_downcast::<gtk4::Label>() {
        bind_labels(&label, trailing.as_ref(), parts_row, count, queue);
    }
    if let Some(locate) = named_child(row, LOCATE_NAME) {
        locate.set_visible(matches!(parts_row, PartsRow::QueueHeader) || target.is_some());
    }
    if let Some(subscribe) = named_child(row, SUBSCRIBE_NAME).and_downcast::<gtk4::Button>() {
        match season_button(parts_row, own_mid, season) {
            Some(model) => {
                subscribe.set_label(subscribe_label(model.state()));
                // A sibling of the (insensitive) title label: stays usable.
                subscribe.set_sensitive(!model.busy());
                subscribe.set_visible(true);
            }
            None => subscribe.set_visible(false),
        }
    }
}

/// `queue`: the queue's header label and position, when there is one.
fn bind_labels(
    label: &gtk4::Label,
    trailing: Option<&gtk4::Label>,
    row: &PartsRow,
    count: Option<&str>,
    queue: Option<(String, usize)>,
) {
    let set_trailing = |text: Option<String>, class: &str| {
        let Some(trailing) = trailing else {
            return;
        };
        if let Some(text) = text.filter(|s| !s.is_empty()) {
            trailing.set_label(&text);
            trailing.set_css_classes(&[class, "dim-label"]);
            trailing.set_visible(true);
        } else {
            trailing.set_label("");
            trailing.set_visible(false);
        }
    };
    match row {
        PartsRow::Header(text) | PartsRow::SeasonHeader { title: text, .. } => {
            label.set_label(text);
            label.set_css_classes(&[theme::PARTS_GROUP_TITLE]);
            label.set_sensitive(false);
            set_trailing(count.map(str::to_owned), theme::PARTS_GROUP_COUNT);
        }
        PartsRow::QueueHeader => {
            label.set_label(&queue.map(|(text, _)| text).unwrap_or_default());
            label.set_css_classes(&[theme::PARTS_GROUP_TITLE]);
            label.set_sensitive(true);
            set_trailing(None, theme::PARTS_GROUP_COUNT);
        }
        PartsRow::QueueItem {
            title, duration, ..
        } => {
            label.set_label(title);
            label.set_css_classes(&[theme::PARTS_ROW_TITLE]);
            label.set_sensitive(true);
            set_trailing(
                (*duration > 0).then(|| format_duration(*duration)),
                theme::PARTS_ROW_DUR,
            );
        }
        PartsRow::PgcEpisode {
            title,
            duration,
            playable,
            ..
        } => {
            let unavailable = if *playable { "" } else { " · 无可用媒体" };
            label.set_label(&format!("{title}{unavailable}"));
            label.set_css_classes(&[theme::PARTS_ROW_TITLE]);
            label.set_sensitive(*playable);
            set_trailing(
                duration.map(|s| format_duration(s as u32)),
                theme::PARTS_ROW_DUR,
            );
        }
        PartsRow::Part {
            title, duration, ..
        }
        | PartsRow::Episode {
            title, duration, ..
        } => {
            label.set_label(title);
            label.set_css_classes(&[theme::PARTS_ROW_TITLE]);
            label.set_sensitive(true);
            set_trailing(
                (*duration > 0).then(|| format_duration(*duration)),
                theme::PARTS_ROW_DUR,
            );
        }
    }
}

impl Panel for PartsPanel {
    fn widget(&self) -> gtk4::Widget {
        self.widget.clone()
    }

    fn on_video_changed(&self, content: &VodContent) {
        self.bind_content(content);
    }

    fn on_queue_pos_changed(&self) {
        self.refresh_queue_pos();
    }

    fn teardown(&self) {
        self.cancel_auto_locate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscribe_button::SubscribeState;

    #[test]
    fn pgc_rows_keep_main_extras_missing_media_and_full_current_identity() {
        let server = crate::vod::page_tests::mock();
        let prepared = crate::vod::page_tests::pgc(&server, None);
        let VodContent::Pgc {
            mut season,
            current,
        } = prepared.content
        else {
            panic!("PGC")
        };
        let rows = pgc_rows(&season);
        assert_eq!(rows.len(), 8);
        assert!(matches!(&rows[0], PartsRow::Header(title) if title == "正片"));
        assert!(matches!(
            &rows[3],
            PartsRow::PgcEpisode {
                ep_id: 3003,
                playable: false,
                ..
            }
        ));
        assert!(matches!(&rows[4], PartsRow::Header(title) if title == "PV&其他"));
        assert!(matches!(&rows[5], PartsRow::PgcEpisode { ep_id: 3011, .. }));
        assert!(matches!(&rows[6], PartsRow::Header(title) if title == "OP&ED"));
        assert!(matches!(&rows[7], PartsRow::PgcEpisode { ep_id: 3012, .. }));
        let content = VodContent::Pgc {
            season: season.clone(),
            current: current.clone(),
        };
        assert!(pgc_row_is_current(&rows[1], &content));
        assert!(!pgc_row_is_current(&rows[2], &content));
        season.season_id += 1;
        assert!(!pgc_row_is_current(
            &rows[1],
            &VodContent::Pgc { season, current }
        ));
    }

    #[test]
    fn section_targets_cover_parts_and_nested_collections() {
        let mut info = season_info();
        let content = VodContent::Archive(info.clone());
        let check = |info: &VideoInfo, expected: &[(usize, Option<u32>)]| {
            let mut rows = Vec::new();
            append_parts(&mut rows, info);
            decorate_rows(&rows, 9, &content);
            for &(index, target) in expected {
                assert_eq!(rows[index].imp().target.get(), target, "header {index}");
            }
            rows
        };
        let rows = check(&info, &[(0, Some(1))]);
        assert_eq!(primary_target(&rows, 9, &content, None), Some(1));
        info.season.as_mut().unwrap().sections[0].title = "第一组".into();
        let mut other = info.season.as_ref().unwrap().sections[0].clone();
        other.title = "第二组".into();
        other.episodes[0].cid = 10;
        info.season.as_mut().unwrap().sections.push(other);
        check(&info, &[(0, Some(2)), (1, Some(2)), (3, None)]);
        info.pages.push(bili_api::VideoPage {
            cid: 10,
            page: 2,
            ..info.pages[0].clone()
        });
        let rows = check(
            &info,
            &[(0, Some(1)), (3, Some(5)), (4, Some(5)), (6, None)],
        );
        assert_eq!(primary_target(&rows, 9, &content, None), Some(1));
        let mut combined = vec![
            PartsObject::new(PartsRow::QueueHeader),
            PartsObject::new(PartsRow::QueueItem {
                index: 0,
                title: "队列".into(),
                duration: 0,
            }),
        ];
        combined.extend(rows);
        decorate_rows(&combined, 9, &content);
        assert_eq!(primary_target(&combined, 9, &content, Some(0)), Some(3));
        assert_eq!(primary_target(&combined, 99, &content, Some(0)), Some(1));
        assert_eq!(primary_target(&combined, 99, &content, None), None);
    }

    #[test]
    fn pgc_section_targets_cover_main_and_extras() {
        let server = crate::vod::page_tests::mock();
        let prepared = crate::vod::page_tests::pgc(&server, None);
        let VodContent::Pgc {
            season,
            mut current,
        } = prepared.content
        else {
            panic!("PGC")
        };
        for (ep_id, header, target) in [(3001, 0, 1), (3011, 4, 5), (3012, 6, 7)] {
            current.ep_id = ep_id;
            let content = VodContent::Pgc {
                season: season.clone(),
                current: current.clone(),
            };
            let rows: Vec<_> = pgc_rows(&season)
                .into_iter()
                .map(PartsObject::new)
                .collect();
            decorate_rows(&rows, 0, &content);
            assert_eq!(rows[header].imp().target.get(), Some(target));
            assert_eq!(primary_target(&rows, 0, &content, None), Some(target));
            for i in [0, 4, 6] {
                if i != header {
                    assert_eq!(rows[i].imp().target.get(), None);
                }
            }
        }
    }

    fn season(id: i64, subscribed: Option<bool>) -> SeasonSub {
        let mut season = SeasonSub::default();
        season.reset(id);
        if let Some(subscribed) = subscribed {
            let stamp = season.read_stamp();
            assert!(season.apply_read(stamp, subscribed));
        }
        season
    }

    fn header(season_id: i64, owner_mid: i64) -> PartsRow {
        PartsRow::SeasonHeader {
            title: "合集".into(),
            season_id,
            owner_mid,
        }
    }

    #[test]
    fn season_button_only_on_someone_elses_known_season() {
        let known = season(5, Some(true));
        let shown = season_button(&header(5, 100), 42, known).expect("shown");
        assert_eq!(shown.state(), SubscribeState::On);
        assert!(
            season_button(&header(5, 42), 42, known).is_none(),
            "own season"
        );
        assert!(
            season_button(&header(5, 100), 0, known).is_none(),
            "logged out"
        );
        assert!(
            season_button(&header(0, 100), 42, known).is_none(),
            "no season id"
        );
        assert!(
            season_button(&header(6, 100), 42, known).is_none(),
            "the state is for another season"
        );
        assert!(
            season_button(&header(5, 100), 42, season(5, None)).is_none(),
            "not known yet"
        );
        for row in [
            PartsRow::Header("分P".into()),
            PartsRow::QueueHeader,
            PartsRow::Part {
                cid: 1,
                title: "P1".into(),
                duration: 1,
            },
        ] {
            assert!(season_button(&row, 42, known).is_none(), "{row:?}");
        }
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux parts_row_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn parts_row_widget_checks() {
        gtk4::test_synced(|| {
            gtk4::init().expect("display");

            let row = build_row();
            let label = row
                .first_child()
                .and_downcast::<gtk4::Label>()
                .expect("label first");
            let subscribe = named_child(&row, SUBSCRIBE_NAME)
                .and_downcast::<gtk4::Button>()
                .expect("subscribe button");
            let locate = named_child(&row, LOCATE_NAME)
                .and_downcast::<gtk4::Button>()
                .expect("locate button");
            assert_ne!(subscribe, locate);
            assert_eq!(
                row.last_child().as_ref(),
                Some(locate.upcast_ref::<gtk4::Widget>())
            );
            assert!(subscribe.has_css_class("flat"));

            // Season title row of someone else's season, subscribed.
            let known = season(5, Some(true));
            let trailing = named_child(&row, TRAILING_NAME)
                .and_downcast::<gtk4::Label>()
                .expect("trailing label");
            let first_pos = RowPosition {
                first: true,
                last: false,
            };
            bind_row(
                &row,
                &header(5, 100),
                first_pos,
                Some("1/4"),
                Some(1),
                0,
                None,
                42,
                known,
                false,
            );
            assert_eq!(label.label(), "合集");
            assert!(!label.is_sensitive(), "title rows are not entries");
            assert!(row.has_css_class(theme::PARTS_GROUP_HEAD));
            assert!(row.has_css_class(theme::PARTS_GROUP_FIRST));
            assert!(trailing.is_visible());
            assert_eq!(trailing.label(), "1/4");
            assert!(subscribe.is_visible());
            assert!(subscribe.is_sensitive(), "the button stays usable");
            assert_eq!(subscribe.label().as_deref(), Some("已订阅"));
            assert!(locate.is_visible());

            // Busy: greyed out until the answer.
            let mut busy = known;
            assert!(busy.begin().is_some());
            bind_row(
                &row,
                &header(5, 100),
                first_pos,
                Some("1/4"),
                None,
                0,
                None,
                42,
                busy,
                false,
            );
            assert!(subscribe.is_visible() && !subscribe.is_sensitive());
            let mut off = season(5, Some(false));
            bind_row(
                &row,
                &header(5, 100),
                first_pos,
                Some("1/4"),
                None,
                0,
                None,
                42,
                off,
                false,
            );
            assert_eq!(subscribe.label().as_deref(), Some("订阅"));
            assert!(subscribe.is_sensitive());

            // Own season, logged out, unknown state: hidden.
            bind_row(
                &row,
                &header(5, 42),
                first_pos,
                None,
                None,
                0,
                None,
                42,
                known,
                false,
            );
            assert!(!subscribe.is_visible());
            bind_row(
                &row,
                &header(5, 100),
                first_pos,
                None,
                None,
                0,
                None,
                0,
                known,
                false,
            );
            assert!(!subscribe.is_visible());
            off.logged_out();
            bind_row(
                &row,
                &header(5, 100),
                first_pos,
                None,
                None,
                0,
                None,
                42,
                off,
                false,
            );
            assert!(!subscribe.is_visible());

            // The queue header (recycled row): locate only.
            bind_row(
                &row,
                &PartsRow::QueueHeader,
                first_pos,
                None,
                None,
                0,
                Some(("播放列表 1 / 3".into(), 0)),
                42,
                known,
                false,
            );
            assert!(locate.is_visible());
            assert!(!subscribe.is_visible());
            assert!(!trailing.is_visible());
            assert_eq!(label.label(), "播放列表 1 / 3");

            // An episode (recycled row): current accent highlight + trailing duration.
            bind_row(
                &row,
                &PartsRow::Episode {
                    bvid: "BV1xx411c7mD".into(),
                    cid: 9,
                    title: "第一集".into(),
                    duration: 60,
                },
                RowPosition {
                    first: true,
                    last: true,
                },
                None,
                None,
                9,
                None,
                42,
                known,
                false,
            );
            assert!(!locate.is_visible() && !subscribe.is_visible());
            assert!(label.is_sensitive());
            assert_eq!(label.label(), "第一集");
            assert!(trailing.is_visible());
            assert_eq!(trailing.label(), "1:00");
            assert!(row.has_css_class(theme::PARTS_ROW));
            assert!(row.has_css_class(theme::PARTS_ROW_FIRST));
            assert!(row.has_css_class(theme::PARTS_ROW_LAST));
            assert!(row.has_css_class(theme::PARTS_CURRENT));
        });
    }

    fn pump(until: impl Fn() -> bool) {
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            while ctx.iteration(false) {}
            if until() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Bound rows on screen: (label text, is current, subscribe button, locate button).
    fn bound_rows(root: &gtk4::Widget) -> Vec<(String, bool, gtk4::Button, gtk4::Button)> {
        let mut out = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(widget) = stack.pop() {
            if let Some(row) = widget.downcast_ref::<gtk4::Box>()
                && let Some(subscribe) =
                    named_child(row, SUBSCRIBE_NAME).and_downcast::<gtk4::Button>()
                && let Some(locate) = named_child(row, LOCATE_NAME).and_downcast::<gtk4::Button>()
                && let Some(label) = row.first_child().and_downcast::<gtk4::Label>()
            {
                out.push((
                    label.label().to_string(),
                    row.has_css_class(theme::PARTS_CURRENT),
                    subscribe,
                    locate,
                ));
                continue;
            }
            let mut child = widget.first_child();
            while let Some(c) = child {
                stack.push(c.clone());
                child = c.next_sibling();
            }
        }
        out
    }

    fn test_ctx(info: VideoInfo, queue: Option<crate::play_queue::PlayQueue>) -> Rc<DetailCtx> {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let toasts = libadwaita::ToastOverlay::new();
        let interactions = crate::interact::Interactions::new(client.clone(), toasts.clone());
        // No cookie: reset leaves the season state unknown, no request.
        interactions.reset(&info);
        let router_window = gtk4::Window::new();
        let router = crate::link_open::LinkRouter::new(
            client.clone(),
            &router_window,
            crate::link_open::LinkHooks {
                open_space: Rc::new(|_, _| {}),
                open_search: Rc::new(|_| {}),
                open_dynamic: Rc::new(|_| {}),
                open_article: Rc::new(|_| {}),
                open_prepared: Rc::new(|_| Ok(())),
                open_live: Rc::new(|_| Ok(())),
                toast: Rc::new(|_| {}),
            },
        );
        Rc::new(DetailCtx {
            generation: Cell::new(0),
            current_cid: Cell::new(info.pages.first().map_or(0, |p| p.cid)),
            content: RefCell::new(VodContent::Archive(info)),
            media_dimensions: Rc::new(|| None),
            playback_status: Rc::new(String::new),
            park_focus: Rc::new(|| {}),
            cache: crate::cover_cache::CoverCache::new(client.clone()),
            client,
            toasts,
            pref: bili_api::Preference::default(),
            open_space: Rc::new(|_, _| {}),
            open_search: Rc::new(|_| {}),
            position: Rc::new(|| None),
            switch: RefCell::new(None),
            seek: RefCell::new(None),
            router,
            interactions,
            queue: RefCell::new(queue),
            jump_queue: RefCell::new(None),
            own_mid: 42,
            on_subscription_changed: Rc::new(|_, _| {}),
            pgc_follow: crate::pgc_follow::PgcFollowStore::new(),
            open_tab_bg: None,
        })
    }

    fn season_info() -> VideoInfo {
        VideoInfo {
            bvid: "BV1xx411c7mD".into(),
            aid: 1,
            title: "第一集".into(),
            pic: String::new(),
            owner_name: "UP".into(),
            owner_mid: 100,
            owner_face: String::new(),
            pages: vec![bili_api::VideoPage {
                page: 1,
                cid: 9,
                part: String::new(),
                duration: 60,
                width: 1920,
                height: 1080,
            }],
            desc: String::new(),
            pubdate: 0,
            stat: bili_api::VideoStat::default(),
            season: Some(bili_api::Season {
                id: 5,
                title: "合集标题".into(),
                mid: 100,
                sections: vec![bili_api::SeasonSection {
                    id: 1,
                    title: String::new(),
                    episodes: vec![bili_api::SeasonEpisode {
                        bvid: "BV1xx411c7mD".into(),
                        aid: 1,
                        cid: 9,
                        title: "第一集".into(),
                        duration: 60,
                    }],
                }],
            }),
            copyright: 1,
            no_reprint: false,
            argue_msg: String::new(),
        }
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn parts_locate_scroll_widget_checks() {
        gtk4::test_synced(|| {
            gtk4::init().expect("display");
            let _ = libadwaita::init();
            let mut info = season_info();
            let page = info.pages[0].clone();
            info.pages = (0..100)
                .map(|i| bili_api::VideoPage {
                    cid: 9 + i,
                    page: (i + 1) as u32,
                    part: format!("分P {i}"),
                    ..page.clone()
                })
                .collect();
            let ctx = test_ctx(info, None);
            let panel = PartsPanel::new(Rc::clone(&ctx));
            let window = gtk4::Window::builder()
                .default_width(400)
                .default_height(400)
                .child(&panel.widget())
                .build();
            window.present();
            pump(|| !bound_rows(&panel.widget()).is_empty());
            assert!(!panel.floating_locate.is_visible());
            let (_, _, _, locate) = bound_rows(&panel.widget())
                .into_iter()
                .find(|(text, _, _, _)| text == "分P")
                .expect("parts header");
            assert!(locate.is_visible());
            locate.emit_clicked();
            panel.scroll.vadjustment().set_value(1000.0);
            pump(|| panel.floating_locate.is_visible());
            assert!(panel.floating_locate.is_visible());
            pump(|| panel.floating_locate.is_mapped() && panel.floating_locate.width() > 0);
            let bounds = panel
                .floating_locate
                .compute_bounds(&panel.widget())
                .expect("button bounds");
            assert!(bounds.width() >= 36.0 && bounds.height() >= 36.0);
            panel.floating_locate.emit_clicked();
            pump(|| panel.scroll.vadjustment().value() < 100.0);
            assert!(panel.scroll.vadjustment().value() < 100.0);
            panel.scroll.vadjustment().set_value(0.0);
            assert!(!panel.floating_locate.is_visible());
            // Rebinding a deep current part gives the header an exact new target.
            ctx.current_cid.set(79);
            panel.on_video_changed(&ctx.content.borrow());
            panel.scroll.vadjustment().set_value(0.0);
            pump(|| {
                bound_rows(&panel.widget())
                    .iter()
                    .any(|(t, _, _, _)| t == "分P")
            });
            let (_, _, _, locate) = bound_rows(&panel.widget())
                .into_iter()
                .find(|(t, _, _, _)| t == "分P")
                .expect("rebound header");
            locate.emit_clicked();
            pump(|| panel.scroll.vadjustment().value() > 500.0);
            assert!(panel.scroll.vadjustment().value() > 500.0);
            ctx.current_cid.set(9999);
            panel.scroll.vadjustment().set_value(1000.0);
            assert!(!panel.floating_locate.is_visible());
            window.destroy();
        });
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn parts_auto_locate_on_open_widget_checks() {
        gtk4::test_synced(|| {
            gtk4::init().expect("display");
            let _ = libadwaita::init();
            let mut info = season_info();
            let page = info.pages[0].clone();
            info.pages = (0..100)
                .map(|i| bili_api::VideoPage {
                    cid: 9 + i,
                    page: (i + 1) as u32,
                    part: format!("分P {i}"),
                    ..page.clone()
                })
                .collect();
            let ctx = test_ctx(info, None);
            ctx.current_cid.set(79); // P71 (row 71)
            let panel = PartsPanel::new(Rc::clone(&ctx));
            let stack = libadwaita::ViewStack::new();
            let other = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            stack.add_titled_with_icon(&other, Some("intro"), "简介", crate::icons::INFO);
            stack.add_titled_with_icon(
                &panel.widget(),
                Some("parts"),
                "分P",
                crate::icons::PLAYLIST,
            );
            stack.set_visible_child(&other);
            let window = gtk4::Window::builder()
                .default_width(400)
                .default_height(400)
                .child(&stack)
                .build();
            window.present();
            pump(|| other.is_mapped());
            assert!(!panel.widget().is_mapped());

            // First time opening the Parts tab: auto-scrolls to P71.
            stack.set_visible_child(&panel.widget());
            pump(|| {
                panel.scroll.vadjustment().value() > 500.0
                    && bound_rows(&panel.widget())
                        .iter()
                        .any(|(t, cur, _, _)| t == "P71 分P 70" && *cur)
            });
            assert!(panel.scroll.vadjustment().value() > 500.0);
            assert!(
                bound_rows(&panel.widget())
                    .iter()
                    .any(|(t, cur, _, _)| t == "P71 分P 70" && *cur)
            );

            // User manually scrolls away, switches tabs, then reopens Parts:
            // auto-scrolls back to the current video.
            panel.scroll.vadjustment().set_value(0.0);
            pump(|| panel.scroll.vadjustment().value() < 10.0);
            stack.set_visible_child(&other);
            pump(|| !panel.widget().is_mapped());
            stack.set_visible_child(&panel.widget());
            pump(|| {
                panel.scroll.vadjustment().value() > 500.0
                    && bound_rows(&panel.widget())
                        .iter()
                        .any(|(t, cur, _, _)| t == "P71 分P 70" && *cur)
            });
            assert!(panel.scroll.vadjustment().value() > 500.0);

            // Switching away immediately cancels any pending auto-locate idle.
            stack.set_visible_child(&other);
            assert!(panel.auto_locate_idle.borrow().is_none());
            panel.teardown();
            window.destroy();
        });
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux parts_panel_refresh_widget_checks -- --ignored --test-threads=1
    /// The real panel: rows bound while the season state is unknown must
    /// show the button once the relation read lands, and a queue step
    /// without a switch must relabel the header and the current mark.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn parts_panel_refresh_widget_checks() {
        gtk4::test_synced(|| {
            gtk4::init().expect("display");
            let _ = libadwaita::init();

            let queue = crate::play_queue::PlayQueue::new(
                "稍后再看",
                (1..=3)
                    .map(|i| crate::play_queue::QueueItem {
                        bvid: format!("BV1xx411c7m{i}"),
                        title: format!("队列{i}"),
                        duration: 0,
                    })
                    .collect(),
            );
            let ctx = test_ctx(season_info(), queue);
            let panel = PartsPanel::new(Rc::clone(&ctx));
            let window = gtk4::Window::builder()
                .default_width(400)
                .default_height(800)
                .child(&panel.widget())
                .build();
            window.present();
            let root = panel.widget();
            let season_row = |root: &gtk4::Widget| {
                bound_rows(root)
                    .into_iter()
                    .find(|(text, _, _, _)| text == "合集标题")
            };
            pump(|| season_row(&root).is_some());
            let (_, _, subscribe, locate) = season_row(&root).expect("season row bound");
            assert!(!subscribe.is_visible(), "state unknown at first bind");
            assert!(
                locate.is_visible(),
                "locate is independent of subscription state"
            );
            locate.emit_clicked();
            assert_eq!(ctx.queue.borrow().as_ref().unwrap().pos, 0);

            // The relation read lands (Interactions::reset's path → notify).
            ctx.interactions.test_season_read(5, true);
            pump(|| season_row(&root).is_some_and(|(_, _, b, _)| b.is_visible()));
            let (_, _, subscribe, _) = season_row(&root).expect("season row bound");
            assert!(
                subscribe.is_visible(),
                "button shows once the state is known"
            );
            assert_eq!(subscribe.label().as_deref(), Some("已订阅"));

            // Queue step without a switch: header and current highlight follow.
            let header = |root: &gtk4::Widget| {
                bound_rows(root)
                    .into_iter()
                    .find(|(text, _, _, _)| text.starts_with("播放列表"))
            };
            let (text, _, _, locate) = header(&root).expect("header");
            assert_eq!(text, "播放列表 1 / 3");
            // Focus on the locate button must survive the header's rebind.
            assert!(locate.grab_focus());
            if let Some(q) = ctx.queue.borrow_mut().as_mut() {
                q.pos = 2;
            }
            panel.on_queue_pos_changed();
            pump(|| header(&root).is_some_and(|(t, _, _, _)| t == "播放列表 3 / 3"));
            let (text, _, _, locate) = header(&root).expect("header");
            assert_eq!(text, "播放列表 3 / 3");
            assert!(locate.is_visible());
            let focus = gtk4::prelude::GtkWindowExt::focus(&window);
            assert!(
                focus.is_some_and(|f| f.is_ancestor(&root) && f.is_visible() && f.is_mapped()),
                "focus stays on a live widget in the panel"
            );
            let rows: Vec<(String, bool)> = bound_rows(&root)
                .into_iter()
                .map(|(t, cur, _, _)| (t, cur))
                .collect();
            assert!(rows.iter().any(|(t, cur)| t == "队列3" && *cur), "{rows:?}");
            assert!(
                rows.iter().any(|(t, cur)| t == "队列1" && !*cur),
                "{rows:?}"
            );

            window.destroy();
        });
    }
}
