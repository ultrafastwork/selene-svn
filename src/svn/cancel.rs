//! Stopping a running `svn` process.

use std::{
    process::Child,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

/// Shared between a task and the process it runs: cancelling ends the process.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Inner>);

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl Cancel {
    pub fn cancel(&self) {
        // The flag is set under the lock, so `attach` either sees it or has
        // already stored the process that is killed here.
        let mut child = self.child();
        self.0.cancelled.store(true, Ordering::Release);
        if let Some(child) = child.as_mut() {
            let _ = child.kill();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    pub(super) fn attach(&self, mut child: Child) {
        let mut slot = self.child();
        if self.is_cancelled() {
            let _ = child.kill();
        }
        *slot = Some(child);
    }

    /// Takes the process back to wait for it.
    pub(super) fn detach(&self) -> Option<Child> {
        self.child().take()
    }

    fn child(&self) -> MutexGuard<'_, Option<Child>> {
        self.0.child.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Cancels when dropped. A superseded UI task is dropped, which ends its process.
pub struct CancelOnDrop(pub Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
