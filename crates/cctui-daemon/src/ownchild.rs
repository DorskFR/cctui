//! The Claude sessions whose `claude` runs as a child of this daemon right now
//! (sdk and oneshot mode). They leave no job directory to find them by.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// One entry per child: a session can have one that runs and others that wait.
static RUNNING: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn running() -> MutexGuard<'static, Vec<String>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held for as long as a child of the session runs or waits to.
#[derive(Debug)]
pub struct OwnChild(String);

impl OwnChild {
    #[must_use]
    pub fn hold(local_id: &str) -> Self {
        running().push(local_id.to_owned());
        Self(local_id.to_owned())
    }
}

impl Drop for OwnChild {
    fn drop(&mut self) {
        let mut running = running();
        if let Some(at) = running.iter().position(|id| *id == self.0) {
            running.swap_remove(at);
        }
        drop(running);
    }
}

#[must_use]
pub fn runs(local_id: &str) -> bool {
    running().iter().any(|id| id == local_id)
}
