//! Live tracking of `CctuiAgent`-spawned child sessions.
//!
//! Completion means the child's TURN ended, not its process: the shared
//! [`cctui_proto::classifier`] decides (claude writes `activity: "success"`
//! to `state.json`; the codex driver emits a done `Status` on
//! `turn/completed` for spawned children; opencode one-shots end outright).
//! The finished/still-running policy lives in [`ChildSnapshot::assess`].
//!
//! A child is matched only by its pre-minted session id or by the
//! `spawn_key` an adapter that mints its own local id echoes into
//! `SessionMeta::extra`. Never bind by `parent_local_id`: observed sessions
//! (codex log-tail rollouts, claude Task subagents) also name the caller as
//! parent and would steal the watch.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cctui_proto::adapter::{AdapterEvent, EndReason};
use cctui_proto::classifier::{Bucket, ClassifyInput, classify, reports_finished};
use tokio::sync::Notify;

use crate::adapters::claude_code::stuck_turn::{
    is_monitor_start, started_id, stopped_id, task_notices,
};

/// After a done-classified status, how long to keep waiting for the final
/// assistant text to land (claude's transcript tail can lag the status poll).
pub const DONE_TEXT_GRACE: Duration = Duration::from_secs(20);
/// How long assistant text with no `stop_reason` must stand as a child's last
/// output before the turn counts as over.
///
/// The claude driver emits a `Status` only when the polled snapshot *changes*,
/// so a follow-up turn running between two identical idle readings produces no
/// done status and the text is the only turn-end evidence there is.
///
/// Narration and the tool call that follows it are SEPARATE assistant
/// responses, with a model round-trip in between: measured over 25 real
/// transcripts, that gap runs to 15s at p99 and 102s at worst. No window is
/// safe on its own, so a `stop_reason` of `end_turn` ends the turn outright and
/// this window only covers adapters that report no stop reason at all.
pub const TEXT_QUIET_GRACE: Duration = Duration::from_secs(45);
/// Trust window for early done readings.
///
/// A done classification observed before the child was ever seen working is
/// distrusted until the watch is at least this old (a freshly dispatched
/// worker can briefly read as idle before its first status poll).
pub const QUIET_DONE_MIN_AGE: Duration = Duration::from_mins(1);
/// Quiet time after which outstanding background tasks stop holding a turn.
///
/// Claude Code starts a new turn on its own once such a task completes, and
/// that turn carries the real answer.
pub const BG_TASK_QUIET_CAP: Duration = Duration::from_mins(20);
/// How long background tasks keep holding a turn a `Stop` hook already ended.
///
/// A task that outlives its turn (a dev server, a watcher) never notifies. A
/// Monitor does, at the latest when it expires, so it is not cut short here.
pub const BG_TASK_TURN_END_HOLD: Duration = Duration::from_mins(3);
/// How long a roster sighting keeps a child's process counted as alive.
pub const ALIVE_FRESH: Duration = Duration::from_secs(30);
/// The `activity` of a child whose failed turn its driver runs again by itself.
pub const TURN_RETRYING: &str = "retrying";
/// The one `stop_reason` that means the model handed back rather than lining up
/// another tool call.
const TURN_END_STOP_REASON: &str = "end_turn";
/// Why a turn the user stopped has no answer.
const FAILED_WITHOUT_REASON: &str = "the child's turn failed";

const STOPPED: &str = "the user stopped its turn before it was done. Ask them before you let it \
                       go on";

/// How a finished child is reported to the parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildOutcome {
    /// The child's last assistant message, when it produced one.
    pub final_text: Option<String>,
    /// Failure text when the child never started or ended badly.
    pub error: Option<String>,
    /// The session id the child actually registered as (codex mints its own
    /// thread id). This is the id a follow-up message targets.
    pub local_id: Option<String>,
    /// The turn's last content was a thinking block: the model planned more
    /// work and stopped, so `final_text` is stale mid-turn narration.
    pub tail_is_thinking: bool,
}

/// Which event set `blocked`: a resolution clears only its own kind, so a
/// resolved permission cannot clear an ask/plan/status block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Status,
    Ask,
    Plan,
    Permission,
}

/// The child's last output, which is what decides whether a turn is over.
/// Thinking and a text tail are mutually exclusive by construction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Tail {
    /// Nothing that could end a turn: a tool call, or nothing yet.
    #[default]
    Other,
    /// A thinking block — the model planned more work and stopped.
    Thinking,
    /// Text the model itself flagged as the turn's last output.
    EndTurn,
    /// Text with no stop reason: a turn tail only once it has stood this long.
    QuietSince(Instant),
}

impl Tail {
    /// Whether this tail is assistant text at all, flagged or not.
    const fn is_text(self) -> bool {
        matches!(self, Self::EndTurn | Self::QuietSince(_))
    }

    /// Whether the text has become the turn's last word by `now`.
    fn ended_turn_by(self, now: Instant) -> bool {
        match self {
            Self::EndTurn => true,
            Self::QuietSince(at) => now.duration_since(at) >= TEXT_QUIET_GRACE,
            Self::Other | Self::Thinking => false,
        }
    }
}

/// Everything observed about a watched child so far.
#[derive(Debug, Clone, Default)]
struct WatchState {
    local_id: Option<String>,
    final_text: Option<String>,
    last_tool: Option<String>,
    status_line: Option<String>,
    blocked: Option<String>,
    blocked_kind: Option<BlockKind>,
    saw_working: bool,
    done_since: Option<Instant>,
    ended: bool,
    error: Option<String>,
    /// When the turn was reported failed, and why.
    failed: Option<(Instant, String)>,
    /// Reset by anything proving the turn carried on.
    tail: Tail,
    /// When a `Stop` hook reported the turn over. Authoritative, unlike the
    /// tail inference; cleared by a new user turn or fresh tool traffic.
    turn_end_at: Option<Instant>,
    tool_errors: u32,
    tokens: u64,
    /// A follow-up's prompt head, held until a user message carrying it lands:
    /// until then every turn the child runs is an earlier one.
    awaiting_prompt: Option<String>,
    /// The child had a prompt open when the follow-up was sent.
    prompt_open: bool,
    /// Background tasks started and not yet notified as completed.
    bg_tasks: BTreeSet<String>,
    monitors: BTreeSet<String>,
    last_event_at: Option<Instant>,
    alive_at: Option<Instant>,
    /// When the user pressed Stop. The turn still ends by the usual signs; the
    /// next one clears it.
    stopped_at: Option<Instant>,
}

impl WatchState {
    const fn at_prompt(&self) -> bool {
        matches!(self.blocked_kind, Some(BlockKind::Ask | BlockKind::Plan | BlockKind::Permission))
    }
}

struct Watch {
    state: WatchState,
    registered_at: Instant,
    notify: Arc<Notify>,
    generation: u64,
}

/// A point-in-time copy of a watch, plus its age. All policy questions are
/// answered off this via [`ChildSnapshot::assess`].
#[derive(Debug, Clone)]
pub struct ChildSnapshot {
    pub local_id: Option<String>,
    pub final_text: Option<String>,
    pub last_tool: Option<String>,
    pub status_line: Option<String>,
    pub blocked: Option<String>,
    blocked_kind: Option<BlockKind>,
    saw_working: bool,
    done_since: Option<Instant>,
    ended: bool,
    error: Option<String>,
    failed: Option<(Instant, String)>,
    registered_at: Instant,
    tail: Tail,
    turn_end_at: Option<Instant>,
    tool_errors: u32,
    tokens: u64,
    /// What a follow-up not yet begun waits behind.
    queued_behind: Option<&'static str>,
    bg_tasks: usize,
    monitors: usize,
    last_event_at: Option<Instant>,
    alive_at: Option<Instant>,
    stopped_at: Option<Instant>,
}

/// What the tool handler should do with the current snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assessment {
    /// The child finished (turn done or session over) — reply with this.
    Finished(ChildOutcome),
    /// Still running; the string is a human-readable progress line.
    Running(String),
}

impl ChildSnapshot {
    fn outcome(&self) -> ChildOutcome {
        ChildOutcome {
            final_text: self.final_text.clone(),
            error: self
                .error
                .clone()
                .or_else(|| self.stopped_at.map(|_| STOPPED.to_owned()))
                .or_else(|| self.failed.as_ref().map(|(_, detail)| detail.clone())),
            local_id: self.local_id.clone(),
            tail_is_thinking: self.tail == Tail::Thinking,
        }
    }

    /// Whether a pending prompt is holding the turn open. Only a real prompt
    /// counts: a child that self-reports `blocked` has answered and is waiting
    /// on its parent, which is a turn that ended.
    const fn prompt_pending(&self) -> bool {
        matches!(self.blocked_kind, Some(BlockKind::Ask | BlockKind::Plan | BlockKind::Permission))
    }

    /// What the child cannot go on without: a tool to allow, a folder to trust, a
    /// question or a plan to answer.
    #[must_use]
    pub fn pending_prompt(&self) -> Option<&str> {
        self.blocked.as_deref().filter(|_| self.prompt_pending())
    }

    /// Decide whether the child counts as finished right now.
    ///
    /// Finished when the session ended (or its spawn failed), or when a
    /// done-classified status has settled: immediately once the final text is
    /// in, after [`DONE_TEXT_GRACE`] without one, and never off a quiet early
    /// done reading (see [`QUIET_DONE_MIN_AGE`]) unless text already proves
    /// the turn ran.
    ///
    /// Also finished when the text was the turn's last output: at once when the
    /// model said so (`stop_reason: "end_turn"`), else after
    /// [`TEXT_QUIET_GRACE`], which is all a turn between two identical deduped
    /// status polls ever produces. Text the model flagged as leading into a
    /// tool call is never a turn tail and never finishes a turn.
    #[must_use]
    pub fn assess(&self, now: Instant) -> Assessment {
        if self.ended || self.error.is_some() {
            return Assessment::Finished(self.outcome());
        }
        if self.queued_behind.is_some() || self.waits_on_background(now) {
            return Assessment::Running(self.progress_line());
        }
        // The grace covers a driver that says next that it tries again.
        if let Some((at, _)) = &self.failed {
            return if now.duration_since(*at) >= DONE_TEXT_GRACE {
                Assessment::Finished(self.outcome())
            } else {
                Assessment::Running(self.progress_line())
            };
        }
        // A `Stop` hook is the harness itself saying the turn is over, so it
        // outranks every inference below. It can beat the transcript poll that
        // carries the turn's last message, and the text in hand is then
        // pre-tool-call narration: the grace covers that lag.
        if let Some(at) = self.turn_end_at
            && (self.text_is_turn_tail() || now.duration_since(at) >= DONE_TEXT_GRACE)
        {
            return Assessment::Finished(self.outcome());
        }
        // A self-reported block with an answer in hand ended its turn on a
        // question to the parent.
        if self.blocked_kind == Some(BlockKind::Status) && self.text_is_turn_tail() {
            return Assessment::Finished(self.outcome());
        }
        // claude's control socket reports done while an AskUserQuestion /
        // ExitPlanMode prompt is pending: such a child is never done.
        if !self.prompt_pending()
            && let Some(done_at) = self.done_since
        {
            let trusted = self.saw_working
                || self.final_text.is_some()
                || now.duration_since(self.registered_at) >= QUIET_DONE_MIN_AGE;
            if trusted
                && (self.text_is_turn_tail() || now.duration_since(done_at) >= DONE_TEXT_GRACE)
            {
                return Assessment::Finished(self.outcome());
            }
        }
        if !self.prompt_pending() && self.tail.ended_turn_by(now) {
            return Assessment::Finished(self.outcome());
        }
        Assessment::Running(self.progress_line())
    }

    /// Whether outstanding background tasks keep the turn open.
    ///
    /// Their completion starts the turn that answers. A child that handed a
    /// question back to its parent is not held, nor one whose turn ended
    /// [`BG_TASK_TURN_END_HOLD`] ago with no notification since and no
    /// Monitor running.
    fn waits_on_background(&self, now: Instant) -> bool {
        self.bg_tasks > 0
            && self.blocked_kind != Some(BlockKind::Status)
            && (self.monitors > 0
                || self.turn_end_at.is_none_or(|at| now.duration_since(at) < BG_TASK_TURN_END_HOLD))
            && now.duration_since(self.last_event_at.unwrap_or(self.registered_at))
                < BG_TASK_QUIET_CAP
    }

    /// Whether any event reached this watch: a transcript entry held back while
    /// a follow-up prompt is pending still proves the child is working.
    #[must_use]
    pub const fn saw_events(&self) -> bool {
        self.last_event_at.is_some() || self.tokens > 0
    }

    /// How long ago the child last gave any event, or was registered.
    #[must_use]
    pub fn quiet_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last_event_at.unwrap_or(self.registered_at))
    }

    /// Whether the adapter listed the child's process alive within [`ALIVE_FRESH`].
    #[must_use]
    pub fn process_alive(&self, now: Instant) -> bool {
        self.alive_at.is_some_and(|at| now.saturating_duration_since(at) < ALIVE_FRESH)
    }

    /// Whether the text in hand is the turn's last output, rather than
    /// narration with more work behind it.
    const fn text_is_turn_tail(&self) -> bool {
        self.final_text.is_some() && self.tail.is_text()
    }

    /// One line describing what the child is doing, streamed to the parent.
    fn progress_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(what) = self.queued_behind {
            parts.push(format!("follow-up queued behind {what}"));
        } else if let Some(blocked) = &self.blocked {
            parts.push(format!("child needs input: {blocked}"));
        } else if let Some(status) = &self.status_line {
            parts.push(status.clone());
        } else if self.local_id.is_none() {
            parts.push("child starting".to_owned());
        } else {
            parts.push("child working".to_owned());
        }
        match self.bg_tasks {
            0 => {}
            1 => parts.push("waiting on 1 background task".to_owned()),
            n => parts.push(format!("waiting on {n} background tasks")),
        }
        if let Some(tool) = &self.last_tool {
            parts.push(format!("tool: {tool}"));
        }
        match self.tool_errors {
            0 => {}
            1 => parts.push("last tool errored".to_owned()),
            n => parts.push(format!("{n} consecutive tool errors")),
        }
        if let Some(text) = &self.final_text {
            parts.push(format!("last message: {}", snippet(text, 160)));
        }
        if self.tokens > 0 {
            parts.push(format!("tokens: {}", humanize_tokens(self.tokens)));
        }
        parts.join(" · ")
    }
}

#[allow(clippy::cast_precision_loss)]
fn humanize_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    }
}

fn queued_behind(state: &WatchState) -> Option<&'static str> {
    state.awaiting_prompt.as_ref()?;
    let asks = state.prompt_open || state.at_prompt();
    Some(if asks {
        "a prompt the child has open: it goes on once that is answered, a question only by the user"
    } else {
        "the child's current turn"
    })
}

/// A registered watch: snapshot on demand, woken on every observed change.
///
/// A newer registration for the same child supersedes it: the stale handle
/// then reads `None` and its drop leaves the newer watch in place.
pub struct WatchHandle {
    key: String,
    watch: Arc<ChildWatch>,
    notify: Arc<Notify>,
    generation: u64,
}

impl WatchHandle {
    #[must_use]
    pub fn snapshot(&self) -> Option<ChildSnapshot> {
        self.watch.snapshot_of(&self.key, Some(self.generation))
    }

    /// The child took the follow-up of [`ChildWatch::register_follow_up`]: from
    /// here on this is its watch, and the one it had is superseded.
    pub fn take_over(&self) {
        let Ok(mut watches) = self.watch.watches.lock() else { return };
        let Ok(mut proposed) = self.watch.proposed.lock() else { return };
        watches.extend(proposed.remove(&self.generation).unwrap_or_default());
    }

    /// Wait for the next observed change, or until `timeout` elapses.
    pub async fn changed(&self, timeout: Duration) {
        let _ = tokio::time::timeout(timeout, self.notify.notified()).await;
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.watch.remove(&self.key, self.generation);
    }
}

/// How long a `spawn_key` bind seen before its watch is kept for the watch
/// to claim. The spawn's HTTP reply can land after the child already started.
const UNCLAIMED_BIND_TTL: Duration = Duration::from_mins(5);

#[derive(Default)]
pub struct ChildWatch {
    watches: Mutex<HashMap<String, Watch>>,
    /// Watches of follow-ups the server has not taken yet, by generation. They
    /// see every event, and leave the child's own watch as it is.
    /// Whoever holds it never waits for `watches`.
    proposed: Mutex<HashMap<u64, HashMap<String, Watch>>>,
    generations: std::sync::atomic::AtomicU64,
    /// `spawn_key → (local_id, seen)` binds that arrived before `register`.
    /// Locked only while `watches` is held.
    unclaimed: Mutex<HashMap<String, (String, Instant)>>,
}

static GLOBAL: OnceLock<Arc<ChildWatch>> = OnceLock::new();

/// The process-wide watcher: written by the supervisor's event pump, read by the
/// agent-tool handler.
pub fn global() -> Arc<ChildWatch> {
    GLOBAL.get_or_init(|| Arc::new(ChildWatch::default())).clone()
}

impl ChildWatch {
    /// Start watching the child `key` (its pre-minted session id).
    pub fn register(self: &Arc<Self>, key: &str) -> WatchHandle {
        self.insert(key, WatchState::default())
    }

    /// Watch an already-registered child (follow-up message): the local id is
    /// known up front, so events bind immediately and a stale done reading
    /// from before the follow-up cannot count as this turn's completion.
    pub fn register_bound(self: &Arc<Self>, key: &str) -> WatchHandle {
        self.insert(key, WatchState { local_id: Some(key.to_owned()), ..WatchState::default() })
    }

    /// [`Self::register_bound`] for a follow-up `prompt`: a turn already in
    /// flight (a peer message, a queued prompt) cannot answer it; only the turn
    /// its own user message opens can.
    ///
    /// The child's present watch stands until [`WatchHandle::take_over`]: a
    /// follow-up the server refuses must not end the follow of a running turn.
    pub fn register_follow_up(self: &Arc<Self>, key: &str, prompt: &str) -> WatchHandle {
        let state = WatchState {
            local_id: Some(key.to_owned()),
            awaiting_prompt: Some(prompt_head(prompt)),
            ..WatchState::default()
        };
        let (watch, handle) = self.watch_of(key, state);
        let own = HashMap::from([(key.to_owned(), watch)]);
        self.proposed.lock().unwrap().insert(handle.generation, own);
        handle
    }

    fn watch_of(self: &Arc<Self>, key: &str, state: WatchState) -> (Watch, WatchHandle) {
        let notify = Arc::new(Notify::new());
        let generation = self.generations.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let watch =
            Watch { state, registered_at: Instant::now(), notify: notify.clone(), generation };
        (watch, WatchHandle { key: key.to_owned(), watch: self.clone(), notify, generation })
    }

    fn insert(self: &Arc<Self>, key: &str, mut state: WatchState) -> WatchHandle {
        let mut watches = self.watches.lock().unwrap();
        let mut unclaimed = self.unclaimed.lock().unwrap();
        if let Some((local_id, _)) = unclaimed.remove(key)
            && state.local_id.is_none()
        {
            state.local_id = Some(local_id);
        }
        drop(unclaimed);
        let (watch, handle) = self.watch_of(key, state);
        watches.insert(key.to_owned(), watch);
        drop(watches);
        handle
    }

    fn remove(&self, key: &str, generation: u64) {
        let mut watches = self.watches.lock().unwrap();
        if watches.get(key).is_some_and(|w| w.generation == generation) {
            watches.remove(key);
        }
        self.proposed.lock().unwrap().remove(&generation);
        drop(watches);
    }

    /// Dates the last event of `key`: tests with a paused clock cannot make the
    /// child act at a later hour.
    #[cfg(test)]
    pub fn seen_at(&self, key: &str, at: Instant) {
        let Ok(mut guard) = self.watches.lock() else { return };
        if let Some(w) = guard.get_mut(key) {
            w.state.last_event_at = Some(at);
        }
    }

    #[cfg(test)]
    fn snapshot(&self, key: &str) -> Option<ChildSnapshot> {
        self.snapshot_of(key, None)
    }

    #[allow(clippy::significant_drop_tightening)]
    fn snapshot_of(&self, key: &str, generation: Option<u64>) -> Option<ChildSnapshot> {
        let guard = self.watches.lock().ok()?;
        let proposed = self.proposed.lock().ok()?;
        let w = guard
            .get(key)
            .filter(|w| generation.is_none_or(|g| w.generation == g))
            .or_else(|| proposed.get(&generation?)?.get(key))?;
        Some(ChildSnapshot {
            local_id: w.state.local_id.clone(),
            final_text: w.state.final_text.clone(),
            last_tool: w.state.last_tool.clone(),
            status_line: w.state.status_line.clone(),
            blocked: w.state.blocked.clone(),
            blocked_kind: w.state.blocked_kind,
            saw_working: w.state.saw_working,
            done_since: w.state.done_since,
            ended: w.state.ended,
            error: w.state.error.clone(),
            failed: w.state.failed.clone(),
            registered_at: w.registered_at,
            tail: w.state.tail,
            turn_end_at: w.state.turn_end_at,
            tool_errors: w.state.tool_errors,
            tokens: w.state.tokens,
            queued_behind: queued_behind(&w.state),
            bg_tasks: w.state.bg_tasks.len(),
            monitors: w.state.monitors.len(),
            last_event_at: w.state.last_event_at,
            alive_at: w.state.alive_at,
            stopped_at: w.state.stopped_at,
        })
    }

    /// The user stopped the turn `local_id` is on: however it ends, it is no
    /// answer, and nobody may tell the child to go on.
    pub fn note_stopped(&self, local_id: &str) {
        let Ok(mut guard) = self.watches.lock() else { return };
        if let Some(w) = find_mut(&mut guard, local_id) {
            w.state.stopped_at = Some(Instant::now());
        }
    }

    fn on_started(
        &self,
        watches: &mut HashMap<String, Watch>,
        local_id: &str,
        extra: &serde_json::Value,
    ) {
        let Some(spawn_key) = bind(watches, local_id, extra) else { return };
        let Ok(mut unclaimed) = self.unclaimed.lock() else { return };
        let now = Instant::now();
        unclaimed.retain(|_, (_, seen)| now.duration_since(*seen) < UNCLAIMED_BIND_TTL);
        unclaimed.insert(spawn_key, (local_id.to_owned(), now));
    }

    /// Record a `Stop`-hook turn end for the session `local_id`, delivered over
    /// the hook socket rather than as an adapter event. No-op for a session
    /// nothing is watching.
    pub fn note_turn_end(&self, local_id: &str) {
        self.each(|watches| {
            if let Some(w) = find_mut(watches, local_id) {
                w.state.turn_end_at = Some(Instant::now());
                w.notify.notify_waiters();
            }
        });
    }

    /// Run `f` on the children's watches and on each proposed one. Both locks
    /// are held throughout, so a watch that takes over misses nothing.
    #[allow(clippy::significant_drop_tightening)]
    fn each(&self, mut f: impl FnMut(&mut HashMap<String, Watch>)) {
        let Ok(mut watches) = self.watches.lock() else { return };
        let Ok(mut proposed) = self.proposed.lock() else { return };
        f(&mut watches);
        proposed.values_mut().for_each(f);
    }

    /// The server says that `local_id` had a prompt open when its follow-up was
    /// sent. This watch began too late to see it.
    pub fn note_prompt_open(&self, local_id: &str) {
        self.each(|watches| {
            if let Some(w) = find_mut(watches, local_id) {
                w.state.prompt_open = true;
                w.notify.notify_waiters();
            }
        });
    }

    /// The adapter lists one of `ids` as a live process. Not activity: a hookless
    /// or idle worker is alive without producing anything.
    pub fn note_alive(&self, ids: &[&str]) {
        let now = Instant::now();
        self.each(|watches| {
            for (key, w) in watches {
                let id = w.state.local_id.as_deref();
                if ids.iter().any(|i| *i == key.as_str() || Some(*i) == id) {
                    w.state.alive_at = Some(now);
                }
            }
        });
    }

    /// Feed one adapter event. Cheap while nothing is being watched: only a
    /// `SessionStarted` is kept, for a watch registered just after it.
    pub fn observe(&self, event: &AdapterEvent) {
        // A follow-up names a session that has started already.
        if matches!(event, AdapterEvent::SessionStarted { .. }) {
            if let Ok(mut watches) = self.watches.lock() {
                self.feed(&mut watches, event);
            }
            return;
        }
        self.each(|watches| {
            if !watches.is_empty() {
                self.feed(watches, event);
            }
        });
    }

    #[allow(clippy::cognitive_complexity, clippy::match_same_arms)]
    fn feed(&self, watches: &mut HashMap<String, Watch>, event: &AdapterEvent) {
        match event {
            AdapterEvent::SessionStarted { local_id, meta } => {
                self.on_started(watches, local_id, &meta.extra);
            }
            AdapterEvent::Message { local_id, payload, .. } => {
                update(watches, local_id, |w| apply_message(w, local_id, payload));
            }
            AdapterEvent::ToolUse { local_id, payload } => {
                update(watches, local_id, |w| apply_tool_use(w, payload));
            }
            AdapterEvent::TokenUsage { local_id, input_tokens, output_tokens, .. } => {
                if let Some(w) = find_mut(watches, local_id) {
                    w.state.tokens += input_tokens + output_tokens;
                }
            }
            AdapterEvent::Status { local_id, tempo, state, detail, activity, .. } => {
                if let Some(w) = find_mut(watches, local_id) {
                    apply_status(
                        w,
                        tempo.as_deref(),
                        state.as_deref(),
                        detail.as_deref(),
                        activity.as_deref(),
                    );
                    w.notify.notify_waiters();
                }
            }
            AdapterEvent::AskQuestion { local_id, question, .. } => {
                update(watches, local_id, |w| {
                    set_blocked(w, BlockKind::Ask, snippet(question, 200));
                });
            }
            AdapterEvent::PlanRequest { local_id, .. } => {
                if let Some(w) = find_mut(watches, local_id) {
                    set_blocked(w, BlockKind::Plan, "plan pending approval".to_owned());
                }
            }
            AdapterEvent::PermissionRequest { local_id, tool, .. } => {
                if let Some(w) = find_mut(watches, local_id) {
                    set_blocked(w, BlockKind::Permission, format!("permission: {tool}"));
                }
            }
            AdapterEvent::AskResolved { local_id } => {
                update(watches, local_id, |w| clear_blocked(w, BlockKind::Ask));
            }
            AdapterEvent::PlanResolved { local_id } => {
                update(watches, local_id, |w| clear_blocked(w, BlockKind::Plan));
            }
            AdapterEvent::PermissionResolved { local_id, .. } => {
                update(watches, local_id, |w| clear_blocked(w, BlockKind::Permission));
            }
            AdapterEvent::SessionEnded { local_id, reason } => {
                if let Some(w) = find_mut(watches, local_id) {
                    w.state.ended = true;
                    match reason {
                        EndReason::Killed => {
                            w.state.error = Some("child session was killed".to_owned());
                        }
                        EndReason::Crashed { detail } | EndReason::Other { detail } => {
                            w.state.error = Some(detail.clone());
                        }
                        _ => {}
                    }
                    w.notify.notify_waiters();
                }
            }
            AdapterEvent::CommandResult { command_id, ok, error } if !ok => {
                let key = command_id.to_string();
                if let Some(w) = watches.get_mut(&key) {
                    w.state.ended = true;
                    w.state.error =
                        Some(error.clone().unwrap_or_else(|| "spawn failed".to_owned()));
                    w.notify.notify_waiters();
                }
            }
            // Listed to record that each was reviewed and is deliberately inert
            // for the watch; the wildcard below is forced by #[non_exhaustive].
            AdapterEvent::CommandResult { .. }
            | AdapterEvent::SessionModel { .. }
            | AdapterEvent::PrLink { .. }
            | AdapterEvent::Diagnose { .. }
            | AdapterEvent::HarnessModels { .. }
            | AdapterEvent::PtyChunk { .. }
            | AdapterEvent::TextDelta { .. }
            | AdapterEvent::TranscriptMark { .. } => {}
            _ => {}
        }
    }
}

fn update(watches: &mut HashMap<String, Watch>, local_id: &str, apply: impl FnOnce(&mut Watch)) {
    if let Some(w) = find_mut(watches, local_id) {
        apply(w);
    }
}

/// Fold a status update into the watch: classify it with the shared bucket
/// classifier so every adapter's "my turn is over" spelling lands the same way.
fn apply_status(
    w: &mut Watch,
    tempo: Option<&str>,
    state: Option<&str>,
    detail: Option<&str>,
    activity: Option<&str>,
) {
    let input = ClassifyInput { tempo, state, activity, ..ClassifyInput::default() };
    let bucket = match classify(&input, &HashMap::new()) {
        // An idle reading without a verdict is also what a child shows before
        // its first prompt lands.
        Bucket::Done if !reports_finished(state, activity) => Bucket::Working,
        bucket => bucket,
    };
    if activity == Some(TURN_RETRYING) {
        w.state.failed = None;
        clear_text_tail(w);
    } else if state == Some("failed") && activity == Some("failure") {
        let (_, why) = w
            .state
            .failed
            .get_or_insert_with(|| (Instant::now(), FAILED_WITHOUT_REASON.to_owned()));
        if why == FAILED_WITHOUT_REASON
            && let Some(detail) = detail
        {
            detail.clone_into(why);
        }
    } else if activity == Some("success") {
        // A rejected steer also reads as failed while the turn goes on.
        w.state.failed = None;
    }
    match bucket {
        // A `working` reading is self-reported and can stand long after the
        // turn's last word, so it must not reopen a turn the text already
        // closed; only tool traffic and new messages do that.
        Bucket::Working => {
            w.state.saw_working = true;
            w.state.done_since = None;
            clear_blocked(w, BlockKind::Status);
        }
        Bucket::Blocked => {
            set_blocked(w, BlockKind::Status, detail.unwrap_or("waiting for input").to_owned());
        }
        Bucket::Done => {
            clear_blocked(w, BlockKind::Status);
            if w.state.done_since.is_none() {
                w.state.done_since = Some(Instant::now());
            }
        }
    }
    // Hibernation is terminal for a child: the worker is gone, nothing more
    // will stream. Whatever text we hold is the result.
    if tempo == Some("hibernated") || tempo == Some("dead") {
        w.state.ended = true;
    }
    w.state.status_line = detail
        .or(activity)
        .or(tempo)
        .or(state)
        .map(str::to_owned)
        .or_else(|| w.state.status_line.clone());
}

/// A child's image refs are qualified with its session, so they still resolve
/// once the text is the parent's tool result.
fn apply_message(w: &mut Watch, local_id: &str, payload: &serde_json::Value) {
    if is_user_role(payload)
        && let Some(text) = user_text(payload).filter(|t| t.contains("<task-notification"))
    {
        apply_task_notification(w, &text);
        return;
    }
    if let Some(head) = w.state.awaiting_prompt.as_deref() {
        if is_user_role(payload)
            && user_text(payload).is_some_and(|t| fold_whitespace(&t).contains(head))
        {
            w.state.awaiting_prompt = None;
            start_turn(w);
            w.notify.notify_waiters();
        }
        return;
    }
    if let Some(text) = assistant_text(payload) {
        w.state.final_text = Some(crate::imagepost::qualify_refs(&text, local_id));
        // Narration that the model itself flagged as leading into a tool call
        // is not a turn tail, however long the tool then takes to appear.
        w.state.tail = match stop_reason(payload) {
            Some(TURN_END_STOP_REASON) => Tail::EndTurn,
            Some(_) => Tail::Other,
            None => Tail::QuietSince(Instant::now()),
        };
        w.notify.notify_waiters();
    } else if is_thinking_message(payload) {
        w.state.tail = Tail::Thinking;
        w.notify.notify_waiters();
    } else if is_turn_summary(payload) {
        apply_summary(w, payload);
    } else if is_user_message(payload) {
        start_turn(w);
    }
}

/// A notice for a tracked task opens the turn Claude Code starts on its own.
///
/// Every turn-end reading so far belongs to the interim reply; the interim
/// text stays as the fallback answer. A Monitor's per-event notice leaves its
/// task running.
fn apply_task_notification(w: &mut Watch, text: &str) {
    let mut touched = false;
    for (id, terminal) in task_notices(text) {
        touched |= if terminal {
            w.state.monitors.remove(id);
            w.state.bg_tasks.remove(id)
        } else {
            w.state.bg_tasks.contains(id)
        };
    }
    if touched && w.state.awaiting_prompt.is_none() {
        w.state.done_since = None;
        w.state.tail = Tail::Other;
        w.state.turn_end_at = None;
        w.state.stopped_at = None;
    }
    w.notify.notify_waiters();
}

/// A new prompt starts a new turn: the previous final text and done reading
/// are stale.
fn start_turn(w: &mut Watch) {
    w.state.final_text = None;
    w.state.done_since = None;
    w.state.failed = None;
    w.state.tail = Tail::Other;
    w.state.turn_end_at = None;
    w.state.stopped_at = None;
    w.state.tool_errors = 0;
}

fn apply_tool_use(w: &mut Watch, payload: &serde_json::Value) {
    if let Some(tool) = payload.get("tool").and_then(serde_json::Value::as_str) {
        w.state.last_tool = Some(tool.to_owned());
    }
    if let Some("tool_result" | "server_tool_result") =
        payload.get("kind").and_then(serde_json::Value::as_str)
    {
        if payload.get("is_error").and_then(serde_json::Value::as_bool).unwrap_or(false) {
            w.state.tool_errors += 1;
        } else {
            w.state.tool_errors = 0;
        }
        let texts = tool_result_texts(payload);
        if let Some(id) = texts.iter().copied().find_map(started_id) {
            if texts.iter().any(|t| is_monitor_start(t)) {
                w.state.monitors.insert(id.clone());
            }
            w.state.bg_tasks.insert(id);
        }
        for id in texts.iter().copied().filter_map(stopped_id) {
            w.state.monitors.remove(id);
            w.state.bg_tasks.remove(id);
        }
    }
    // Tool traffic is proof of an in-flight turn.
    w.state.saw_working = true;
    w.state.done_since = None;
    w.state.failed = None;
    w.state.turn_end_at = None;
    clear_text_tail(w);
    w.notify.notify_waiters();
}

/// Drop a text tail without disturbing a thinking one: a thinking block stays
/// the tail across the tool call it planned, which is what nudges a stalled turn.
const fn clear_text_tail(w: &mut Watch) {
    if w.state.tail.is_text() {
        w.state.tail = Tail::Other;
    }
}

fn set_blocked(w: &mut Watch, kind: BlockKind, reason: String) {
    // Claude Code's own "blocked" follows the prompt it stands at in the same
    // poll; taking it over would hide from the parent that a prompt is open.
    if kind != BlockKind::Status || !w.state.at_prompt() {
        w.state.blocked = Some(reason);
        w.state.blocked_kind = Some(kind);
    }
    w.state.done_since = None;
    // A pending prompt makes the text before it a preamble, not an answer; a
    // self-reported block leaves the answer standing.
    if kind != BlockKind::Status {
        clear_text_tail(w);
    }
    w.notify.notify_waiters();
}

/// A done reading or text tail captured while the block was pending is stale,
/// so both clocks reset too.
fn clear_blocked(w: &mut Watch, kind: BlockKind) {
    if w.state.blocked_kind == Some(kind) {
        w.state.blocked = None;
        w.state.blocked_kind = None;
        w.state.done_since = None;
        clear_text_tail(w);
        w.notify.notify_waiters();
    }
}

/// Bind `local_id` to its watch by exact key, else by the echoed `spawn_key` —
/// both pre-minted, so a bind can never land on a session the tool did not spawn.
/// Returns the `spawn_key` when no watch holds it yet, for `register` to claim.
fn bind(
    watches: &mut HashMap<String, Watch>,
    local_id: &str,
    extra: &serde_json::Value,
) -> Option<String> {
    if let Some(w) = watches.get_mut(local_id) {
        w.state.local_id = Some(local_id.to_owned());
        w.notify.notify_waiters();
        return None;
    }
    let spawn_key =
        extra.get("spawn_key").and_then(serde_json::Value::as_str).filter(|k| !k.is_empty())?;
    let Some(w) = watches.get_mut(spawn_key) else { return Some(spawn_key.to_owned()) };
    if w.state.local_id.is_none() {
        w.state.local_id = Some(local_id.to_owned());
        w.notify.notify_waiters();
    }
    None
}

/// The watch for `local_id`, stamped as just having seen an event.
fn find_mut<'a>(watches: &'a mut HashMap<String, Watch>, local_id: &str) -> Option<&'a mut Watch> {
    let key = watches
        .iter()
        .find(|(k, w)| w.state.local_id.as_deref() == Some(local_id) || k.as_str() == local_id)
        .map(|(k, _)| k.clone())?;
    let w = watches.get_mut(&key)?;
    w.state.last_event_at = Some(Instant::now());
    Some(w)
}

/// The text parts of a `tool_result` payload's content.
fn tool_result_texts(payload: &serde_json::Value) -> Vec<&str> {
    match payload.get("content") {
        Some(serde_json::Value::String(s)) => vec![s.as_str()],
        Some(serde_json::Value::Array(parts)) => {
            parts.iter().filter_map(|p| p.get("text")?.as_str()).collect()
        }
        _ => Vec::new(),
    }
}

/// The text of an assistant message, ignoring thinking blocks and user turns.
fn assistant_text(payload: &serde_json::Value) -> Option<String> {
    if !is_assistant(payload) {
        return None;
    }
    let text = payload.get("text").and_then(serde_json::Value::as_str)?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

pub(crate) fn is_assistant(payload: &serde_json::Value) -> bool {
    payload.get("role").and_then(serde_json::Value::as_str).map_or_else(
        || {
            matches!(
                payload.get("type").and_then(serde_json::Value::as_str),
                Some("agentMessage" | "agent_message")
            )
        },
        |role| role == "assistant",
    )
}

/// A human-authored message (a follow-up prompt landing in the child).
/// Excludes `meta:true` user turns (system-reminders, task-notifications,
/// hook feedback): injected content is not a new human turn.
fn is_user_message(payload: &serde_json::Value) -> bool {
    !payload.get("meta").and_then(serde_json::Value::as_bool).unwrap_or(false)
        && is_user_role(payload)
}

pub(crate) fn is_user_role(payload: &serde_json::Value) -> bool {
    payload.get("role").and_then(serde_json::Value::as_str) == Some("user")
        || matches!(
            payload.get("type").and_then(serde_json::Value::as_str),
            Some("userMessage" | "user_message")
        )
}

/// The text of a user message across adapter shapes: claude/opencode/acp
/// `text`, codex rollout `message`, codex item `content` parts.
fn user_text(payload: &serde_json::Value) -> Option<String> {
    let field = |key: &str| payload.get(key).and_then(serde_json::Value::as_str);
    if let Some(text) = field("text").or_else(|| field("message")) {
        return Some(text.to_owned());
    }
    match payload.get("content")? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

const PROMPT_HEAD_CHARS: usize = 200;

/// The prompt's opening, whitespace-folded: what its user message must contain.
fn prompt_head(prompt: &str) -> String {
    fold_whitespace(prompt).chars().take(PROMPT_HEAD_CHARS).collect()
}

fn fold_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The adapter-reported stop reason of an assistant message, when it reports
/// one at all. `None` means no evidence either way, not "the turn goes on".
fn stop_reason(payload: &serde_json::Value) -> Option<&str> {
    payload
        .get("stop_reason")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty())
}

fn is_thinking_message(payload: &serde_json::Value) -> bool {
    matches!(
        payload.get("role").and_then(serde_json::Value::as_str),
        Some("assistant_thinking" | "assistant_redacted_thinking")
    )
}

fn is_turn_summary(payload: &serde_json::Value) -> bool {
    payload.get("role").and_then(serde_json::Value::as_str) == Some("summary")
}

/// Fold a `post_turn_summary` in: `needs_action` (bool or non-empty text)
/// blocks the child; otherwise the summary is a turn-end hint.
fn apply_summary(w: &mut Watch, payload: &serde_json::Value) {
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let needs_action = match payload.get("needs_action") {
        Some(serde_json::Value::Bool(true)) => {
            Some(text("status_detail").unwrap_or_else(|| "needs action".to_owned()))
        }
        Some(serde_json::Value::String(_)) => text("needs_action"),
        _ => None,
    };
    if let Some(reason) = needs_action {
        set_blocked(w, BlockKind::Status, reason);
    } else if w.state.done_since.is_none() {
        w.state.done_since = Some(Instant::now());
        w.notify.notify_waiters();
    }
}

/// First `max` characters of `text` on one line, ellipsised.
#[must_use]
pub fn snippet(text: &str, max: usize) -> String {
    let one_line = fold_whitespace(text);
    if one_line.chars().count() <= max {
        return one_line;
    }
    let cut: String = one_line.chars().take(max).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_proto::adapter::SessionMeta;
    use serde_json::json;

    fn started(local_id: &str, parent: Option<&str>) -> AdapterEvent {
        AdapterEvent::SessionStarted {
            local_id: local_id.to_owned(),
            meta: SessionMeta {
                parent_local_id: parent.map(str::to_owned),
                ..SessionMeta::default()
            },
        }
    }

    fn started_with_spawn_key(local_id: &str, spawn_key: &str) -> AdapterEvent {
        AdapterEvent::SessionStarted {
            local_id: local_id.to_owned(),
            meta: SessionMeta {
                extra: json!({ "spawn_key": spawn_key }),
                ..SessionMeta::default()
            },
        }
    }

    fn msg(local_id: &str, role: &str, text: &str) -> AdapterEvent {
        AdapterEvent::Message {
            local_id: local_id.to_owned(),
            payload: json!({ "role": role, "text": text }),
            turn_id: None,
        }
    }

    /// An assistant message carrying the stop reason claude writes alongside it.
    fn msg_stopping(local_id: &str, text: &str, stop_reason: &str) -> AdapterEvent {
        AdapterEvent::Message {
            local_id: local_id.to_owned(),
            payload: json!({ "role": "assistant", "text": text, "stop_reason": stop_reason }),
            turn_id: None,
        }
    }

    fn tool_use(local_id: &str, tool: &str) -> AdapterEvent {
        AdapterEvent::ToolUse { local_id: local_id.to_owned(), payload: json!({ "tool": tool }) }
    }

    fn status(
        local_id: &str,
        tempo: Option<&str>,
        state: Option<&str>,
        activity: Option<&str>,
    ) -> AdapterEvent {
        AdapterEvent::Status {
            local_id: local_id.to_owned(),
            tempo: tempo.map(str::to_owned),
            state: state.map(str::to_owned),
            detail: None,
            activity: activity.map(str::to_owned),
            name: None,
            intent: None,
            model: None,
            effort: None,
            permission_mode: None,
            chosen_mode: None,
            children: Vec::new(),
        }
    }

    fn ended(local_id: &str) -> AdapterEvent {
        AdapterEvent::SessionEnded { local_id: local_id.to_owned(), reason: EndReason::Completed }
    }

    fn finished(handle: &WatchHandle) -> Option<ChildOutcome> {
        match handle.snapshot().unwrap().assess(Instant::now()) {
            Assessment::Finished(o) => Some(o),
            Assessment::Running(_) => None,
        }
    }

    fn bg_started(local_id: &str, id: &str) -> AdapterEvent {
        AdapterEvent::ToolUse {
            local_id: local_id.to_owned(),
            payload: json!({
                "kind": "tool_result",
                "content": format!(
                    "Command running in background with ID: {id}. Output is being written to: /tmp/{id}.output"
                ),
            }),
        }
    }

    fn bg_notified(local_id: &str, id: &str) -> AdapterEvent {
        AdapterEvent::Message {
            local_id: local_id.to_owned(),
            payload: json!({
                "role": "user",
                "meta": true,
                "text": format!(
                    "<task-notification><task-id>{id}</task-id><status>completed</status></task-notification>"
                ),
            }),
            turn_id: None,
        }
    }

    #[test]
    fn a_turn_ended_with_a_background_task_running_is_held_until_the_self_started_turn_answers() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "build it"));
        watch.observe(&tool_use("child-1", "Bash"));
        watch.observe(&bg_started("child-1", "b6s5c7kle"));
        watch.observe(&msg_stopping("child-1", "build running, I'll report back", "end_turn"));
        watch.note_turn_end("child-1");
        assert!(finished(&h).is_none(), "an outstanding background task holds the turn open");
        watch.observe(&bg_notified("child-1", "b6s5c7kle"));
        assert!(finished(&h).is_none(), "the interim reply does not answer the self-started turn");
        watch.observe(&tool_use("child-1", "Read"));
        watch.observe(&msg_stopping("child-1", "build passed: 42 tests", "end_turn"));
        let out = finished(&h).expect("the self-started turn's answer finishes the watch");
        assert_eq!(out.final_text.as_deref(), Some("build passed: 42 tests"));
    }

    #[test]
    fn a_background_hold_lapses_once_the_child_stays_quiet_past_the_cap() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&bg_started("child-1", "dev1"));
        watch.observe(&msg_stopping("child-1", "dev server up", "end_turn"));
        let snap = h.snapshot().unwrap();
        assert!(matches!(snap.assess(Instant::now()), Assessment::Running(_)));
        let later = Instant::now() + BG_TASK_QUIET_CAP;
        assert!(matches!(snap.assess(later), Assessment::Finished(_)));
    }

    fn bg_stopped(local_id: &str, id: &str) -> AdapterEvent {
        AdapterEvent::ToolUse {
            local_id: local_id.to_owned(),
            payload: json!({
                "kind": "tool_result",
                "content": json!({
                    "message": format!("Successfully stopped task: {id} (npm run dev)"),
                    "task_id": id,
                    "task_type": "local_bash",
                    "command": "npm run dev",
                })
                .to_string(),
            }),
        }
    }

    #[test]
    fn a_background_hold_lapses_shortly_after_a_confirmed_turn_end() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "start the dev server"));
        watch.observe(&bg_started("child-1", "dev1"));
        watch.observe(&msg_stopping("child-1", "dev server up on :5173", "end_turn"));
        watch.note_turn_end("child-1");
        let snap = h.snapshot().unwrap();
        assert!(matches!(snap.assess(Instant::now()), Assessment::Running(_)));
        let later = Instant::now() + BG_TASK_TURN_END_HOLD;
        match snap.assess(later) {
            Assessment::Finished(out) => {
                assert_eq!(out.final_text.as_deref(), Some("dev server up on :5173"));
            }
            Assessment::Running(line) => panic!("still held: {line}"),
        }
    }

    #[test]
    fn a_stopped_background_task_no_longer_holds_the_turn() {
        assert_eq!(stopped_id("Successfully killed shell: bash1 (sleep 99)"), Some("bash1"));
        assert_eq!(stopped_id("Command running in background with ID: b1."), None);
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "run it then stop it"));
        watch.observe(&bg_started("child-1", "bmwb3frgk"));
        watch.observe(&bg_started("child-1", "other1"));
        watch.observe(&bg_stopped("child-1", "bmwb3frgk"));
        assert_eq!(h.snapshot().unwrap().bg_tasks, 1, "only the stopped task is cleared");
        watch.observe(&bg_stopped("child-1", "other1"));
        watch.observe(&msg_stopping("child-1", "stopped the dev server", "end_turn"));
        let out = finished(&h).expect("no task left to wait on");
        assert_eq!(out.final_text.as_deref(), Some("stopped the dev server"));
    }

    fn monitor_started(local_id: &str, id: &str) -> AdapterEvent {
        AdapterEvent::ToolUse {
            local_id: local_id.to_owned(),
            payload: json!({
                "kind": "tool_result",
                "content": format!(
                    "Monitor started (task {id}, expires in 30m unless the source ends first; \
                     you get one notice at expiry). You will be notified on each event."
                ),
            }),
        }
    }

    fn monitor_event(local_id: &str, id: &str) -> AdapterEvent {
        AdapterEvent::Message {
            local_id: local_id.to_owned(),
            payload: json!({
                "role": "user",
                "meta": true,
                "text": format!(
                    "<task-notification><task-id>{id}</task-id><summary>Monitor event: CI</summary>\
                     <event>pending</event></task-notification>"
                ),
            }),
            turn_id: None,
        }
    }

    #[test]
    fn a_child_waiting_on_a_monitor_is_held_through_its_event_notices() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "watch CI"));
        watch.observe(&monitor_started("child-1", "b3bzv1ch3"));
        watch.observe(&msg_stopping("child-1", "watching CI", "end_turn"));
        watch.note_turn_end("child-1");
        assert_eq!(h.snapshot().unwrap().bg_tasks, 1, "a Monitor start is a background task");
        assert!(finished(&h).is_none(), "the Monitor holds the turn open");

        watch.observe(&monitor_event("child-1", "b3bzv1ch3"));
        assert_eq!(h.snapshot().unwrap().bg_tasks, 1, "an event notice is not the end of it");
        watch.observe(&msg_stopping("child-1", "CI still pending", "end_turn"));
        watch.note_turn_end("child-1");
        let snap = h.snapshot().unwrap();
        let past_hold = Instant::now() + BG_TASK_TURN_END_HOLD;
        assert!(
            matches!(snap.assess(past_hold), Assessment::Running(_)),
            "a Monitor outlasts the short turn-end hold"
        );
        assert!(
            matches!(snap.assess(Instant::now() + BG_TASK_QUIET_CAP), Assessment::Finished(_)),
            "but not the quiet cap"
        );

        watch.observe(&bg_notified("child-1", "b3bzv1ch3"));
        watch.observe(&msg_stopping("child-1", "CI green", "end_turn"));
        let out = finished(&h).expect("the Monitor's final notice ends the wait");
        assert_eq!(out.final_text.as_deref(), Some("CI green"));
    }

    #[test]
    fn a_status_less_notice_for_an_untracked_task_changes_nothing() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "build it"));
        watch.observe(&tool_use("child-1", "Bash"));
        watch.observe(&msg_stopping("child-1", "built", "end_turn"));
        watch.observe(&monitor_event("child-1", "unknown1"));
        let out = finished(&h).expect("a stray event notice does not reopen the turn");
        assert_eq!(out.final_text.as_deref(), Some("built"));
    }

    #[test]
    fn a_turn_ended_with_no_background_task_finishes_at_once() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "build it"));
        watch.observe(&tool_use("child-1", "Bash"));
        watch.observe(&bg_started("child-1", "b1"));
        watch.observe(&bg_notified("child-1", "b1"));
        watch.observe(&msg_stopping("child-1", "build passed", "end_turn"));
        let out = finished(&h).expect("a notified task no longer holds the turn");
        assert_eq!(out.final_text.as_deref(), Some("build passed"));
    }

    #[test]
    fn session_end_returns_the_last_assistant_text() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", Some("parent-1")));
        watch.observe(&msg("child-1", "assistant", "first pass"));
        watch.observe(&msg("child-1", "assistant", "VERDICT: approve"));
        watch.observe(&ended("child-1"));
        let out = finished(&h).unwrap();
        assert_eq!(out.final_text.as_deref(), Some("VERDICT: approve"));
        assert!(out.error.is_none());
        assert_eq!(out.local_id.as_deref(), Some("child-1"));
    }

    #[test]
    fn a_childs_image_refs_reach_the_parent_qualified_with_the_child_session() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "show me"));
        watch.observe(&msg_stopping("child-1", "here: ![shot](cctui-img://img-7)", "end_turn"));
        let out = finished(&h).expect("an end_turn answer finishes the turn");
        assert_eq!(out.final_text.as_deref(), Some("here: ![shot](cctui-img://child-1/img-7)"));
    }

    #[test]
    fn turn_done_with_text_finishes_without_session_end() {
        // The claude fleet shape: the worker finishes its prompt and idles.
        // state.json flips activity to success; the session never ends.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), Some("working"), None));
        watch.observe(&msg("child-1", "assistant", "report: all good"));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        let out = finished(&h).expect("done status + text must finish the watch");
        assert_eq!(out.final_text.as_deref(), Some("report: all good"));
    }

    #[test]
    fn quiet_done_before_any_work_is_distrusted() {
        // A freshly dispatched worker can read idle/done before its first
        // real status. Without text or working-evidence that must NOT finish.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", None, Some("done"), None));
        assert!(finished(&h).is_none(), "early quiet done must not finish");
    }

    #[test]
    fn done_without_text_finishes_after_the_grace_window() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), None, None));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        assert!(finished(&h).is_none(), "inside the grace window");
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + DONE_TEXT_GRACE + Duration::from_secs(1);
        assert!(matches!(snap.assess(later), Assessment::Finished(_)));
    }

    #[test]
    fn renewed_work_clears_a_stale_done_reading() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), None, None));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        watch.observe(&status("child-1", Some("active"), Some("working"), None));
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + DONE_TEXT_GRACE * 2;
        assert!(
            matches!(snap.assess(later), Assessment::Running(_)),
            "renewed activity must clear the done reading"
        );
    }

    #[test]
    fn follow_up_user_message_resets_text_and_done() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&status("child-1", Some("active"), None, None));
        watch.observe(&msg("child-1", "assistant", "turn one answer"));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        // Follow-up prompt lands: previous answer is stale.
        watch.observe(&msg("child-1", "user", "and now do this"));
        assert!(finished(&h).is_none(), "new turn must reopen the watch");
        watch.observe(&status("child-1", Some("active"), None, None));
        watch.observe(&msg("child-1", "assistant", "turn two answer"));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("turn two answer"));
    }

    #[test]
    fn a_follow_up_turn_ends_on_text_then_silence_with_no_status_event_at_all() {
        // The claude driver dedupes an unchanged status poll: a child idle
        // before the follow-up and idle after it emits no done status for the
        // turn in between, so the text is the only evidence there is.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "Reply with exactly the word: pong"));
        watch.observe(&msg("child-1", "assistant", "pong"));
        assert!(finished(&h).is_none(), "the turn stays open inside the quiet grace");
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + TEXT_QUIET_GRACE + Duration::from_secs(1);
        let Assessment::Finished(out) = snap.assess(later) else {
            panic!("silence after the answer must end the turn")
        };
        assert_eq!(out.final_text.as_deref(), Some("pong"));
        assert!(out.error.is_none());
    }

    #[test]
    fn a_turn_landing_as_the_watch_attaches_is_not_finished_by_the_previous_done_reading() {
        // The stale done status from the turn before the follow-up arrives
        // just after register_bound; only the new turn's text may finish it.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        let snap = h.snapshot().unwrap();
        // Past DONE_TEXT_GRACE but still inside QUIET_DONE_MIN_AGE, which is
        // what keeps this never-worked done reading distrusted.
        assert!(DONE_TEXT_GRACE + Duration::from_secs(1) < QUIET_DONE_MIN_AGE);
        let later = Instant::now() + DONE_TEXT_GRACE + Duration::from_secs(1);
        assert!(
            matches!(snap.assess(later), Assessment::Running(_)),
            "a done reading predating the follow-up must not answer it"
        );
        watch.observe(&msg("child-1", "user", "now say pong"));
        watch.observe(&msg("child-1", "assistant", "pong"));
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + TEXT_QUIET_GRACE + Duration::from_secs(1);
        let Assessment::Finished(out) = snap.assess(later) else { panic!("the new turn ended") };
        assert_eq!(out.final_text.as_deref(), Some("pong"));
    }

    #[test]
    fn text_that_is_not_the_tail_never_ends_a_turn_on_silence() {
        let watch = Arc::new(ChildWatch::default());
        let later = || Instant::now() + TEXT_QUIET_GRACE * 3;

        let tooling = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "assistant", "let me check the tests"));
        watch.observe(&AdapterEvent::ToolUse {
            local_id: "child-1".into(),
            payload: json!({ "tool": "Bash" }),
        });
        assert!(
            matches!(tooling.snapshot().unwrap().assess(later()), Assessment::Running(_)),
            "a tool call after the text proves the turn carried on"
        );

        let thinking = watch.register_bound("child-2");
        watch.observe(&msg("child-2", "assistant", "let me check the tests"));
        watch.observe(&msg("child-2", "assistant_thinking", "which test first?"));
        assert!(
            matches!(thinking.snapshot().unwrap().assess(later()), Assessment::Running(_)),
            "a thinking tail is mid-turn narration, not an answer"
        );

        let asked = watch.register_bound("child-4");
        watch.observe(&msg("child-4", "assistant", "Before I continue:"));
        watch.observe(&AdapterEvent::AskQuestion {
            local_id: "child-4".into(),
            question: "which database?".into(),
            questions: None,
            preamble: None,
            prompt_id: None,
        });
        assert!(
            matches!(asked.snapshot().unwrap().assess(later()), Assessment::Running(_)),
            "a pending question is not a finished turn"
        );
    }

    #[test]
    fn narration_flagged_as_leading_into_a_tool_call_never_ends_a_turn() {
        // acceptance: observed live — "Sanity-checking the final diffs by eye"
        // was handed back as the answer while the child went on to amend a
        // commit. Such text carries stop_reason "tool_use", and the tool call
        // that follows is a SEPARATE assistant response an arbitrary model
        // round-trip later (102s at worst), so no quiet window can cover it.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), Some("working"), None));
        watch.observe(&msg_stopping(
            "child-1",
            "Sanity-checking the final diffs by eye.",
            "tool_use",
        ));
        let snap = h.snapshot().unwrap();
        for after in [TEXT_QUIET_GRACE, TEXT_QUIET_GRACE * 4, Duration::from_mins(30)] {
            assert!(
                matches!(snap.assess(Instant::now() + after), Assessment::Running(_)),
                "narration must never be returned as the answer, even after {after:?}"
            );
        }
        // The tool call it announced lands long after the old 10s window.
        watch.observe(&tool_use("child-1", "Bash"));
        watch.observe(&msg_stopping("child-1", "the real answer", "end_turn"));
        let out = finished(&h).expect("end_turn ends the turn on the spot");
        assert_eq!(out.final_text.as_deref(), Some("the real answer"));
    }

    #[test]
    fn a_tool_call_inside_the_quiet_window_keeps_an_unflagged_turn_running() {
        // Text with no stop reason at all (codex, opencode) still leans on the
        // quiet window, so a tool call arriving inside it must reopen the turn.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "assistant", "let me check the tests"));
        watch.observe(&tool_use("child-1", "Bash"));
        let snap = h.snapshot().unwrap();
        assert!(
            matches!(snap.assess(Instant::now() + TEXT_QUIET_GRACE * 3), Assessment::Running(_)),
            "a tool call after the text proves the turn carried on"
        );
    }

    #[test]
    fn an_end_turn_answer_finishes_without_waiting_out_any_window() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "Reply with exactly the word: pong"));
        watch.observe(&msg_stopping("child-1", "pong", "end_turn"));
        let out = finished(&h).expect("the model said it handed back");
        assert_eq!(out.final_text.as_deref(), Some("pong"));
    }

    #[test]
    fn a_stop_hook_ends_the_turn_without_waiting_out_the_quiet_window() {
        // acceptance: text with no stop reason normally waits out
        // TEXT_QUIET_GRACE; the Stop hook is authoritative, so it ends the turn
        // on the spot with that text as the answer.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "do the thing"));
        watch.observe(&msg("child-1", "assistant", "the answer"));
        assert!(finished(&h).is_none(), "no Stop yet, and the quiet window has not elapsed");
        watch.note_turn_end("child-1");
        let out = finished(&h).expect("the Stop hook ends the turn");
        assert_eq!(out.final_text.as_deref(), Some("the answer"));
        assert!(out.error.is_none());
    }

    #[test]
    fn text_then_a_tool_call_keeps_running_until_a_stop_hook_fires() {
        // acceptance: narration followed by a tool call is mid-turn however long
        // the tool takes; only the Stop hook ends it.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "assistant", "let me check the tests"));
        watch.observe(&tool_use("child-1", "Bash"));
        let snap = h.snapshot().unwrap();
        assert!(
            matches!(snap.assess(Instant::now() + TEXT_QUIET_GRACE * 3), Assessment::Running(_)),
            "a tool call after the text proves the turn carried on"
        );
        watch.observe(&msg("child-1", "assistant", "tests pass"));
        watch.note_turn_end("child-1");
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("tests pass"));
    }

    #[test]
    fn a_stop_hook_beating_the_final_text_does_not_hand_back_the_narration() {
        // acceptance: observed live — narration flagged `tool_use`, a Bash
        // call, then the real answer; the hook fired before the transcript
        // poll relayed it and the follow returned the narration.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "user", "do the thing"));
        watch.observe(&msg_stopping(
            "child-1",
            "Running environment command: cargo test",
            "tool_use",
        ));
        watch.observe(&tool_use("child-1", "Bash"));
        watch.note_turn_end("child-1");
        assert!(finished(&h).is_none(), "the narration is not the turn's answer");
        watch.observe(&msg_stopping("child-1", "the real answer", "end_turn"));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("the real answer"));
    }

    #[test]
    fn a_stop_hook_left_with_only_narration_still_ends_at_the_grace() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg_stopping("child-1", "Running the tests now.", "tool_use"));
        watch.observe(&tool_use("child-1", "Bash"));
        watch.note_turn_end("child-1");
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + DONE_TEXT_GRACE + Duration::from_secs(1);
        let Assessment::Finished(out) = snap.assess(later) else {
            panic!("the wait must not hang when the final text never lands")
        };
        assert_eq!(out.final_text.as_deref(), Some("Running the tests now."));
    }

    #[test]
    fn a_stop_hook_with_no_text_yet_waits_for_the_transcript_poll() {
        // The hook can beat the poll that carries the final assistant message,
        // so the grace covers it rather than answering with nothing.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.note_turn_end("child-1");
        assert!(finished(&h).is_none(), "nothing to hand back inside the grace");
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + DONE_TEXT_GRACE + Duration::from_secs(1);
        assert!(matches!(snap.assess(later), Assessment::Finished(_)), "the grace still expires");
    }

    #[test]
    fn a_follow_up_turn_is_not_finished_by_the_previous_turns_stop_hook() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "assistant", "turn one answer"));
        watch.note_turn_end("child-1");
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("turn one answer"));
        watch.observe(&msg("child-1", "user", "and now do this"));
        assert!(finished(&h).is_none(), "a new prompt reopens the watch");
        let snap = h.snapshot().unwrap();
        assert!(
            matches!(snap.assess(Instant::now() + DONE_TEXT_GRACE * 3), Assessment::Running(_)),
            "the previous turn's Stop must not answer the new one"
        );
    }

    #[test]
    fn a_stop_hook_for_an_unwatched_session_is_a_no_op() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.note_turn_end("someone-else");
        assert!(finished(&h).is_none());
    }

    #[test]
    fn an_idle_status_does_not_hand_back_text_known_to_be_mid_turn() {
        // A done reading that lands while the held text is flagged narration
        // must wait out DONE_TEXT_GRACE rather than answer with it at once.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), Some("working"), None));
        watch.observe(&msg_stopping("child-1", "One more sweep of the writes.", "tool_use"));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        assert!(finished(&h).is_none(), "narration plus an idle blip is not an answer");
        let snap = h.snapshot().unwrap();
        assert!(
            matches!(snap.assess(Instant::now() + DONE_TEXT_GRACE * 2), Assessment::Finished(_)),
            "a done status that persists still has to end the wait"
        );
    }

    #[test]
    fn a_turn_ends_on_its_final_text_while_the_job_state_still_reads_working() {
        // acceptance: the job `state` is self-reported and observed to stay
        // "working" for half an hour after the answer landed; it must not keep
        // the follower waiting out its window.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), Some("working"), None));
        watch.observe(&AdapterEvent::ToolUse {
            local_id: "child-1".into(),
            payload: json!({ "tool": "Grep" }),
        });
        watch.observe(&msg("child-1", "assistant", "the findings, in full"));
        watch.observe(&status("child-1", Some("active"), Some("working"), Some("still working")));
        assert!(finished(&h).is_none(), "the turn stays open inside the quiet grace");
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + TEXT_QUIET_GRACE + Duration::from_secs(1);
        let Assessment::Finished(out) = snap.assess(later) else {
            panic!("a stale working state must not outlast the answer")
        };
        assert_eq!(out.final_text.as_deref(), Some("the findings, in full"));
        assert!(out.error.is_none());

        // The same, as claude really writes it: the answer says end_turn, and a
        // later stale `working` reading must not reopen it.
        let flagged = watch.register("child-2");
        watch.observe(&started("child-2", None));
        watch.observe(&msg_stopping("child-2", "the findings, in full", "end_turn"));
        watch.observe(&status("child-2", Some("active"), Some("working"), Some("still working")));
        let out = finished(&flagged).expect("a stale working state cannot reopen an ended turn");
        assert_eq!(out.final_text.as_deref(), Some("the findings, in full"));
    }

    #[test]
    fn a_self_reported_blocked_state_ends_the_turn_with_its_answer() {
        // acceptance: a child whose answer ends in a question to the parent
        // self-reports `blocked`; that is a turn that ended, and the text is
        // returned at once rather than after the follow window expires.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), Some("working"), None));
        watch.observe(&msg("child-1", "assistant", "no skills contain 'yubisashi'; clarify?"));
        watch.observe(&AdapterEvent::Status {
            local_id: "child-1".into(),
            tempo: Some("blocked".into()),
            state: Some("blocked".into()),
            detail: Some("no skills contain 'yubisashi'; clarify search".into()),
            activity: None,
            name: None,
            intent: None,
            model: None,
            effort: None,
            permission_mode: None,
            chosen_mode: None,
            children: Vec::new(),
        });
        let out = finished(&h).expect("a blocked child with an answer has finished its turn");
        assert_eq!(out.final_text.as_deref(), Some("no skills contain 'yubisashi'; clarify?"));
        assert!(out.error.is_none());
    }

    #[test]
    fn a_needs_action_turn_summary_ends_the_turn_too() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "assistant", "one question before I go on"));
        watch.observe(&AdapterEvent::Message {
            local_id: "child-1".into(),
            payload: json!({ "role": "summary", "needs_action": "pick a database" }),
            turn_id: None,
        });
        let out = finished(&h).expect("needs_action is a turn that ended on a question");
        assert_eq!(out.final_text.as_deref(), Some("one question before I go on"));
    }

    #[test]
    fn a_blocked_child_that_never_spoke_keeps_the_watch_open() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("blocked"), Some("blocked"), None));
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + DONE_TEXT_GRACE * 3;
        assert!(
            matches!(snap.assess(later), Assessment::Running(_)),
            "with no text there is nothing to hand back"
        );
    }

    #[test]
    fn hibernated_child_is_terminal_with_whatever_text_arrived() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), None, None));
        watch.observe(&msg("child-1", "assistant", "partial findings"));
        watch.observe(&status("child-1", Some("hibernated"), None, None));
        let out = finished(&h).unwrap();
        assert_eq!(out.final_text.as_deref(), Some("partial findings"));
    }

    #[test]
    fn blocked_child_reports_needs_input_in_progress() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("blocked"), None, None));
        match h.snapshot().unwrap().assess(Instant::now()) {
            Assessment::Running(line) => assert!(line.contains("needs input"), "{line}"),
            Assessment::Finished(_) => panic!("blocked is not finished"),
        }
    }

    fn running_line(handle: &WatchHandle) -> String {
        match handle.snapshot().unwrap().assess(Instant::now()) {
            Assessment::Running(line) => line,
            Assessment::Finished(o) => panic!("expected running, finished with {o:?}"),
        }
    }

    #[test]
    fn ask_question_blocks_even_while_status_reads_done() {
        // claude's control socket reports state:"done" while AskUserQuestion
        // is pending — the question must keep the watch open, not finish it
        // with the preamble prose as the answer.
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), Some("working"), None));
        watch.observe(&msg("child-1", "assistant", "I checked the repo. Before I continue:"));
        watch.observe(&AdapterEvent::AskQuestion {
            local_id: "child-1".into(),
            question: "Which database should the migration target?".into(),
            questions: None,
            preamble: None,
            prompt_id: None,
        });
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + DONE_TEXT_GRACE * 2;
        match snap.assess(later) {
            Assessment::Running(line) => {
                assert!(line.contains("child needs input"), "{line}");
                assert!(line.contains("Which database"), "{line}");
            }
            Assessment::Finished(o) => panic!("pending question must not finish: {o:?}"),
        }
    }

    #[test]
    fn long_questions_are_snippeted_in_the_progress_line() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&AdapterEvent::AskQuestion {
            local_id: "child-1".into(),
            question: "x".repeat(500),
            questions: None,
            preamble: None,
            prompt_id: None,
        });
        let line = running_line(&h);
        assert!(line.contains('…'), "{line}");
        assert!(line.chars().count() < 300, "{line}");
    }

    #[test]
    fn plan_and_permission_requests_block_until_resolved() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&AdapterEvent::PlanRequest {
            local_id: "child-1".into(),
            plan: "1. do the thing".into(),
            preamble: None,
            prompt_id: None,
        });
        assert!(running_line(&h).contains("plan pending approval"));
        watch.observe(&AdapterEvent::PlanResolved { local_id: "child-1".into() });
        assert!(h.snapshot().unwrap().blocked.is_none());

        watch.observe(&AdapterEvent::PermissionRequest {
            local_id: "child-1".into(),
            request_id: "req-1".into(),
            tool: "Bash".into(),
            input: json!(null),
            options: Vec::new(),
        });
        assert!(running_line(&h).contains("permission: Bash"));
        watch.observe(&AdapterEvent::PermissionResolved {
            local_id: "child-1".into(),
            request_id: "req-1".into(),
        });
        assert!(h.snapshot().unwrap().blocked.is_none());
    }

    #[test]
    fn a_blocked_status_behind_an_open_prompt_leaves_the_prompt_standing() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&AdapterEvent::PermissionRequest {
            local_id: "child-1".into(),
            request_id: "req-1".into(),
            tool: "Folder to trust".into(),
            input: json!(null),
            options: Vec::new(),
        });
        watch.observe(&status("child-1", Some("blocked"), Some("blocked"), None));
        assert_eq!(
            h.snapshot().unwrap().pending_prompt(),
            Some("permission: Folder to trust"),
            "the parent still sees which prompt is open"
        );
        watch.observe(&AdapterEvent::PermissionResolved {
            local_id: "child-1".into(),
            request_id: "req-1".into(),
        });
        assert!(h.snapshot().unwrap().blocked.is_none());

        watch.observe(&status("child-1", Some("blocked"), Some("blocked"), None));
        let snap = h.snapshot().unwrap();
        assert!(snap.blocked.is_some() && snap.pending_prompt().is_none());
    }

    #[test]
    fn a_resolution_only_clears_a_block_of_its_own_kind() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&AdapterEvent::AskQuestion {
            local_id: "child-1".into(),
            question: "pick one".into(),
            questions: None,
            preamble: None,
            prompt_id: None,
        });
        watch.observe(&AdapterEvent::PermissionResolved {
            local_id: "child-1".into(),
            request_id: "req-1".into(),
        });
        assert!(running_line(&h).contains("pick one"));
        watch.observe(&AdapterEvent::AskResolved { local_id: "child-1".into() });
        assert!(h.snapshot().unwrap().blocked.is_none());
    }

    #[test]
    fn resolving_a_question_discards_the_done_reading_seen_while_pending() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), Some("working"), None));
        watch.observe(&msg("child-1", "assistant", "preamble prose"));
        watch.observe(&AdapterEvent::AskQuestion {
            local_id: "child-1".into(),
            question: "pick one".into(),
            questions: None,
            preamble: None,
            prompt_id: None,
        });
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        watch.observe(&AdapterEvent::AskResolved { local_id: "child-1".into() });
        assert!(finished(&h).is_none(), "the pending-window done reading is stale");
        watch.observe(&msg("child-1", "assistant", "real answer"));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("real answer"));
    }

    #[test]
    fn killed_child_finishes_with_a_killed_error() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&msg("child-1", "assistant", "half-done text"));
        watch.observe(&AdapterEvent::SessionEnded {
            local_id: "child-1".into(),
            reason: EndReason::Killed,
        });
        let out = finished(&h).unwrap();
        assert!(out.error.as_deref().unwrap().contains("killed"), "{out:?}");
    }

    #[test]
    fn child_with_its_own_local_id_is_matched_by_spawn_key() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-key");
        watch.observe(&started_with_spawn_key("ses_abc", "child-key"));
        watch.observe(&msg("ses_abc", "assistant", "done"));
        watch.observe(&ended("ses_abc"));
        let out = finished(&h).unwrap();
        assert_eq!(out.final_text.as_deref(), Some("done"));
        assert_eq!(out.local_id.as_deref(), Some("ses_abc"), "reply must carry the real id");
    }

    #[test]
    fn observed_session_naming_the_same_parent_cannot_steal_the_watch() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-key");
        watch.observe(&started("019fca47-rollout", Some("parent-1")));
        watch.observe(&ended("019fca47-rollout"));
        assert!(finished(&h).is_none(), "watch must survive the observed session's end");

        watch.observe(&started_with_spawn_key("ses_real", "child-key"));
        watch.observe(&msg("ses_real", "assistant", "VERDICT: approve"));
        watch.observe(&ended("ses_real"));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("VERDICT: approve"));
    }

    #[test]
    fn a_spawn_key_bind_seen_before_register_is_claimed() {
        let watch = Arc::new(ChildWatch::default());
        watch.observe(&started_with_spawn_key("ses_fast", "child-key"));
        let h = watch.register("child-key");
        assert_eq!(h.snapshot().unwrap().local_id.as_deref(), Some("ses_fast"));
        watch.observe(&msg("ses_fast", "assistant", "No findings."));
        watch.observe(&ended("ses_fast"));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("No findings."));
    }

    #[test]
    fn an_unclaimed_bind_is_claimed_once_and_expires() {
        let watch = Arc::new(ChildWatch::default());
        watch.observe(&started_with_spawn_key("ses_other", "other-key"));
        let h = watch.register("child-key");
        assert!(h.snapshot().unwrap().local_id.is_none());

        watch.unclaimed.lock().unwrap().insert(
            "stale-key".into(),
            ("ses_stale".into(), Instant::now().checked_sub(UNCLAIMED_BIND_TTL).unwrap()),
        );
        watch.observe(&started_with_spawn_key("ses_new", "new-key"));
        let keys: Vec<String> = watch.unclaimed.lock().unwrap().keys().cloned().collect();
        assert!(!keys.contains(&"stale-key".to_owned()), "expired binds are pruned");
        assert!(keys.contains(&"new-key".to_owned()));
        assert!(keys.contains(&"other-key".to_owned()));
    }

    #[test]
    fn a_bound_watch_ignores_later_spawn_key_rebinds() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-key");
        watch.observe(&started_with_spawn_key("ses_first", "child-key"));
        watch.observe(&started_with_spawn_key("ses_second", "child-key"));
        watch.observe(&msg("ses_first", "assistant", "from first"));
        watch.observe(&ended("ses_first"));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("from first"));
    }

    #[test]
    fn unrelated_sessions_never_finish_a_watch() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("someone-else", Some("other-parent")));
        watch.observe(&msg("someone-else", "assistant", "not mine"));
        watch.observe(&ended("someone-else"));
        assert!(finished(&h).is_none(), "watch must still be pending");
    }

    #[test]
    fn crashed_child_reports_the_failure_detail() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&AdapterEvent::SessionEnded {
            local_id: "child-1".into(),
            reason: EndReason::Crashed { detail: "binary missing".into() },
        });
        assert_eq!(finished(&h).unwrap().error.as_deref(), Some("binary missing"));
    }

    #[test]
    fn a_failed_turn_reaches_the_parent_as_a_failure() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "assistant", "Looking at the tests first."));
        watch.observe(&status("child-1", None, Some("failed"), Some("failure")));
        // Codex says next that the thread is idle.
        watch.observe(&status("child-1", None, Some("idle"), None));
        let snap = h.snapshot().unwrap();
        let Assessment::Finished(out) = snap.assess(Instant::now() + DONE_TEXT_GRACE) else {
            panic!("a failed turn ends the wait");
        };
        assert!(out.error.is_some(), "narration is not the result of a failed turn");
    }

    /// The order of codex 0.180.0: the thread fails first, without a word why.
    #[test]
    fn the_reason_of_a_failed_turn_reaches_the_parent_though_it_comes_second() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        let failed = |why: Option<&str>| {
            let mut event = status("child-1", None, Some("failed"), Some("failure"));
            if let AdapterEvent::Status { detail, .. } = &mut event {
                *detail = why.map(str::to_owned);
            }
            watch.observe(&event);
        };
        failed(None);
        failed(Some("You've hit your usage limit. Try again at 2:02 PM."));
        failed(Some("something later"));
        let snap = h.snapshot().unwrap();
        let Assessment::Finished(out) = snap.assess(Instant::now() + DONE_TEXT_GRACE) else {
            panic!("a failed turn ends the wait");
        };
        assert_eq!(
            out.error.as_deref(),
            Some("You've hit your usage limit. Try again at 2:02 PM.")
        );
    }

    #[test]
    fn a_turn_that_ends_well_after_a_failed_reading_is_no_failure() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&status("child-1", None, Some("failed"), Some("failure")));
        watch.observe(&msg("child-1", "assistant", "all green"));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        let out = finished(&h).expect("the turn is over");
        assert_eq!((out.final_text.as_deref(), out.error), (Some("all green"), None));
    }

    #[test]
    fn a_failed_turn_with_a_retry_due_keeps_the_parent_waiting() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "assistant", "Looking at the tests first."));
        watch.observe(&status("child-1", None, Some("failed"), Some("failure")));
        watch.observe(&status("child-1", Some("active"), Some("working"), Some(TURN_RETRYING)));
        let snap = h.snapshot().unwrap();
        let before_the_last_retry = Instant::now() + Duration::from_mins(10);
        assert!(matches!(snap.assess(before_the_last_retry), Assessment::Running(_)));

        watch.observe(&msg("child-1", "user", "Continue where you left off."));
        watch.observe(&msg_stopping("child-1", "all green", "end_turn"));
        let out = finished(&h).expect("the retried turn answers");
        assert_eq!((out.final_text.as_deref(), out.error), (Some("all green"), None));
    }

    #[test]
    fn failed_spawn_command_finishes_immediately() {
        let watch = Arc::new(ChildWatch::default());
        let id = uuid::Uuid::new_v4();
        let h = watch.register(&id.to_string());
        watch.observe(&AdapterEvent::CommandResult {
            command_id: id,
            ok: false,
            error: Some("adapter offline".into()),
        });
        assert_eq!(finished(&h).unwrap().error.as_deref(), Some("adapter offline"));
    }

    #[test]
    fn a_stopped_turn_ends_as_stopped_and_the_next_one_does_not() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_bound("child-1");
        watch.observe(&msg("child-1", "assistant", "Now let me check the callers:"));
        watch.note_stopped("child-1");
        watch.note_turn_end("child-1");
        let stopped = finished(&h).unwrap();
        assert_eq!(stopped.error.as_deref(), Some(STOPPED));
        assert_eq!(stopped.final_text.as_deref(), Some("Now let me check the callers:"));

        watch.observe(&msg("child-1", "user", "only the tests, please"));
        watch.observe(&msg_stopping("child-1", "all green", "end_turn"));
        let next = finished(&h).unwrap();
        assert_eq!(next.error, None);
        assert_eq!(next.final_text.as_deref(), Some("all green"));
    }

    #[test]
    fn dropping_the_handle_unregisters_the_watch() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        drop(h);
        assert!(watch.snapshot("child-1").is_none());
    }

    #[test]
    fn a_superseded_handle_reads_nothing_and_its_drop_keeps_the_newer_watch() {
        let watch = Arc::new(ChildWatch::default());
        let old = watch.register_bound("child-1");
        let new = watch.register_bound("child-1");
        assert!(old.snapshot().is_none(), "a stale handle must not read the newer turn");
        drop(old);
        assert!(new.snapshot().is_some(), "dropping the stale handle removed the newer watch");
        drop(new);
        assert!(watch.snapshot("child-1").is_none());
    }

    #[test]
    fn a_follow_up_leaves_the_running_watch_alone_until_it_takes_over() {
        let watch = Arc::new(ChildWatch::default());
        let running = watch.register_bound("child-1");
        let refused = watch.register_follow_up("child-1", "say ping");
        let taken = watch.register_follow_up("child-1", "say pong");
        watch.observe(&msg_stopping("child-1", "the first answer", "end_turn"));
        assert_eq!(finished(&running).unwrap().final_text.as_deref(), Some("the first answer"));
        drop(refused);
        assert!(running.snapshot().is_some(), "a refused follow-up ended the running follow");

        watch.observe(&msg("child-1", "user", "say pong"));
        taken.take_over();
        assert!(running.snapshot().is_none());
        drop(running);
        watch.observe(&msg_stopping("child-1", "pong", "end_turn"));
        assert_eq!(finished(&taken).unwrap().final_text.as_deref(), Some("pong"));
        drop(taken);
        assert!(watch.snapshot("child-1").is_none());
    }

    #[test]
    fn progress_line_carries_tool_and_snippet() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register("child-1");
        watch.observe(&started("child-1", None));
        watch.observe(&status("child-1", Some("active"), None, None));
        watch.observe(&AdapterEvent::ToolUse {
            local_id: "child-1".into(),
            payload: json!({ "tool": "Bash" }),
        });
        watch.observe(&msg("child-1", "assistant", "looking at the diff now"));
        match h.snapshot().unwrap().assess(Instant::now()) {
            Assessment::Running(line) => {
                assert!(line.contains("tool: Bash"), "{line}");
                assert!(line.contains("looking at the diff"), "{line}");
            }
            Assessment::Finished(_) => panic!("still running"),
        }
    }

    #[test]
    fn thinking_and_user_messages_are_not_the_final_text() {
        assert!(assistant_text(&json!({ "role": "assistant_thinking", "text": "hmm" })).is_none());
        assert!(assistant_text(&json!({ "role": "user", "text": "go" })).is_none());
        assert!(assistant_text(&json!({ "role": "assistant", "text": "  " })).is_none());
        assert_eq!(
            assistant_text(&json!({ "role": "assistant", "text": " ok " })).as_deref(),
            Some("ok")
        );
    }

    #[test]
    fn codex_native_agent_messages_are_final_text() {
        assert_eq!(
            assistant_text(&json!({ "type": "agentMessage", "text": "done" })).as_deref(),
            Some("done")
        );
        assert!(assistant_text(&json!({ "type": "userMessage", "text": "go" })).is_none());
        assert!(assistant_text(&json!({ "type": "reasoning", "text": "hmm" })).is_none());
    }

    const FOLLOW_UP: &str = "QA test of a thinking-only turn: think briefly, then make exactly \
                             ONE tool call: Bash `true`.";

    #[test]
    fn a_follow_up_is_not_answered_by_the_peer_turn_in_flight() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_follow_up("child-1", FOLLOW_UP);
        watch.observe(&msg_stopping("child-1", "Received.", "end_turn"));
        watch.observe(&status("child-1", None, Some("done"), Some("success")));
        watch.note_turn_end("child-1");
        let snap = h.snapshot().unwrap();
        let later = Instant::now() + QUIET_DONE_MIN_AGE + DONE_TEXT_GRACE;
        assert!(
            matches!(snap.assess(later), Assessment::Running(_)),
            "the peer turn's answer must not answer the follow-up"
        );
        assert!(running_line(&h).contains("follow-up queued"));
        watch.observe(&msg("child-1", "user", FOLLOW_UP));
        assert!(finished(&h).is_none(), "the follow-up's own turn just opened");
        watch.observe(&tool_use("child-1", "Bash"));
        watch.observe(&msg_stopping("child-1", "I ran `true`.", "end_turn"));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("I ran `true`."));
    }

    #[test]
    fn a_follow_up_behind_an_open_prompt_says_so_until_its_turn_opens() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_follow_up("child-1", "say pong");
        assert!(running_line(&h).contains("the child's current turn"));
        watch.note_prompt_open("child-1");
        assert!(running_line(&h).contains("a question only by the user"));
        watch.observe(&msg("child-1", "user", "say pong"));
        assert!(!running_line(&h).contains("queued"), "its turn has begun");
        watch.observe(&msg_stopping("child-1", "pong", "end_turn"));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("pong"));
    }

    #[test]
    fn a_peer_message_landing_after_the_follow_up_does_not_open_its_turn() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_follow_up("child-1", "say pong");
        watch.observe(&msg(
            "child-1",
            "user",
            "<cctui-peer-message from=\"p\">image test</cctui-peer-message>",
        ));
        watch.observe(&msg_stopping("child-1", "Received.", "end_turn"));
        assert!(finished(&h).is_none());
        watch.observe(&msg("child-1", "user", "say pong"));
        watch.observe(&msg_stopping("child-1", "pong", "end_turn"));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("pong"));
    }

    #[test]
    fn a_follow_up_is_recognised_inside_the_envelope_the_server_puts_around_it() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_follow_up("child-1", "say pong\n\ntwice");
        let sent = "<cctui-peer-message from=\"p\" from-name=\"lead (codex on box)\">\n\
                    say pong\n\ntwice\n</cctui-peer-message>";
        watch.observe(&msg("child-1", "user", sent));
        watch.observe(&msg_stopping("child-1", "pong pong", "end_turn"));
        assert_eq!(finished(&h).unwrap().final_text.as_deref(), Some("pong pong"));
    }

    #[test]
    fn a_follow_up_prompt_is_recognised_in_every_adapter_shape() {
        let watch = Arc::new(ChildWatch::default());
        let codex = watch.register_follow_up("thr-1", "line one\n\n  line two");
        watch.observe(&AdapterEvent::Message {
            local_id: "thr-1".to_owned(),
            payload: json!({
                "type": "userMessage",
                "content": [{ "type": "text", "text": "line one line two" }],
            }),
            turn_id: None,
        });
        watch.observe(&msg_stopping("thr-1", "two lines", "end_turn"));
        assert_eq!(finished(&codex).unwrap().final_text.as_deref(), Some("two lines"));

        let meta = watch.register_follow_up("child-2", "<system-reminder>check</system-reminder>");
        watch.observe(&AdapterEvent::Message {
            local_id: "child-2".to_owned(),
            payload: json!({
                "role": "user",
                "text": "<system-reminder>check</system-reminder>",
                "meta": true,
            }),
            turn_id: None,
        });
        watch.observe(&msg_stopping("child-2", "checked", "end_turn"));
        assert_eq!(finished(&meta).unwrap().final_text.as_deref(), Some("checked"));
    }

    #[test]
    fn a_child_ending_before_the_follow_up_lands_returns_no_stale_answer() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_follow_up("child-1", "say pong");
        watch.observe(&msg_stopping("child-1", "Received.", "end_turn"));
        watch.observe(&ended("child-1"));
        assert_eq!(finished(&h).unwrap().final_text, None);
    }

    #[test]
    fn a_roster_sighting_marks_the_child_alive_without_counting_as_activity() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_follow_up("child-1", "run the build");
        watch.note_alive(&["some-other-session"]);
        assert!(!h.snapshot().unwrap().process_alive(Instant::now()));
        watch.note_alive(&["child-1"]);
        let snap = h.snapshot().unwrap();
        assert!(snap.process_alive(Instant::now()));
        assert!(!snap.saw_events(), "being listed alive is not activity");
        assert!(!snap.process_alive(Instant::now() + ALIVE_FRESH), "a stale sighting expires");
    }

    #[test]
    fn a_transcript_entry_held_back_by_a_pending_follow_up_still_counts_as_events() {
        let watch = Arc::new(ChildWatch::default());
        let h = watch.register_follow_up("child-1", "run the build");
        assert!(!h.snapshot().unwrap().saw_events());
        watch.observe(&msg("child-1", "assistant", "still on the earlier turn"));
        let snap = h.snapshot().unwrap();
        assert!(snap.final_text.is_none(), "the earlier turn's text is not this turn's");
        assert!(snap.saw_events());
    }

    #[test]
    fn snippet_folds_whitespace_and_truncates() {
        assert_eq!(snippet("a  b\n\nc", 100), "a b c");
        assert_eq!(snippet("abcdef", 3), "abc…");
    }
}
