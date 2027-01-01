//! Turn-complete marker for dispatch-originated sessions.
//!
//! A dispatched worker pod's entrypoint (deploy/worker-entrypoint.sh,
//! `await_dispatch_done`) blocks on done/crash signals — but a session that
//! finishes its turn and just sits idle-and-alive under `claude daemon` fires
//! none of them (no guard step=-1, no `RESULT_FILE`, the daemon stays up, the
//! session stays registered), so the pod lingered to `activeDeadlineSeconds`.
//!
//! This tracker watches the one session `maybe_dispatch_on_start` launched
//! and, once it has been seen busy at least once and then stayed non-busy for
//! a settle window, writes `<jobs_root>/<short>/dispatch_done`. The entrypoint
//! polls for that marker and winds the pod down within seconds. Only
//! dispatch-originated sessions ever construct a tracker, so interactive
//! sessions can never get a marker file.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cctui_proto::adapter::AdapterEvent;

/// How long the session must stay non-busy before the marker is written.
/// A session pausing between tool calls / API turns flickers idle for a poll
/// or two; 60s is comfortably past that while still ending the pod promptly.
/// Overridable via `CCTUI_DISPATCH_DONE_SETTLE_SECS`.
const DEFAULT_SETTLE_SECS: u64 = 60;

/// The settle window once the guard says the job is over: only the closing report is still to come,
/// and the pod waits for it.
pub(super) const EXITED_SETTLE: Duration = Duration::from_secs(5);

/// Resolve the settle window from `CCTUI_DISPATCH_DONE_SETTLE_SECS`
/// (unset/unparsable ⇒ [`DEFAULT_SETTLE_SECS`]).
pub(super) fn settle_from_env(var: Option<&str>) -> Duration {
    Duration::from_secs(
        var.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(DEFAULT_SETTLE_SECS),
    )
}

/// Whether `path` holds a JSON verdict, the entrypoint's `result_valid`.
pub(super) fn result_written(path: &Path) -> bool {
    std::fs::read(path)
        .is_ok_and(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).is_ok())
}

pub(super) fn is_reply(event: &AdapterEvent) -> bool {
    match event {
        AdapterEvent::Message { payload, .. } => payload["role"] == "assistant",
        AdapterEvent::ToolUse { .. } => true,
        _ => false,
    }
}

#[derive(Debug)]
pub(super) struct DispatchDoneTracker {
    session_id: String,
    short: String,
    marker_path: PathBuf,
    settle: Duration,
    seen_busy: bool,
    idle_since: Option<Instant>,
    done: bool,
    /// Done, and the marker is still to be written.
    unwritten: bool,
    last_transcript_offset: Option<u64>,
}

impl DispatchDoneTracker {
    pub fn new(session_id: &str, jobs_root: &Path, settle: Duration) -> Self {
        // Same derivation as the spawn path: `short = session_id[..8]`
        // (`chars` so a malformed short id can't panic on a byte boundary).
        let short: String = session_id.chars().take(8).collect();
        let marker_path = jobs_root.join(&short).join("dispatch_done");
        Self {
            session_id: session_id.to_owned(),
            short,
            marker_path,
            settle,
            seen_busy: false,
            idle_since: None,
            done: false,
            unwritten: false,
            last_transcript_offset: None,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn short(&self) -> &str {
        &self.short
    }

    pub fn marker_path(&self) -> &Path {
        &self.marker_path
    }

    pub const fn seen_busy(&self) -> bool {
        self.seen_busy
    }

    /// Whether the marker has already fired (diagnose observability).
    pub const fn is_done(&self) -> bool {
        self.done
    }

    /// Whether the session finished its work: it settled idle after working,
    /// or wrote its verdict to `RESULT_FILE` after it started working.
    pub const fn finished(&self, result_written: bool) -> bool {
        self.done || (self.seen_busy && result_written)
    }

    /// Whether a live snapshot's `tempo`/`state` counts as busy. `blocked`
    /// (pending prompt) is treated as busy: the turn isn't complete, and the
    /// crash backstops still bound a wedged prompt. `tempo` is the live turn
    /// signal; `state` is claude's self-reported job label, which can read
    /// `working` long after the turn ended, so it only stands in when `tempo`
    /// is absent.
    pub fn is_busy(tempo: Option<&str>, state: Option<&str>) -> bool {
        tempo.map_or_else(
            || matches!(state, Some("working" | "running")),
            |tempo| matches!(tempo, "active" | "blocked"),
        )
    }

    /// Whether the tracked session's transcript grew since the last poll. A
    /// growing transcript means the session is actively working even if the
    /// control-socket snapshot flickered idle — the exact blind spot that let a
    /// worktree-entered session be reaped mid-work. Callers OR this into `busy`.
    pub fn transcript_grew(&mut self, offset: u64) -> bool {
        let grew = self.last_transcript_offset.is_some_and(|prev| offset > prev);
        self.last_transcript_offset = Some(offset);
        grew
    }

    /// A reply counts as work: a fast answer can go idle between two polls.
    pub const fn note_reply(&mut self) {
        self.seen_busy = true;
    }

    pub fn settle_within(&mut self, settle: Duration) {
        self.settle = self.settle.min(settle);
    }

    /// The marker could not be written: the next idle poll asks for it again.
    /// The session stays finished.
    pub const fn marker_failed(&mut self) {
        self.unwritten = true;
    }

    /// Feed one poll observation. Returns `true` when the marker is to be
    /// written, once unless [`Self::marker_failed`] says it was not: when the
    /// session has been busy at least once (so a slow cold start is never
    /// mistaken for completion) and has then stayed non-busy for the full
    /// settle window.
    pub fn observe(&mut self, busy: bool, now: Instant) -> bool {
        if self.done {
            return !busy && std::mem::take(&mut self.unwritten);
        }
        if busy {
            self.seen_busy = true;
            self.idle_since = None;
            return false;
        }
        if !self.seen_busy {
            return false;
        }
        let since = *self.idle_since.get_or_insert(now);
        if now.duration_since(since) >= self.settle {
            self.done = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    fn tracker(settle_secs: u64) -> DispatchDoneTracker {
        DispatchDoneTracker::new(
            "abcd1234-5678-90ab-cdef-000000000000",
            Path::new("/tmp/jobs"),
            Duration::from_secs(settle_secs),
        )
    }

    #[test]
    fn transcript_growth_keeps_a_snapshot_idle_session_alive() {
        // The blind-watcher reap: the control snapshot reads idle for the whole
        // window, but the transcript keeps growing (the session works in a
        // worktree). ORing growth into busy must hold the marker off.
        let mut t = tracker(60);
        let start = Instant::now();
        let mut off = 0u64;
        for i in 0..20 {
            off += 64;
            let grew = t.transcript_grew(off);
            let busy = grew || DispatchDoneTracker::is_busy(Some("idle"), Some("done"));
            assert!(
                !t.observe(busy, start + Duration::from_secs(i * 10)),
                "a growing transcript must never fire the marker"
            );
        }
        // Once the transcript stops growing and the snapshot stays idle, the
        // settle clock runs and the marker eventually fires.
        assert!(!t.transcript_grew(off));
        assert!(!t.observe(false, start + Duration::from_secs(210)));
        assert!(t.observe(false, start + Duration::from_secs(271)));
    }

    #[test]
    fn after_the_guards_exit_the_end_of_the_turn_is_told_soon_but_not_before() {
        let mut t = tracker(60);
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        assert!(!t.observe(true, at(0)));
        t.settle_within(EXITED_SETTLE);
        assert!(!t.observe(true, at(40)), "it still writes its report");
        assert!(!t.observe(false, at(41)));
        assert!(t.observe(false, at(46)));
        let mut short = tracker(2);
        short.settle_within(EXITED_SETTLE);
        assert_eq!(short.settle, Duration::from_secs(2));
    }

    #[test]
    fn result_written_requires_a_json_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("result.json");
        assert!(!result_written(&path), "missing");
        std::fs::write(&path, b"").unwrap();
        assert!(!result_written(&path), "empty");
        std::fs::write(&path, b"{\"status\":").unwrap();
        assert!(!result_written(&path), "truncated");
        std::fs::write(&path, br#"{"task_id":"t","status":"success"}"#).unwrap();
        assert!(result_written(&path));
    }
}
