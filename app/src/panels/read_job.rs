//! A single cancellable network read, with instance-safe completion.
//! Owners supply their own content/resource generation checks.

use std::cell::{Cell, RefCell};
use tokio::task::AbortHandle;

#[derive(Default)]
pub(crate) struct ReadJob {
    sequence: Cell<u64>,
    active: RefCell<Option<(u64, AbortHandle)>>,
}

impl ReadJob {
    #[cfg(test)]
    pub(crate) fn test_handle(&self) -> Option<AbortHandle> {
        self.active.borrow().as_ref().map(|(_, h)| h.clone())
    }
    pub fn is_active(&self) -> bool {
        self.active.borrow().is_some()
    }

    pub fn start(&self, handle: AbortHandle) -> u64 {
        self.cancel();
        let id = self.sequence.get();
        *self.active.borrow_mut() = Some((id, handle));
        id
    }

    /// Only this instance may retire the handle; late/cancelled tasks
    /// must not clear a replacement job's slot.
    pub fn finish(&self, id: u64) -> bool {
        if self.active.borrow().as_ref().map(|(id, _)| *id) != Some(id) {
            return false;
        }
        self.active.borrow_mut().take();
        true
    }

    pub fn cancel(&self) {
        self.sequence.set(self.sequence.get().wrapping_add(1));
        if let Some((_, handle)) = self.active.borrow_mut().take() {
            handle.abort();
        }
    }
}

impl Drop for ReadJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_job_abort_and_late_finish_cannot_retire_replacement() {
        let job = ReadJob::default();
        let a = crate::runtime::spawn(std::future::pending::<()>());
        let a_id = job.start(a.abort_handle());
        let b = crate::runtime::spawn(std::future::pending::<()>());
        let b_id = job.start(b.abort_handle());
        let err = crate::runtime::handle().block_on(a).expect_err("a aborted");
        assert!(err.is_cancelled());
        assert!(!job.finish(a_id));
        assert_eq!(job.active.borrow().as_ref().map(|(id, _)| *id), Some(b_id));
        job.cancel();
        assert!(
            crate::runtime::handle()
                .block_on(b)
                .expect_err("b aborted")
                .is_cancelled()
        );
        assert!(!job.finish(b_id));
    }
}
