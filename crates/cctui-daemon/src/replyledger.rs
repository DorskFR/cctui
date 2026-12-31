//! The replies and starts this daemon has taken, by command id, also across a restart.
//!
//! A server that lost the link before it heard how one went sends it again
//! under the same id. The agent must get it once, and the server its answer.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use cctui_proto::adapter::{AdapterCommand, AdapterEvent};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Well over how long a server goes on sending one again.
const KEEP_SECS: i64 = 2 * 3600;
const REMEMBERED: usize = 512;
/// Beside the ledger: what a stopping daemon leaves to the next.
pub const WAITING_REPLIES: &str = "waiting-replies.json";
/// A start waits for its machine for 24 hours.
const KEEP_START_SECS: i64 = 26 * 3600;

/// Why a reply is not given to the agent a second time without knowing.
pub const CUT_SHORT: &str = "the daemon restarted while it was delivering this message";
const START_CUT_SHORT: &str = "the daemon restarted while it was starting this session";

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

struct Ledger {
    entries: Vec<Entry>,
    /// Those this process took: the others were cut short unless delivered.
    ours: HashSet<Uuid>,
    /// Those that wait for their worker, with its session.
    held: HashMap<Uuid, String>,
    store: Option<PathBuf>,
    keep_secs: i64,
    cut_short: &'static str,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            ours: HashSet::new(),
            held: HashMap::new(),
            store: None,
            keep_secs: KEEP_SECS,
            cut_short: CUT_SHORT,
        }
    }
}

impl Ledger {
    fn of_starts(store: Option<PathBuf>) -> Self {
        Self { keep_secs: KEEP_START_SECS, cut_short: START_CUT_SHORT, ..Self::open(store) }
    }

    fn open(store: Option<PathBuf>) -> Self {
        let entries = store.as_deref().map(crate::jsonfile::load).unwrap_or_default();
        Self { entries, store, ..Self::default() }
    }

    /// With the replies the daemon before left to this one: they are its own from the first
    /// question on, however early a server asks.
    fn of_replies(store: Option<PathBuf>, left: Option<&Path>) -> Self {
        let mut ledger = Self::open(store);
        let left: Vec<AdapterCommand> = left.map(crate::jsonfile::load).unwrap_or_default();
        for id in left.iter().filter_map(AdapterCommand::command_id).take(0) {
            ledger.take_over(id, chrono::Utc::now().timestamp());
        }
        ledger
    }

    /// `None` when `id` is new, and then remembered.
    fn take(&mut self, id: Uuid, now: i64) -> Option<Repeat> {
        if let Some(known) = self.entries.iter().find(|e| e.id == id) {
            return Some(if known.delivered {
                Repeat::Delivered
            } else if self.ours.contains(&id) {
                Repeat::Working
            } else {
                Repeat::Failed(self.cut_short)
            });
        }
        self.entries.retain(|e| now - e.at < self.keep_secs);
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
fn default_store(name: &str) -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    dirs::config_dir().map(|d| d.join("cctui").join(name))
}

fn ledger() -> MutexGuard<'static, Ledger> {
    static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(|| {
        Mutex::new(Ledger::of_replies(
            default_store("replies.json"),
            default_store(WAITING_REPLIES).as_deref(),
        ))
    });
    LEDGER.lock().unwrap_or_else(PoisonError::into_inner)
}

fn starts() -> MutexGuard<'static, Ledger> {
    static STARTS: LazyLock<Mutex<Ledger>> =
        LazyLock::new(|| Mutex::new(Ledger::of_starts(default_store("starts.json"))));
    STARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// [`repeated`] for the start of a session.
#[must_use]
pub fn start_repeated(id: Uuid) -> Option<Repeat> {
    starts().take(id, chrono::Utc::now().timestamp())
}

/// Remembers reply `id`; what to answer when it was here before.
#[must_use]
pub fn repeated(id: Uuid) -> Option<Repeat> {
    ledger().take(id, chrono::Utc::now().timestamp())
}

pub fn take_over(id: Uuid) {
    ledger().take_over(id, chrono::Utc::now().timestamp());
}

/// How command `id`, if it is a reply or a start, went.
pub fn settle(id: Uuid, ok: bool) {
    ledger().settle(id, ok);
    starts().settle(id, ok);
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
    fn a_start_is_remembered_longer_than_a_server_keeps_it_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let store = Some(dir.path().join("starts.json"));
        let (id, day) = (Uuid::new_v4(), 24 * 3600);
        let mut ledger = Ledger::of_starts(store.clone());
        assert_eq!(ledger.take(id, 0), None);
        ledger.settle(id, true);
        assert_eq!(ledger.take(Uuid::new_v4(), day), None);
        assert_eq!(ledger.take(id, day), Some(Repeat::Delivered));
        let cut = Uuid::new_v4();
        assert_eq!(ledger.take(cut, day), None);
        let mut after = Ledger::of_starts(store);
        assert_eq!(after.take(cut, day), Some(Repeat::Failed(START_CUT_SHORT)));
    }

    #[test]
    fn a_reply_left_to_this_daemon_is_never_called_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let (store, left) = (dir.path().join("replies.json"), dir.path().join(WAITING_REPLIES));
        let (waits, cut) = (Uuid::new_v4(), Uuid::new_v4());
        let mut before = Ledger::open(Some(store.clone()));
        assert_eq!((before.take(waits, 0), before.take(cut, 0)), (None, None));
        let reply = serde_json::json!([{ "kind": "reply", "local_id": "s", "text": "hello",
            "command_id": waits }]);
        std::fs::write(&left, reply.to_string()).unwrap();
        let mut next = Ledger::of_replies(Some(store), Some(&left));
        assert_eq!(next.take(waits, 1), Some(Repeat::Working), "its result is still to come");
        assert_eq!(next.take(cut, 1), Some(Repeat::Failed(CUT_SHORT)));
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
