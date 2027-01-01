//! A question Claude Code asks before its first turn and cctui has no card for:
//! the session would hang without a word, so its text goes into the conversation.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cctui_proto::adapter::AdapterEvent;
use serde_json::json;

use super::{Driver, LiveSnapshot, StateJson, socket};

/// How long the screen stands still before it is read.
const QUIET: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(10);
/// Reads per worker: a slow start may stand still before its question is drawn. One that got no
/// picture does not count.
const READS: u8 = 6;
const TEXT_MAX: usize = 800;

/// The reads of a worker's screen so far, and the last one.
#[derive(Debug, Clone, Copy)]
struct Reads(u8, Instant);

#[derive(Debug, Default)]
pub(super) struct Watch {
    reads: HashMap<String, Reads>,
    told: Arc<Mutex<HashSet<String>>>,
    /// Workers whose last read got no picture.
    unseen: Arc<Mutex<HashSet<String>>>,
}

impl Watch {
    pub(super) fn due(&mut self, short: &str, now: Instant) -> bool {
        if self.unseen.lock().is_ok_and(|mut unseen| unseen.remove(short))
            && let Some(Reads(n, _)) = self.reads.get_mut(short)
        {
            *n = n.saturating_sub(1);
        }
        let before = self.reads.get(short).copied();
        let due = before.is_none_or(|Reads(n, at)| n < READS && now.duration_since(at) >= RETRY);
        if due {
            let n = before.map_or(0, |Reads(n, _)| n) + 1;
            self.reads.insert(short.to_owned(), Reads(n, now));
        }
        due && !self.told.lock().is_ok_and(|told| told.contains(short))
    }

    pub(super) fn forget(&mut self, short: &str) {
        self.reads.remove(short);
        if let Ok(mut told) = self.told.lock() {
            told.remove(short);
        }
        if let Ok(mut unseen) = self.unseen.lock() {
            unseen.remove(short);
        }
    }

    #[cfg(test)]
    pub(super) fn got_no_picture(&self, short: &str) -> bool {
        self.unseen.lock().unwrap().contains(short)
    }

    /// The time for another read has come.
    #[cfg(test)]
    pub(super) fn hurry(&mut self) {
        self.reads.values_mut().for_each(|Reads(_, at)| *at -= RETRY);
    }
}

fn marker(menu: &str) -> serde_json::Value {
    let mut shown: String = menu.chars().take(TEXT_MAX).collect();
    if shown.len() < menu.len() {
        shown.push('\u{2026}');
    }
    json!({
        "role": "system_marker",
        "marker": "cctui/start-question",
        "text": format!(
            "Claude Code waits for an answer here before it starts. Open the terminal to answer:\n\n{shown}"
        ),
    })
}

impl Driver {
    /// Reads the screen of a worker that has no conversation yet, no card open
    /// and has stood still for [`QUIET`].
    pub(super) fn watch_start_question(
        &mut self,
        job: &LiveSnapshot,
        local_id: &str,
        on_disk: Option<&StateJson>,
    ) {
        let short = job.short.as_str();
        let last = self.attach.snapshot(short).and_then(|a| a.last_output_at);
        let still = last.is_some_and(|at| at.elapsed().is_ok_and(|d| d >= QUIET));
        if !still
            || self.pending_perms.contains_key(short)
            || self.transcript_len(job, on_disk) > 0
            || !self.start_questions.due(short, Instant::now())
        {
            return;
        }
        let (discovery, events) = (self.cfg.discovery.clone(), self.events.clone());
        let told = Arc::clone(&self.start_questions.told);
        let unseen = Arc::clone(&self.start_questions.unseen);
        let (short, local_id) = (short.to_owned(), local_id.to_owned());
        tokio::spawn(async move {
            let picture = match discovery.locate_live().await {
                Some(sock) => socket::menu_in_picture(&sock, &short).await,
                None => None,
            };
            let Some(menu) = picture else {
                if let Ok(mut unseen) = unseen.lock() {
                    unseen.insert(short);
                }
                return;
            };
            let Some(menu) = menu else { return };
            if !told.lock().is_ok_and(|mut told| told.insert(short.clone())) {
                return;
            }
            tracing::warn!(%short, %local_id, "a question at the start of the session has no card");
            let payload = marker(&menu);
            let _ = events.send(AdapterEvent::Message { local_id, payload, turn_id: None }).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_that_got_no_picture_uses_no_try_up() {
        let mut watch = Watch::default();
        let start = Instant::now();
        let mut later = (0..).map(|n| start + RETRY * n);
        for _ in 0..20 {
            assert!(watch.due("s", later.next().unwrap()), "nothing was seen yet");
            watch.unseen.lock().unwrap().insert("s".into());
        }
        for _ in 0..READS {
            assert!(watch.due("s", later.next().unwrap()));
        }
        assert!(!watch.due("s", later.next().unwrap()), "the question would have been there");
    }
}
