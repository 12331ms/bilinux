//! Dynamic likes and reposts (feed cards, detail page).
//!
//! - [`DynState`]: per-dynamic GObject (liked, like / forward counts, busy
//!   flags). Widgets only render it on `notify`; they keep no state.
//! - [`DynStateStore`]: one per window, `dyn_id → WeakRef<DynState>`, so
//!   every open view of the same dynamic shares one state. Owners are the
//!   list items (`DynObject`) and the detail page; the store never keeps a
//!   state alive.
//! - [`DynActions`]: like / repost requests and the repost dialog. No
//!   optimistic update: a write sets the busy flag, and only a confirmed
//!   answer changes the state. Repost text is never logged.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use bili_api::{Client, DynAuthor, DynBody, DynStat, DynamicsEntry, RepostNode, RichNode};
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use libadwaita as adw;

use crate::interact::common_error_text;
use crate::runtime;
use crate::theme;

/// Server code for「未绑定手机，无法发布动态」.
const NO_PHONE_CODE: i64 = 4126021;
/// Minimum prune threshold of [`DynStateStore`].
const PRUNE_FLOOR: usize = 64;

mod imp {
    use super::*;
    use std::sync::OnceLock;

    #[derive(Default)]
    pub struct DynState {
        pub dyn_id: OnceCell<String>,
        pub liked: Cell<bool>,
        pub likes: Cell<u64>,
        pub forwards: Cell<u64>,
        pub like_busy: Cell<bool>,
        pub repost_busy: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynState {
        const NAME: &'static str = "BilinuxDynState";
        type Type = super::DynState;
        type ParentType = glib::Object;
    }

    impl ObjectImpl for DynState {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| {
                vec![
                    glib::ParamSpecBoolean::builder("liked").read_only().build(),
                    glib::ParamSpecUInt64::builder("likes").read_only().build(),
                    glib::ParamSpecUInt64::builder("forwards")
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("like-busy")
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("repost-busy")
                        .read_only()
                        .build(),
                ]
            })
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "liked" => self.liked.get().to_value(),
                "likes" => self.likes.get().to_value(),
                "forwards" => self.forwards.get().to_value(),
                "like-busy" => self.like_busy.get().to_value(),
                "repost-busy" => self.repost_busy.get().to_value(),
                name => unreachable!("unknown DynState property {name}"),
            }
        }
    }
}

glib::wrapper! {
    /// Shared like / forward state of one dynamic (see the module docs).
    pub struct DynState(ObjectSubclass<imp::DynState>);
}

impl DynState {
    fn new(dyn_id: &str, stat: &DynStat) -> Self {
        let this: Self = glib::Object::new();
        let imp = this.imp();
        imp.dyn_id.set(dyn_id.to_owned()).expect("dyn_id set once");
        imp.liked.set(stat.liked);
        imp.likes.set(stat.like);
        imp.forwards.set(stat.forward);
        this
    }

    pub fn dyn_id(&self) -> &str {
        self.imp().dyn_id.get().map_or("", String::as_str)
    }

    pub fn liked(&self) -> bool {
        self.imp().liked.get()
    }

    pub fn likes(&self) -> u64 {
        self.imp().likes.get()
    }

    pub fn forwards(&self) -> u64 {
        self.imp().forwards.get()
    }

    pub fn like_busy(&self) -> bool {
        self.imp().like_busy.get()
    }

    pub fn repost_busy(&self) -> bool {
        self.imp().repost_busy.get()
    }

    fn busy(&self) -> bool {
        self.like_busy() || self.repost_busy()
    }

    /// Set a cell and notify only on change.
    fn put<T: PartialEq + Copy>(&self, cell: &Cell<T>, value: T, name: &str) {
        if cell.get() != value {
            cell.set(value);
            self.notify(name);
        }
    }

    /// Fresh server data (feed refresh, detail load).
    fn overwrite(&self, stat: &DynStat) {
        let imp = self.imp();
        self.put(&imp.liked, stat.liked, "liked");
        self.put(&imp.likes, stat.like, "likes");
        self.put(&imp.forwards, stat.forward, "forwards");
    }

    fn set_like_busy(&self, busy: bool) {
        self.put(&self.imp().like_busy, busy, "like-busy");
    }

    fn set_repost_busy(&self, busy: bool) {
        self.put(&self.imp().repost_busy, busy, "repost-busy");
    }

    /// The server confirmed a like (`liked = true`) or unlike.
    fn apply_like(&self, liked: bool) {
        let imp = self.imp();
        if imp.liked.get() == liked {
            return;
        }
        let likes = if liked {
            imp.likes.get().saturating_add(1)
        } else {
            imp.likes.get().saturating_sub(1)
        };
        self.put(&imp.liked, liked, "liked");
        self.put(&imp.likes, likes, "likes");
    }

    /// The server confirmed a repost.
    fn apply_repost(&self) {
        let imp = self.imp();
        self.put(
            &imp.forwards,
            imp.forwards.get().saturating_add(1),
            "forwards",
        );
    }
}

/// `dyn_id → DynState` for every open view of one window (weak only).
#[derive(Default)]
pub struct DynStateStore {
    map: RefCell<HashMap<String, glib::WeakRef<DynState>>>,
    /// Prune dead entries when an insert finds the map this large.
    prune_at: Cell<usize>,
}

impl DynStateStore {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            map: RefCell::new(HashMap::new()),
            prune_at: Cell::new(PRUNE_FLOOR),
        })
    }

    /// Busy states outlive their pages while writes are in flight. They must
    /// never be reused by a different user viewing the same dynamic.
    pub fn reset_for_identity(&self) {
        self.map.borrow_mut().clear();
        self.prune_at.set(PRUNE_FLOOR);
    }

    /// The live state of `dyn_id`, refreshed from `stat` unless a write is
    /// in flight; a new one when none is alive. An empty id is never
    /// shared.
    pub fn state(&self, dyn_id: &str, stat: &DynStat) -> DynState {
        if dyn_id.is_empty() {
            return DynState::new(dyn_id, stat);
        }
        if let Some(state) = self.map.borrow().get(dyn_id).and_then(|w| w.upgrade()) {
            if !state.busy() {
                state.overwrite(stat);
            }
            return state;
        }
        let state = DynState::new(dyn_id, stat);
        let mut map = self.map.borrow_mut();
        if map.len() >= self.prune_at.get() {
            map.retain(|_, weak| weak.upgrade().is_some());
            self.prune_at.set((map.len() * 2).max(PRUNE_FLOOR));
        }
        map.insert(dyn_id.to_owned(), state.downgrade());
        state
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.borrow().len()
    }
}

/// What a repost of a card sends besides the comment: the chain of a
/// repost (`//@author:their comment`, PRD R4). `None` for an original
/// post.
#[derive(Clone, Default)]
pub struct RepostTarget {
    pub chain: Option<(DynAuthor, Vec<RichNode>)>,
}

impl RepostTarget {
    /// A forward entry reposts itself with its author's comment chained.
    pub fn of_entry(entry: &DynamicsEntry) -> Self {
        match entry.content.body {
            DynBody::Forward(_) => Self::forward_chain(&entry.author, &entry.content.nodes),
            _ => Self { chain: None },
        }
    }

    /// Reposting a forward by `author` whose comment is `nodes` (feed card
    /// or forward detail page).
    pub fn forward_chain(author: &DynAuthor, nodes: &[RichNode]) -> Self {
        Self {
            chain: Some((author.clone(), nodes.to_vec())),
        }
    }

    fn contents(&self, comment: &str) -> Vec<RepostNode> {
        bili_api::repost_contents(comment, self.chain.as_ref().map(|(a, n)| (a, n.as_slice())))
    }

    /// Read-only chain preview for the dialog (`//@name:comment`), one
    /// line; `None` without a chain.
    pub fn preview(&self) -> Option<String> {
        self.chain.as_ref()?;
        let text: String = self
            .contents("")
            .iter()
            .map(|node| match node {
                RepostNode::Text(t) => t.clone(),
                RepostNode::At { name, .. } => format!("@{name}"),
            })
            .collect();
        Some(text.replace(['\n', '\r'], " "))
    }
}

/// Text for a failed dynamic write (PRD R7).
pub fn dyn_error_text(e: &bili_api::Error) -> String {
    use bili_api::Error;
    if let Some(text) = common_error_text(e) {
        return text.to_owned();
    }
    match e {
        Error::Api {
            code: NO_PHONE_CODE,
            ..
        } => "未绑定手机，无法转发动态".to_owned(),
        Error::Api { message, .. } if !message.trim().is_empty() => message.trim().to_owned(),
        e => e.to_string(),
    }
}

/// Like / repost requests of one page (each page has its own toasts; all
/// share the window's [`DynStateStore`] through the states they pass in).
pub struct DynActions {
    client: Client,
    toasts: glib::WeakRef<adw::ToastOverlay>,
    /// The open repost dialog (one at a time).
    dialog: RefCell<glib::WeakRef<adw::Window>>,
}

impl DynActions {
    pub fn new(client: Client, toasts: &adw::ToastOverlay) -> Rc<Self> {
        Rc::new(Self {
            client,
            toasts: toasts.downgrade(),
            dialog: RefCell::new(glib::WeakRef::new()),
        })
    }

    pub fn logged_in(&self) -> bool {
        self.client.has_cookie("bili_jct")
    }

    fn toast(&self, message: &str) {
        toast_on(&self.toasts, message);
    }

    /// Toggle the like of `state`. Busy or logged out: nothing is sent.
    pub fn like(&self, state: &DynState) {
        if !self.logged_in() {
            self.toast("请先登录");
            return;
        }
        if state.like_busy() {
            return;
        }
        let target = !state.liked();
        state.set_like_busy(true);
        let client = self.client.clone();
        let dyn_id = state.dyn_id().to_owned();
        let toasts = self.toasts.clone();
        // Strong: the state holds no widgets, and keeping it until the
        // answer lets a view reopened meanwhile see the busy flag.
        let state = state.clone();
        let switches = crate::guest_mode::switches();
        glib::spawn_future_local(async move {
            if switches != crate::guest_mode::switches() {
                return;
            }
            let result =
                runtime::spawn(async move { client.dyn_like(&dyn_id, target).await }).await;
            if switches != crate::guest_mode::switches() {
                return;
            }
            state.set_like_busy(false);
            match result {
                Ok(Ok(())) => state.apply_like(target),
                Ok(Err(e)) => {
                    tracing::warn!(op = "dyn_like", error = %e, "dynamic like failed");
                    toast_on(&toasts, &dyn_error_text(&e));
                }
                Err(e) => {
                    tracing::warn!(op = "dyn_like", error = %e, "dynamic like join failed");
                    toast_on(&toasts, "点赞失败");
                }
            }
        });
    }

    /// Open the repost dialog for `state` (an already open one is raised).
    pub fn repost(&self, state: &DynState, target: RepostTarget) {
        if !self.logged_in() {
            self.toast("请先登录");
            return;
        }
        if let Some(open) = self.dialog.borrow().upgrade() {
            open.present();
            return;
        }
        let window = self.build_dialog(state, target);
        *self.dialog.borrow_mut() = window.downgrade();
        window.present();
    }

    /// Close the open repost dialog, if any (the owning page is going
    /// away). A request in flight still finishes and updates the state.
    pub fn close_dialog(&self) {
        let open = self.dialog.borrow().upgrade();
        if let Some(window) = open {
            window.close();
        }
    }

    fn build_dialog(&self, state: &DynState, target: RepostTarget) -> adw::Window {
        theme::install();
        let view = gtk4::TextView::builder()
            .wrap_mode(gtk4::WrapMode::WordChar)
            .accepts_tab(false)
            .hexpand(true)
            .build();
        view.update_property(&[gtk4::accessible::Property::Label("转发附言")]);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .min_content_height(72)
            .max_content_height(240)
            .propagate_natural_height(true)
            .child(&view)
            .build();
        let placeholder = gtk4::Label::builder()
            .label("说点什么吧")
            .xalign(0.0)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .can_target(false)
            .css_classes(["dim-label"])
            .build();
        {
            let placeholder = placeholder.downgrade();
            view.buffer().connect_changed(move |buf| {
                if let Some(placeholder) = placeholder.upgrade() {
                    placeholder.set_visible(buf.char_count() == 0);
                }
            });
        }
        let input = gtk4::Overlay::builder()
            .child(&scroll)
            .hexpand(true)
            .css_classes([theme::REPLY_INPUT, theme::REPOST_INPUT])
            .build();
        input.add_overlay(&placeholder);

        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        body.append(&input);
        if let Some(preview) = target.preview() {
            let chain_icon = gtk4::Image::builder()
                .icon_name(crate::icons::FORWARD)
                .pixel_size(16)
                .valign(gtk4::Align::Start)
                .css_classes(["dim-label"])
                .build();
            let chain = gtk4::Label::builder()
                .label(&preview)
                .xalign(0.0)
                .hexpand(true)
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(["caption", "dim-label"])
                .build();
            let chain_row = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(6)
                .build();
            chain_row.append(&chain_icon);
            chain_row.append(&chain);
            body.append(&chain_row);
        }

        let busy = state.repost_busy();
        let cancel = gtk4::Button::builder()
            .label("取消")
            .css_classes(["flat"])
            .build();
        let spinner = gtk4::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .valign(gtk4::Align::Center)
            .spinning(busy)
            .visible(busy)
            .build();
        let submit = gtk4::Button::builder()
            .label("转发")
            .css_classes(["suggested-action"])
            .sensitive(!busy)
            .build();
        let end_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .valign(gtk4::Align::Center)
            .build();
        end_box.append(&spinner);
        end_box.append(&submit);
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .title_widget(&adw::WindowTitle::new("转发动态", ""))
            .build();
        header.pack_start(&cancel);
        header.pack_end(&end_box);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&body));

        let window = adw::Window::builder()
            .modal(true)
            .destroy_with_parent(true)
            .default_width(420)
            .content(&toolbar)
            .build();
        if let Some(parent) = self
            .toasts
            .upgrade()
            .and_then(|t| t.root())
            .and_downcast::<gtk4::Window>()
        {
            window.set_transient_for(Some(&parent));
        }
        let keys = gtk4::ShortcutController::new();
        keys.add_shortcut(gtk4::Shortcut::new(
            gtk4::ShortcutTrigger::parse_string("Escape"),
            Some(gtk4::NamedAction::new("window.close")),
        ));
        window.add_controller(keys);

        let busy_handler = Rc::new(RefCell::new(Some({
            let spinner = spinner.downgrade();
            let submit = submit.downgrade();
            state.connect_notify_local(Some("repost-busy"), move |state, _| {
                let busy = state.repost_busy();
                if let Some(spinner) = spinner.upgrade() {
                    spinner.set_spinning(busy);
                    spinner.set_visible(busy);
                }
                if let Some(submit) = submit.upgrade() {
                    submit.set_sensitive(!busy);
                }
            })
        })));
        {
            let spinner = spinner.downgrade();
            let state = state.clone();
            let busy_handler = Rc::clone(&busy_handler);
            window.connect_close_request(move |_| {
                if let Some(handler) = busy_handler.borrow_mut().take() {
                    state.disconnect(handler);
                }
                if let Some(spinner) = spinner.upgrade() {
                    spinner.set_spinning(false);
                    spinner.set_visible(false);
                }
                glib::Propagation::Proceed
            });
        }
        {
            let spinner = spinner.downgrade();
            let state = state.clone();
            window.connect_destroy(move |_| {
                if let Some(handler) = busy_handler.borrow_mut().take() {
                    state.disconnect(handler);
                }
                if let Some(spinner) = spinner.upgrade() {
                    spinner.set_spinning(false);
                    spinner.set_visible(false);
                }
            });
        }
        {
            let window = window.downgrade();
            cancel.connect_clicked(move |_| {
                if let Some(window) = window.upgrade() {
                    window.close();
                }
            });
        }
        {
            // The closure is owned by the button inside the window: the
            // window, spinner and view are weak; the state holds no widgets.
            let client = self.client.clone();
            let toasts = self.toasts.clone();
            let window = window.downgrade();
            let view = view.downgrade();
            let spinner = spinner.downgrade();
            let state = state.clone();
            let switches = crate::guest_mode::switches();
            submit.connect_clicked(move |button| {
                if switches != crate::guest_mode::switches() {
                    return;
                }
                let Some(view) = view.upgrade() else {
                    return;
                };
                if state.repost_busy() {
                    return;
                }
                let buffer = view.buffer();
                let comment = buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .to_string();
                let contents = target.contents(&comment);
                button.set_sensitive(false);
                if let Some(spinner) = spinner.upgrade() {
                    spinner.set_visible(true);
                    spinner.set_spinning(true);
                }
                state.set_repost_busy(true);
                let client = client.clone();
                let toasts = toasts.clone();
                let window = window.clone();
                let button = button.downgrade();
                let spinner = spinner.clone();
                let state = state.clone();
                let dyn_id = state.dyn_id().to_owned();
                glib::spawn_future_local(async move {
                    if switches != crate::guest_mode::switches() {
                        return;
                    }
                    let result =
                        runtime::spawn(async move { client.dyn_repost(&dyn_id, &contents).await })
                            .await;
                    if switches != crate::guest_mode::switches() {
                        return;
                    }
                    state.set_repost_busy(false);
                    if let Some(spinner) = spinner.upgrade() {
                        spinner.set_spinning(false);
                        spinner.set_visible(false);
                    }
                    match result {
                        Ok(Ok(_)) => {
                            state.apply_repost();
                            if let Some(window) = window.upgrade() {
                                window.close();
                            }
                            toast_on(&toasts, "已转发");
                        }
                        Ok(Err(e)) => {
                            tracing::warn!(op = "dyn_repost", error = %e, "repost failed");
                            toast_on(&toasts, &dyn_error_text(&e));
                            if let Some(button) = button.upgrade() {
                                button.set_sensitive(true);
                            }
                        }
                        Err(e) => {
                            tracing::warn!(op = "dyn_repost", error = %e, "repost join failed");
                            toast_on(&toasts, "转发失败");
                            if let Some(button) = button.upgrade() {
                                button.set_sensitive(true);
                            }
                        }
                    }
                });
            });
        }
        gtk4::prelude::GtkWindowExt::set_focus(&window, Some(&view));
        window
    }
}

fn toast_on(toasts: &glib::WeakRef<adw::ToastOverlay>, message: &str) {
    if let Some(overlay) = toasts.upgrade() {
        crate::toasts::show(&overlay, message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::{Error, RichKind};

    fn stat(like: u64, forward: u64, liked: bool) -> DynStat {
        DynStat {
            like,
            comment: 0,
            forward,
            liked,
        }
    }

    #[test]
    fn store_reuses_live_state_and_refreshes_it() {
        let store = DynStateStore::new();
        let a = store.state("1", &stat(5, 1, false));
        let b = store.state("1", &stat(7, 2, true));
        assert_eq!(a, b);
        assert!(a.liked());
        assert_eq!((a.likes(), a.forwards()), (7, 2));
        assert_eq!(a.dyn_id(), "1");
    }

    #[test]
    fn store_does_not_overwrite_busy_state() {
        let store = DynStateStore::new();
        let a = store.state("1", &stat(5, 1, false));
        a.set_like_busy(true);
        let b = store.state("1", &stat(9, 9, true));
        assert_eq!(a, b);
        assert!(!a.liked());
        assert_eq!((a.likes(), a.forwards()), (5, 1));
        a.set_like_busy(false);
        a.set_repost_busy(true);
        store.state("1", &stat(9, 9, true));
        assert_eq!(a.likes(), 5);
    }

    #[test]
    fn identity_reset_detaches_in_flight_dynamic_writes() {
        let store = DynStateStore::new();
        let old = store.state("1", &stat(5, 0, false));
        old.set_like_busy(true);
        store.reset_for_identity();
        let current = store.state("1", &stat(5, 0, false));
        old.apply_like(true);
        assert_ne!(old, current);
        assert!(!current.like_busy());
        assert!(!current.liked());
        assert_eq!(current.likes(), 5);
    }

    #[test]
    fn store_creates_fresh_state_after_drop() {
        let store = DynStateStore::new();
        let a = store.state("1", &stat(5, 0, false));
        let weak = a.downgrade();
        drop(a);
        assert!(weak.upgrade().is_none());
        let b = store.state("1", &stat(6, 0, true));
        assert_eq!(b.likes(), 6);
        assert!(b.liked());
    }

    #[test]
    fn store_prunes_dead_entries() {
        let store = DynStateStore::new();
        let keep: Vec<DynState> = (0..10)
            .map(|i| store.state(&format!("k{i}"), &DynStat::default()))
            .collect();
        for i in 0..1000 {
            drop(store.state(&format!("d{i}"), &DynStat::default()));
            assert!(store.len() <= (keep.len() * 2).max(PRUNE_FLOOR) + 1);
        }
        for (i, state) in keep.iter().enumerate() {
            assert_eq!(&store.state(&format!("k{i}"), &DynStat::default()), state);
        }
    }

    #[test]
    fn empty_id_is_never_shared() {
        let store = DynStateStore::new();
        let a = store.state("", &DynStat::default());
        let b = store.state("", &DynStat::default());
        assert_ne!(a, b);
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn apply_like_counts_and_notifies_once() {
        let store = DynStateStore::new();
        let s = store.state("1", &stat(0, 0, false));
        let notes = Rc::new(Cell::new(0));
        {
            let notes = Rc::clone(&notes);
            s.connect_notify_local(None, move |_, _| notes.set(notes.get() + 1));
        }
        s.apply_like(true);
        assert!(s.liked());
        assert_eq!(s.likes(), 1);
        assert_eq!(notes.get(), 2);
        s.apply_like(true); // already liked: no change
        assert_eq!((s.likes(), notes.get()), (1, 2));
        s.apply_like(false);
        s.apply_like(true);
        s.apply_like(false);
        assert_eq!(s.likes(), 0);
        s.imp().liked.set(true);
        s.apply_like(false); // never below zero
        assert_eq!(s.likes(), 0);
        s.apply_repost();
        assert_eq!(s.forwards(), 1);
    }

    fn api(code: i64, message: &str) -> Error {
        Error::Api {
            op: "dyn_repost",
            code,
            message: message.to_owned(),
        }
    }

    #[test]
    fn error_text_branches() {
        assert_eq!(dyn_error_text(&Error::NotLoggedIn), "请先登录");
        assert_eq!(
            dyn_error_text(&Error::CsrfInvalid { op: "dyn_like" }),
            "登录已过期，请重新登录"
        );
        assert_eq!(
            dyn_error_text(&Error::RateLimited { op: "dyn_like" }),
            crate::interact::RATE_LIMITED_TEXT
        );
        assert_eq!(
            dyn_error_text(&api(4126021, "x")),
            "未绑定手机，无法转发动态"
        );
        assert_eq!(dyn_error_text(&api(4100001, " 参数错误 ")), "参数错误");
        assert_eq!(
            dyn_error_text(&api(4100001, "  ")),
            api(4100001, "  ").to_string()
        );
        let decode = Error::Decode {
            op: "dyn_like",
            detail: "missing dyn_id".into(),
        };
        assert_eq!(dyn_error_text(&decode), decode.to_string());
    }

    fn entry_with(body: DynBody, nodes: Vec<RichNode>) -> DynamicsEntry {
        DynamicsEntry {
            dyn_id: "9".into(),
            author: DynAuthor {
                mid: 1000,
                name: "测试甲".into(),
                ..DynAuthor::default()
            },
            pinned: false,
            stat: DynStat::default(),
            content: bili_api::DynContent {
                topic: None,
                title: None,
                nodes,
                truncated: false,
                article: false,
                body,
            },
        }
    }

    #[test]
    fn target_chains_only_forwards() {
        let plain = entry_with(DynBody::Text, vec![RichNode::Text("你好".into())]);
        assert!(RepostTarget::of_entry(&plain).chain.is_none());
        assert_eq!(RepostTarget::of_entry(&plain).preview(), None);

        let forward = entry_with(
            DynBody::Forward(Box::new(bili_api::DynForward::Unavailable {
                tip: String::new(),
            })),
            vec![
                RichNode::Text("看\n".into()),
                RichNode::Highlight {
                    kind: RichKind::Mention(2222),
                    text: "@测试乙".into(),
                    orig: "@测试乙".into(),
                    target: None,
                },
            ],
        );
        let target = RepostTarget::of_entry(&forward);
        assert_eq!(target.preview().as_deref(), Some("//@测试甲:看 @测试乙"));
        assert_eq!(
            target.contents("好"),
            vec![
                RepostNode::Text("好//".into()),
                RepostNode::At {
                    mid: 1000,
                    name: "测试甲".into()
                },
                RepostNode::Text(":看\n".into()),
                RepostNode::At {
                    mid: 2222,
                    name: "测试乙".into()
                },
            ]
        );
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux dyn_interact::tests::repost_dialog_widget_checks -- --ignored --exact --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn repost_dialog_widget_checks() {
        use std::time::{Duration, Instant};

        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();

        let settle = |ms: u64| {
            let ctx = glib::MainContext::default();
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        fn collect(root: &gtk4::Widget, out: &mut Vec<gtk4::Widget>) {
            out.push(root.clone());
            let mut child = root.first_child();
            while let Some(c) = child {
                collect(&c, out);
                child = c.next_sibling();
            }
        }

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let toasts = adw::ToastOverlay::new();
        let parent = gtk4::Window::builder().child(&toasts).build();
        parent.present();
        settle(50);

        let actions = DynActions::new(client, &toasts);
        let store = DynStateStore::new();
        let state = store.state("100", &stat(0, 0, false));
        let forward = entry_with(
            DynBody::Forward(Box::new(bili_api::DynForward::Unavailable {
                tip: String::new(),
            })),
            vec![RichNode::Text("转发内容".into())],
        );
        let win = actions.build_dialog(&state, RepostTarget::of_entry(&forward));
        win.present();
        settle(100);

        let mut all = Vec::new();
        collect(win.upcast_ref(), &mut all);

        // Input overlay uses REPLY_INPUT + REPOST_INPUT, not card.
        let overlay = all
            .iter()
            .find_map(|w| w.downcast_ref::<gtk4::Overlay>())
            .expect("input overlay");
        assert!(overlay.has_css_class(theme::REPLY_INPUT));
        assert!(overlay.has_css_class(theme::REPOST_INPUT));
        assert!(!overlay.has_css_class("card"));

        let placeholder = all
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk4::Label>())
            .find(|l| l.label() == "说点什么吧")
            .expect("placeholder");
        assert!(placeholder.is_visible());

        let view = all
            .iter()
            .find_map(|w| w.downcast_ref::<gtk4::TextView>())
            .expect("text view");
        view.buffer().set_text("附言");
        assert!(!placeholder.is_visible());
        view.buffer().set_text("");
        assert!(placeholder.is_visible());

        // Chain preview has `icons::FORWARD` icon.
        assert!(
            all.iter()
                .filter_map(|w| w.downcast_ref::<gtk4::Image>())
                .any(|img| { img.icon_name().as_deref() == Some(crate::icons::FORWARD) })
        );

        // Spinner starts hidden & stopped, spins only while repost-busy.
        let spinner = all
            .iter()
            .find_map(|w| w.downcast_ref::<gtk4::Spinner>())
            .expect("submit spinner");
        let submit = all
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk4::Button>())
            .find(|b| b.label().as_deref() == Some("转发"))
            .expect("submit button");
        assert!(!spinner.is_visible() && !spinner.is_spinning());
        assert!(submit.is_sensitive());

        state.set_repost_busy(true);
        assert!(spinner.is_visible() && spinner.is_spinning());
        assert!(!submit.is_sensitive());

        state.set_repost_busy(false);
        assert!(!spinner.is_visible() && !spinner.is_spinning());
        assert!(submit.is_sensitive());

        // Idle 0-frame check (unfocus TextView so cursor blink does not tick).
        gtk4::prelude::GtkWindowExt::set_focus(&win, None::<&gtk4::Widget>);
        settle(300);
        let paints = Rc::new(Cell::new(0u32));
        if let Some(clock) = win.frame_clock() {
            let paints = Rc::clone(&paints);
            clock.connect_after_paint(move |_| paints.set(paints.get() + 1));
        }
        settle(2000);
        assert_eq!(paints.get(), 0, "idle repost dialog must paint 0 frames");

        // Closing while busy stops the spinner.
        state.set_repost_busy(true);
        win.close();
        settle(30);
        assert!(!spinner.is_spinning());

        // AC5: Failed repost keeps the dialog open, preserves user text,
        // leaves forwards unchanged, and restores submit/spinner state.
        let closed_addr = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind closed port");
            listener.local_addr().expect("local addr")
        };
        let fail_client = Client::new(bili_api::ClientConfig {
            api_base: format!("http://{closed_addr}"),
            persist_session: false,
            ..bili_api::ClientConfig::default()
        })
        .expect("fail client");
        fail_client.load_session(&bili_api::Session::new(
            bili_api::Secret::new("fake-sessdata"),
            bili_api::Secret::new("fake"),
            "12345".into(),
            "fake-ckmd5".into(),
            None,
            bili_api::Secret::new("fake-refresh"),
        ));
        let fail_actions = DynActions::new(fail_client, &toasts);
        let fail_state = store.state("101", &stat(0, 0, false));
        let fail_win = fail_actions.build_dialog(&fail_state, RepostTarget::default());
        fail_win.present();
        settle(50);

        let mut fail_all = Vec::new();
        collect(fail_win.upcast_ref(), &mut fail_all);
        let fail_view = fail_all
            .iter()
            .find_map(|w| w.downcast_ref::<gtk4::TextView>())
            .expect("fail text view");
        let fail_spinner = fail_all
            .iter()
            .find_map(|w| w.downcast_ref::<gtk4::Spinner>())
            .expect("fail submit spinner");
        let fail_submit = fail_all
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk4::Button>())
            .find(|b| b.label().as_deref() == Some("转发"))
            .expect("fail submit button");

        let draft = "转发失败保留草稿";
        fail_view.buffer().set_text(draft);
        fail_submit.emit_clicked();
        assert!(fail_state.repost_busy());

        let ctx = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && fail_state.repost_busy() {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(5));
        }
        settle(30);

        assert!(
            !fail_state.repost_busy(),
            "timed out waiting for failed repost"
        );
        assert!(fail_win.is_visible(), "failed repost must keep dialog open");
        let buf = fail_view.buffer();
        let remaining = buf.text(&buf.start_iter(), &buf.end_iter(), false);
        assert_eq!(
            remaining.as_str(),
            draft,
            "failed repost must preserve draft text"
        );
        assert_eq!(fail_state.forwards(), 0);
        assert!(fail_submit.is_sensitive());
        assert!(!fail_spinner.is_spinning() && !fail_spinner.is_visible());

        fail_win.close();
        settle(30);
        parent.close();
        settle(30);
    }
}
