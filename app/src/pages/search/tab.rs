//! One result tab of the search page: its own list store, grid, scroller,
//! pagination model and inner state (loading / failed / empty / results),
//! so switching tabs never overwrites another tab's state.
//!
//! The page drives every tab through the object-safe [`TabOps`]; landing a
//! typed page goes through [`ResultTab::merge`].

use std::cell::{Cell, RefCell};

use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use super::model::{EndRule, PageTicket, PagedItem, PagedModel, PagedResponse};

/// Widgets and per-keyword flags of one tab.
pub(super) struct TabUi {
    pub store: gio::ListStore,
    pub grid: gtk4::GridView,
    pub vadj: gtk4::Adjustment,
    grid_end: crate::widgets::grid_end::GridEndOverlay,
    /// Row above the grid (综合: best-match UP card); `None` elsewhere.
    /// It sits in [`Self::top_revealer`], outside the scroller, so the grid
    /// stays the scroller's direct child and keeps its virtualization.
    pub top_row: Option<gtk4::Box>,
    /// Collapses the top row once the grid scrolls past
    /// [`TOP_ROW_COLLAPSE_AT`] and re-expands it back at the top.
    pub top_revealer: Option<gtk4::Revealer>,
    /// `list` (scroller) / `status` (loading, failed, empty).
    pub stack: gtk4::Stack,
    status: adw::StatusPage,
    pub status_spinner: gtk4::Spinner,
    loading: Cell<bool>,
    pub retry_btn: gtk4::Button,
    pub clear_filters_btn: gtk4::Button,
    /// Filter groups shown in the filter bar while this tab is visible.
    pub filters: gtk4::Box,
    /// A request was issued for the current keyword / filters: switching
    /// back to the tab keeps its list instead of loading again.
    pub started: Cell<bool>,
    empty_title: &'static str,
}

impl TabUi {
    pub fn new(
        store: gio::ListStore,
        grid: gtk4::GridView,
        top_row: Option<gtk4::Box>,
        filters: gtk4::Box,
        empty_title: &'static str,
    ) -> Self {
        let scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&scrolled);
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scrolled.set_vexpand(true);
        scrolled.set_child(Some(&grid));
        let vadj = scrolled.vadjustment();
        let grid_end = crate::widgets::grid_end::GridEndOverlay::new(&scrolled, &grid);
        let (list, top_revealer): (gtk4::Widget, _) = match &top_row {
            // No margins: the card's own margin lines its edges up with
            // the grid's cards.
            Some(top) => {
                let revealer = gtk4::Revealer::builder()
                    .transition_type(gtk4::RevealerTransitionType::SlideUp)
                    .transition_duration(200)
                    .reveal_child(true)
                    .visible(false)
                    .child(top)
                    .build();
                connect_collapse(&vadj, &revealer, top);
                let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
                content.append(&revealer);
                content.append(grid_end.widget());
                (content.upcast(), Some(revealer))
            }
            None => (grid_end.widget().clone().upcast(), None),
        };
        let status_spinner = gtk4::Spinner::new();
        status_spinner.set_size_request(32, 32);
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([crate::theme::STATUS_PILL])
            .build();
        let clear_filters_btn = gtk4::Button::builder()
            .label("清除筛选")
            .css_classes([crate::theme::STATUS_PILL])
            .visible(false)
            .build();
        let status = adw::StatusPage::builder().title("搜索中").build();
        status.add_css_class(crate::theme::STATUS_PAGE);
        let stack = gtk4::Stack::new();
        stack.add_named(&list, Some("list"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");
        Self {
            store,
            grid,
            vadj,
            grid_end,
            top_row,
            top_revealer,
            stack,
            status,
            status_spinner,
            loading: Cell::new(true),
            retry_btn,
            clear_filters_btn,
            filters,
            started: Cell::new(false),
            empty_title,
        }
    }

    /// Something to show: list items or the top row's card.
    pub fn has_content(&self) -> bool {
        self.store.n_items() > 0
            || self
                .top_row
                .as_ref()
                .is_some_and(|row| row.first_child().is_some())
    }

    /// Drop every result and scroll to the top; the tab loads again on its
    /// next show. Callers park focus first (see the focus-chain spec).
    pub fn clear(&self) {
        self.store.remove_all();
        self.clear_top_row();
        self.vadj.set_value(0.0);
        self.started.set(false);
        self.loading.set(true);
        self.status_spinner.stop();
        self.retry_btn.set_visible(false);
        self.clear_filters_btn.set_visible(false);
        self.status.set_icon_name(None);
        self.status.set_title("搜索中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        self.stack.set_visible_child_name("status");
        self.grid_end.set_end(false, false);
    }

    /// Drop the top row's card and hide the row entirely (no UP).
    pub fn clear_top_row(&self) {
        if let Some(row) = &self.top_row {
            while let Some(child) = row.first_child() {
                row.remove(&child);
            }
            row.set_visible(false);
        }
        if let Some(revealer) = &self.top_revealer {
            revealer.set_visible(false);
            revealer.set_reveal_child(true);
        }
    }

    /// Show the top row (a card was just appended), expanded.
    pub fn show_top_row(&self) {
        if let Some(row) = &self.top_row {
            row.set_visible(true);
        }
        if let Some(revealer) = &self.top_revealer {
            revealer.set_reveal_child(true);
            revealer.set_visible(true);
        }
    }

    pub fn show_list(&self) {
        self.loading.set(false);
        self.status_spinner.stop();
        self.stack.set_visible_child_name("list");
    }

    pub fn show_loading(&self) {
        self.loading.set(true);
        self.retry_btn.set_visible(false);
        self.clear_filters_btn.set_visible(false);
        self.status.set_icon_name(None);
        self.status.set_title("搜索中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        self.status_spinner.stop();
        self.stack.set_visible_child_name("status");
    }

    pub fn show_failed(&self, message: &str) {
        self.loading.set(false);
        self.status_spinner.stop();
        self.clear_filters_btn.set_visible(false);
        self.status.set_icon_name(Some(crate::icons::CLOUD_OFF));
        self.status.set_title("搜索失败");
        self.status.set_description(Some(message));
        self.status.set_child(Some(&self.retry_btn));
        self.retry_btn.set_visible(true);
        self.stack.set_visible_child_name("status");
    }

    pub fn show_empty(&self, clear_filters: bool) {
        self.loading.set(false);
        self.status_spinner.stop();
        self.retry_btn.set_visible(false);
        self.status.set_icon_name(Some(crate::icons::SEARCH));
        self.status.set_title(self.empty_title);
        self.status.set_description(None);
        self.clear_filters_btn.set_visible(clear_filters);
        self.status.set_child(
            clear_filters
                .then_some(self.clear_filters_btn.upcast_ref::<gtk4::Widget>())
                .or(None),
        );
        self.stack.set_visible_child_name("status");
    }

    pub fn loading(&self) -> bool {
        self.loading.get()
    }

    pub fn set_end(&self, end: bool, has_items: bool) {
        self.grid_end.set_end(end, has_items);
    }
}

/// Grid scroll offset (px) past which the top row collapses; it expands
/// again only back at 0, so small scrolls in between never toggle it.
pub(crate) const TOP_ROW_COLLAPSE_AT: f64 = 48.0;

/// Collapse / expand decision for the top row: `Some(reveal)` when it
/// should change. Never collapses while focus is inside the row.
pub(crate) fn top_row_reveal_with_slack(
    expanded: bool,
    value: f64,
    focus_within: bool,
    scrollable_slack: f64,
    collapse_delta: f64,
) -> Option<bool> {
    if expanded
        && value > TOP_ROW_COLLAPSE_AT
        && !focus_within
        && scrollable_slack > collapse_delta + TOP_ROW_COLLAPSE_AT
    {
        Some(false)
    } else if !expanded && value <= 0.0 {
        Some(true)
    } else {
        None
    }
}

pub(crate) fn top_row_reveal(expanded: bool, value: f64, focus_within: bool) -> Option<bool> {
    top_row_reveal_with_slack(expanded, value, focus_within, f64::INFINITY, 0.0)
}

/// Toggle `revealer` from the grid's `value-changed` only (no timers or
/// tick callbacks); captures the widgets weakly.
fn connect_collapse(vadj: &gtk4::Adjustment, revealer: &gtk4::Revealer, row: &gtk4::Box) {
    let revealer = revealer.downgrade();
    let row = row.downgrade();
    vadj.connect_value_changed(move |adj| {
        let (Some(revealer), Some(row)) = (revealer.upgrade(), row.upgrade()) else {
            return;
        };
        if !revealer.is_visible() {
            return;
        }
        let focus_within = row.state_flags().contains(gtk4::StateFlags::FOCUS_WITHIN);
        let slack = adj.upper() - adj.page_size();
        let collapse_delta = f64::from(row.height().max(0));
        if let Some(reveal) = top_row_reveal_with_slack(
            revealer.reveals_child(),
            adj.value(),
            focus_within,
            slack,
            collapse_delta,
        ) {
            revealer.set_reveal_child(reveal);
        }
    });
}

/// Type-erased operations the page needs on any tab.
pub(super) trait TabOps {
    fn ui(&self) -> &TabUi;
    /// Restart the model (late answers are dropped) and clear the widgets.
    fn reset(&self);
    fn begin_load(&self) -> Option<PageTicket>;
    /// `false` for a stale ticket.
    fn failed(&self, ticket: PageTicket) -> bool;
    /// Near-bottom scroll trigger with the shared hysteresis.
    fn scroll_should_load(&self) -> bool;
    fn can_autofill(&self) -> bool;
    fn end(&self) -> bool;
}

/// A tab over items of type `T`.
pub(super) struct ResultTab<T: PagedItem> {
    pub ui: TabUi,
    pub model: RefCell<PagedModel<T>>,
}

impl<T: PagedItem> ResultTab<T> {
    pub fn new(rule: EndRule, ui: TabUi) -> Self {
        Self {
            ui,
            model: RefCell::new(PagedModel::new(rule)),
        }
    }

    /// Merge a page into the store (new items only, wrapped by `wrap`).
    /// `None` when a reset happened while the request was in flight.
    pub fn merge<R, O>(&self, ticket: PageTicket, page: R, wrap: impl Fn(T) -> O) -> Option<()>
    where
        R: PagedResponse<Item = T>,
        O: IsA<glib::Object>,
    {
        let fresh = self.model.borrow_mut().loaded(ticket, page)?;
        for item in fresh {
            self.ui.store.append(&wrap(item));
        }
        Some(())
    }
}

impl<T: PagedItem> TabOps for ResultTab<T> {
    fn ui(&self) -> &TabUi {
        &self.ui
    }

    fn reset(&self) {
        self.model.borrow_mut().restart();
        self.ui.clear();
    }

    fn begin_load(&self) -> Option<PageTicket> {
        self.model.borrow_mut().begin_load()
    }

    fn failed(&self, ticket: PageTicket) -> bool {
        self.model.borrow_mut().failed(ticket)
    }

    fn scroll_should_load(&self) -> bool {
        let adj = &self.ui.vadj;
        self.model
            .borrow_mut()
            .scroll_should_load(adj.upper(), adj.value(), adj.page_size())
    }

    fn can_autofill(&self) -> bool {
        self.model.borrow().can_autofill()
    }

    fn end(&self) -> bool {
        self.model.borrow().end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_row_collapses_past_48_and_expands_at_0() {
        assert_eq!(top_row_reveal(true, 10.0, false), None);
        assert_eq!(top_row_reveal(true, 48.0, false), None);
        assert_eq!(top_row_reveal(true, 49.0, false), Some(false));
        assert_eq!(top_row_reveal(true, 400.0, true), None, "focus keeps it");
        assert_eq!(
            top_row_reveal_with_slack(true, 49.0, false, 100.0, 100.0),
            None,
            "short list stays expanded"
        );
        assert_eq!(top_row_reveal(false, 20.0, false), None);
        assert_eq!(top_row_reveal(false, 0.0, false), Some(true));
        assert_eq!(top_row_reveal(true, 0.0, false), None);
    }
}
