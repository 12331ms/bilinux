//! Dynamic action row (feed card bottom, detail page): forward · comment ·
//! like in three equal cells, same look as the old read-only stat row
//! (`StatIcon` 18 + `.bilinux-dyn-stat`). Forward and like are flat
//! buttons (`.bilinux-dyn-action`); comment stays read-only. Everything
//! shown comes from the bound [`DynState`] (re-rendered on `notify`);
//! clicks go to [`DynActions`].
//!
//! Inside the dynamics `GridView` the buttons claim their own clicks, so
//! the grid item does not activate. An insensitive button (busy, logged
//! out) gets no events, so its cell claims the press instead.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::dyn_interact::{DynActions, DynState, RepostTarget};
use crate::feed_model::stat_text;
use crate::theme;
use crate::widgets::stat_icon::{StatGlyph, StatIcon};

/// Glyph size (logical px): the row spans a wide card in three equal
/// cells, so it is a step larger than the recommend card's 14px.
const GLYPH_SIZE: i32 = 18;
/// Label class (14px, line height 20, see the home CSS).
const STAT_CLASS: &str = "bilinux-dyn-stat";
const LOGIN_TIP: &str = "登录后可用";

/// What the row is showing.
struct Bound {
    state: DynState,
    comments: u64,
    handler: glib::SignalHandlerId,
    actions: Option<Rc<DynActions>>,
    target: RepostTarget,
}

mod imp {
    use super::*;

    pub struct DynActionRow {
        pub(super) forward_btn: gtk4::Button,
        pub(super) forward_box: gtk4::Box,
        pub(super) forward_label: gtk4::Label,
        pub(super) forward_count: gtk4::Label,
        pub(super) comment_cell: gtk4::Box,
        pub(super) comment_box: gtk4::Box,
        pub(super) comment_label: gtk4::Label,
        pub(super) comment_count: gtk4::Label,
        pub(super) like_btn: gtk4::Button,
        pub(super) like_box: gtk4::Box,
        pub(super) like_icon: StatIcon,
        pub(super) like_label: gtk4::Label,
        pub(super) like_count: gtk4::Label,
        pub(super) bound: RefCell<Option<Bound>>,
        pub(super) detail: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynActionRow {
        const NAME: &'static str = "BilinuxDynActionRow";
        type Type = super::DynActionRow;
        type ParentType = gtk4::Box;

        fn new() -> Self {
            let label = || {
                gtk4::Label::builder()
                    .single_line_mode(true)
                    .css_classes([STAT_CLASS])
                    .build()
            };
            let count = || {
                gtk4::Label::builder()
                    .single_line_mode(true)
                    .visible(false)
                    .css_classes([STAT_CLASS, "dim-label"])
                    .build()
            };
            let content = |glyph: StatGlyph, main: &gtk4::Label, num: &gtk4::Label| {
                let cell = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(4)
                    .halign(gtk4::Align::Center)
                    .build();
                let icon = StatIcon::new(glyph);
                icon.set_size_request(GLYPH_SIZE, GLYPH_SIZE);
                icon.set_valign(gtk4::Align::Center);
                cell.append(&icon);
                cell.append(main);
                cell.append(num);
                (cell, icon)
            };
            let button = || {
                gtk4::Button::builder()
                    .hexpand(true)
                    .halign(gtk4::Align::Fill)
                    .valign(gtk4::Align::Fill)
                    // Focus on click would scroll the grid row into view.
                    .focus_on_click(false)
                    .css_classes(["flat", theme::INTERACT_BTN, theme::DYN_ACTION, "dim-label"])
                    .build()
            };
            let forward_label = label();
            let forward_count = count();
            let (forward_box, _) = content(StatGlyph::Forward, &forward_label, &forward_count);
            forward_box.set_valign(gtk4::Align::Center);
            let comment_label = label();
            let comment_count = count();
            let (comment_box, _) = content(StatGlyph::Comment, &comment_label, &comment_count);
            comment_box.set_valign(gtk4::Align::Center);
            let comment_cell = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .hexpand(true)
                .halign(gtk4::Align::Fill)
                .valign(gtk4::Align::Fill)
                .build();
            let like_label = label();
            let like_count = count();
            let (like_box, like_icon) = content(StatGlyph::Like, &like_label, &like_count);
            like_box.set_valign(gtk4::Align::Center);
            Self {
                forward_btn: button(),
                forward_box,
                forward_label,
                forward_count,
                comment_cell,
                comment_box,
                comment_label,
                comment_count,
                like_btn: button(),
                like_box,
                like_icon,
                like_label,
                like_count,
                bound: RefCell::new(None),
                detail: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for DynActionRow {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_homogeneous(true);
            obj.add_css_class(theme::DYN_ACTION_BAR);

            self.forward_btn.set_child(Some(&self.forward_box));
            self.forward_btn
                .update_property(&[gtk4::accessible::Property::Label("转发")]);
            self.like_btn.set_child(Some(&self.like_box));
            self.like_btn
                .update_property(&[gtk4::accessible::Property::Label("点赞")]);
            self.comment_box.set_hexpand(true);
            self.comment_cell.append(&self.comment_box);
            self.comment_cell.add_css_class("dim-label");
            self.comment_cell.add_css_class(theme::DYN_ACTION_COMMENT);

            obj.append(&claiming_cell(&self.forward_btn));
            obj.append(&self.comment_cell);
            obj.append(&claiming_cell(&self.like_btn));

            let weak = obj.downgrade();
            self.like_btn.connect_clicked(move |_| {
                if let Some(row) = weak.upgrade()
                    && let Some((state, Some(actions), _)) = row.bound_parts()
                {
                    actions.like(&state);
                }
            });
            let weak = obj.downgrade();
            self.forward_btn.connect_clicked(move |_| {
                if let Some(row) = weak.upgrade()
                    && let Some((state, Some(actions), target)) = row.bound_parts()
                {
                    actions.repost(&state, target);
                }
            });
            obj.render();
        }

        fn dispose(&self) {
            self.obj().unbind();
        }
    }

    impl WidgetImpl for DynActionRow {}
    impl BoxImpl for DynActionRow {}
}

glib::wrapper! {
    pub struct DynActionRow(ObjectSubclass<imp::DynActionRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

/// A full-width cell around `button` that claims presses the button cannot
/// take (insensitive): otherwise they would reach the grid item.
fn claiming_cell(button: &gtk4::Button) -> gtk4::Box {
    let cell = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .hexpand(true)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Fill)
        .build();
    cell.append(button);
    let click = gtk4::GestureClick::new();
    let weak = button.downgrade();
    click.connect_pressed(move |gesture, _, _, _| {
        if weak.upgrade().is_some_and(|b| !b.is_sensitive()) {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
        }
    });
    cell.add_controller(click);
    cell
}

impl DynActionRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn new_detail() -> Self {
        let row = Self::new();
        let imp = row.imp();
        imp.detail.set(true);
        row.remove_css_class(theme::DYN_ACTION_BAR);
        row.set_homogeneous(false);
        row.set_spacing(8);
        row.set_halign(gtk4::Align::Start);
        let mut child = row.first_child();
        while let Some(widget) = child {
            widget.set_hexpand(false);
            widget.set_halign(gtk4::Align::Start);
            widget.set_valign(gtk4::Align::Center);
            child = widget.next_sibling();
        }
        for content in [&imp.forward_box, &imp.comment_box, &imp.like_box] {
            content.set_spacing(6);
        }
        imp.forward_btn.set_hexpand(false);
        imp.forward_btn.set_halign(gtk4::Align::Start);
        imp.comment_box.set_hexpand(false);
        imp.comment_box.set_halign(gtk4::Align::Start);
        imp.like_btn.set_hexpand(false);
        imp.like_btn.set_halign(gtk4::Align::Start);
        imp.forward_btn.remove_css_class("dim-label");
        imp.comment_cell.remove_css_class("dim-label");
        imp.like_btn.remove_css_class("dim-label");
        imp.forward_btn.add_css_class(theme::DYN_ACTION_DETAIL);
        imp.comment_cell.add_css_class(theme::DYN_ACTION_DETAIL);
        imp.like_btn.add_css_class(theme::DYN_ACTION_DETAIL);
        row.render();
        row
    }

    /// Show `state` (and the read-only comment count); clicks go to
    /// `actions` (`None`: read-only). `target` is what a repost sends.
    pub fn bind(
        &self,
        state: &DynState,
        comments: u64,
        actions: Option<Rc<DynActions>>,
        target: RepostTarget,
    ) {
        self.unbind();
        let weak = self.downgrade();
        let handler = state.connect_notify_local(None, move |_, _| {
            if let Some(row) = weak.upgrade() {
                row.render();
            }
        });
        self.imp()
            .comment_label
            .set_label(&stat_text(comments, "评论"));
        *self.imp().bound.borrow_mut() = Some(Bound {
            state: state.clone(),
            comments,
            handler,
            actions,
            target,
        });
        self.render();
    }

    /// Disconnect from the state and show empty counts. Idempotent.
    pub fn unbind(&self) {
        let bound = self.imp().bound.borrow_mut().take();
        if let Some(bound) = bound {
            bound.state.disconnect(bound.handler);
        }
        self.imp().comment_label.set_label("评论");
        self.render();
    }

    fn bound_parts(&self) -> Option<(DynState, Option<Rc<DynActions>>, RepostTarget)> {
        let bound = self.imp().bound.borrow();
        let b = bound.as_ref()?;
        Some((b.state.clone(), b.actions.clone(), b.target.clone()))
    }

    fn render(&self) {
        let imp = self.imp();
        let bound = imp.bound.borrow();
        let state = bound.as_ref().map(|b| &b.state);
        let actions = bound.as_ref().and_then(|b| b.actions.as_ref());
        let logged_in = actions.is_some_and(|a| a.logged_in());
        let (likes, forwards, liked) =
            state.map_or((0, 0, false), |s| (s.likes(), s.forwards(), s.liked()));
        imp.like_icon.set_filled(liked);
        if imp.detail.get() {
            imp.forward_label.set_label("转发");
            set_detail_count(&imp.forward_count, forwards);
            imp.comment_label.set_label("评论");
            set_detail_count(&imp.comment_count, bound.as_ref().map_or(0, |b| b.comments));
            imp.like_label
                .set_label(if liked { "已赞" } else { "点赞" });
            set_detail_count(&imp.like_count, likes);
            if liked {
                imp.like_btn.add_css_class(theme::INTERACT_DONE);
                imp.like_count.remove_css_class("dim-label");
            } else {
                imp.like_btn.remove_css_class(theme::INTERACT_DONE);
                imp.like_count.add_css_class("dim-label");
            }
        } else {
            imp.forward_label.set_label(&stat_text(forwards, "转发"));
            imp.like_label.set_label(&stat_text(likes, "点赞"));
            imp.forward_count.set_visible(false);
            imp.comment_count.set_visible(false);
            imp.like_count.set_visible(false);
            if liked {
                imp.like_btn.remove_css_class("dim-label");
                imp.like_btn.add_css_class(theme::INTERACT_DONE);
            } else {
                imp.like_btn.remove_css_class(theme::INTERACT_DONE);
                imp.like_btn.add_css_class("dim-label");
            }
        }
        let like_busy = state.is_some_and(DynState::like_busy);
        let repost_busy = state.is_some_and(DynState::repost_busy);
        imp.like_btn.set_sensitive(logged_in && !like_busy);
        imp.forward_btn.set_sensitive(logged_in && !repost_busy);
        let (like_tip, forward_tip) = match (state.is_some() && actions.is_some(), logged_in) {
            (false, _) => (None, None),
            (true, false) => (Some(LOGIN_TIP), Some(LOGIN_TIP)),
            (true, true) => (Some(if liked { "取消点赞" } else { "点赞" }), Some("转发")),
        };
        imp.like_btn.set_tooltip_text(like_tip);
        imp.forward_btn.set_tooltip_text(forward_tip);
    }
    #[cfg(test)]
    pub(crate) fn detail_parts(&self) -> (String, String, bool, bool) {
        let imp = self.imp();
        (
            imp.like_label.label().to_string(),
            imp.like_count.label().to_string(),
            imp.like_count.is_visible(),
            imp.like_count.has_css_class("dim-label"),
        )
    }

    #[cfg(test)]
    pub(crate) fn like_filled(&self) -> bool {
        self.imp().like_icon.filled()
    }

    #[cfg(test)]
    pub(crate) fn buttons_have_interact_base(&self) -> bool {
        let imp = self.imp();
        imp.like_btn.has_css_class(theme::INTERACT_BTN)
            && imp.forward_btn.has_css_class(theme::INTERACT_BTN)
    }

    #[cfg(test)]
    pub(crate) fn test_card_cells(
        &self,
    ) -> (gtk4::Button, gtk4::Box, gtk4::Box, gtk4::Button, gtk4::Box) {
        let imp = self.imp();
        let fwd_cell = self
            .first_child()
            .and_downcast::<gtk4::Box>()
            .expect("fwd cell");
        let like_cell = self
            .last_child()
            .and_downcast::<gtk4::Box>()
            .expect("like cell");
        (
            imp.forward_btn.clone(),
            fwd_cell,
            imp.comment_cell.clone(),
            imp.like_btn.clone(),
            like_cell,
        )
    }

    #[cfg(test)]
    pub(crate) fn test_detail_classes_set(&self) -> bool {
        let imp = self.imp();
        imp.forward_btn.has_css_class(theme::DYN_ACTION_DETAIL)
            && imp.comment_cell.has_css_class(theme::DYN_ACTION_DETAIL)
            && imp.like_btn.has_css_class(theme::DYN_ACTION_DETAIL)
    }
}

fn set_detail_count(label: &gtk4::Label, count: u64) {
    if count == 0 {
        label.set_label("");
        label.set_visible(false);
    } else {
        label.set_label(&stat_text(count, ""));
        label.set_visible(true);
    }
}

impl Default for DynActionRow {
    fn default() -> Self {
        Self::new()
    }
}
