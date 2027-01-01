//! The session context of a worker that was started without a prompt. Given to it at once, it
//! would be a turn of its own, answered with "no task came through"; so it waits for the first
//! message, on disk, as that may be hours and a few daemons away.
//!
//! Until then Claude Code keeps neither a job state nor a conversation of the session. That its
//! context waits is all that says there is one, and what its worker is started from again.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, PoisonError};

/// Those a message on its way carries.
static TAKEN: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

fn path_of(short: &str) -> Option<PathBuf> {
    super::settings::hook_settings_path(&format!("first-context-{short}.json"))
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct NotBegun {
    pub(super) context: String,
    pub(super) cwd: String,
    pub(super) name: Option<String>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
}

pub(super) fn keep(short: &str, session: &NotBegun) -> std::io::Result<()> {
    let path = path_of(short).ok_or_else(|| std::io::Error::other("no config folder"))?;
    let doc = serde_json::to_vec(session).map_err(std::io::Error::other)?;
    cctui_proto::util::write_private(&path, &doc)
}

pub(super) fn kept(short: &str) -> Option<NotBegun> {
    serde_json::from_slice(&std::fs::read(path_of(short)?).ok()?).ok()
}

pub(super) fn waits(short: &str) -> bool {
    path_of(short).is_some_and(|path| path.is_file())
}

/// A context one message carries. Dropped before it was `sent`, it is there for the next one.
pub(super) struct FirstContext {
    path: PathBuf,
    context: String,
}

/// The context that goes in front of `text`. A command of claude's own is one only at the
/// beginning of a message: it goes alone, and the next message carries the context.
pub(super) fn take(short: &str, text: &str) -> Option<FirstContext> {
    if text.trim_start().starts_with(['/', '!']) {
        return None;
    }
    let path = path_of(short)?;
    if !TAKEN.lock().unwrap_or_else(PoisonError::into_inner).insert(path.clone()) {
        return None;
    }
    // Read once it is ours: the one before may have sent it until then. Dropped, it is given back.
    let mut first = FirstContext { path, context: String::new() };
    first.context = kept(short)?.context;
    Some(first)
}

impl FirstContext {
    pub(super) fn before(&self, text: &str) -> String {
        format!("{}\n\n{text}", self.context)
    }

    pub(super) fn sent(&self) {
        if let Err(err) = std::fs::remove_file(&self.path) {
            tracing::warn!(%err, path = %self.path.display(), "a delivered session context stays on disk");
        }
    }
}

impl Drop for FirstContext {
    fn drop(&mut self) {
        TAKEN.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.path);
    }
}

#[cfg(test)]
mod tests;
