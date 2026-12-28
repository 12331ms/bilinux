//! Search suggestion list under the search entry: a popover that never
//! takes the keyboard (`autohide = false`, nothing in it focusable), so
//! typing goes on in the entry. Same approach as the comment @-mention
//! list (`mention_popup.rs`). The search page drives it — what it shows,
//! Up / Down ([`SuggestPopup::move_selection`]), Enter
//! ([`SuggestPopup::selected`]) — and a click picks a row. Nothing is
//! selected until Up / Down, so Enter alone searches the entry text. No
//! timers.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::Suggestion;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::theme;

/// Most rows shown (the endpoint returns up to 10).
pub const MAX_ROWS: usize = 10;

/// Pango markup for a suggestion: highlighted runs bold, all text escaped.
pub fn suggestion_markup(segments: &[(String, bool)]) -> String {
    let mut out = String::new();
    for (text, highlighted) in segments {
        let escaped = glib::markup_escape_text(text);
        if *highlighted {
            out.push_str("<b>");
            out.push_str(&escaped);
            out.push_str("</b>");
        } else {
            out.push_str(&escaped);
        }
    }
    out
}

type PickFn = Rc<dyn Fn(&str)>;

pub struct SuggestPopup {
    popover: gtk4::Popover,
    list: gtk4::Box,
    /// Shown rows in order, with the word each one searches.
    rows: RefCell<Vec<(gtk4::Label, String)>>,
    selected: Cell<Option<usize>>,
    on_pick: RefCell<Option<PickFn>>,
    slf: RefCell<Weak<Self>>,
}

impl SuggestPopup {
    pub fn new() -> Rc<Self> {
        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        // Not autohide: no grab, no focus move; keys stay with the entry.
        let popover = gtk4::Popover::builder()
            .position(gtk4::PositionType::Bottom)
            .autohide(false)
            .has_arrow(false)
            .can_focus(false)
            .child(&list)
            .css_classes([theme::MENTION_POPUP])
            .build();
        popover.set_offset(0, 4);
        let this = Rc::new(Self {
            popover,
            list,
            rows: RefCell::new(Vec::new()),
            selected: Cell::new(None),
            on_pick: RefCell::new(None),
            slf: RefCell::new(Weak::new()),
        });
        *this.slf.borrow_mut() = Rc::downgrade(&this);
        this
    }

    pub fn popover(&self) -> &gtk4::Popover {
        &self.popover
    }

    /// Called with the clicked row's word.
    pub fn set_on_pick(&self, f: impl Fn(&str) + 'static) {
        *self.on_pick.borrow_mut() = Some(Rc::new(f));
    }

    pub fn is_open(&self) -> bool {
        self.popover.is_visible()
    }

    /// Replace the rows with `suggestions` (first [`MAX_ROWS`], nothing
    /// selected) and show the list under its parent, `width` wide. An
    /// empty list hides instead.
    pub fn show(&self, suggestions: &[Suggestion], width: i32) {
        self.rebuild(suggestions);
        if self.rows.borrow().is_empty() {
            self.hide();
            return;
        }
        self.list.set_width_request(width.max(1));
        let height = self.popover.parent().map_or(1, |p| p.height().max(1));
        self.popover
            .set_pointing_to(Some(&gdk::Rectangle::new(0, 0, width.max(1), height)));
        if !self.popover.is_visible() {
            self.popover.popup();
        }
    }

    pub fn hide(&self) {
        if self.popover.is_visible() {
            self.popover.popdown();
        }
    }

    /// The selected row's word, if a row is selected.
    pub fn selected(&self) -> Option<String> {
        let index = self.selected.get()?;
        self.rows.borrow().get(index).map(|(_, w)| w.clone())
    }

    /// Move the selection by `delta` rows, wrapping around; from no
    /// selection, Down picks the first row and Up the last.
    pub fn move_selection(&self, delta: i32) {
        let n = self.rows.borrow().len();
        if n == 0 {
            return;
        }
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        let next = match self.selected.get() {
            None if delta >= 0 => 0,
            None => n - 1,
            Some(cur) => (i64::try_from(cur).unwrap_or(0) + i64::from(delta)).rem_euclid(n),
        };
        self.select(usize::try_from(next).ok());
    }

    fn select(&self, index: Option<usize>) {
        let rows = self.rows.borrow();
        if let Some((row, _)) = self.selected.get().and_then(|i| rows.get(i)) {
            row.remove_css_class(theme::REPLY_HIGHLIGHT);
        }
        let index = index.filter(|&i| i < rows.len());
        if let Some((row, _)) = index.and_then(|i| rows.get(i)) {
            row.add_css_class(theme::REPLY_HIGHLIGHT);
        }
        self.selected.set(index);
    }

    fn rebuild(&self, suggestions: &[Suggestion]) {
        self.select(None);
        self.rows.borrow_mut().clear();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let mut rows = Vec::new();
        for suggestion in suggestions.iter().take(MAX_ROWS) {
            let row = self.build_row(suggestion, rows.len());
            self.list.append(&row);
            rows.push((row, suggestion.value.clone()));
        }
        *self.rows.borrow_mut() = rows;
    }

    fn build_row(&self, suggestion: &Suggestion, index: usize) -> gtk4::Label {
        let row = gtk4::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes([theme::MENTION_ROW])
            .build();
        row.set_markup(&suggestion_markup(&suggestion.segments));
        // Pressed, not released: the pick lands before anything can move
        // focus or close the list.
        let click = gtk4::GestureClick::new();
        let weak = self.slf.borrow().clone();
        click.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.select(Some(index));
            let word = this.selected();
            // Bind before calling: the handler hides / rebuilds us.
            let handler = this.on_pick.borrow().clone();
            if let (Some(f), Some(word)) = (handler, word) {
                f(&word);
            }
        });
        row.add_controller(click);
        row
    }

    /// Words shown, in order (tests).
    #[cfg(test)]
    pub fn shown(&self) -> Vec<String> {
        self.rows.borrow().iter().map(|(_, w)| w.clone()).collect()
    }
}

impl Drop for SuggestPopup {
    fn drop(&mut self) {
        // Parented by the search page with `set_parent`: nothing else
        // unparents it, and a parent must not finalize with it attached.
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_bolds_highlights_and_escapes() {
        let segments = vec![("原神".to_owned(), true), (" <&> 攻略".to_owned(), false)];
        assert_eq!(
            suggestion_markup(&segments),
            "<b>原神</b> &lt;&amp;&gt; 攻略"
        );
        assert_eq!(suggestion_markup(&[]), "");
    }
}
