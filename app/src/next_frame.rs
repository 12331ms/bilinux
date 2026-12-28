//! One-shot "next video frame" callback for `VideoView` and `VideoArea`.
//!
//! Registered and fired on the GTK main thread only (from the widget's
//! frame dispatch / render), so it adds no cross-thread posting and never
//! touches the mailbox / wakeup `pending` flags. Pure: no GTK.

use std::cell::RefCell;

/// At most one pending callback. Registering replaces (drops unrun) the
/// previous one; [`fire`](Self::fire) runs it exactly once.
#[derive(Default)]
pub struct NextFrame {
    pending: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl NextFrame {
    pub fn set(&self, f: impl FnOnce() + 'static) {
        // Drop the old callback outside the borrow: destructors of its
        // captures may re-enter.
        let old = self.pending.borrow_mut().replace(Box::new(f));
        drop(old);
    }

    /// Runs the pending callback, if any. It is taken out first, so it may
    /// register a new one (which then waits for the following frame).
    pub fn fire(&self) -> bool {
        let f = self.pending.borrow_mut().take();
        match f {
            Some(f) => {
                f();
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn fires_exactly_once() {
        let next = NextFrame::default();
        let n = Rc::new(Cell::new(0));
        let c = Rc::clone(&n);
        next.set(move || c.set(c.get() + 1));
        assert!(next.fire());
        assert!(!next.fire());
        assert!(!next.fire());
        assert_eq!(n.get(), 1);
    }

    #[test]
    fn nothing_fires_without_registration() {
        let next = NextFrame::default();
        assert!(!next.fire());
    }

    #[test]
    fn registering_again_replaces_the_pending_callback() {
        let next = NextFrame::default();
        let hits = Rc::new(RefCell::new(Vec::new()));
        let h = Rc::clone(&hits);
        next.set(move || h.borrow_mut().push("old"));
        let h = Rc::clone(&hits);
        next.set(move || h.borrow_mut().push("new"));
        assert!(next.fire());
        assert!(!next.fire());
        assert_eq!(*hits.borrow(), ["new"]);
    }

    #[test]
    fn callback_may_register_for_the_following_frame() {
        let next = Rc::new(NextFrame::default());
        let n = Rc::new(Cell::new(0));
        let (inner, c) = (Rc::clone(&next), Rc::clone(&n));
        next.set(move || {
            c.set(c.get() + 1);
            let c = Rc::clone(&c);
            inner.set(move || c.set(c.get() + 10));
        });
        assert!(next.fire());
        assert_eq!(n.get(), 1);
        assert!(next.fire());
        assert_eq!(n.get(), 11);
        assert!(!next.fire());
    }
}
