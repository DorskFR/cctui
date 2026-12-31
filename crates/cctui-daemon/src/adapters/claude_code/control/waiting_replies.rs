//! Messages a stopping daemon had not begun to type, for the next one to deliver.
//!
//! They wait for an open prompt or a worker that restarts, for hours if need be, or stand behind
//! one that does. Whoever sent them may be gone, and the server restarts at every release as well.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use cctui_proto::adapter::AdapterCommand;

#[derive(Debug, Default)]
pub(super) struct WaitingReplies {
    store: Option<PathBuf>,
    /// Those of the daemon before, until they are taken.
    left: Mutex<Vec<AdapterCommand>>,
    /// Those this daemon leaves, in their order.
    leaves: Mutex<Vec<AdapterCommand>>,
}

impl WaitingReplies {
    /// The replies found in `store` are this daemon's from now on: its server gets their result, and
    /// not that they were cut short, when it sends one again.
    pub(super) fn open(store: Option<PathBuf>) -> Self {
        let left: Vec<AdapterCommand> =
            store.as_deref().map(crate::jsonfile::load).unwrap_or_default();
        for id in left.iter().filter_map(AdapterCommand::command_id) {
            crate::replyledger::take_over(id);
        }
        Self { store, left: Mutex::new(left), leaves: Mutex::default() }
    }

    /// Those the daemon before left, once.
    pub(super) fn take(&self) -> Vec<AdapterCommand> {
        let left = std::mem::take(&mut *self.left.lock().unwrap_or_else(PoisonError::into_inner));
        if !left.is_empty()
            && let Some(store) = &self.store
        {
            let _ = std::fs::remove_file(store);
        }
        left
    }

    /// `first`: it waited for its session, and the others stand behind it.
    pub(super) fn keep(&self, reply: AdapterCommand, first: bool) {
        let mut leaves = self.leaves.lock().unwrap_or_else(PoisonError::into_inner);
        let at = if first { 0 } else { leaves.len() };
        leaves.insert(at, without_env(reply));
        // Not taken yet: this daemon stops as soon as it started.
        let left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        let all: Vec<&AdapterCommand> = left.iter().chain(&*leaves).collect();
        let Some(store) = &self.store else { return };
        let written = serde_json::to_vec(&all)
            .map_err(std::io::Error::other)
            .and_then(|_| cctui_proto::util::write_private(store, b"[]"));
        if let Err(err) = written {
            tracing::warn!(%err, path = %store.display(), "waiting messages not kept on disk");
        }
    }
}

/// It holds the session's token, and the next daemon gets its own.
fn without_env(mut reply: AdapterCommand) -> AdapterCommand {
    if let AdapterCommand::Reply { env, .. } = &mut reply {
        env.clear();
    }
    reply
}
