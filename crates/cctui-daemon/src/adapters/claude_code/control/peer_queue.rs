//! Turns from other sessions that wait for their target: an open question form,
//! or a worker that did not start. The sender was already told "delivered", so
//! they are kept on disk and nothing is thrown away in silence.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const MAX_QUEUED: usize = 32;
const MAX_TRIES: u32 = 6;
/// Doubles with each failed try: the last one is about eight minutes in.
const RETRY_GAP: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PeerTurn {
    pub(super) text: String,
    #[serde(default)]
    tries: u32,
    #[serde(skip)]
    not_before: Option<Instant>,
}

impl From<String> for PeerTurn {
    fn from(text: String) -> Self {
        Self { text, tries: 0, not_before: None }
    }
}

impl PeerTurn {
    /// The turn after a failed try, or `None` when that was its last.
    pub(super) fn failed(mut self, now: Instant) -> Option<Self> {
        self.tries += 1;
        if self.tries >= MAX_TRIES {
            return None;
        }
        self.not_before = Some(now + RETRY_GAP * 2_u32.pow(self.tries - 1));
        Some(self)
    }
}

/// Keyed by the target's `local_id`, oldest first.
#[derive(Debug, Default)]
pub(super) struct PeerQueue {
    turns: HashMap<String, VecDeque<PeerTurn>>,
    /// Handed to a worker that has not taken them yet, which can last for as
    /// long as a permission prompt is open. On disk they stand before `turns`.
    handed: HashMap<String, VecDeque<PeerTurn>>,
    store: Option<PathBuf>,
}

impl PeerQueue {
    pub(super) fn open(store: Option<PathBuf>) -> Self {
        let turns = store.as_deref().map(crate::jsonfile::load).unwrap_or_default();
        Self { turns, handed: HashMap::new(), store }
    }

    /// Keep `turns` until [`Self::settled`].
    pub(super) fn handed(&mut self, local_id: &str, turns: Vec<PeerTurn>) {
        if !turns.is_empty() {
            self.handed.entry(local_id.to_owned()).or_default().extend(turns);
            self.save();
        }
    }

    pub(super) fn settled(&mut self, local_id: &str) {
        if self.handed.remove(local_id).is_some() {
            self.save();
        }
    }

    pub(super) fn contains_key(&self, local_id: &str) -> bool {
        self.turns.contains_key(local_id)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.turns.len()
    }

    /// Add a turn behind the others, and answer the oldest when it no longer
    /// fits. A new turn cuts a long wait after a failed try short, but not to
    /// nothing: a burst of them must not use up the tries.
    #[must_use]
    pub(super) fn push(&mut self, local_id: &str, turn: PeerTurn) -> Option<PeerTurn> {
        let queue = self.turns.entry(local_id.to_owned()).or_default();
        let dropped = if queue.len() >= MAX_QUEUED { queue.pop_front() } else { None };
        if let Some(first) = queue.front_mut() {
            first.not_before = first.not_before.map(|at| at.min(Instant::now() + RETRY_GAP));
        }
        queue.push_back(turn);
        self.save();
        dropped
    }

    /// Put turns taken out with [`Self::take`] back in front.
    pub(super) fn put_back(&mut self, local_id: &str, turns: Vec<PeerTurn>) {
        if turns.is_empty() {
            return;
        }
        let queue = self.turns.entry(local_id.to_owned()).or_default();
        for turn in turns.into_iter().rev() {
            queue.push_front(turn);
        }
        self.save();
    }

    pub(super) fn take(&mut self, local_id: &str) -> VecDeque<PeerTurn> {
        let taken = self.turns.remove(local_id);
        if taken.is_some() {
            self.save();
        }
        taken.unwrap_or_default()
    }

    /// The sessions whose oldest turn may be tried at `now`.
    pub(super) fn due(&self, now: Instant) -> Vec<String> {
        self.turns
            .iter()
            .filter(|(_, queue)| {
                queue.front().is_some_and(|t| t.not_before.is_none_or(|at| at <= now))
            })
            .map(|(local_id, _)| local_id.clone())
            .collect()
    }

    /// Best-effort: a failed write costs the turns only if the daemon restarts.
    fn save(&self) {
        let Some(path) = &self.store else { return };
        let mut kept: HashMap<&str, Vec<&PeerTurn>> = HashMap::new();
        for (local_id, turns) in self.handed.iter().chain(&self.turns) {
            kept.entry(local_id).or_default().extend(turns);
        }
        let written = serde_json::to_vec(&kept)
            .map_err(std::io::Error::other)
            .and_then(|json| cctui_proto::util::write_private(path, &json));
        if let Err(err) = written {
            tracing::warn!(%err, path = %path.display(), "waiting peer turns not kept on disk");
        }
    }
}

/// The line the target's timeline gets for a turn given up on.
pub(super) fn lost_payload(turn: &PeerTurn, why: &str) -> serde_json::Value {
    const SHOWN: usize = 300;
    let mut text: String = turn.text.chars().take(SHOWN).collect();
    if text.len() < turn.text.len() {
        text.push('\u{2026}');
    }
    serde_json::json!({
        "role": "system_marker",
        "marker": "cctui/peer-lost",
        "text": format!("A message from another session was not delivered here ({why}):\n{text}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_turns_survive_a_restart_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Some(dir.path().join("peer-queue.json"));
        let mut queue = PeerQueue::open(store.clone());
        assert!(queue.push("s1", "two".to_owned().into()).is_none());
        queue.put_back("s1", vec!["one".to_owned().into()]);
        drop(queue);

        let mut queue = PeerQueue::open(store.clone());
        assert_eq!(queue.due(Instant::now()), ["s1"]);
        let texts: Vec<String> = queue.take("s1").into_iter().map(|t| t.text).collect();
        assert_eq!(texts, ["one", "two"]);
        assert!(!PeerQueue::open(store).contains_key("s1"), "a delivered turn is not kept");
    }

    #[test]
    fn a_turn_handed_to_a_worker_stays_on_disk_in_front_until_it_is_settled() {
        let dir = tempfile::tempdir().unwrap();
        let store = Some(dir.path().join("peer-queue.json"));
        let mut queue = PeerQueue::open(store.clone());
        assert!(queue.push("s1", "two".to_owned().into()).is_none());
        queue.handed("s1", vec!["one".to_owned().into()]);
        let mut next = PeerQueue::open(store.clone());
        let texts: Vec<String> = next.turns["s1"].iter().map(|t| t.text.clone()).collect();
        assert_eq!(texts, ["one", "two"]);
        queue.settled("s1");
        next = PeerQueue::open(store);
        assert_eq!(next.take("s1").len(), 1);
    }

    #[test]
    fn a_failed_turn_waits_longer_each_time_and_is_given_up_at_last() {
        let start = Instant::now();
        let mut turn = PeerTurn::from("hi".to_owned());
        for tries in 1..MAX_TRIES {
            turn = turn.failed(start).expect("there are tries left");
            let mut queue = PeerQueue::default();
            queue.put_back("s1", vec![turn.clone()]);
            let gap = RETRY_GAP * 2_u32.pow(tries - 1);
            assert!(queue.due(start + gap / 2).is_empty());
            assert_eq!(queue.due(start + gap), ["s1"]);
        }
        assert_eq!(turn.failed(start), None);
    }

    #[test]
    fn a_new_turn_shortens_a_long_wait_but_does_not_end_it() {
        let failed = PeerTurn { not_before: None, tries: 4, text: "hi".to_owned() };
        let mut queue = PeerQueue::default();
        queue.put_back("s1", vec![failed.failed(Instant::now()).unwrap()]);
        assert!(queue.push("s1", "next".to_owned().into()).is_none());
        assert!(queue.due(Instant::now()).is_empty());
        assert_eq!(queue.due(Instant::now() + RETRY_GAP), ["s1"]);
    }

    #[test]
    fn the_turn_that_no_longer_fits_is_handed_back() {
        let mut queue = PeerQueue::default();
        for n in 0..MAX_QUEUED {
            assert!(queue.push("s1", n.to_string().into()).is_none());
        }
        let dropped = queue.push("s1", "new".to_owned().into()).expect("the oldest");
        assert_eq!(dropped.text, "0");
    }
}
