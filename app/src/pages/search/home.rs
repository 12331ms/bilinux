//! Empty-entry view: trending words on the left, search history on the right.
//! Narrow windows stack both lists with trending words first.
//! Pure widgets: the page owns the history and the requests and connects
//! the callbacks.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::HotWord;
use gtk4::gdk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::theme;

/// Trending words shown.
pub(super) const HOT_LIMIT: u32 = 10;
type WordFn = Rc<dyn Fn(&str)>;

#[derive(Default)]
struct Callbacks {
    search: Option<WordFn>,
    remove: Option<WordFn>,
}

pub(super) struct SearchHome {
    pub root: adw::BreakpointBin,
    history_empty: gtk4::Label,
    history_flow: gtk4::FlowBox,
    pub clear_btn: gtk4::Button,
    /// Words in [`Self::history_flow`] order.
    history: Rc<RefCell<Vec<String>>>,
    /// `loading` / `list` / `failed`.
    hot_stack: gtk4::Stack,
    hot_spinner: gtk4::Spinner,
    hot_loading: Cell<bool>,
    hot_grid: gtk4::Grid,
    pub hot_retry: gtk4::Button,
    callbacks: Rc<RefCell<Callbacks>>,
}

fn heading(text: &str) -> gtk4::Label {
    gtk4::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .height_request(40)
        .css_classes(["heading"])
        .build()
}

impl SearchHome {
    pub fn new() -> Self {
        let callbacks = Rc::new(RefCell::new(Callbacks::default()));
        let history: Rc<RefCell<Vec<String>>> = Rc::default();

        let clear_btn = gtk4::Button::builder()
            .label("清空")
            .valign(gtk4::Align::Center)
            .sensitive(false)
            .css_classes(["flat"])
            .build();
        let history_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        history_header.append(&heading("搜索记录"));
        history_header.append(&clear_btn);
        let history_flow = gtk4::FlowBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .activate_on_single_click(true)
            .homogeneous(false)
            .column_spacing(8)
            .row_spacing(4)
            .min_children_per_line(1)
            .max_children_per_line(1)
            .build();
        let history_block = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .hexpand(true)
            .valign(gtk4::Align::Start)
            .build();
        let history_empty = gtk4::Label::builder()
            .label("暂无搜索记录")
            .xalign(0.0)
            .margin_top(8)
            .css_classes(["dim-label"])
            .build();
        history_block.append(&history_header);
        history_block.append(&history_flow);
        history_block.append(&history_empty);

        let hot_spinner = gtk4::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk4::Align::Center)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        let hot_grid = gtk4::Grid::builder()
            .column_homogeneous(true)
            .column_spacing(16)
            .row_spacing(4)
            .build();
        let hot_retry = gtk4::Button::builder()
            .label("重试")
            .halign(gtk4::Align::Center)
            .css_classes([theme::STATUS_PILL])
            .build();
        let failed = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        failed.append(
            &gtk4::Label::builder()
                .label("热搜加载失败")
                .css_classes(["dim-label"])
                .build(),
        );
        failed.append(&hot_retry);
        let hot_stack = gtk4::Stack::builder().vhomogeneous(false).build();
        hot_stack.add_named(&hot_spinner, Some("loading"));
        hot_stack.add_named(&hot_grid, Some("list"));
        hot_stack.add_named(&failed, Some("failed"));
        let hot_block = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .hexpand(true)
            .valign(gtk4::Align::Start)
            .build();
        hot_block.append(&heading("热搜"));
        hot_block.append(&hot_stack);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .homogeneous(true)
            .spacing(24)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .build();
        content.append(&hot_block);
        content.append(&history_block);
        let clamp = adw::Clamp::builder()
            .maximum_size(1040)
            .tightening_threshold(1040)
            .child(&content)
            .build();
        let scrolled = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .child(&clamp)
            .build();
        crate::widgets::smooth_scroll::install(&scrolled);
        let root = adw::BreakpointBin::builder()
            .width_request(240)
            .height_request(200)
            .child(&scrolled)
            .build();
        let narrow = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 680px").expect("valid breakpoint"),
        );
        narrow.add_setter(
            &content,
            "orientation",
            Some(&gtk4::Orientation::Vertical.to_value()),
        );
        narrow.add_setter(&content, "homogeneous", Some(&false.to_value()));
        root.add_breakpoint(narrow);

        {
            let callbacks = Rc::clone(&callbacks);
            let history = Rc::clone(&history);
            history_flow.connect_child_activated(move |_, child| {
                let word = usize::try_from(child.index())
                    .ok()
                    .and_then(|i| history.borrow().get(i).cloned());
                let search = callbacks.borrow().search.clone();
                if let (Some(f), Some(word)) = (search, word) {
                    f(&word);
                }
            });
        }

        Self {
            root,
            history_empty,
            history_flow,
            clear_btn,
            history,
            hot_stack,
            hot_spinner,
            hot_loading: Cell::new(false),
            hot_grid,
            hot_retry,
            callbacks,
        }
    }

    /// Called with a clicked history / trending word.
    pub fn set_on_search(&self, f: impl Fn(&str) + 'static) {
        self.callbacks.borrow_mut().search = Some(Rc::new(f));
    }

    /// Called with a history word to delete (✕ or the Delete key).
    pub fn set_on_remove(&self, f: impl Fn(&str) + 'static) {
        self.callbacks.borrow_mut().remove = Some(Rc::new(f));
    }

    /// Rebuild the history words (newest first). When a deleted word had
    /// focus, focus moves to the word now at its place (or the last one,
    /// or 清空 / nothing when the list emptied).
    pub fn set_history(&self, words: &[String]) {
        let focused = self.focused_history_index();
        while let Some(child) = self.history_flow.first_child() {
            self.history_flow.remove(&child);
        }
        for word in words {
            self.history_flow.insert(&self.history_child(word), -1);
        }
        *self.history.borrow_mut() = words.to_vec();
        self.history_empty.set_visible(words.is_empty());
        self.clear_btn.set_sensitive(!words.is_empty());
        if let Some(index) = focused
            && !words.is_empty()
        {
            let index = index.min(words.len() - 1);
            if let Some(child) = self
                .history_flow
                .child_at_index(i32::try_from(index).unwrap_or(0))
            {
                child.grab_focus();
            }
        }
    }

    fn focused_history_index(&self) -> Option<usize> {
        let root = self.root.root()?;
        let focus = RootExt::focus(&root)?;
        let child = if let Ok(child) = focus.clone().downcast::<gtk4::FlowBoxChild>() {
            child
        } else {
            focus
                .ancestor(gtk4::FlowBoxChild::static_type())?
                .downcast()
                .ok()?
        };
        if child.parent().as_ref() != Some(self.history_flow.upcast_ref()) {
            return None;
        }
        usize::try_from(child.index()).ok()
    }

    fn history_child(&self, word: &str) -> gtk4::FlowBoxChild {
        let label = gtk4::Label::builder()
            .label(word)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(20)
            .build();
        // Mouse only: the child itself takes focus, Delete removes it.
        let remove = gtk4::Button::builder()
            .icon_name(crate::icons::CLOSE)
            .tooltip_text("删除")
            .valign(gtk4::Align::Center)
            .can_focus(false)
            .focus_on_click(false)
            .css_classes(["flat", "circular", theme::SEARCH_WORD_REMOVE])
            .build();
        let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        content.append(&label);
        content.append(&remove);
        let child = gtk4::FlowBoxChild::builder()
            .child(&content)
            .css_classes([theme::SEARCH_WORD])
            .build();
        {
            let callbacks = Rc::clone(&self.callbacks);
            let word = word.to_owned();
            remove.connect_clicked(move |_| {
                let f = callbacks.borrow().remove.clone();
                if let Some(f) = f {
                    f(&word);
                }
            });
        }
        {
            let keys = gtk4::EventControllerKey::new();
            let callbacks = Rc::clone(&self.callbacks);
            let word = word.to_owned();
            keys.connect_key_pressed(move |_, key, _, _| {
                if !matches!(key, gdk::Key::Delete | gdk::Key::KP_Delete) {
                    return gtk4::glib::Propagation::Proceed;
                }
                let f = callbacks.borrow().remove.clone();
                if let Some(f) = f {
                    f(&word);
                }
                gtk4::glib::Propagation::Stop
            });
            child.add_controller(keys);
        }
        child
    }

    pub fn hot_loading(&self) {
        self.hot_loading.set(true);
        self.hot_spinner.stop();
        self.hot_stack.set_visible_child_name("loading");
    }

    pub fn hot_failed(&self) {
        self.hot_loading.set(false);
        self.hot_spinner.stop();
        self.hot_stack.set_visible_child_name("failed");
    }

    /// Fill the left-hand trending list in rank order.
    pub fn set_hot(&self, words: &[HotWord]) {
        self.hot_loading.set(false);
        self.hot_spinner.stop();
        while let Some(child) = self.hot_grid.first_child() {
            self.hot_grid.remove(&child);
        }
        for (i, word) in words.iter().enumerate() {
            let rank = gtk4::Label::builder()
                .label((i + 1).to_string())
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .build();
            rank.add_css_class(theme::SEARCH_HOT_RANK);
            if i < 3 {
                rank.add_css_class(theme::SEARCH_HOT_TOP);
            } else {
                rank.add_css_class("dim-label");
            }
            let name = gtk4::Label::builder()
                .label(&word.show_name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes([theme::SEARCH_HOT_WORD])
                .build();
            let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
            content.append(&rank);
            content.append(&name);
            let button = gtk4::Button::builder()
                .child(&content)
                .css_classes(["flat", theme::SEARCH_HOT_ROW])
                .build();
            {
                let callbacks = Rc::clone(&self.callbacks);
                let keyword = word.keyword.clone();
                button.connect_clicked(move |_| {
                    let f = callbacks.borrow().search.clone();
                    if let Some(f) = f {
                        f(&keyword);
                    }
                });
            }
            let (col, row) = hot_position(i);
            self.hot_grid.attach(&button, col, row, 1, 1);
        }
        self.hot_stack.set_visible_child_name("list");
    }

    pub fn is_hot_loading(&self) -> bool {
        self.hot_loading.get()
    }

    pub fn set_hot_spinning(&self, spinning: bool) {
        if spinning && self.hot_loading.get() {
            self.hot_spinner.start();
        } else {
            self.hot_spinner.stop();
        }
    }

    /// History words shown, in order (tests).
    #[cfg(test)]
    pub fn history_words(&self) -> Vec<String> {
        self.history.borrow().clone()
    }

    #[cfg(test)]
    pub fn history_visible(&self) -> bool {
        !self.history_empty.is_visible()
    }

    #[cfg(test)]
    pub fn history_child_at(&self, index: i32) -> Option<gtk4::FlowBoxChild> {
        self.history_flow.child_at_index(index)
    }

    #[cfg(test)]
    pub(super) fn hot_spinner(&self) -> &gtk4::Spinner {
        &self.hot_spinner
    }

    #[cfg(test)]
    pub(super) fn hot_grid(&self) -> &gtk4::Grid {
        &self.hot_grid
    }
}

fn hot_position(index: usize) -> (i32, i32) {
    (0, i32::try_from(index).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::hot_position;

    #[test]
    fn hot_rows_keep_rank_order_in_one_column() {
        for i in 0..10 {
            assert_eq!(hot_position(i), (0, i as i32));
        }
    }
}
