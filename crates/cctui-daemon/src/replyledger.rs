//! The replies this daemon has taken, by command id, also across a restart.
//!
//! A server that lost the link before it heard how a reply went sends it again
//! under the same id. The agent must get it once, and the server its answer.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use cctui_proto::adapter::AdapterEvent;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Well over how long a server goes on sending one again.
const KEEP_SECS: i64 = 2 * 3600;
const REMEMBERED: usize = 512;

/// Why a reply is not given to the agent a second time without knowing.
pub const CUT_SHORT: &str = "the daemon restarted while it was delivering this message";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    id: Uuid,
    /// Unix seconds.
    at: i64,
    delivered: bool,
}

/// What a reply that was here before is answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeat {
    /// It is on its way to the agent: its own result follows.
    Working,
    Delivered,
    Failed(&'static str),
}

#[derive(Default)]
struct Ledger {
    entries: Vec<Entry>,
    /// Those this process took: the others were cut short unless delivered.
    ours: HashSet<Uuid>,
    /// Those that wait for their worker, with its session.
    held: HashMap<Uuid, String>,
    store: Option<PathBuf>,
}

impl Ledger {
    fn open(store: Option<PathBuf>) -> Self {
        let entries = store.as_deref().map(crate::jsonfile::load).unwrap_or_default();
        Self { entries, store, ..Self::default() }
    }

    /// `None` when `id` is new, and then remembered.
    fn take(&mut self, id: Uuid, now: i64) -> Option<Repeat> {
        if let Some(known) = self.entries.iter().find(|e| e.id == id) {
            return Some(if known.delivered {
                Repeat::Delivered
            } else if self.ours.contains(&id) {
                Repeat::Working
            } else {
                Repeat::Failed(CUT_SHORT)
            });
        }
        self.entries.retain(|e| now - e.at < KEEP_SECS);
        let over = (self.entries.len() + 1).saturating_sub(REMEMBERED);
        self.entries.drain(..over);
        self.entries.push(Entry { id, at: now, delivered: false });
        self.ours.retain(|ours| self.entries.iter().any(|e| e.id == *ours));
        self.ours.insert(id);
        self.save();
        None
    }

    /// A reply the daemon before took, never gave to its agent and left to this one.
    fn take_over(&mut self, id: Uuid, now: i64) {
        self.entries.retain(|e| e.id != id);
        self.entries.push(Entry { id, at: now, delivered: false });
        self.ours.insert(id);
        self.save();
    }

    /// A reply that failed here may be sent again.
    fn settle(&mut self, id: Uuid, ok: bool) {
        self.held.remove(&id);
        let Some(at) = self.entries.iter().position(|e| e.id == id && !e.delivered) else { return };
        if ok {
            self.entries[at].delivered = true;
        } else if self.ours.remove(&id) {
            self.entries.remove(at);
        } else {
            return;
        }
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.store else { return };
        let written = serde_json::to_string(&self.entries)
            .map_err(std::io::Error::other)
            .and_then(|json| crate::jsonfile::replace(path, &json));
        if let Err(err) = written {
            tracing::warn!(%err, path = %path.display(), "reply ledger persist failed");
        }
    }
}

/// Unit tests never touch the developer's real state file.
fn default_store() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    dirs::config_dir().map(|d| d.join("cctui").join("replies.json"))
}

fn ledger() -> MutexGuard<'static, Ledger> {
    static LEDGER: LazyLock<Mutex<Ledger>> =
        LazyLock::new(|| Mutex::new(Ledger::open(default_store())));
    LEDGER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Remembers reply `id`; what to answer when it was here before.
#[must_use]
pub fn repeated(id: Uuid) -> Option<Repeat> {
    ledger().take(id, chrono::Utc::now().timestamp())
}

pub fn take_over(id: Uuid) {
    ledger().take_over(id, chrono::Utc::now().timestamp());
}

/// How command `id`, if it is a reply, went.
pub fn settle(id: Uuid, ok: bool) {
    ledger().settle(id, ok);
}

pub fn observe(event: &AdapterEvent) {
    match event {
        AdapterEvent::CommandResult { command_id, ok, .. } => settle(*command_id, *ok),
        AdapterEvent::ReplyHeld { local_id, command_id } => {
            ledger().held.insert(*command_id, local_id.clone());
        }
        _ => {}
    }
}

/// What tells a server again that reply `id` is held: one that sends it a second time has lost
/// what it heard the first time.
#[must_use]
pub fn still_held(id: Uuid) -> Option<AdapterEvent> {
    let local_id = ledger().held.get(&id).cloned()?;
    Some(AdapterEvent::ReplyHeld { local_id, command_id: id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_taken_once_and_its_repeat_answered() {
        let mut ledger = Ledger::default();
        let id = Uuid::new_v4();
        assert_eq!(ledger.take(id, 0), None);
        assert_eq!(ledger.take(id, 1), Some(Repeat::Working));
        ledger.settle(id, true);
        assert_eq!(ledger.take(id, 2), Some(Repeat::Delivered));
        ledger.settle(id, false);
        assert_eq!(ledger.take(id, 3), Some(Repeat::Delivered), "a late failure changes nothing");
        assert_eq!(ledger.take(Uuid::new_v4(), 3), None);
    }

    #[test]
    fn a_held_reply_is_called_held_until_its_result() {
        let id = Uuid::new_v4();
        assert_eq!(repeated(id), None);
        assert!(still_held(id).is_none());
        observe(&AdapterEvent::ReplyHeld { local_id: "s".to_owned(), command_id: id });
        for _ in 0..2 {
            assert_eq!(repeated(id), Some(Repeat::Working));
            assert!(matches!(still_held(id),
                Some(AdapterEvent::ReplyHeld { local_id, command_id }) if local_id == "s" && command_id == id));
        }
        observe(&AdapterEvent::CommandResult { command_id: id, ok: true, error: None });
        assert!(still_held(id).is_none());
    }

    #[test]
    fn a_reply_that_failed_may_come_again() {
        let mut ledger = Ledger::default();
        let id = Uuid::new_v4();
        assert_eq!(ledger.take(id, 0), None);
        ledger.settle(id, false);
        assert_eq!(ledger.take(id, 1), None);
    }

    #[test]
    fn a_reply_left_to_the_next_daemon_is_not_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let store = Some(dir.path().join("replies.json"));
        let id = Uuid::new_v4();
        assert_eq!(Ledger::open(store.clone()).take(id, 0), None);
        let mut after = Ledger::open(store);
        after.take_over(id, 1);
        assert_eq!(after.take(id, 2), Some(Repeat::Working), "its result follows");
        after.settle(id, true);
        assert_eq!(after.take(id, 3), Some(Repeat::Delivered));
    }

    #[test]
    fn a_restart_forgets_no_reply() {
        let dir = tempfile::tempdir().unwrap();
        let store = Some(dir.path().join("cctui").join("replies.json"));
        let (done, cut) = (Uuid::new_v4(), Uuid::new_v4());
        let mut before = Ledger::open(store.clone());
        assert_eq!(before.take(done, 0), None);
        assert_eq!(before.take(cut, 0), None);
        before.settle(done, true);

        let mut after = Ledger::open(store);
        assert_eq!(after.take(done, 1), Some(Repeat::Delivered));
        assert_eq!(after.take(cut, 1), Some(Repeat::Failed(CUT_SHORT)));
        after.settle(cut, false);
        assert_eq!(after.take(cut, 2), Some(Repeat::Failed(CUT_SHORT)), "its answer may be lost");
    }

    #[test]
    fn old_replies_make_room() {
        let mut ledger = Ledger::default();
        let ids: Vec<Uuid> = (0..=REMEMBERED).map(|_| Uuid::new_v4()).collect();
        for id in &ids {
            assert_eq!(ledger.take(*id, 0), None);
        }
        assert_eq!(ledger.entries.len(), REMEMBERED);
        assert_eq!(ledger.ours.len(), REMEMBERED);
        assert_eq!(ledger.take(ids[REMEMBERED], 0), Some(Repeat::Working));
        assert_eq!(ledger.take(Uuid::new_v4(), KEEP_SECS), None);
        assert_eq!(ledger.entries.len(), 1);
    }
}
