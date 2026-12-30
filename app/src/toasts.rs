//! App toasts with a live count. A toast is GTK content that can cover the
//! video, so while any is shown (queued or visible) the player keeps GTK
//! presentation (`crate::presentation`). Main thread only.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::{Rc, Weak};

use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::widgets::toast_countdown::{DEFAULT_TOAST_TIMEOUT_MS, ToastCountdown};

type ToastListener = Rc<dyn Fn(bool)>;
type Listeners = RefCell<Vec<Weak<dyn Fn(bool)>>>;
type OneShot = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

/// Single-slot toast handle shared across repeated messages of one kind so a
/// newer message replaces the previous one instead of queueing behind it.
pub type ToastSlot = Rc<RefCell<Option<adw::Toast>>>;

/// Plain feedback expires without a frame-driven countdown widget.
pub const PLAIN_TOAST_TIMEOUT_SECS: u32 = 3;

/// Release deduplication state even when an identity switch discards callbacks.
pub struct PendingRemoval<K: Eq + Hash> {
    pending: Rc<RefCell<HashSet<K>>>,
    key: K,
}

impl<K: Eq + Hash> PendingRemoval<K> {
    pub fn new(pending: &Rc<RefCell<HashSet<K>>>, key: K) -> Rc<Self> {
        Rc::new(Self {
            pending: Rc::clone(pending),
            key,
        })
    }

    pub fn finish(&self) {
        self.pending.borrow_mut().remove(&self.key);
    }
}

impl<K: Eq + Hash> Drop for PendingRemoval<K> {
    fn drop(&mut self) {
        self.finish();
    }
}

fn make_plain_toast(message: &str, timeout_secs: u32) -> adw::Toast {
    adw::Toast::builder()
        .title(message)
        .use_markup(false)
        .timeout(timeout_secs)
        .build()
}

struct OverlayEntry {
    id: u64,
    count: u32,
    listeners: Vec<Weak<dyn Fn(bool)>>,
}

#[derive(Default)]
struct OverlayTracker {
    next_id: u64,
    entries: HashMap<usize, OverlayEntry>,
}

impl OverlayTracker {
    fn ensure(&mut self, key: usize) -> (u64, bool) {
        if let Some(entry) = self.entries.get(&key) {
            return (entry.id, false);
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.entries.insert(
            key,
            OverlayEntry {
                id,
                count: 0,
                listeners: Vec::new(),
            },
        );
        (id, true)
    }

    fn watch(&mut self, key: usize, cb: Weak<dyn Fn(bool)>) -> (u64, bool) {
        let (id, newly_inserted) = self.ensure(key);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.listeners.retain(|w| w.strong_count() > 0);
            entry.listeners.push(cb);
        }
        (id, newly_inserted)
    }

    fn any(&self, key: usize) -> bool {
        self.entries.get(&key).is_some_and(|e| e.count > 0)
    }

    fn add(&mut self, key: usize) -> (u64, bool, Vec<ToastListener>) {
        let (id, newly_inserted) = self.ensure(key);
        let notify = match self.entries.get_mut(&key) {
            Some(entry) => {
                entry.count += 1;
                if entry.count == 1 {
                    entry.listeners.retain(|w| w.strong_count() > 0);
                    entry.listeners.iter().filter_map(Weak::upgrade).collect()
                } else {
                    Vec::new()
                }
            }
            None => Vec::new(),
        };
        (id, newly_inserted, notify)
    }

    fn dismiss(&mut self, key: usize, id: u64) -> Vec<ToastListener> {
        let Some(entry) = self.entries.get_mut(&key) else {
            return Vec::new();
        };
        if entry.id != id {
            return Vec::new();
        }
        let prev = entry.count;
        entry.count = entry.count.saturating_sub(1);
        if prev > 0 && entry.count == 0 {
            entry.listeners.retain(|w| w.strong_count() > 0);
            entry.listeners.iter().filter_map(Weak::upgrade).collect()
        } else {
            Vec::new()
        }
    }

    fn remove(&mut self, key: usize, id: u64) {
        if self.entries.get(&key).is_some_and(|e| e.id == id) {
            self.entries.remove(&key);
        }
    }
}

struct PendingUndo {
    overlay_key: usize,
    toast: glib::WeakRef<adw::Toast>,
    on_undo: OneShot,
    on_commit: OneShot,
}

thread_local! {
    /// Toasts added and not yet dismissed.
    static LIVE: Cell<u32> = const { Cell::new(0) };
    /// Told `true` when the first toast appears, `false` when the last goes.
    static LISTENERS: Listeners = const { RefCell::new(Vec::new()) };
    /// Per-overlay live counts and listeners (keyed by `ToastOverlay` pointer).
    static OVERLAYS: RefCell<OverlayTracker> = RefCell::new(OverlayTracker::default());
    /// Active delayed-commit undo toasts, flushed on window close or discarded
    /// on identity switch.
    static PENDING_UNDO: RefCell<Vec<PendingUndo>> = const { RefCell::new(Vec::new()) };
}

fn build_timed_toast_parts(message: &str, duration_ms: u64) -> (adw::Toast, ToastCountdown) {
    let countdown = ToastCountdown::new(duration_ms);
    let label = gtk4::Label::builder()
        .label(message)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .single_line_mode(true)
        .xalign(0.0)
        .hexpand(true)
        .build();
    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .valign(gtk4::Align::Center)
        .build();
    content.append(&countdown);
    content.append(&label);

    let toast = adw::Toast::builder()
        .timeout(0)
        .custom_title(&content)
        .build();
    {
        let weak_countdown = countdown.downgrade();
        toast.connect_dismissed(move |_| {
            if let Some(countdown) = weak_countdown.upgrade() {
                countdown.stop();
            }
        });
    }

    (toast, countdown)
}

fn make_timed_toast(message: &str, duration_ms: u64) -> (adw::Toast, ToastCountdown) {
    let (toast, countdown) = build_timed_toast_parts(message, duration_ms);
    {
        let weak_toast = toast.downgrade();
        countdown.set_on_finish(move || {
            if let Some(toast) = weak_toast.upgrade() {
                toast.dismiss();
            }
        });
    }
    (toast, countdown)
}

/// Shows `message` as plain, short-lived feedback on `overlay`
/// (instead of `add_toast`, so the count stays right).
pub fn show(overlay: &adw::ToastOverlay, message: &str) {
    let toast = make_plain_toast(message, PLAIN_TOAST_TIMEOUT_SECS);
    add(overlay, toast);
}

/// [`show`] with a button; `on_click` runs when it is pressed.
pub fn show_with_button(
    overlay: &adw::ToastOverlay,
    message: &str,
    label: &str,
    on_click: impl Fn() + 'static,
) {
    let toast = make_plain_toast(message, PLAIN_TOAST_TIMEOUT_SECS);
    toast.set_button_label(Some(label));
    toast.connect_button_clicked(move |_| on_click());
    add(overlay, toast);
}

/// Immediate action with a time-limited reversal (for example, blocking danmaku).
pub fn show_countdown_with_button(
    overlay: &adw::ToastOverlay,
    message: &str,
    label: &str,
    on_click: impl Fn() + 'static,
) {
    let (toast, _countdown) = make_timed_toast(message, DEFAULT_TOAST_TIMEOUT_MS);
    toast.set_button_label(Some(label));
    toast.connect_button_clicked(move |_| on_click());
    add(overlay, toast);
}

fn add_undo_toast(
    overlay: &adw::ToastOverlay,
    message: &str,
    duration_ms: u64,
    label: &str,
    on_undo: impl FnOnce() + 'static,
    on_commit: impl FnOnce() + 'static,
) -> (adw::Toast, ToastCountdown) {
    let (toast, countdown) = make_timed_toast(message, duration_ms);
    toast.set_button_label(Some(label));

    let undone = Rc::new(Cell::new(false));
    let on_undo: OneShot = Rc::new(RefCell::new(Some(Box::new(on_undo))));
    let on_commit: OneShot = Rc::new(RefCell::new(Some(Box::new(on_commit))));

    {
        let undone = Rc::clone(&undone);
        let on_undo = Rc::clone(&on_undo);
        let on_commit = Rc::clone(&on_commit);
        toast.connect_button_clicked(move |_| {
            undone.set(true);
            let _ = on_commit.borrow_mut().take();
            let cb = on_undo.borrow_mut().take();
            if let Some(cb) = cb {
                cb();
            }
        });
    }
    {
        let undone = Rc::clone(&undone);
        let on_undo = Rc::clone(&on_undo);
        let on_commit = Rc::clone(&on_commit);
        toast.connect_dismissed(move |t| {
            PENDING_UNDO.with(|list| {
                list.borrow_mut()
                    .retain(|entry| entry.toast.upgrade().is_some_and(|live| live != *t));
            });
            let _ = on_undo.borrow_mut().take();
            let cb = if !undone.get() {
                on_commit.borrow_mut().take()
            } else {
                None
            };
            if let Some(cb) = cb {
                cb();
            }
        });
    }

    let key = overlay_key(overlay);
    PENDING_UNDO.with(|list| {
        let mut list = list.borrow_mut();
        list.retain(|entry| entry.toast.upgrade().is_some());
        list.push(PendingUndo {
            overlay_key: key,
            toast: toast.downgrade(),
            on_undo,
            on_commit,
        });
    });
    add(overlay, toast.clone());
    (toast, countdown)
}

/// [`show_with_button`] with delayed-commit undo semantics: clicking `label`
/// invokes `on_undo` once and cancels `on_commit`; letting the countdown finish
/// or dismissing the toast without clicking `label` invokes `on_commit` once.
pub fn show_with_undo(
    overlay: &adw::ToastOverlay,
    message: &str,
    label: &str,
    on_undo: impl FnOnce() + 'static,
    on_commit: impl FnOnce() + 'static,
) -> adw::Toast {
    let (toast, _countdown) = add_undo_toast(
        overlay,
        message,
        DEFAULT_TOAST_TIMEOUT_MS,
        label,
        on_undo,
        on_commit,
    );
    toast
}

/// Dismiss every live delayed-commit undo toast immediately so its `on_commit`
/// runs before window shutdown.
pub fn flush_undo_toasts() {
    let live: Vec<adw::Toast> = PENDING_UNDO.with(|list| {
        list.borrow_mut()
            .drain(..)
            .filter_map(|entry| entry.toast.upgrade())
            .collect()
    });
    for toast in live {
        toast.dismiss();
    }
}

/// Dismiss every live delayed-commit undo toast belonging to `overlay` so its
/// `on_commit` runs when that window closes, without disturbing undo toasts on
/// other open windows.
pub fn flush_undo_toasts_on(overlay: &adw::ToastOverlay) {
    let key = overlay_key(overlay);
    let live: Vec<adw::Toast> = PENDING_UNDO.with(|list| {
        let mut list = list.borrow_mut();
        let mut matched = Vec::new();
        let mut kept = Vec::with_capacity(list.len());
        for entry in list.drain(..) {
            if entry.overlay_key == key {
                if let Some(toast) = entry.toast.upgrade() {
                    matched.push(toast);
                }
            } else if entry.toast.upgrade().is_some() {
                kept.push(entry);
            }
        }
        *list = kept;
        matched
    });
    for toast in live {
        toast.dismiss();
    }
}

/// Dismiss every live delayed-commit undo toast without invoking `on_undo` or
/// `on_commit` (used on logout / guest mode switch so uncommitted actions from
/// the previous session cannot fire against a cleared or different account).
pub fn discard_undo_toasts() {
    let drained: Vec<PendingUndo> = PENDING_UNDO.with(|list| list.borrow_mut().drain(..).collect());
    for entry in drained {
        let _ = entry.on_undo.borrow_mut().take();
        let _ = entry.on_commit.borrow_mut().take();
        if let Some(toast) = entry.toast.upgrade() {
            toast.dismiss();
        }
    }
}

fn add_countdown_action_toast(
    overlay: &adw::ToastOverlay,
    message: &str,
    duration_ms: u64,
    label: &str,
    on_cancel: impl FnOnce() + 'static,
    on_finish: impl FnOnce() + 'static,
) -> (adw::Toast, ToastCountdown) {
    let (toast, countdown) = build_timed_toast_parts(message, duration_ms);
    toast.set_button_label(Some(label));

    let finished = Rc::new(Cell::new(false));
    let on_cancel: OneShot = Rc::new(RefCell::new(Some(Box::new(on_cancel))));
    let on_finish: OneShot = Rc::new(RefCell::new(Some(Box::new(on_finish))));

    {
        let finished = Rc::clone(&finished);
        let on_cancel = Rc::clone(&on_cancel);
        let on_finish = Rc::clone(&on_finish);
        let weak_toast = toast.downgrade();
        countdown.set_on_finish(move || {
            finished.set(true);
            let _ = on_cancel.borrow_mut().take();
            let cb = on_finish.borrow_mut().take();
            if let Some(toast) = weak_toast.upgrade() {
                toast.dismiss();
            }
            if let Some(cb) = cb {
                cb();
            }
        });
    }
    {
        let on_cancel = Rc::clone(&on_cancel);
        let on_finish = Rc::clone(&on_finish);
        toast.connect_button_clicked(move |_| {
            let _ = on_finish.borrow_mut().take();
            if let Some(cb) = on_cancel.borrow_mut().take() {
                cb();
            }
        });
    }
    {
        let finished = Rc::clone(&finished);
        let on_cancel = Rc::clone(&on_cancel);
        let on_finish = Rc::clone(&on_finish);
        toast.connect_dismissed(move |_| {
            let _ = on_finish.borrow_mut().take();
            if !finished.get()
                && let Some(cb) = on_cancel.borrow_mut().take()
            {
                cb();
            }
        });
    }

    add(overlay, toast.clone());
    (toast, countdown)
}

/// Shows a timed toast with a countdown ring for `duration_ms` and a button
/// `label` (for example, autoplay 「即将播放」 + 「取消」).
///
/// - Letting the countdown reach zero dismisses the toast and runs `on_finish`
///   once (without running `on_cancel`).
/// - Clicking `label` or dismissing the toast before completion (close button,
///   programmatic `dismiss()`) runs `on_cancel` once and cancels `on_finish`.
/// - Not registered in `PENDING_UNDO` (closing the window cancels rather than
///   triggering the action).
pub fn show_countdown_action(
    overlay: &adw::ToastOverlay,
    message: &str,
    duration_ms: u64,
    label: &str,
    on_cancel: impl FnOnce() + 'static,
    on_finish: impl FnOnce() + 'static,
) -> adw::Toast {
    let (toast, _countdown) =
        add_countdown_action_toast(overlay, message, duration_ms, label, on_cancel, on_finish);
    toast
}

/// [`show`] that stays until the caller `dismiss`es the returned toast
/// (`timeout = 0`), with no countdown ring or animation.
pub fn show_persistent(overlay: &adw::ToastOverlay, message: &str) -> adw::Toast {
    let toast = make_plain_toast(message, 0);
    add(overlay, toast.clone());
    toast
}

/// [`show_with_button`] that stays until pressed or until the caller
/// `dismiss`es the returned toast (`timeout = 0`), with no countdown ring or
/// animation.
pub fn show_persistent_with_button(
    overlay: &adw::ToastOverlay,
    message: &str,
    label: &str,
    on_click: impl Fn() + 'static,
) -> adw::Toast {
    let toast = make_plain_toast(message, 0);
    toast.set_button_label(Some(label));
    toast.connect_button_clicked(move |_| on_click());
    add(overlay, toast.clone());
    toast
}

/// [`show`] that first dismisses the toast left in `slot` by the previous
/// call, so repeated messages of one kind never queue up: at most one of
/// them is shown or queued. Dismissing a toast that is already gone is a
/// no-op in libadwaita (no second `dismissed`, so `LIVE` drops once).
pub fn show_replacing(
    overlay: &adw::ToastOverlay,
    message: &str,
    slot: &RefCell<Option<adw::Toast>>,
) {
    // Taken out first: `dismiss` emits `dismissed` synchronously.
    let old = slot.borrow_mut().take();
    if let Some(old) = old {
        old.dismiss();
    }
    let toast = make_plain_toast(message, PLAIN_TOAST_TIMEOUT_SECS);
    add(overlay, toast.clone());
    *slot.borrow_mut() = Some(toast);
}

/// [`show_replacing`] with an action button; `on_click` runs when pressed.
pub fn show_replacing_with_button(
    overlay: &adw::ToastOverlay,
    message: &str,
    label: &str,
    slot: &RefCell<Option<adw::Toast>>,
    on_click: impl Fn() + 'static,
) {
    let old = slot.borrow_mut().take();
    if let Some(old) = old {
        old.dismiss();
    }
    let toast = make_plain_toast(message, PLAIN_TOAST_TIMEOUT_SECS);
    toast.set_button_label(Some(label));
    toast.connect_button_clicked(move |_| on_click());
    add(overlay, toast.clone());
    *slot.borrow_mut() = Some(toast);
}

#[cfg(test)]
pub(crate) fn undo_toast_for_test(overlay: &adw::ToastOverlay) -> adw::Toast {
    PENDING_UNDO
        .with(|list| {
            list.borrow()
                .iter()
                .rev()
                .find(|entry| entry.overlay_key == overlay_key(overlay))
                .and_then(|entry| entry.toast.upgrade())
        })
        .expect("pending undo toast")
}

#[cfg(test)]
pub(crate) fn show_with_duration(
    overlay: &adw::ToastOverlay,
    message: &str,
    duration_ms: u64,
) -> (adw::Toast, ToastCountdown) {
    let (toast, countdown) = make_timed_toast(message, duration_ms);
    add(overlay, toast.clone());
    (toast, countdown)
}

#[cfg(test)]
pub(crate) fn show_with_undo_duration(
    overlay: &adw::ToastOverlay,
    message: &str,
    duration_ms: u64,
    label: &str,
    on_undo: impl FnOnce() + 'static,
    on_commit: impl FnOnce() + 'static,
) -> (adw::Toast, ToastCountdown) {
    add_undo_toast(overlay, message, duration_ms, label, on_undo, on_commit)
}

#[cfg(test)]
pub(crate) fn show_replacing_with_duration(
    overlay: &adw::ToastOverlay,
    message: &str,
    duration_ms: u64,
    slot: &RefCell<Option<adw::Toast>>,
) -> (adw::Toast, ToastCountdown) {
    let old = slot.borrow_mut().take();
    if let Some(old) = old {
        old.dismiss();
    }
    let (toast, countdown) = make_timed_toast(message, duration_ms);
    add(overlay, toast.clone());
    *slot.borrow_mut() = Some(toast.clone());
    (toast, countdown)
}

fn overlay_key(overlay: &adw::ToastOverlay) -> usize {
    overlay.as_ptr() as usize
}

fn hook_overlay_destroy(overlay: &adw::ToastOverlay, key: usize, id: u64) {
    overlay.connect_destroy(move |_| {
        OVERLAYS.with(|tracker| tracker.borrow_mut().remove(key, id));
    });
}

fn add(overlay: &adw::ToastOverlay, toast: adw::Toast) {
    let key = overlay_key(overlay);
    let (overlay_id, newly_inserted, overlay_notify) =
        OVERLAYS.with(|tracker| tracker.borrow_mut().add(key));
    if newly_inserted {
        hook_overlay_destroy(overlay, key, overlay_id);
    }
    toast.connect_dismissed(move |_| {
        let overlay_notify = OVERLAYS.with(|tracker| tracker.borrow_mut().dismiss(key, overlay_id));
        let left = LIVE.with(|n| {
            let left = n.get().saturating_sub(1);
            n.set(left);
            left
        });
        tracing::debug!(live = left, "toast dismissed");
        for f in overlay_notify {
            f(false);
        }
        if left == 0 {
            notify(false);
        }
    });
    let first = LIVE.with(|n| {
        n.set(n.get() + 1);
        n.get() == 1
    });
    for f in overlay_notify {
        f(true);
    }
    if first {
        notify(true);
    }
    // Count only: messages can carry names or server text.
    tracing::debug!(
        live = LIVE.with(Cell::get),
        mapped = gtk4::prelude::WidgetExt::is_mapped(overlay),
        "toast added"
    );
    overlay.add_toast(toast);
}

/// The window's toast overlay above `widget` (for code that only holds a
/// widget, like the player page's danmaku controls). `None` when it is not
/// in a window with one (CLI file windows).
pub fn overlay_for(widget: &impl IsA<gtk4::Widget>) -> Option<adw::ToastOverlay> {
    widget
        .ancestor(adw::ToastOverlay::static_type())
        .and_then(|w| w.downcast::<adw::ToastOverlay>().ok())
}

/// Whether a toast is shown or queued on `overlay`.
pub fn any_on(overlay: &adw::ToastOverlay) -> bool {
    let key = overlay_key(overlay);
    OVERLAYS.with(|tracker| tracker.borrow().any(key))
}

/// `cb(any)` runs on every change of [`any_on`] for `overlay` while the caller
/// keeps the strong `Rc` behind `cb`. The overlay's entry is removed
/// automatically when `overlay` is destroyed.
pub fn watch_on(overlay: &adw::ToastOverlay, cb: Weak<dyn Fn(bool)>) {
    let key = overlay_key(overlay);
    let (id, newly_inserted) = OVERLAYS.with(|tracker| tracker.borrow_mut().watch(key, cb));
    if newly_inserted {
        hook_overlay_destroy(overlay, key, id);
    }
}

/// Whether a toast is shown or queued across any overlay.
pub fn any() -> bool {
    LIVE.with(|n| n.get() > 0)
}

/// `f(any)` runs on every change of [`any`] while the caller keeps `f`.
pub fn subscribe(f: &Rc<dyn Fn(bool)>) {
    LISTENERS.with(|l| {
        let mut l = l.borrow_mut();
        l.retain(|w| w.strong_count() > 0);
        l.push(Rc::downgrade(f));
    });
}

fn notify(any: bool) {
    // Collected first: a listener may subscribe or drop others.
    let live: Vec<Rc<dyn Fn(bool)>> =
        LISTENERS.with(|l| l.borrow().iter().filter_map(Weak::upgrade).collect());
    for f in live {
        f(any);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn overlay_tracker_isolates_overlays_and_cleans_up() {
        let mut tracker = OverlayTracker::default();
        let key_a = 0x1000usize;
        let key_b = 0x2000usize;

        let events_a: Rc<RefCell<Vec<bool>>> = Rc::default();
        let events_b: Rc<RefCell<Vec<bool>>> = Rc::default();
        let cb_a: Rc<dyn Fn(bool)> = {
            let events = Rc::clone(&events_a);
            Rc::new(move |on| events.borrow_mut().push(on))
        };
        let cb_b: Rc<dyn Fn(bool)> = {
            let events = Rc::clone(&events_b);
            Rc::new(move |on| events.borrow_mut().push(on))
        };

        let (id_a, new_a) = tracker.watch(key_a, Rc::downgrade(&cb_a));
        let (id_b, new_b) = tracker.watch(key_b, Rc::downgrade(&cb_b));
        assert!(new_a && new_b);
        assert!(!tracker.any(key_a));
        assert!(!tracker.any(key_b));

        // Adding two toasts on A notifies A once and never touches B.
        let (add_id_1, newly, notify) = tracker.add(key_a);
        assert_eq!(add_id_1, id_a);
        assert!(!newly);
        for f in notify {
            f(true);
        }
        assert!(tracker.any(key_a));
        assert!(!tracker.any(key_b));
        assert_eq!(*events_a.borrow(), vec![true]);
        assert!(events_b.borrow().is_empty());

        let (add_id_2, _, notify) = tracker.add(key_a);
        assert_eq!(add_id_2, id_a);
        assert!(notify.is_empty(), "second toast must not re-notify true");

        // Dismissing first toast on A leaves one live; dismissing second notifies false.
        assert!(tracker.dismiss(key_a, id_a).is_empty());
        assert!(tracker.any(key_a));
        for f in tracker.dismiss(key_a, id_a) {
            f(false);
        }
        assert!(!tracker.any(key_a));
        assert_eq!(*events_a.borrow(), vec![true, false]);
        assert!(events_b.borrow().is_empty());

        // Destroy A and reuse its pointer key for a new overlay: stale dismiss
        // carrying the old id must be ignored.
        tracker.remove(key_a, id_a);
        assert!(!tracker.entries.contains_key(&key_a));
        let (id_a2, newly, _) = tracker.add(key_a);
        assert!(newly);
        assert_ne!(id_a2, id_a);
        assert!(tracker.dismiss(key_a, id_a).is_empty());
        assert!(tracker.any(key_a), "stale id must not decrement reused key");
        let _ = tracker.dismiss(key_a, id_a2);
        assert!(!tracker.any(key_a));

        // Destroy B removes its entry cleanly.
        tracker.remove(key_b, id_b);
        assert!(!tracker.entries.contains_key(&key_b));
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1280x720x24' cargo test -p bilinux toast_overlay_isolation -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn toast_overlay_isolation_widget_checks() {
        adw::init().expect("display");
        crate::theme::install();

        let overlay_a = adw::ToastOverlay::new();
        let overlay_b = adw::ToastOverlay::new();
        let key_a = overlay_key(&overlay_a);
        let key_b = overlay_key(&overlay_b);

        let win_a = adw::ApplicationWindow::builder()
            .default_width(320)
            .default_height(240)
            .content(&overlay_a)
            .build();
        let win_b = adw::ApplicationWindow::builder()
            .default_width(320)
            .default_height(240)
            .content(&overlay_b)
            .build();
        win_a.present();
        win_b.present();

        let events_a: Rc<RefCell<Vec<bool>>> = Rc::default();
        let events_b: Rc<RefCell<Vec<bool>>> = Rc::default();
        let cb_a: Rc<dyn Fn(bool)> = {
            let events = Rc::clone(&events_a);
            Rc::new(move |on| events.borrow_mut().push(on))
        };
        let cb_b: Rc<dyn Fn(bool)> = {
            let events = Rc::clone(&events_b);
            Rc::new(move |on| events.borrow_mut().push(on))
        };
        watch_on(&overlay_a, Rc::downgrade(&cb_a));
        watch_on(&overlay_b, Rc::downgrade(&cb_b));

        assert!(!any_on(&overlay_a));
        assert!(!any_on(&overlay_b));

        let toast_a = show_persistent(&overlay_a, "主窗提示");
        assert!(any_on(&overlay_a));
        assert!(!any_on(&overlay_b));
        assert_eq!(*events_a.borrow(), vec![true]);
        assert!(
            events_b.borrow().is_empty(),
            "toast on overlay A must not notify overlay B"
        );

        toast_a.dismiss();
        while glib::MainContext::default().iteration(false) {}
        assert!(!any_on(&overlay_a));
        assert!(!any_on(&overlay_b));
        assert_eq!(*events_a.borrow(), vec![true, false]);
        assert!(events_b.borrow().is_empty());

        let toast_b = show_persistent(&overlay_b, "播放窗提示");
        assert!(!any_on(&overlay_a));
        assert!(any_on(&overlay_b));
        assert_eq!(*events_a.borrow(), vec![true, false]);
        assert_eq!(*events_b.borrow(), vec![true]);

        toast_b.dismiss();
        while glib::MainContext::default().iteration(false) {}
        assert!(!any_on(&overlay_b));
        assert_eq!(*events_b.borrow(), vec![true, false]);

        // Flushing undo toasts on overlay A commits only A and leaves B's undo
        // toast alive (and still undoable) while B stays open.
        let commit_a = Rc::new(Cell::new(0u32));
        let commit_b = Rc::new(Cell::new(0u32));
        let undo_b = Rc::new(Cell::new(0u32));
        let (_ua, _ca) = {
            let c = Rc::clone(&commit_a);
            show_with_undo_duration(
                &overlay_a,
                "已取关 A",
                5_000,
                "撤销",
                || {},
                move || c.set(c.get() + 1),
            )
        };
        let (ub, _cb) = {
            let u = Rc::clone(&undo_b);
            let c = Rc::clone(&commit_b);
            show_with_undo_duration(
                &overlay_b,
                "已取关 B",
                5_000,
                "撤销",
                move || u.set(u.get() + 1),
                move || c.set(c.get() + 1),
            )
        };
        assert!(any_on(&overlay_a));
        assert!(any_on(&overlay_b));
        flush_undo_toasts_on(&overlay_a);
        while glib::MainContext::default().iteration(false) {}
        assert_eq!(commit_a.get(), 1, "flushing overlay A must commit A's undo");
        assert_eq!(commit_b.get(), 0, "flushing overlay A must not commit B");
        assert!(any_on(&overlay_b), "overlay B undo toast must stay live");
        ub.emit_by_name::<()>("button-clicked", &[]);
        ub.dismiss();
        while glib::MainContext::default().iteration(false) {}
        assert_eq!(undo_b.get(), 1);
        assert_eq!(commit_b.get(), 0);
        assert!(!any_on(&overlay_b));

        win_a.destroy();
        win_b.destroy();
        drop(toast_a);
        drop(toast_b);
        drop(win_a);
        drop(win_b);
        drop(overlay_a);
        drop(overlay_b);
        while glib::MainContext::default().iteration(false) {}
        OVERLAYS.with(|tracker| {
            let t = tracker.borrow();
            assert!(!t.entries.contains_key(&key_a));
            assert!(!t.entries.contains_key(&key_b));
        });
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1280x720x24' cargo test -p bilinux toast_countdown -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn toast_countdown_widget_checks() {
        adw::init().expect("display");
        crate::theme::install();

        let overlay = adw::ToastOverlay::new();
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        overlay.set_child(Some(&body));
        let win = adw::ApplicationWindow::builder()
            .default_width(640)
            .default_height(480)
            .content(&overlay)
            .build();
        win.present();

        let ctx = glib::MainContext::default();
        let run_ms = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                glib::timeout_add_local_once(Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let spin_until = |timeout_ms: u64, pred: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_millis(timeout_ms);
            while Instant::now() < end {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                if pred() {
                    return;
                }
                glib::timeout_add_local_once(Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
            assert!(pred(), "timed out waiting for toast state");
        };

        run_ms(100);
        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            win.frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }

        // Track Cover::Toast subscriber notifications.
        let events: Rc<RefCell<Vec<bool>>> = Rc::default();
        let sub: Rc<dyn Fn(bool)> = {
            let events = Rc::clone(&events);
            Rc::new(move |live| events.borrow_mut().push(live))
        };
        subscribe(&sub);
        assert!(!any());

        // Plain feedback has no countdown, replaces synchronously, and rests at zero paints.
        let plain = make_plain_toast("Tom & <Jerry>", PLAIN_TOAST_TIMEOUT_SECS);
        assert!(!plain.uses_markup());
        assert_eq!(plain.timeout(), 3);
        assert!(plain.custom_title().is_none());
        show(&overlay, "普通提示");
        run_ms(900);
        frames.set(0);
        run_ms(500);
        assert_eq!(frames.get(), 0);
        spin_until(4_000, &|| !any());
        let slot = RefCell::new(None);
        show_replacing(&overlay, "旧提示", &slot);
        let old = slot.borrow().clone().unwrap();
        let dismissed = Rc::new(Cell::new(false));
        let flag = Rc::clone(&dismissed);
        old.connect_dismissed(move |_| flag.set(true));
        show_replacing(&overlay, "新提示", &slot);
        let new = slot.borrow().clone().unwrap();
        assert!(
            dismissed.get(),
            "old feedback is dismissed before adding the replacement"
        );
        assert_eq!(LIVE.with(Cell::get), 1);
        assert!(old.custom_title().is_none() && new.custom_title().is_none());
        assert_eq!(new.title().as_deref(), Some("新提示"));
        run_ms(900);
        frames.set(0);
        run_ms(500);
        assert_eq!(frames.get(), 0);
        new.dismiss();
        run_ms(900);
        events.borrow_mut().clear();
        let clicks = Rc::new(Cell::new(0));
        let count = Rc::clone(&clicks);
        show_countdown_with_button(&overlay, "已屏蔽", "撤销", move || {
            count.set(count.get() + 1)
        });
        run_ms(300);
        let countdown = crate::pages::settings::tests::descendants(overlay.upcast_ref())
            .into_iter()
            .find_map(|w| w.downcast::<ToastCountdown>().ok())
            .expect("countdown button ring");
        countdown.set_paused(true);
        run_ms(900);
        frames.set(0);
        run_ms(300);
        assert_eq!(frames.get(), 0);
        assert!(!countdown.is_ticking());
        countdown.set_paused(false);
        spin_until(6_000, &|| !any());
        assert_eq!(clicks.get(), 0);
        run_ms(900);
        events.borrow_mut().clear();

        // 1. Timed toast counts down and auto-dismisses; queued toast does NOT
        // tick before it is mapped.
        let (_t1, c1) = show_with_duration(&overlay, "第一条提示", 350);
        let (_t2, c2) = show_with_duration(&overlay, "排队中的第二条提示", 350);
        assert!(any());
        run_ms(120);
        assert!(c1.is_mapped(), "first toast countdown should be mapped");
        assert!(
            c1.remaining_us() < 350_000,
            "first toast should have advanced while mapped"
        );
        // Hover host must be the toast pill (direct child of ToastOverlay),
        // not the overlay itself or full window.
        let host = c1.hover_host_widget().expect("hover host attached on map");
        assert_eq!(
            host.parent(),
            Some(overlay.clone().upcast::<gtk4::Widget>()),
            "hover host should be direct child of ToastOverlay (entire pill)"
        );
        assert!(
            host.height() > 0 && host.height() < 120,
            "hover host should be compact toast pill height, got {}",
            host.height()
        );
        assert!(
            !c2.is_mapped(),
            "queued toast should not be mapped while first is showing"
        );
        assert!(
            !c2.is_ticking(),
            "queued toast must not register a tick callback before map"
        );
        assert_eq!(
            c2.remaining_us(),
            350_000,
            "queued toast must not consume countdown before map"
        );

        // Wait until both toasts auto-dismiss.
        spin_until(2_500, &|| !any());
        assert!(!c1.is_ticking());
        assert!(!c2.is_ticking());
        assert_eq!(*events.borrow(), vec![true, false]);

        // 2. Hover pause stops ticking, freezes remaining_us, and emits 0 paints.
        let (_t3, c3) = show_with_duration(&overlay, "悬停暂停测试", 500);
        spin_until(1_000, &|| c3.is_mapped() && c3.is_ticking());
        c3.set_paused(true);
        assert!(c3.is_paused());
        assert!(!c3.is_ticking(), "pausing must remove tick callback");
        let paused_remaining = c3.remaining_us();
        // Let libadwaita's AdwSpringAnimation toast reveal finish while paused.
        run_ms(900);
        frames.set(0);
        run_ms(800);
        assert_eq!(
            c3.remaining_us(),
            paused_remaining,
            "remaining time must not advance while paused"
        );
        assert_eq!(
            frames.get(),
            0,
            "paused toast must emit 0 paints while idle"
        );
        assert!(any(), "paused toast must remain alive");

        // Resume and let it auto-dismiss.
        c3.set_paused(false);
        assert!(c3.is_ticking(), "resuming must re-attach tick callback");
        spin_until(2_000, &|| !any());
        assert!(!c3.is_ticking());

        // 3. Post-dismiss idle 1.2s produces 0 paints.
        // Wait for libadwaita's toast dismiss spring transition to settle first.
        run_ms(900);
        frames.set(0);
        run_ms(1_200);
        assert_eq!(
            frames.get(),
            0,
            "post-dismiss idle 1.2s must produce 0 paints"
        );

        // 4. Persistent toast has no countdown (no custom_title) and 0 paints.
        let persistent = show_persistent(&overlay, "常驻提示");
        assert!(
            persistent.custom_title().is_none(),
            "persistent toast must not attach countdown custom_title"
        );
        assert!(any());
        run_ms(900);
        frames.set(0);
        run_ms(600);
        assert_eq!(frames.get(), 0, "persistent toast must emit 0 paints");
        persistent.dismiss();
        spin_until(1_000, &|| !any());

        // 5. show_replacing dismisses the old toast and keeps LIVE accurate.
        let slot: RefCell<Option<adw::Toast>> = RefCell::new(None);
        let (_r1, rc1) = show_replacing_with_duration(&overlay, "旧消息", 5_000, &slot);
        run_ms(50);
        assert!(any());
        let (_r2, rc2) = show_replacing_with_duration(&overlay, "新消息", 300, &slot);
        assert!(
            !rc1.is_ticking(),
            "replaced toast countdown must stop immediately"
        );
        assert!(any());
        spin_until(2_000, &|| !any());
        assert!(!rc2.is_ticking());
        assert_eq!(LIVE.with(Cell::get), 0);

        // 6. Long message with markup-like characters ellipsizes within the window.
        let long_msg = format!("已取关 Tom & <Jerry> {}", "很长的用户名".repeat(25));
        let (_tl, cl) = show_with_duration(&overlay, &long_msg, 300);
        spin_until(1_000, &|| cl.is_mapped());
        run_ms(50);
        let pill = cl.hover_host_widget().expect("long toast pill");
        assert!(
            pill.width() <= win.width(),
            "long toast pill ({}) must not overflow window width ({})",
            pill.width(),
            win.width()
        );
        spin_until(2_000, &|| !any());
        assert_eq!(LIVE.with(Cell::get), 0);

        // 7. show_with_undo:
        // 7a. Clicking undo runs on_undo once and cancels on_commit.
        let undo_count = Rc::new(Cell::new(0u32));
        let commit_count = Rc::new(Cell::new(0u32));
        let (tu1, cu1) = {
            let u = Rc::clone(&undo_count);
            let c = Rc::clone(&commit_count);
            show_with_undo_duration(
                &overlay,
                "已取关 UP1",
                5_000,
                "撤销",
                move || u.set(u.get() + 1),
                move || c.set(c.get() + 1),
            )
        };
        spin_until(1_000, &|| cu1.is_mapped());
        tu1.emit_by_name::<()>("button-clicked", &[]);
        tu1.dismiss();
        // Repeated button-clicked/dismiss must be a no-op.
        tu1.emit_by_name::<()>("button-clicked", &[]);
        tu1.dismiss();
        spin_until(1_000, &|| !any());
        assert_eq!(undo_count.get(), 1, "undo must fire exactly once");
        assert_eq!(commit_count.get(), 0, "commit must not fire after undo");
        assert!(PENDING_UNDO.with(|l| l.borrow().is_empty()));

        // 7b. Letting countdown expire invokes on_commit once and never on_undo.
        let undo_count2 = Rc::new(Cell::new(0u32));
        let commit_count2 = Rc::new(Cell::new(0u32));
        let (_tu2, cu2) = {
            let u = Rc::clone(&undo_count2);
            let c = Rc::clone(&commit_count2);
            show_with_undo_duration(
                &overlay,
                "已取关 UP2",
                250,
                "撤销",
                move || u.set(u.get() + 1),
                move || c.set(c.get() + 1),
            )
        };
        spin_until(2_000, &|| !any());
        assert!(!cu2.is_ticking());
        assert_eq!(undo_count2.get(), 0, "undo must not fire on expiry");
        assert_eq!(commit_count2.get(), 1, "commit must fire once on expiry");
        assert!(PENDING_UNDO.with(|l| l.borrow().is_empty()));

        // 7c. flush_undo_toasts dismisses live undo toasts and triggers on_commit once.
        let undo_count3 = Rc::new(Cell::new(0u32));
        let commit_count3 = Rc::new(Cell::new(0u32));
        let (_tu3, cu3) = {
            let u = Rc::clone(&undo_count3);
            let c = Rc::clone(&commit_count3);
            show_with_undo_duration(
                &overlay,
                "已取关 UP3",
                5_000,
                "撤销",
                move || u.set(u.get() + 1),
                move || c.set(c.get() + 1),
            )
        };
        spin_until(1_000, &|| cu3.is_mapped());
        flush_undo_toasts();
        flush_undo_toasts();
        spin_until(1_000, &|| !any());
        assert!(!cu3.is_ticking());
        assert_eq!(undo_count3.get(), 0, "flush must not invoke undo");
        assert_eq!(commit_count3.get(), 1, "flush must invoke commit once");
        assert!(PENDING_UNDO.with(|l| l.borrow().is_empty()));
        assert_eq!(LIVE.with(Cell::get), 0);

        // 7d. Multiple queued undo toasts are all flushed cleanly on close.
        let commit_q1 = Rc::new(Cell::new(0u32));
        let commit_q2 = Rc::new(Cell::new(0u32));
        let (_tq1, cq1) = {
            let c = Rc::clone(&commit_q1);
            show_with_undo_duration(
                &overlay,
                "已取关 Q1",
                5_000,
                "撤销",
                || {},
                move || c.set(c.get() + 1),
            )
        };
        let (_tq2, cq2) = {
            let c = Rc::clone(&commit_q2);
            show_with_undo_duration(
                &overlay,
                "已取关 Q2",
                5_000,
                "撤销",
                || {},
                move || c.set(c.get() + 1),
            )
        };
        spin_until(1_000, &|| cq1.is_mapped());
        flush_undo_toasts();
        spin_until(1_000, &|| !any());
        assert!(!cq1.is_ticking());
        assert!(!cq2.is_ticking());
        assert_eq!(commit_q1.get(), 1, "active queued toast commits once");
        assert_eq!(commit_q2.get(), 1, "waiting queued toast commits once");
        assert!(PENDING_UNDO.with(|l| l.borrow().is_empty()));
        assert_eq!(LIVE.with(Cell::get), 0);

        // 7e. discard_undo_toasts dismisses without running on_undo or on_commit.
        let undo_d = Rc::new(Cell::new(0u32));
        let commit_d = Rc::new(Cell::new(0u32));
        let (_td, cd) = {
            let u = Rc::clone(&undo_d);
            let c = Rc::clone(&commit_d);
            show_with_undo_duration(
                &overlay,
                "已取关 D1",
                5_000,
                "撤销",
                move || u.set(u.get() + 1),
                move || c.set(c.get() + 1),
            )
        };
        spin_until(1_000, &|| cd.is_mapped());
        discard_undo_toasts();
        spin_until(1_000, &|| !any());
        assert!(!cd.is_ticking());
        assert_eq!(undo_d.get(), 0, "discard must not invoke undo");
        assert_eq!(commit_d.get(), 0, "discard must not invoke commit");
        assert!(PENDING_UNDO.with(|l| l.borrow().is_empty()));
        assert_eq!(LIVE.with(Cell::get), 0);

        // 8. show_countdown_action (autoplay countdown semantics):
        // 8a. Letting countdown expire invokes on_finish once, never on_cancel.
        let cancel_a = Rc::new(Cell::new(0u32));
        let finish_a = Rc::new(Cell::new(0u32));
        let (_ta, ca) = {
            let c = Rc::clone(&cancel_a);
            let f = Rc::clone(&finish_a);
            add_countdown_action_toast(
                &overlay,
                "即将播放：P2",
                250,
                "取消",
                move || c.set(c.get() + 1),
                move || f.set(f.get() + 1),
            )
        };
        assert!(
            PENDING_UNDO.with(|l| l.borrow().is_empty()),
            "countdown action toast must not enter PENDING_UNDO"
        );
        spin_until(2_000, &|| !any());
        assert!(!ca.is_ticking());
        assert_eq!(cancel_a.get(), 0, "expiry must not invoke on_cancel");
        assert_eq!(finish_a.get(), 1, "expiry must invoke on_finish once");
        assert_eq!(LIVE.with(Cell::get), 0);

        // 8b. Clicking button invokes on_cancel once, never on_finish.
        let cancel_b = Rc::new(Cell::new(0u32));
        let finish_b = Rc::new(Cell::new(0u32));
        let (tb, cb) = {
            let c = Rc::clone(&cancel_b);
            let f = Rc::clone(&finish_b);
            add_countdown_action_toast(
                &overlay,
                "即将播放：P3",
                5_000,
                "取消",
                move || c.set(c.get() + 1),
                move || f.set(f.get() + 1),
            )
        };
        spin_until(1_000, &|| cb.is_mapped());
        tb.emit_by_name::<()>("button-clicked", &[]);
        tb.dismiss();
        spin_until(1_000, &|| !any());
        assert!(!cb.is_ticking());
        assert_eq!(cancel_b.get(), 1, "button click must invoke on_cancel once");
        assert_eq!(finish_b.get(), 0, "button click must not invoke on_finish");
        assert_eq!(LIVE.with(Cell::get), 0);

        // 8c. Dismissing without clicking button (e.g. close ×) invokes on_cancel once.
        let cancel_c = Rc::new(Cell::new(0u32));
        let finish_c = Rc::new(Cell::new(0u32));
        let (tc, cc) = {
            let c = Rc::clone(&cancel_c);
            let f = Rc::clone(&finish_c);
            add_countdown_action_toast(
                &overlay,
                "即将播放：P4",
                5_000,
                "取消",
                move || c.set(c.get() + 1),
                move || f.set(f.get() + 1),
            )
        };
        spin_until(1_000, &|| cc.is_mapped());
        tc.dismiss();
        spin_until(1_000, &|| !any());
        assert!(!cc.is_ticking());
        assert_eq!(cancel_c.get(), 1, "dismiss must invoke on_cancel once");
        assert_eq!(finish_c.get(), 0, "dismiss must not invoke on_finish");
        assert_eq!(LIVE.with(Cell::get), 0);

        win.close();
    }
}
