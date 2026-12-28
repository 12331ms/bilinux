//! Subscribe / unsubscribe for someone else's favourite folder or season:
//! the pure [`SubscribeModel`] (shared with the player page's season row,
//! see `interact.rs`) and the [`SubscribeButton`] the folder contents page
//! and the season page place next to 「播放全部」.
//!
//! No optimistic update and no confirm: a click marks the button busy
//! (insensitive), and only the server's answer flips 「订阅」 / 「已订阅」.
//! While the state is unknown the button is hidden. Contract:

use std::cell::RefCell;
use std::rc::Rc;

use bili_api::Client;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::runtime;

/// What a subscription is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubTarget {
    /// A favourite folder (`media_id`).
    Folder(i64),
    /// A UGC season (`season_id`).
    Season(i64),
}

impl SubTarget {
    fn kind(self) -> &'static str {
        match self {
            Self::Folder(_) => "folder",
            Self::Season(_) => "season",
        }
    }

    fn id(self) -> i64 {
        match self {
            Self::Folder(id) | Self::Season(id) => id,
        }
    }

    /// Send the write; `subscribe == false` unsubscribes.
    pub async fn write(self, client: &Client, subscribe: bool) -> bili_api::Result<()> {
        match self {
            Self::Folder(id) => client.fav_folder_subscribe(id, subscribe).await,
            Self::Season(id) => client.fav_season_subscribe(id, subscribe).await,
        }
    }
}

/// Whether the user is subscribed, as far as this page knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscribeState {
    /// Not known (yet): nothing is shown.
    Unknown,
    Off,
    On,
}

/// Subscription state plus the in-flight flag. Pure, so the rules are
/// testable without GTK.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubscribeModel {
    state: SubscribeState,
    busy: bool,
}

impl Default for SubscribeModel {
    fn default() -> Self {
        Self::new()
    }
}

impl SubscribeModel {
    pub fn new() -> Self {
        Self {
            state: SubscribeState::Unknown,
            busy: false,
        }
    }

    pub fn state(&self) -> SubscribeState {
        self.state
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn known(&self) -> bool {
        self.state != SubscribeState::Unknown
    }

    /// The state read from the server.
    pub fn set(&mut self, subscribed: bool) {
        self.state = if subscribed {
            SubscribeState::On
        } else {
            SubscribeState::Off
        };
    }

    /// Back to unknown (another target); drops the busy flag too.
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Start a toggle: `Some(target value)` when the state is known and no
    /// write is running; `None` leaves the model unchanged.
    pub fn begin(&mut self) -> Option<bool> {
        if self.busy {
            return None;
        }
        let target = match self.state {
            SubscribeState::Unknown => return None,
            SubscribeState::Off => true,
            SubscribeState::On => false,
        };
        self.busy = true;
        Some(target)
    }

    /// The write answered: success flips the state, failure keeps it.
    /// Ignored when no write is running.
    pub fn finish(&mut self, ok: bool) {
        if !self.busy {
            return;
        }
        self.busy = false;
        if ok {
            self.state = match self.state {
                SubscribeState::Off => SubscribeState::On,
                SubscribeState::On => SubscribeState::Off,
                SubscribeState::Unknown => SubscribeState::Unknown,
            };
        }
    }
}

/// Button text for a known state.
pub fn subscribe_label(state: SubscribeState) -> &'static str {
    match state {
        SubscribeState::On => "已订阅",
        SubscribeState::Off | SubscribeState::Unknown => "订阅",
    }
}

/// Toast after a confirmed write.
pub fn subscribed_toast(subscribed: bool) -> &'static str {
    if subscribed {
        "已订阅"
    } else {
        "已取消订阅"
    }
}

/// Error text for a failed write (same wording as the folder list page).
pub fn subscribe_error_text(e: &bili_api::Error) -> String {
    crate::pages::fav_folders::folders_error_message(e)
}

/// Called after a confirmed write with the target and its new state.
pub type OnSubscriptionChanged = Rc<dyn Fn(SubTarget, bool)>;

/// A 「订阅」 / 「已订阅」 button bound to one target. The page keeps the
/// `Rc`; the widget's click handler and in-flight requests only hold weak
/// references, so a popped page drops late answers.
pub struct SubscribeButton {
    button: gtk4::Button,
    check_icon: gtk4::Image,
    label: gtk4::Label,
    client: Client,
    toasts: adw::ToastOverlay,
    target: SubTarget,
    model: RefCell<SubscribeModel>,
    on_changed: RefCell<Option<OnSubscriptionChanged>>,
}

impl SubscribeButton {
    /// Hidden until [`set_subscribed`](Self::set_subscribed).
    pub fn new(client: Client, toasts: adw::ToastOverlay, target: SubTarget) -> Rc<Self> {
        let check_icon = gtk4::Image::builder()
            .icon_name(crate::icons::CHECK)
            .pixel_size(14)
            .visible(false)
            .build();
        let label = gtk4::Label::new(Some(subscribe_label(SubscribeState::Off)));
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .halign(gtk4::Align::Center)
            .build();
        content.append(&check_icon);
        content.append(&label);
        let button = gtk4::Button::builder()
            .child(&content)
            .css_classes(["pill"])
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        let this = Rc::new(Self {
            button,
            check_icon,
            label,
            client,
            toasts,
            target,
            model: RefCell::new(SubscribeModel::new()),
            on_changed: RefCell::new(None),
        });
        let weak = Rc::downgrade(&this);
        this.button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.toggle();
            }
        });
        this
    }

    pub fn widget(&self) -> &gtk4::Button {
        &self.button
    }

    pub fn model(&self) -> SubscribeModel {
        *self.model.borrow()
    }

    pub fn connect_changed(&self, f: OnSubscriptionChanged) {
        *self.on_changed.borrow_mut() = Some(f);
    }

    /// The state the server reported; shows the button.
    pub fn set_subscribed(&self, subscribed: bool) {
        self.model.borrow_mut().set(subscribed);
        self.render();
    }

    #[cfg(test)]
    pub fn label_text(&self) -> gtk4::glib::GString {
        self.label.label()
    }

    #[cfg(test)]
    pub fn has_check_icon(&self) -> bool {
        self.check_icon.is_visible()
    }

    fn render(&self) {
        let model = *self.model.borrow();
        self.button.set_visible(model.known());
        self.check_icon
            .set_visible(model.state() == SubscribeState::On);
        self.label.set_label(subscribe_label(model.state()));
        self.button.set_sensitive(!model.busy());
    }

    fn toggle(self: &Rc<Self>) {
        let Some(subscribe) = self.model.borrow_mut().begin() else {
            return;
        };
        self.render();
        let client = self.client.clone();
        let target = self.target;
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result =
                runtime::spawn(async move { target.write(&client, subscribe).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            let message = match result {
                Ok(Ok(())) => {
                    tracing::debug!(
                        kind = target.kind(),
                        id = target.id(),
                        subscribe,
                        "subscription changed"
                    );
                    this.model.borrow_mut().finish(true);
                    this.render();
                    crate::toasts::show(&this.toasts, subscribed_toast(subscribe));
                    let cb = this.on_changed.borrow().clone();
                    if let Some(cb) = cb {
                        cb(target, subscribe);
                    }
                    return;
                }
                Ok(Err(e)) => {
                    tracing::debug!(kind = target.kind(), error = %e, "subscription write failed");
                    subscribe_error_text(&e)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "subscription write join failed");
                    "后台任务失败".to_owned()
                }
            };
            this.model.borrow_mut().finish(false);
            this.render();
            crate::toasts::show(&this.toasts, &message);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_cannot_begin() {
        let mut m = SubscribeModel::new();
        assert_eq!(m.state(), SubscribeState::Unknown);
        assert!(!m.known());
        assert_eq!(m.begin(), None);
        assert!(!m.busy());
    }

    #[test]
    fn off_subscribes_and_on_unsubscribes() {
        let mut m = SubscribeModel::new();
        m.set(false);
        assert_eq!(m.begin(), Some(true));
        assert!(m.busy());
        assert_eq!(m.begin(), None, "one write at a time");
        m.finish(true);
        assert_eq!((m.state(), m.busy()), (SubscribeState::On, false));
        assert_eq!(m.begin(), Some(false));
        m.finish(true);
        assert_eq!(m.state(), SubscribeState::Off);
    }

    #[test]
    fn failure_keeps_the_state() {
        let mut m = SubscribeModel::new();
        m.set(true);
        assert_eq!(m.begin(), Some(false));
        m.finish(false);
        assert_eq!((m.state(), m.busy()), (SubscribeState::On, false));
        assert_eq!(m.begin(), Some(false), "usable again");
    }

    #[test]
    fn finish_without_a_write_is_ignored() {
        let mut m = SubscribeModel::new();
        m.set(false);
        m.finish(true);
        assert_eq!(m.state(), SubscribeState::Off);
    }

    #[test]
    fn clear_forgets_state_and_busy() {
        let mut m = SubscribeModel::new();
        m.set(true);
        assert!(m.begin().is_some());
        m.clear();
        assert_eq!((m.state(), m.busy()), (SubscribeState::Unknown, false));
        m.finish(true);
        assert_eq!(m.state(), SubscribeState::Unknown);
    }

    #[test]
    fn labels_and_toasts() {
        assert_eq!(subscribe_label(SubscribeState::Off), "订阅");
        assert_eq!(subscribe_label(SubscribeState::On), "已订阅");
        assert_eq!(subscribed_toast(true), "已订阅");
        assert_eq!(subscribed_toast(false), "已取消订阅");
    }
}
