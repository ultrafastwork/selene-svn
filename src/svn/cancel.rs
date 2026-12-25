//! Stopping a running `svn` process.

use std::{
    process::Child,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

/// Shared between a task and the processes it runs: cancelling ends them.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Inner>);

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    /// The processes, by a number of their own: two can run beside each other.
    children: Mutex<Vec<(u32, Child)>>,
}

impl Cancel {
    pub fn cancel(&self) {
        // The flag is set under the lock, so `attach` either sees it or has
        // already stored the process that is killed here.
        let mut children = self.children();
        self.0.cancelled.store(true, Ordering::Release);
        for (_, child) in children.iter_mut() {
            let _ = child.kill();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    /// Gives the number to [`Cancel::detach`] it with.
    pub(super) fn attach(&self, mut child: Child) -> u32 {
        let mut children = self.children();
        if self.is_cancelled() {
            let _ = child.kill();
        }
        // No two processes that are not waited for yet share an id.
        let id = child.id();
        children.push((id, child));
        id
    }

    /// Takes the process back to wait for it.
    pub(super) fn detach(&self, id: u32) -> Option<Child> {
        let mut children = self.children();
        let at = children.iter().position(|(other, _)| *other == id)?;
        Some(children.swap_remove(at).1)
    }

    fn children(&self) -> MutexGuard<'_, Vec<(u32, Child)>> {
        self.0
            .children
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Cancels when dropped. A superseded UI task is dropped, which ends its process.
pub struct CancelOnDrop(pub Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
