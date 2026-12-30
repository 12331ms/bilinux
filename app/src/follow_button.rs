//! Follow / unfollow button shared by the space page header and the live
//! page's streamer card: the relation state machine ([`FollowModel`]), its
//! mapping onto a `pill` button ([`render_follow_button`]), and the async
//! `relation` / `relation_modify` calls ([`FollowButton`]).
//!
//! Not to be confused with `pages/follow.rs` (the followings list page).
//! The relation is calibrated once per construction (only with a session);
//! a successful write flips the state locally instead of re-querying.

use std::cell::RefCell;
use std::rc::Rc;

use bili_api::Client;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::runtime;

/// Follow-button state derived from the relation attribute (0 / 2 / 6 /
/// 128). Special follows show as plain following: the special tier is
/// out of scope for the button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowStatus {
    None,
    Following,
    Mutual,
    Blocked,
}

/// What the follow button should show right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUi {
    /// The relation request is still in flight.
    Loading,
    /// Not actionable; the string is the tooltip reason (load failure or
    /// no session).
    Unavailable(&'static str),
    Ready(FollowStatus),
    /// A follow/unfollow write is in flight; the pre-press state is kept
    /// for rollback on failure.
    Busy(FollowStatus),
}

/// Follow-button state machine, decoupled from the widgets so the
/// transitions are unit-testable. The relation is calibrated once per page
/// open; a successful write flips the state locally instead of re-querying
/// (the real state, e.g. mutual, is recalibrated on the next open).
#[derive(Debug)]
pub struct FollowModel {
    ui: FollowUi,
}

impl Default for FollowModel {
    fn default() -> Self {
        Self::new()
    }
}

impl FollowModel {
    pub fn new() -> Self {
        Self {
            ui: FollowUi::Loading,
        }
    }

    pub fn ui(&self) -> FollowUi {
        self.ui
    }

    /// Calibrate from a `/x/relation` answer. Unknown attribute values
    /// count as not following (the button stays usable).
    pub fn loaded(&mut self, attribute: i64) {
        self.ui = FollowUi::Ready(match attribute {
            2 => FollowStatus::Following,
            6 => FollowStatus::Mutual,
            128 => FollowStatus::Blocked,
            _ => FollowStatus::None,
        });
    }

    /// The relation request failed: the button becomes inert with a
    /// tooltip instead of showing a possibly wrong state.
    pub fn load_failed(&mut self) {
        self.ui = FollowUi::Unavailable("关注状态获取失败");
    }

    pub fn not_logged_in(&mut self) {
        self.ui = FollowUi::Unavailable("登录后可关注");
    }

    /// Press the button: returns the write to perform, or `None` when the
    /// button is not actionable (loading, unavailable, blocked, busy).
    pub fn press(&mut self) -> Option<bili_api::FollowAct> {
        match self.ui {
            FollowUi::Ready(
                status @ (FollowStatus::None | FollowStatus::Following | FollowStatus::Mutual),
            ) => {
                let act = match status {
                    FollowStatus::None => bili_api::FollowAct::Follow,
                    _ => bili_api::FollowAct::Unfollow,
                };
                self.ui = FollowUi::Busy(status);
                Some(act)
            }
            _ => None,
        }
    }

    /// The write succeeded: flip locally. A follow never locally claims
    /// mutual; that is recalibrated on the next page open.
    pub fn write_ok(&mut self, act: bili_api::FollowAct) {
        self.ui = FollowUi::Ready(match act {
            bili_api::FollowAct::Follow => FollowStatus::Following,
            bili_api::FollowAct::Unfollow => FollowStatus::None,
        });
    }

    /// The write failed: restore the pre-press state.
    pub fn write_failed(&mut self) {
        if let FollowUi::Busy(status) = self.ui {
            self.ui = FollowUi::Ready(status);
        }
    }
}

pub(crate) fn follow_content() -> adw::ButtonContent {
    adw::ButtonContent::builder()
        .icon_name(crate::icons::ADD)
        .label("关注")
        .build()
}

/// Map a [`FollowUi`] onto the button: filled (`suggested-action`) for the
/// not-following call to action, plain for the already-following states,
/// insensitive + tooltip where the state is not actionable. All styling
/// comes from libadwaita classes, no hardcoded colors.
fn render_follow_button(btn: &gtk4::Button, content: &adw::ButtonContent, ui: FollowUi) {
    let (label, sensitive, filled, tooltip, icon) = match ui {
        FollowUi::Loading => (
            "关注",
            false,
            false,
            Some("正在获取关注状态"),
            Some(crate::icons::ADD),
        ),
        FollowUi::Unavailable(reason) => {
            ("关注", false, false, Some(reason), Some(crate::icons::ADD))
        }
        FollowUi::Ready(FollowStatus::None) => ("关注", true, true, None, Some(crate::icons::ADD)),
        FollowUi::Ready(FollowStatus::Following) => {
            ("已关注", true, false, None, Some(crate::icons::CHECK))
        }
        FollowUi::Ready(FollowStatus::Mutual) => {
            ("互相关注", true, false, None, Some(crate::icons::CHECK))
        }
        FollowUi::Ready(FollowStatus::Blocked) | FollowUi::Busy(FollowStatus::Blocked) => {
            ("已拉黑", false, false, None, None)
        }
        FollowUi::Busy(status) => match status {
            FollowStatus::None => ("关注", false, true, None, Some(crate::icons::ADD)),
            _ => ("已关注", false, false, None, Some(crate::icons::CHECK)),
        },
    };
    if let Some(icon) = icon {
        content.set_label(label);
        content.set_icon_name(icon);
        if content.parent().is_none() {
            btn.set_child(Some(content));
        }
    } else {
        // ButtonContent always has an image slot. Use a text-only child instead.
        btn.set_label(label);
    }
    btn.set_sensitive(sensitive);
    btn.set_tooltip_text(tooltip);
    if filled {
        btn.add_css_class("suggested-action");
    } else {
        btn.remove_css_class("suggested-action");
    }
}

/// Toast sink for write failures (the caller's `ToastOverlay`, usually via
/// `crate::toasts::show`).
pub type FollowToast = Rc<dyn Fn(&str)>;

/// A follow button bound to one target uid. The caller keeps the `Rc`
/// (widget callbacks only hold a weak reference) and places
/// [`button`](Self::button) in its widget tree.
pub struct FollowButton {
    button: gtk4::Button,
    content: adw::ButtonContent,
    client: Client,
    mid: i64,
    toast: FollowToast,
    model: RefCell<FollowModel>,
}

impl FollowButton {
    /// Drive an existing button / content pair with `+` / checkmark icons
    /// (`SpaceHeader`, `IntroPanel`, `ArticlePage`, `LiveInfoPanel`).
    /// `initial` is a known relation attribute; `None` calibrates with one
    /// `relation` request when logged in, otherwise the button goes straight
    /// to its "log in" state without any request.
    pub fn attach_with_icons(
        button: gtk4::Button,
        content: adw::ButtonContent,
        client: Client,
        mid: i64,
        toast: FollowToast,
        initial: Option<i64>,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            button,
            content,
            client,
            mid,
            toast,
            model: RefCell::new(FollowModel::new()),
        });
        {
            let weak = Rc::downgrade(&this);
            this.button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.on_clicked();
                }
            });
        }
        match initial {
            Some(attribute) => {
                this.model.borrow_mut().loaded(attribute);
                this.render();
            }
            None => this.load_relation(),
        }
        this
    }

    pub fn button(&self) -> &gtk4::Button {
        &self.button
    }

    /// The relation request only goes out with a session (`/x/relation`
    /// is login-enforced server-side).
    fn load_relation(self: &Rc<Self>) {
        self.render();
        if !self.client.has_cookie("bili_jct") {
            self.model.borrow_mut().not_logged_in();
            self.render();
            return;
        }
        let client = self.client.clone();
        let mid = self.mid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.relation(mid).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(state)) => this.model.borrow_mut().loaded(state.attribute),
                Ok(Err(bili_api::Error::NotLoggedIn)) => this.model.borrow_mut().not_logged_in(),
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "relation failed");
                    this.model.borrow_mut().load_failed();
                }
                Err(e) => {
                    tracing::debug!(error = %e, "relation join failed");
                    this.model.borrow_mut().load_failed();
                }
            }
            this.render();
        });
    }

    fn on_clicked(self: &Rc<Self>) {
        let Some(act) = self.model.borrow_mut().press() else {
            return;
        };
        self.render();
        let client = self.client.clone();
        let mid = self.mid;
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result =
                runtime::spawn(async move { client.relation_modify(mid, act).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(())) => this.model.borrow_mut().write_ok(act),
                Ok(Err(e)) => {
                    this.model.borrow_mut().write_failed();
                    (this.toast)(&write_error_message(&e));
                }
                Err(e) => {
                    this.model.borrow_mut().write_failed();
                    (this.toast)("后台任务失败");
                    tracing::warn!(error = %e, "relation modify join failed");
                }
            }
            this.render();
        });
    }

    fn render(&self) {
        let ui = self.model.borrow().ui();
        render_follow_button(&self.button, &self.content, ui);
    }
}

/// Toast text for a failed write. Failures are never silent; server
/// messages surface as-is.
fn write_error_message(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::CsrfInvalid { .. } => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        e => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a display"]
    fn follow_button_widget_checks() {
        adw::init().unwrap();
        crate::theme::install();
        let content = follow_content();
        let btn = gtk4::Button::builder().child(&content).build();
        let theme = gtk4::IconTheme::for_display(&btn.display());
        fn images(widget: &gtk4::Widget, names: &mut Vec<String>) {
            if let Some(image) = widget.downcast_ref::<gtk4::Image>() {
                names.push(image.icon_name().expect("named icon").to_string());
            }
            let mut child = widget.first_child();
            while let Some(w) = child {
                images(&w, names);
                child = w.next_sibling();
            }
        }
        use crate::icons::{ADD, CHECK};
        use FollowStatus::{Blocked, Following, Mutual};
        use FollowUi::{Busy, Loading, Ready, Unavailable};
        for (ui, expected, sensitive, tooltip) in [
            (Loading, Some(ADD), false, Some("正在获取关注状态")),
            (
                Unavailable("登录后可关注"),
                Some(ADD),
                false,
                Some("登录后可关注"),
            ),
            (
                Unavailable("关注状态获取失败"),
                Some(ADD),
                false,
                Some("关注状态获取失败"),
            ),
            (Ready(Blocked), None, false, None),
            (Busy(Blocked), None, false, None),
            (Ready(FollowStatus::None), Some(ADD), true, None),
            (Busy(FollowStatus::None), Some(ADD), false, None),
            (Ready(Following), Some(CHECK), true, None),
            (Ready(Mutual), Some(CHECK), true, None),
            (Busy(Mutual), Some(CHECK), false, None),
            (Busy(Following), Some(CHECK), false, None),
        ] {
            render_follow_button(&btn, &content, ui);
            let mut names = Vec::new();
            images(btn.upcast_ref(), &mut names);
            assert_eq!(names, expected.into_iter().collect::<Vec<_>>(), "{ui:?}");
            assert!(names.iter().all(|name| theme.has_icon(name)));
            assert_eq!(btn.is_sensitive(), sensitive);
            assert_eq!(btn.tooltip_text().as_deref(), tooltip);
            if expected.is_none() {
                assert_eq!(btn.label().as_deref(), Some("已拉黑"));
            } else if expected == Some(ADD) {
                assert_eq!(content.label(), "关注");
            }
        }
    }

    #[test]
    fn follow_loaded_maps_attribute_values() {
        for (attribute, expected) in [
            (0_i64, FollowStatus::None),
            (2, FollowStatus::Following),
            (6, FollowStatus::Mutual),
            (128, FollowStatus::Blocked),
            (999, FollowStatus::None),
        ] {
            let mut m = FollowModel::new();
            m.loaded(attribute);
            assert_eq!(m.ui(), FollowUi::Ready(expected), "attribute {attribute}");
        }
    }

    #[test]
    fn follow_press_toggles_and_writes_flip_locally() {
        let mut m = FollowModel::new();
        m.loaded(0);
        let act = m.press().expect("pressable");
        assert_eq!(act, bili_api::FollowAct::Follow);
        assert_eq!(m.ui(), FollowUi::Busy(FollowStatus::None));
        assert!(m.press().is_none(), "busy state is not pressable");
        m.write_ok(act);
        assert_eq!(m.ui(), FollowUi::Ready(FollowStatus::Following));
        let act = m.press().expect("pressable");
        assert_eq!(act, bili_api::FollowAct::Unfollow);
        m.write_ok(act);
        assert_eq!(m.ui(), FollowUi::Ready(FollowStatus::None));
    }

    #[test]
    fn follow_write_failure_restores_pre_press_state() {
        let mut m = FollowModel::new();
        m.loaded(6);
        let act = m.press().expect("pressable");
        m.write_failed();
        assert_eq!(m.ui(), FollowUi::Ready(FollowStatus::Mutual));
        assert_eq!(act, bili_api::FollowAct::Unfollow);
    }

    #[test]
    fn follow_blocked_and_unavailable_never_press() {
        let mut m = FollowModel::new();
        m.loaded(128);
        assert_eq!(m.ui(), FollowUi::Ready(FollowStatus::Blocked));
        assert!(m.press().is_none(), "blocked is display-only");
        m.load_failed();
        assert!(m.press().is_none());
        m.not_logged_in();
        assert!(m.press().is_none());
        assert!(matches!(m.ui(), FollowUi::Unavailable(_)));
        // Loading never presses either.
        assert!(FollowModel::new().press().is_none());
    }
}
