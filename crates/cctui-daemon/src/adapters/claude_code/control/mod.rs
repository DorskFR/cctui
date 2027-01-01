//! Driver for the `claude daemon` control-socket adapter path.
//!
//! Polls `list` every `poll_interval`, diffs against the previous roster
//! to emit `SessionStarted` / `SessionEnded`, and merges identity fields
//! from `~/.claude/jobs/<short>/state.json` to produce `Status` events.
//!
//! Per-session `subscribe` streams and the transcript tail land in
//! Phase 3 — `list` already gives us state/tempo/detail at the
//! 2s poll cadence.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context;
use cctui_proto::adapter::{
    AdapterCommand, AdapterEvent, EndReason, JobShort, PurgeKept, PurgeOutcome, RemoveInitiator,
    SessionMeta,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use super::backfill::{self, BackfillConfig, CursorFile, default_cursor_path};
use super::discovery::Discovery;
use super::dispatch_done::{self, DispatchDoneTracker};
use super::kickstart::Kickstarter;
use super::launch::{self, JobIds, LaunchArgs};
use super::spawn_watchdog::SpawnWatchdog;
use super::state::{StateJson, default_jobs_root};
use super::transcript::{self, OffsetStore, default_projects_root};
use super::{SessionMap, purge, socket};
use crate::adapter_runtime::{CommandOutcome, Handled, Interrupter, PurgeOrder, SessionDriver};

mod boot_grace;
mod conversation;
mod delivered;
mod deny_memory;
mod diagnose;
mod file_watch;
mod first_context;
mod hookless_turn;
#[cfg(test)]
mod lane_tests;
mod lanes;
mod liveness;
mod open_asks;
mod open_calls;
mod peer_queue;
mod removal;
mod reply;
mod reseed;
mod screen_ask;
#[cfg(test)]
mod screen_ask_tests;
mod settings;
mod snapshot;
mod spawn;
mod start_question;
mod stuck_turn;
mod subagents;
mod tail;
mod tasks;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trust_tests;
mod voice;
mod waiting_replies;

use peer_queue::PeerTurn;
use settings::{BG_ISOLATION_ENV, agent_relay_config, build_session_context, with_bg_isolation};
#[cfg(test)]
pub(super) use settings::{ConfigRootOverride, HookSettingsError};
pub(super) use settings::{HookPosture, LaunchFlags, freedom, with_daemon_path};
pub use settings::{forget_session_file, stage_mid_chat_files};

/// How often a session with a text watcher has its transcript tailed
/// between polls.
const WATCHED_TAIL_INTERVAL: Duration = Duration::from_millis(200);
/// How long after a message the answer is looked for that often.
const ANSWER_AWAITED: Duration = Duration::from_mins(5);

/// Config knobs read from `adapters_enabled.config`.
#[derive(Debug, Clone)]
pub struct DriverConfig {
    pub poll_interval: Duration,
    pub jobs_root: PathBuf,
    pub projects_root: PathBuf,
    /// Override the discovery base for tests / non-standard layouts.
    pub discovery: Discovery,
    /// Where to persist transcript-tail offsets. `None` — the default — keeps
    /// them in memory only: a persisted offset can outrun the events it covers
    /// if the WS drops between the tail and the send, and those events would
    /// then never be re-read. Server-side dedupe makes the re-tail from 0 that
    /// this costs us idempotent. Tests set a path to exercise the file I/O.
    pub offsets_path: Option<PathBuf>,
    /// Optional override for the backfill cursor path. `None` uses the
    /// default `$XDG_CONFIG_HOME/cctui/backfill.json`.
    pub backfill_cursor_path: Option<PathBuf>,
    /// Where turns from other sessions wait for their target, and beside it the
    /// messages a stopping daemon leaves. `None` keeps them in memory only.
    pub peer_queue_path: Option<PathBuf>,
    /// Skip the startup backfill pass. Default: false (backfill runs).
    pub skip_backfill: bool,
    /// Binary used for the `claude rm <short>` removal invoked by
    /// [`AdapterCommand::Remove`]. Defaults to `claude` (resolved on `PATH`).
    pub claude_bin: String,
    /// Local socket the `AskUserQuestion` hook delivers to. Shared
    /// with the listener spawned in [`super::ClaudeCodeAdapter::start`] so the
    /// injected `--settings` hook command targets the same path the daemon
    /// binds.
    pub hook_socket_path: PathBuf,
    /// Whether this driver may boot and supervise the on-demand `claude
    /// daemon` at all — install/start/cycle the OS user service, or spawn
    /// `claude daemon run` as a direct child. Tests set false so neither the
    /// real user service manager nor a real claude process is ever reached.
    pub supervise_daemon: bool,
    /// What was deleted here for good, see [`super::purge`].
    pub purge_ledger: PathBuf,
}

impl Default for DriverConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(2),
            jobs_root: default_jobs_root(),
            projects_root: default_projects_root(),
            discovery: Discovery::for_current_user(),
            offsets_path: None,
            backfill_cursor_path: None,
            peer_queue_path: default_peer_queue_path(),
            skip_backfill: false,
            claude_bin: "claude".to_string(),
            hook_socket_path: super::resolve_legacy_socket_path(&serde_json::Value::Null),
            supervise_daemon: true,
            purge_ledger: super::purge::default_ledger(),
        }
    }
}

/// Unit tests never touch the developer's real state file.
fn default_peer_queue_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    dirs::config_dir().map(|d| d.join("cctui").join("peer-queue.json"))
}

/// Machine-local override for `supervise_daemon`. The `adapters_enabled.config`
/// key is server-side state an operator standing at the machine cannot reach,
/// so the machine that owns the claude daemon gets the last word.
const SUPERVISE_ENV: &str = "CCTUI_CLAUDE_SUPERVISE_DAEMON";

/// `0`/`false`/`no`/`off` disable supervision, `1`/`true`/`yes`/`on` force it
/// on; anything else (including unset and empty) leaves the config alone.
fn supervise_env_override(raw: Option<&str>) -> Option<bool> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "no" | "off" => Some(false),
        "1" | "true" | "yes" | "on" => Some(true),
        "" => None,
        other => {
            tracing::warn!(value = other, var = SUPERVISE_ENV, "ignoring unparseable override");
            None
        }
    }
}

impl DriverConfig {
    pub fn from_value(v: &serde_json::Value) -> Self {
        let mut cfg = Self::default();
        if let Some(ms) = v.get("poll_interval_ms").and_then(serde_json::Value::as_u64) {
            cfg.poll_interval = Duration::from_millis(ms);
        }
        if let Some(p) = v.get("jobs_root").and_then(serde_json::Value::as_str) {
            cfg.jobs_root = PathBuf::from(p);
        }
        if let Some(p) = v.get("projects_root").and_then(serde_json::Value::as_str) {
            cfg.projects_root = PathBuf::from(p);
        }
        if let Some(p) = v.get("discovery_base").and_then(serde_json::Value::as_str) {
            cfg.discovery = Discovery::with_base(PathBuf::from(p));
        }
        if let Some(p) = v.get("offsets_path").and_then(serde_json::Value::as_str) {
            cfg.offsets_path = Some(PathBuf::from(p));
        }
        if let Some(p) = v.get("backfill_cursor_path").and_then(serde_json::Value::as_str) {
            cfg.backfill_cursor_path = Some(PathBuf::from(p));
        }
        if let Some(p) = v.get("purge_ledger").and_then(serde_json::Value::as_str) {
            cfg.purge_ledger = PathBuf::from(p);
        }
        if let Some(b) = v.get("skip_backfill").and_then(serde_json::Value::as_bool) {
            cfg.skip_backfill = b;
        }
        if let Some(s) = v.get("claude_bin").and_then(serde_json::Value::as_str) {
            cfg.claude_bin = s.to_string();
        }
        if let Some(b) = v.get("supervise_daemon").and_then(serde_json::Value::as_bool) {
            cfg.supervise_daemon = b;
        }
        if let Some(b) = supervise_env_override(std::env::var(SUPERVISE_ENV).ok().as_deref()) {
            cfg.supervise_daemon = b;
        }
        cfg.hook_socket_path = super::resolve_legacy_socket_path(v);
        cfg
    }
}

/// The `source` every cctui dispatch stamps on its jobs. An absent source is
/// treated as ours (older claude builds omit the field).
pub(super) const FLEET_SOURCE: &str = "fleet";

const SPARE_SOURCE: &str = "spare";

/// How many times one `claude rm` target may be retried while clearing the
/// occupants of its worktree.
const MAX_REMOVE_ATTEMPTS: u8 = 3;

/// The `list` op returns `{ok: true, op: "list", jobs: [LiveSnapshot]}`.
#[derive(Debug, Deserialize)]
struct ListResponse {
    #[serde(default)]
    jobs: Vec<LiveSnapshot>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct LiveSnapshot {
    pub short: String,
    #[serde(default)]
    pub pid: Option<i32>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default, alias = "sessionId")]
    pub session_id_camel: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub tempo: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    /// Set by the claude daemon when the worker is awaiting a decision; for a
    /// tool-permission prompt it reads e.g. `"approve Bash: touch /tmp/x"`.
    /// Empty/absent when nothing is pending.
    #[serde(default)]
    pub needs: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub intent: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub dying: bool,
    /// Claude's per-session "process gone" flag. When the worker
    /// process exits while still listed (e.g. it died while the supervisor was
    /// down — "process gone while supervisor down"), claude keeps the entry in
    /// `daemon list` but marks it dead. We have no live known-dead sample of
    /// the exact wire shape, so we parse DEFENSIVELY: a boolean `gone`/`dead`
    /// flag, OR an explicit `alive: false`, OR a terminal `status` string
    /// (`gone`/`exited`/`dead`). `is_dead()` folds them together.
    #[serde(default)]
    pub gone: bool,
    #[serde(default)]
    pub dead: bool,
    /// Defensive: some builds may report liveness positively. `Some(false)`
    /// means dead; `None`/`Some(true)` mean "no signal / alive".
    #[serde(default)]
    pub alive: Option<bool>,
    /// Defensive: a free-form lifecycle string distinct from `state`/`tempo`.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, alias = "cliVersion")]
    pub cli_version: Option<String>,
    /// Epoch milliseconds at which the supervisor (re)started this worker.
    #[serde(default, alias = "startedAt")]
    pub started_at: Option<i64>,
    /// Counts Claude Code's own restarts of the worker, which keep `started_at`.
    #[serde(default)]
    pub attempt: Option<i64>,
}

impl LiveSnapshot {
    fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref().or(self.session_id_camel.as_deref())
    }

    /// Skip dying workers and the daemon's pre-warmed spares, which are not
    /// sessions anyone drives.
    fn is_user_visible(&self) -> bool {
        !self.dying && !self.is_spare()
    }

    /// Dispatched by someone other than cctui — a human's `claude --bg`, a
    /// spare, a shell session. Registered and driveable like any other, but no
    /// automatic path of ours may attach to, kill or `claude rm` it.
    fn is_foreign(&self) -> bool {
        self.source.as_deref().is_some_and(|s| s != FLEET_SOURCE)
    }

    fn is_spare(&self) -> bool {
        self.source.as_deref() == Some(SPARE_SOURCE)
    }

    /// A `failed` worker counts as exited: a launch Claude Code refuses at
    /// startup lands there with the reason in `detail`.
    fn canary_view(&self) -> super::canary::Observed {
        super::canary::Observed {
            short: self.short.clone(),
            exited: self.is_dead() || self.state.as_deref() == Some("failed"),
            detail: self.detail.clone().filter(|d| !d.trim().is_empty()),
            started_at_ms: self.started_at,
            asks: false,
        }
    }

    /// Whether claude reports this still-listed session as dead / "process
    /// gone". Parsed DEFENSIVELY across the plausible wire shapes:
    ///   - boolean `gone` / `dead` flags,
    ///   - `alive: false`,
    ///   - a terminal `status`/`state`/`tempo` string
    ///     (`gone`/`exited`/`dead`/`process gone`),
    ///   - a `detail` that CONTAINS `process gone` — the live wire shape we
    ///     actually observed is `state:"failed"`, `tempo:"idle"`,
    ///     `detail:"process gone while supervisor was down"`. None of
    ///     those fields exact-match a terminal token, so the session would
    ///     otherwise linger showing that detail with a non-terminal status.
    ///
    /// `dying` is handled separately (it filters the session out entirely), so
    /// it is intentionally NOT folded in here.
    fn is_dead(&self) -> bool {
        const TERMINAL: &[&str] = &["gone", "exited", "dead", "process gone"];
        let terminal_str = |o: &Option<String>| {
            o.as_deref().is_some_and(|s| {
                let s = s.trim().to_ascii_lowercase();
                TERMINAL.contains(&s.as_str())
            })
        };
        // The "process gone" phrase arrives wrapped in a longer sentence in the
        // `detail` field (e.g. "process gone while supervisor was down"), so we
        // match it as a substring rather than an exact token.
        let detail_gone =
            self.detail.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains("process gone"));
        self.gone
            || self.dead
            || self.alive == Some(false)
            || detail_gone
            || terminal_str(&self.status)
            || terminal_str(&self.state)
            || terminal_str(&self.tempo)
    }
}

/// Spawn-time `(model, effort)` pair remembered per worker `short`.
type SpawnModelEffort = (Option<String>, Option<String>);

type ForkParents = Arc<Mutex<HashMap<String, (String, &'static str)>>>;

/// `claude rm` runs one at a time: an occupied worktree is resolved by
/// removing its occupant, which must not race that occupant's own removal.
const CONCURRENT_REMOVALS: usize = 1;

/// How long after a reply op its turn id keeps landing on the session's user
/// events. Claude emits the re-encodings within seconds; anything later is a
/// different turn, most likely typed into the native TUI.
const TURN_ID_WINDOW: Duration = Duration::from_mins(1);

/// How long a reply's own text is waited for: Claude writes a message down when
/// it takes it, which for one queued behind a long turn is late.
const TURN_TEXT_WINDOW: Duration = Duration::from_hours(1);

/// Replies per session whose text is waited for.
const MAX_PENDING_TURNS: usize = 16;

#[derive(Clone, Copy)]
struct PendingTurn {
    id: uuid::Uuid,
    at: Instant,
    text: Option<delivered::Fingerprint>,
    /// When its text was first read back.
    read: Option<Instant>,
}

impl PendingTurn {
    /// The same words typed into the native TUI later on are another turn.
    fn awaits(&self, text: delivered::Fingerprint) -> bool {
        self.text.is_some_and(|own| own.same(text))
            && self.at.elapsed() <= TURN_TEXT_WINDOW
            && self.read.is_none_or(|read| read.elapsed() <= TURN_ID_WINDOW)
    }
}

/// A prepared spawn/fork `dispatch` request whose control-socket round-trip
/// is awaited outside the run loop, so a slow or silent claude daemon can't
/// wedge polling and every later command for the adapter.
pub struct DeferredDispatch {
    sock: PathBuf,
    req: serde_json::Value,
    short: String,
    what: String,
    session_id: String,
    gate: Option<crate::preflight::Preflight>,
    /// `None` skips the post-dispatch confirmation: the dispatch reply alone
    /// becomes the ack, which is what tests against a fake daemon want.
    watchdog: Option<SpawnWatchdog>,
}

/// ESC into the worker's PTY straight from the shared roster. No kickstart
/// wait: with no live claude daemon there is no turn to stop.
pub(super) struct ControlInterrupter {
    discovery: Discovery,
    roster: super::roster::SessionRoster,
    pending_asks: super::PendingAsks,
    events: mpsc::Sender<AdapterEvent>,
}

#[async_trait::async_trait]
impl Interrupter for ControlInterrupter {
    async fn interrupt(&self, local_id: &str, _command_ids: &[uuid::Uuid]) -> CommandOutcome {
        let short = self
            .roster
            .get(local_id)
            .ok_or_else(|| anyhow::anyhow!("unknown session {local_id}"))?;
        let sock = self
            .discovery
            .locate_live()
            .await
            .ok_or_else(|| anyhow::anyhow!("no claude daemon running, nothing to interrupt"))?;
        socket::attach_interrupt(&sock, &short).await?;
        tracing::info!(%short, "interrupted in-flight turn via attach+ESC");
        drop_stale_ask(&self.pending_asks, &self.events, local_id).await;
        Ok(Handled::Done)
    }
}

/// The ESC or the worker's death took the form down, and no `resolved` hook
/// fires for it: forget it so deferred peer turns flow again.
async fn drop_stale_ask(
    pending_asks: &super::PendingAsks,
    events: &mpsc::Sender<AdapterEvent>,
    local_id: &str,
) {
    if !pending_asks.lock().is_ok_and(|mut m| m.remove(local_id).is_some()) {
        return;
    }
    let _ = events.send(AdapterEvent::AskResolved { local_id: local_id.to_owned() }).await;
    let _ = events.send(AdapterEvent::PlanResolved { local_id: local_id.to_owned() }).await;
}

pub struct Driver {
    /// Every path of a test's driver lies in here.
    #[cfg(test)]
    test_dir: Option<tempfile::TempDir>,
    cfg: DriverConfig,
    events: mpsc::Sender<AdapterEvent>,
    /// Inbound: commands routed from server → daemon → adapter.
    commands: mpsc::Receiver<AdapterCommand>,
    shutdown: CancellationToken,
    roster: HashSet<String>,
    last_status: HashMap<String, StatusSnapshot>,
    /// Workers reported as blocked by the folder-trust dialog.
    trust_told: std::collections::HashSet<String>,
    /// Shorts re-announced on a connect edge whose next Status goes out even
    /// if unchanged: the one `last_status` remembers may have died with the
    /// previous connection.
    status_resend: HashSet<String>,
    /// Per `local_id`, the last turn end read from a hookless worker's transcript.
    hookless_turn_ends: HashMap<String, String>,
    transcript_reads: HashMap<String, Option<hookless_turn::TranscriptRead>>,
    /// Shorts claude reports dead-but-still-listed. Once we emit the
    /// dead transition (hibernated or `SessionEnded`) we record the short here
    /// and suppress further live-status emits for it, so the still-present
    /// roster entry can't re-emit a non-terminal Status and re-green the dot
    /// (daemon-side sticky, mirroring the server's sticky terminal status).
    /// Cleared when the worker revives (reports alive again) or drops
    /// off the roster.
    dead_shorts: HashSet<String>,
    liveness: liveness::Liveness,
    boot_grace: boot_grace::BootGrace,
    /// Shorts the last `list` reported with a non-fleet `source`. No automatic
    /// path may attach to, kill or `claude rm` one of these.
    foreign_shorts: HashSet<String>,
    /// Whether any of those is a session a human drives (a spare is not), which
    /// vetoes the version gate's `daemon stop --any`.
    native_live: bool,
    /// Shared `session_id → stable local_id` map. Populated as transcripts are
    /// pinned (incl. across `/clear` rotations) and read by the ask-hook
    /// listener so a hook's live `session_id` resolves to the `local_id` the
    /// server keys on.
    session_to_local: SessionMap,
    /// Reverse lookup: `local_id` (`session_id`) → worker `short`. Built
    /// from list snapshots so command dispatch can target the right
    /// worker even though the server identifies sessions by their
    /// `session_id`. Shared with the pty-watch pump, which resolves shorts
    /// off the command path.
    short_by_session: super::roster::SessionRoster,
    /// Per-session transcript byte offsets, persisted across daemon
    /// restarts to avoid replay.
    offsets: OffsetStore,
    /// Cache: short → (cwd, `session_id`) so we can locate the transcript
    /// without re-reading `state.json` on every tick.
    transcript_locations: HashMap<String, TranscriptLocation>,
    /// The conversation each running worker is in, by short, as the CLI registered it. Read
    /// once per poll.
    registered: HashMap<String, super::session_registry::Registered>,
    /// The worker start whose restart mode [`Self::keep_restart_mode`] last looked at.
    mode_seen_at: HashMap<String, (Option<i64>, Option<i64>)>,
    files: file_watch::FileWatch,
    /// When each session last got a message: its answer is waited for.
    spoken_to: HashMap<String, Instant>,
    /// Task-tool subagents currently tracked, keyed by `agentId`.
    /// Observe-only nested sessions discovered by scanning each parent's
    /// `subagents/` transcript directory.
    subagents: HashMap<String, SubagentState>,
    /// `agentId`s already ended (via quiescence). Prevents a finished
    /// subagent's still-present transcript from being rediscovered and
    /// re-announced on the next poll.
    ended_subagents: HashSet<String>,
    /// The last of them, told again on every new connection: the old one may
    /// have been dead when they ended.
    last_ended_subagents: VecDeque<String>,
    /// Self-heals the on-demand `claude daemon`: when the control socket is
    /// missing (idle shutdown, sleep, teardown) this boots it via `claude
    /// agents --json` so polling/dispatch stop failing with "no claude daemon
    /// socket present".
    kickstarter: Kickstarter,
    /// Cycles the claude daemon when a CLI auto-update left it on an older
    /// version, but only while no worker is running.
    version_gate: super::version_gate::VersionGate,
    /// Holds a persistent headless `attach` open per live session so the
    /// dispatched worker actually wakes (focus-in seed) and is kept off the
    /// 60s idle-retire path. Without this, dispatched/replied sessions sit in
    /// limbo until a human opens them in `claude agents`.
    attach: super::attach::AttachManager,
    /// Tool-permission prompts currently pending, keyed by worker `short`.
    /// Derived from the snapshot's `tempo:"blocked"`/`needs` signal:
    /// a fresh/changed `needs` emits a `PermissionRequest`, and clearing it
    /// emits `PermissionResolved`. Dedups so a still-pending prompt isn't
    /// re-emitted on every poll.
    pending_perms: HashMap<String, PendingPerm>,
    /// When to say which questions of a session are open, by short.
    open_asks_due: HashMap<String, Instant>,
    /// Transcript size per worker when it was first seen while the
    /// folder-trust dialog could still appear. Growth past it means a prompt
    /// ran, so the session is past its startup.
    trust_baseline: HashMap<String, u64>,
    start_questions: start_question::Watch,
    screen_asks: screen_ask::Watch,
    /// Monotonic counter minting synthesized permission `request_id`s. Claude's
    /// control socket exposes no id for an interactive prompt (the `needs`
    /// string is all we get), so we mint our own purely as a correlation token
    /// the server/clients echo back; the answer is keyed on the worker `short`.
    /// It starts at the clock: an open page may still show a card of the daemon
    /// before this one, whose id must not come again for another prompt.
    perm_seq: u64,
    /// Sessions with an `AskUserQuestion` form currently up in the PTY,
    /// maintained by the ask-hook listener. A `reply` injected while
    /// the form is up would just confirm the highlighted option — the reply
    /// path dismisses the form (attach+ESC) first so the user's actual text is
    /// what claude receives.
    pending_asks: super::PendingAsks,
    /// Tool-permission `PreToolUse` hooks currently parked in the ask-hook
    /// listener, long-polling for a human's decision. Keyed by the
    /// session's stable `local_id`. The `PermissionResponse` handler resolves
    /// the matching entry — handing the decision straight back to the blocked
    /// hook (which returns an `allow`/`deny` decision to Claude Code) — instead
    /// of attaching + injecting `1\r`/ESC keystrokes. The keystroke path is kept
    /// only as the fallback for when no hook is registered (hook timed out, or
    /// a prompt that surfaced via the legacy `tempo:"blocked"` signal).
    pending_perm_hooks: super::PendingPermHooks,
    /// When the last periodic divergence check ran. At idle
    /// it's a no-op; it re-sends a bounded window only when a session's offset
    /// has run ahead of the server's mark (see [`Driver::reconcile_tail`]).
    last_reconcile: Instant,
    /// Set when the control socket vanished (roster flushed) so the next
    /// successful poll triggers an immediate reconciliation re-tail rather
    /// than waiting for the periodic cycle.
    churned: bool,
    /// Best-known server transcript high-water mark per `offset_key`.
    /// Seeded by the server's `ResumeMarks` on connect and advanced as the
    /// forward tail emits, so the periodic pass only re-sends on real
    /// divergence (local offset ahead of what the server holds).
    server_marks: HashMap<String, u64>,
    /// Transcript marks the server itself reported (`ResumeMarks` on connect,
    /// `TranscriptAck` as each mark lands), never advanced by our own emits:
    /// the only proof of what it stored.
    acked_marks: HashMap<String, u64>,
    /// Spawn-time `--model`/`--effort` remembered per worker `short`.
    /// Used as a fallback for the Status event when `state.json` isn't on disk
    /// yet (freshly spawned) or transiently absent (`/clear` rotation), so the
    /// session list still shows the model/effort we launched the worker with.
    /// `Mutex` because `spawn` takes `&self` while the poll loop holds `&mut self`.
    spawn_model_effort: std::sync::Mutex<HashMap<String, SpawnModelEffort>>,
    /// The replies injected into each session, the latest last. A user event
    /// takes the id of the reply whose text it has. Claude re-encodes one
    /// injected turn as several transcript lines, so any other user event
    /// inside [`TURN_ID_WINDOW`] takes the latest id; past the window a turn
    /// typed straight into the native TUI would otherwise inherit it.
    /// `Mutex` because the reply path takes `&self` while the poll loop holds
    /// `&mut self`.
    pending_turns: std::sync::Mutex<HashMap<String, Vec<PendingTurn>>>,
    /// Peer turns that arrived while an ask form was up, delivered by the poll
    /// once the form is gone so they never decline it, and turns whose worker
    /// did not start.
    deferred_peer: peer_queue::PeerQueue,
    waiting_replies: Arc<waiting_replies::WaitingReplies>,
    /// Fingerprints of text this daemon delivered per session, so a transcript
    /// user line it wrote is never mistaken for harness-injected text.
    delivered: Arc<delivered::Delivered>,
    voice: Arc<voice::VoiceClocks>,
    /// Parent session id remembered per freshly-forked child `short`.
    /// `fork` dispatches a new worker but the `SessionStarted` for it is emitted
    /// later by the poll loop when the short first appears in the roster — that
    /// path has no idea it was a fork, so we stash the parent here and the
    /// roster-discovery emit reads it to set `SessionMeta::parent_local_id` (the
    /// link the server resolves into `parent_id`). `Mutex` for the same reason as
    /// `spawn_model_effort`.
    fork_parent_by_short: ForkParents,
    /// The `SessionStarted` last emitted per listed short (`local_id`, meta),
    /// replayed on every connect edge. A registration lost with a dropped WS
    /// otherwise never reaches the server again: the short stays in `roster`,
    /// so roster discovery never re-announces it, and the session works for
    /// hours with no row (404, every usage frame an FK error).
    announced_meta: std::sync::Mutex<HashMap<String, (String, SessionMeta)>>,
    /// Until when no transcript is read, unless the server's resume marks come
    /// first (see [`MARKS_GRACE`]).
    marks_awaited: Option<Instant>,
    /// Until when the messages of the daemon before wait for a poll that succeeds.
    left_until: Instant,
    /// Connect edges from the supervisor (see [`Self::with_connected`]).
    connected: Option<tokio::sync::broadcast::Receiver<()>>,
    /// Authenticated server client + machine key for the launch-time gateway-env
    /// pull. Every worker (re)launch resolves the session's account
    /// env here from the server's durable `sessions.account_id` binding, so
    /// routing survives a daemon / claude-daemon restart and session-id rotation
    /// instead of depending on env carried by the triggering command. `None` in
    /// tests / when no server is configured — the chokepoint then falls back to
    /// the pushed env hint.
    server: Option<crate::client::ServerClient>,
    machine_key: Option<String>,
    /// Session folders can block `open()`, so their git metadata is never
    /// read on the poll.
    git_meta: crate::git::GitMetaCache,
    /// Turn-complete watcher for the one session `maybe_dispatch_on_start`
    /// launched: writes `<jobs_root>/<short>/dispatch_done` once
    /// that session has been busy and then settles idle, so the worker
    /// entrypoint can wind the pod down instead of idling to the Job
    /// deadline. `None` on normal (non-dispatched) daemons — interactive
    /// sessions never get a marker. `Mutex` because it's armed from
    /// `maybe_dispatch_on_start` (`&self`).
    dispatch_done: std::sync::Mutex<Option<DispatchDoneTracker>>,
    stuck_turn: std::sync::Mutex<Option<super::stuck_turn::StuckTurnWatchdog>>,
    /// Last ask/permission/plan hook delivery per `local_id`, maintained by
    /// the ask-hook listener. Read by the diagnose aggregation.
    hook_log: super::HookLog,
    /// When each short was last seen in a `list` snapshot — the observation
    /// timestamp behind the diagnose report's effective-state fact.
    last_status_at: HashMap<String, std::time::SystemTime>,
    /// Kind + time of the last event parsed out of each transcript tail,
    /// keyed by `offset_key`.
    last_parsed: HashMap<String, (String, std::time::SystemTime)>,
    /// Permission posture (`default`/`auto`/`yolo`/`whip`) recorded per
    /// worker `short` at spawn/fork time. `Mutex` for the same
    /// reason as `spawn_model_effort`.
    spawn_permission_mode: std::sync::Mutex<HashMap<String, String>>,
    auto_mode_watch: std::sync::Mutex<super::auto_mode::AutoModeWatch>,
    /// Read-only live-view PTY relay. Opens a fresh viewer attach per
    /// watched session while a browser has its terminal open, forwarding
    /// coalesced PTY bytes as `PtyChunk` events. Interior-mutable so the `&self`
    /// command path can start/stop viewers.
    pty_view: super::pty_view::PtyViewManager,
    last_reseed: Option<Instant>,
    reseeding: Option<tokio::task::JoinHandle<usize>>,
    pulls: reseed::PullClock,
    lanes: lanes::Lanes,
    removals: Arc<tokio::sync::Semaphore>,
    /// Task-list folder watch per worker `short`.
    task_watches: HashMap<String, tasks::TaskWatch>,
}

#[derive(Debug, Clone)]
struct PendingPerm {
    /// Synthesized id echoed back via `AdapterCommand::PermissionResponse`.
    request_id: String,
    /// Stable session `local_id` the request was emitted under.
    local_id: String,
    /// The request as it went up.
    asked: AdapterEvent,
    /// The raw `needs` string this request was emitted for. A change means a
    /// new prompt (the previous one resolved), so we re-emit.
    needs: String,
    /// When its keys were sent.
    answered: Option<std::time::Instant>,
    /// Raised because an answered `needs` stayed listed: another prompt with
    /// the same text, or a roster that lags behind.
    repeated: bool,
    /// Repeats in a row whose answer found no prompt on the screen.
    misses: u32,
}

/// How long the roster may still list a prompt that was answered.
const ANSWER_SETTLES: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 200 } else { 6000 });

/// How many consecutive idle polls end a subagent whose transcript closes on a
/// finished turn (~30s at the 2s default poll). Lifecycle end never arrives
/// over the control socket (subagents aren't `list` jobs), so quiescence is
/// the primary signal, with parent-session end as a backstop.
///
/// Quiescence alone is not enough: a subagent blocked in a long tool call (a
/// test suite, a `flock` wait) or a long thought writes nothing for minutes
/// while it is still working. Only a transcript whose last entry is a finished
/// assistant turn counts as done after this short window.
const SUBAGENT_IDLE_TICKS_TO_END: u32 = 15;

/// Backstop for a subagent whose transcript stops mid-turn while the model is
/// to answer: ~45 min at the 2s default poll, so a crashed subagent still ends.
const SUBAGENT_STALL_TICKS_TO_END: u32 = 1350;

/// The same for one that waits for a tool, which can run for hours: ~6 h. Once
/// it counts as over, its parent can be archived and the call is stopped.
const SUBAGENT_CALL_TICKS_TO_END: u32 = 10_800;

const ENDED_SUBAGENTS_TOLD_AGAIN: usize = 100;

/// How long a started driver leaves the transcripts alone while the server's
/// resume marks are missing.
///
/// They follow the frame that starts the driver, and without them every
/// transcript is read from its first byte. A server that holds no mark for this
/// machine sends none.
const MARKS_GRACE: Duration = Duration::from_secs(5);

/// Transcript bytes one live poll reads per session (see
/// [`transcript::tail_bounded`]). Far above a poll's normal growth, so live
/// streaming is unchanged; a backlog drains at this pace per 2s poll instead
/// of in one blocking burst.
const LIVE_TAIL_BUDGET: u64 = 256 * 1024;

/// The next supervisor connect edge, or never when there is no receiver.
async fn next_edge(
    rx: Option<&mut tokio::sync::broadcast::Receiver<()>>,
) -> Result<(), tokio::sync::broadcast::error::RecvError> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

#[derive(Debug, Clone)]
struct TranscriptLocation {
    path: PathBuf,
    local_id: String,
    /// Working directory of the parent session — reused as the subagents'
    /// `working_dir` and to locate their `subagents/` transcript dir.
    cwd: String,
    /// Key into the offset store. Stable across daemon restarts.
    offset_key: String,
}

#[derive(Debug, Clone)]
struct SubagentState {
    /// The parent session id (== parent's `local_id` / DB row id).
    parent_local_id: String,
    /// The subagent's own transcript, read to tell a finished turn from a
    /// quiet one.
    path: PathBuf,
    /// Consecutive polls during which the transcript did not grow.
    idle_ticks: u32,
    /// A new connection has not heard of it yet.
    reannounce: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StatusSnapshot {
    tempo: Option<String>,
    state: Option<String>,
    detail: Option<String>,
    name: Option<String>,
    activity: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    /// Who launched the live worker (`fleet`, `respawn`, …) and when, as the
    /// supervisor reports it. Auth recovery needs both to tell a worker the
    /// native daemon revived from one that is genuinely mid-turn.
    source: Option<String>,
    started_at: Option<i64>,
    version: Option<String>,
    /// An `AskUserQuestion` form is open on screen, read from `needs`: a
    /// hookless worker never reports it any other way.
    asking: bool,
}

/// Everything the launch chokepoint pulls from the server's durable binding for
/// a (re)launch: the gateway-routing `env`, the per-account `settings_json`
/// the daemon merges under its managed hook settings, and the user's
/// `whipStopPhrases` override.
#[derive(Debug, Default)]
pub(super) struct LaunchEnv {
    pub env: std::collections::BTreeMap<String, String>,
    pub settings: Option<serde_json::Value>,
    pub whip_phrases: Option<serde_json::Value>,
    /// Present only when the server says this session may spawn subagents; it
    /// gates whether the `CctuiAgent` MCP server is registered at all.
    pub spawn_capability: Option<cctui_proto::api::SpawnCapability>,
    /// Local mirrors of the owner's enabled plugin skills, passed as
    /// `--plugin-dir` so the worker loads them without touching the repo.
    pub plugin_dirs: Vec<String>,
    /// The tools of apps the person can lend to the session.
    pub lent: Vec<crate::lent_tool::LentTool>,
    /// Server-resolved memory notes, staged and announced through the preamble.
    pub context: Vec<cctui_proto::api::SessionContextItem>,
    /// Whether the server answered, which re-mints the session token.
    pub pulled: bool,
    /// The server's record of the session's launch policy; `None` when the
    /// pull did not happen or the server predates it.
    pub hook_policy: Option<cctui_proto::hook_policy::SessionHookPolicy>,
    /// The permission mode the server has stored, `None` likewise.
    pub permission_mode: Option<cctui_proto::adapter::PermissionMode>,
    /// The mode chosen for the session in cctui as the server has it, `None` likewise.
    pub chosen_mode: Option<cctui_proto::adapter::PermissionMode>,
    /// The effort and the model the server has stored, `None` likewise.
    pub effort: Option<String>,
    pub model: Option<String>,
}

/// Resolve a launch env into a full [`LaunchEnv`] from the server pull, shared
/// by the control/headless/oneshot drivers. Fail-closed refusal (account-bound
/// but missing/partial gateway env) surfaces as `Err`; an absent server degrades
/// to `hint`, and a failed pull to `hint` under the user's last known deny rules.
pub(super) async fn resolve_launch_env_for(
    server: Option<&crate::client::ServerClient>,
    machine_key: Option<&String>,
    local_id: &str,
    hint: &std::collections::BTreeMap<String, String>,
) -> anyhow::Result<LaunchEnv> {
    let (Some(server), Some(mk)) = (server, machine_key) else {
        let mut env = with_resume_guard(hint.clone());
        if let Some(server) = server {
            crate::childenv::with_web_origin(&mut env, server.base_url());
            crate::childenv::with_session_id(&mut env, local_id);
        }
        with_bg_isolation(&mut env, std::env::var(BG_ISOLATION_ENV).ok(), None);
        return Ok(LaunchEnv { env, ..Default::default() });
    };
    let span = crate::adapter_runtime::child_span!(
        "daemon.gateway_env",
        "resolve_launch_env_for",
        otel.kind = "client",
        session_id = %local_id,
    );
    match pull(server, mk, local_id).instrument(span).await {
        Ok(resp) => {
            if let Some(rules) = &resp.deny_rules {
                deny_memory::keep(rules);
            }
            let mut env = with_resume_guard(crate::adapters::gateway_env::launch_env_decision(
                "claude",
                local_id,
                &resp,
                hint,
                crate::adapters::gateway_env::CLAUDE_GATEWAY_KEYS,
            )?);
            crate::childenv::with_web_origin(&mut env, server.base_url());
            crate::childenv::with_session_id(&mut env, local_id);
            crate::plugins::export_env(&mut env, &resp.plugins);
            with_bg_isolation(
                &mut env,
                std::env::var(BG_ISOLATION_ENV).ok(),
                resp.settings.as_ref(),
            );
            let span = crate::adapter_runtime::child_span!("daemon.plugin_mirror", "plugin_dirs");
            let plugin_dirs =
                crate::plugins::plugin_dirs(server, &resp.plugins).instrument(span).await;
            Ok(LaunchEnv {
                env,
                settings: resp.settings,
                whip_phrases: resp.whip_phrases,
                spawn_capability: resp.spawn_capability,
                plugin_dirs,
                lent: crate::lent_tool::find(&resp.plugins),
                context: resp.context,
                pulled: true,
                hook_policy: resp.hook_policy,
                permission_mode: resp.permission_mode,
                chosen_mode: resp.chosen_mode,
                effort: resp.effort,
                model: resp.model,
            })
        }
        Err(e) => {
            crate::adapters::gateway_env::refuse_on_timeout("claude", local_id, &e)?;
            let rules = deny_memory::kept().map_err(|unread| {
                tracing::error!(%local_id, "gateway-env pull failed, and the kept deny rules: {unread:#}");
                DenyRulesUnread(format!("{e:#}"))
            })?;
            tracing::warn!(
                %local_id, deny_rules = rules.len(),
                "gateway-env pull failed; falling back to pushed env: {e:#}"
            );
            let settings = (!rules.is_empty()).then(|| json!({ "permissions": { "deny": rules } }));
            let mut env = with_resume_guard(hint.clone());
            crate::childenv::with_web_origin(&mut env, server.base_url());
            crate::childenv::with_session_id(&mut env, local_id);
            with_bg_isolation(&mut env, std::env::var(BG_ISOLATION_ENV).ok(), None);
            Ok(LaunchEnv { env, settings, ..Default::default() })
        }
    }
}

/// The user has deny rules, and neither the server nor the kept copy says which.
#[derive(Debug)]
pub(super) struct DenyRulesUnread(String);

impl std::fmt::Display for DenyRulesUnread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "your deny rules could not be read, neither from the server nor from this machine's \
             copy, so the session was not started without them. Try again. ({})",
            self.0
        )
    }
}

impl std::error::Error for DenyRulesUnread {}

const PULL_PAUSES: [Duration; 2] = [Duration::from_millis(300), Duration::from_secs(1)];

/// The launch pull, tried again over a short outage. One that ran out of time
/// has waited long enough.
async fn pull(
    server: &crate::client::ServerClient,
    machine_key: &str,
    local_id: &str,
) -> anyhow::Result<cctui_proto::api::GatewayEnvResponse> {
    for pause in PULL_PAUSES {
        match server.gateway_env(machine_key, local_id).await {
            Err(e) if !crate::adapters::gateway_env::is_timeout(&e) => {
                tracing::warn!(%local_id, "gateway-env pull failed, trying again: {e:#}");
                tokio::time::sleep(pause).await;
            }
            done => return done,
        }
    }
    server.gateway_env(machine_key, local_id).await
}

/// Bound what Claude Code's own supervisor may do when it respawns one of our
/// workers: no auto-continue, and a max age so the injected
/// `CLAUDE_CODE_RESUME_PROMPT` continuation is skipped too — unset or `0` there
/// means *no* bound, which is why it must be written explicitly. Caller-supplied
/// values win.
fn with_resume_guard(
    mut env: std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    for (key, value) in [
        ("CLAUDE_CODE_RESUME_INTERRUPTED_TURN", "0"),
        ("CLAUDE_CODE_RESUME_INTERRUPTED_TURN_MAX_AGE_MS", RESUME_INTERRUPTED_TURN_MAX_AGE_MS),
    ] {
        env.entry(key.to_owned()).or_insert_with(|| value.to_owned());
    }
    env
}

/// One minute: long enough that a worker restarted while a human watches can
/// still pick its turn up, short enough that a supervisor revive hours later
/// never re-sends a whole context.
const RESUME_INTERRUPTED_TURN_MAX_AGE_MS: &str = "60000";

/// A peer turn never touches an open ask form: it waits until the form resolves.
fn defers_for_ask(ask_up: bool, text: &str) -> bool {
    ask_up && crate::adapters::is_peer_envelope(text)
}

/// Parse `CCTUI_GATEWAY_RESEED_SECS` (positive integer seconds) or fall back to
/// one hour — comfortably under the server's default 12h token TTL.
fn reseed_interval_from(var: Option<String>) -> Duration {
    var.and_then(|v| v.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map_or(Duration::from_hours(1), Duration::from_secs)
}

/// Whether the gateway-env re-seed pass should run this poll: always on a
/// (re)attach, otherwise once `interval` has elapsed since the last pass (and
/// unconditionally on the very first pass).
fn reseed_due(last: Option<Instant>, interval: Duration, reattached: bool) -> bool {
    reattached || last.is_none_or(|t| t.elapsed() >= interval)
}

impl Driver {
    pub fn new(
        cfg: DriverConfig,
        events: mpsc::Sender<AdapterEvent>,
        commands: mpsc::Receiver<AdapterCommand>,
        shutdown: CancellationToken,
    ) -> Self {
        // Offsets are kept in-memory only in production: the
        // transcript-tail offset could otherwise advance + persist past
        // events that hadn't yet shipped over the WS, losing them on a
        // disconnect. With server-side idempotency on `stream_events`
        // we can safely re-tail from 0 on every adapter (re)start.
        // Tests still pass an explicit path so they can verify the file
        // I/O path itself.
        let offsets = cfg
            .offsets_path
            .clone()
            .map_or_else(|| OffsetStore::open(None), |p| OffsetStore::open(Some(p)));
        let deferred_peer = peer_queue::PeerQueue::open(cfg.peer_queue_path.clone());
        let beside = |path: &PathBuf| path.with_file_name(crate::replyledger::WAITING_REPLIES);
        let waiting_replies =
            waiting_replies::WaitingReplies::open(cfg.peer_queue_path.as_ref().map(beside));
        let kickstarter = Kickstarter::new(cfg.claude_bin.clone(), cfg.supervise_daemon);
        let version_gate = super::version_gate::VersionGate::new(cfg.claude_bin.clone());
        let attach = super::attach::AttachManager::new(cfg.discovery.clone(), shutdown.clone());
        let pty_view = super::pty_view::PtyViewManager::new(
            events.clone(),
            cfg.discovery.clone(),
            shutdown.clone(),
        );
        Self {
            #[cfg(test)]
            test_dir: None,
            cfg,
            events,
            commands,
            shutdown,
            roster: HashSet::new(),
            last_status: HashMap::new(),
            trust_told: std::collections::HashSet::new(),
            status_resend: HashSet::new(),
            hookless_turn_ends: HashMap::new(),
            transcript_reads: HashMap::new(),
            dead_shorts: HashSet::new(),
            liveness: liveness::Liveness::default(),
            boot_grace: boot_grace::BootGrace::default(),
            foreign_shorts: HashSet::new(),
            native_live: false,
            session_to_local: Arc::new(Mutex::new(HashMap::new())),
            offsets,
            transcript_locations: HashMap::new(),
            registered: HashMap::new(),
            mode_seen_at: HashMap::new(),
            files: file_watch::FileWatch::default(),
            spoken_to: HashMap::new(),
            short_by_session: super::roster::SessionRoster::default(),
            subagents: HashMap::new(),
            ended_subagents: HashSet::new(),
            last_ended_subagents: VecDeque::new(),
            kickstarter,
            version_gate,
            attach,
            pending_perms: HashMap::new(),
            open_asks_due: HashMap::new(),
            trust_baseline: HashMap::new(),
            start_questions: start_question::Watch::default(),
            screen_asks: screen_ask::Watch::default(),
            perm_seq: crate::adapters::now_ms(),
            pending_asks: super::PendingAsks::default(),
            pending_perm_hooks: super::PendingPermHooks::default(),
            last_reconcile: Instant::now(),
            churned: false,
            server_marks: HashMap::new(),
            acked_marks: HashMap::new(),
            spawn_model_effort: std::sync::Mutex::new(HashMap::new()),
            pending_turns: std::sync::Mutex::new(HashMap::new()),
            deferred_peer,
            waiting_replies: Arc::new(waiting_replies),
            delivered: Arc::default(),
            voice: Arc::default(),
            fork_parent_by_short: ForkParents::default(),
            announced_meta: std::sync::Mutex::new(HashMap::new()),
            marks_awaited: None,
            left_until: Instant::now() + Self::LEFT_WAITS,
            connected: None,
            server: None,
            machine_key: None,
            git_meta: crate::git::GitMetaCache::default(),
            dispatch_done: std::sync::Mutex::new(None),
            stuck_turn: std::sync::Mutex::new(None),
            hook_log: super::HookLog::default(),
            last_status_at: HashMap::new(),
            last_parsed: HashMap::new(),
            spawn_permission_mode: std::sync::Mutex::new(HashMap::new()),
            auto_mode_watch: std::sync::Mutex::default(),
            pty_view,
            last_reseed: None,
            reseeding: None,
            pulls: reseed::PullClock::default(),
            lanes: lanes::Lanes::default(),
            removals: Arc::new(tokio::sync::Semaphore::new(CONCURRENT_REMOVALS)),
            task_watches: HashMap::new(),
        }
    }

    /// Re-announce every live session on each supervisor connect edge.
    #[must_use]
    pub fn with_connected(mut self, connected: tokio::sync::broadcast::Receiver<()>) -> Self {
        self.connected = Some(connected);
        self
    }

    /// Attach the authenticated server client + machine key used by the
    /// launch-time gateway-env pull. Builder-style so the test
    /// constructor and any future caller can omit it.
    #[must_use]
    pub fn with_server(
        mut self,
        server: Option<crate::client::ServerClient>,
        machine_key: Option<String>,
    ) -> Self {
        self.server = server;
        self.machine_key = machine_key;
        self
    }

    /// How often the periodic reconciliation re-tail runs. Chosen
    /// in the 30–60s band: frequent enough that a dropped-send gap self-heals
    /// quickly, infrequent enough that the re-emitted (then deduped) volume is
    /// negligible next to the regular poll tail.
    const RECONCILE_INTERVAL: Duration = Duration::from_secs(45);

    /// Must stay well under the server's session-token TTL (default 12h) so a
    /// live worker's token is re-minted before it can expire.
    fn reseed_interval() -> Duration {
        reseed_interval_from(std::env::var("CCTUI_GATEWAY_RESEED_SECS").ok())
    }

    /// Clone handle to the shared `session_id → local_id` map, for the
    /// ask-hook listener to translate live `session_id`s.
    pub fn session_map(&self) -> SessionMap {
        self.session_to_local.clone()
    }

    /// Clone handle to the shared pending-ask set, for the ask-hook listener
    /// to maintain.
    pub fn pending_asks(&self) -> super::PendingAsks {
        self.pending_asks.clone()
    }

    /// Clone handle to the shared pending tool-permission hook map, for the
    /// ask-hook listener to register blocked `PreToolUse` hooks into.
    pub fn pending_perm_hooks(&self) -> super::PendingPermHooks {
        self.pending_perm_hooks.clone()
    }

    /// Clone handle to the shared hook-delivery log, for the ask-hook
    /// listener to maintain.
    pub fn hook_log(&self) -> super::HookLog {
        self.hook_log.clone()
    }

    pub(super) fn interrupter(&self) -> ControlInterrupter {
        ControlInterrupter {
            discovery: self.cfg.discovery.clone(),
            roster: self.short_by_session.clone(),
            pending_asks: self.pending_asks.clone(),
            events: self.events.clone(),
        }
    }

    /// Clone handles the pty-watch pump needs to serve a `WatchPty` without
    /// going through this driver's serial command loop.
    pub(super) fn pty_watch_pump(
        &self,
    ) -> (super::pty_view::PtyViewManager, super::roster::SessionRoster) {
        (self.pty_view.clone(), self.short_by_session.clone())
    }

    #[allow(clippy::cognitive_complexity)]
    pub async fn run(mut self) -> anyhow::Result<()> {
        self.refresh_managed_unit().await;
        // Dispatched-worker bring-up: if this daemon was launched as a
        // dispatched kube/docker worker, self-start its session before entering
        // the poll loop. Best-effort — never aborts `run`.
        self.maybe_dispatch_on_start().await;
        let mut tick = tokio::time::interval(self.cfg.poll_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut watched_tick = tokio::time::interval(WATCHED_TAIL_INTERVAL);
        watched_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        self.files = file_watch::FileWatch::open();
        let events = self.events.clone();
        let mut connected = self.connected.take();
        self.marks_awaited = connected.is_some().then(|| Instant::now() + MARKS_GRACE);
        let mut backfill = !self.cfg.skip_backfill;
        let mut waited = false;
        loop {
            if self.awaits_marks() {
                waited = true;
            } else {
                if std::mem::take(&mut waited) {
                    tick.reset_immediately();
                }
                if std::mem::take(&mut backfill) {
                    self.run_backfill().await;
                }
            }
            let watched = self.has_tail_to_hurry();
            tokio::select! {
                // Biased: the interval's first tick is ready immediately, so an
                // unbiased select can poll before a queued `ResumeMarks` is
                // applied — and a tail that starts with no marks restarts from
                // byte 0 and replays the whole transcript.
                biased;
                () = self.shutdown.cancelled() => {
                    self.leave_waiting().await;
                    self.flush_before_teardown().await;
                    return Ok(());
                }
                Some(done) = self.lanes.done_rx.recv() => self.finish_lane(&events, done).await,
                Some(cmd) = self.commands.recv() => {
                    if let Some(cmd) = self.waiting_replies.behind(cmd) {
                        self.route_command(&events, cmd).await;
                    }
                }
                edge = next_edge(connected.as_mut()), if connected.is_some() => {
                    // Lagged is an edge like any other; Closed only retires
                    // the arm (a closed receiver is ready forever).
                    if matches!(edge, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        connected = None;
                        continue;
                    }
                    self.reannounce_live().await;
                }
                _ = watched_tick.tick(), if watched => self.tail_hurried().await,
                _ = tick.tick() => {
                    let polled = self.poll_once().await;
                    if let Err(err) = &polled {
                        tracing::debug!(%err, "claude daemon poll failed (will retry)");
                    }
                    self.after_poll(&events, polled.is_ok()).await;
                    self.follow_files();
                    // Periodic reconciliation re-tail: catch up any
                    // transcript gap the forward-only tail left behind. Driven
                    // off the poll tick (rather than a second timer) so it
                    // can't race apply_snapshot's tail/offset updates.
                    if self.last_reconcile.elapsed() >= Self::RECONCILE_INTERVAL {
                        self.reconcile_tail(false).await;
                        self.maybe_cycle_stale_daemon().await;
                    }
                }
                // Last: files written without a pause must not keep the poll waiting.
                grown = self.files.grown() => {
                    self.tail_only(|short| grown.contains(short)).await;
                }
            }
        }
    }

    /// Whether no transcript may be read yet. Everything else goes on: the
    /// sessions are listed and commands are served.
    pub(super) fn awaits_marks(&self) -> bool {
        self.marks_awaited.is_some_and(|until| Instant::now() < until)
    }

    /// Shorts the claude daemon currently lists as live — the jobs backfill
    /// must NOT touch (see `backfill::run_once`). No live socket
    /// (true cold start, claude daemon down) means nothing is live and the
    /// pass may sweep everything, as before.
    async fn live_shorts(&self) -> std::collections::HashSet<String> {
        let Some(sock) = self.cfg.discovery.locate_live().await else {
            return std::collections::HashSet::new();
        };
        match socket::call::<ListResponse>(&sock, &json!({"proto": 1, "op": "list"})).await {
            Ok(resp) => resp.jobs.into_iter().map(|j| j.short).collect(),
            Err(err) => {
                tracing::debug!(%err, "backfill live-roster list failed; treating none live");
                std::collections::HashSet::new()
            }
        }
    }

    // Linear setup (config → cursor → live roster → one pass) plus outcome
    // logging; no nesting to split.
    #[allow(clippy::cognitive_complexity)]
    async fn run_backfill(&mut self) {
        let cfg = BackfillConfig {
            jobs_root: self.cfg.jobs_root.clone(),
            projects_root: self.cfg.projects_root.clone(),
            cursor_path: self.cfg.backfill_cursor_path.clone().or_else(default_cursor_path),
        };
        let mut cursor = cfg
            .cursor_path
            .clone()
            .map_or_else(CursorFile::open_default, |p| CursorFile::open(Some(p)));
        let live_shorts = self.live_shorts().await;
        match backfill::run_once(&cfg, &live_shorts, &self.events, &mut cursor, &mut self.offsets)
            .await
        {
            Ok(n) if n > 0 => {
                tracing::info!(backfilled = n, "claude-code backfill pass complete");
                self.offsets.flush();
            }
            Ok(_) => tracing::debug!("no historical sessions to backfill"),
            Err(err) => tracing::warn!(%err, "backfill pass failed"),
        }
    }

    async fn kill_session(
        &self,
        sock: &Path,
        local_id: &str,
        signal: Option<i32>,
    ) -> anyhow::Result<()> {
        let short = self.resolve_short(local_id)?;
        let mut req = json!({"proto":1,"op":"kill","short":short});
        if let Some(s) = signal {
            // Claude's control-socket `kill` op validates `signal`
            // against the string enum ["SIGTERM","SIGKILL"] (zod). A
            // numeric signal (e.g. the interrupt route's `15`) fails
            // that validation and the whole op is rejected silently. The
            // control socket exposes no in-place turn-interrupt op, so
            // the best we can do for a headless worker is terminate it;
            // map to the enum name the daemon accepts.
            req["signal"] = serde_json::Value::String(kill_signal_name(s).to_owned());
        }
        let resp = socket::one_shot(sock, &req).await?;
        tracing::debug!(?resp, %short, "kill ack");
        Ok(())
    }

    async fn answer_permission(
        &mut self,
        sock: &Path,
        local_id: &str,
        request_id: &str,
        allow: bool,
    ) -> anyhow::Result<()> {
        // No hook holds it ([`Self::answer_hook`]): it timed out, or the
        // prompt surfaced only via the legacy `tempo:"blocked"`/`needs`
        // signal). The control socket's `permission-response` op is a
        // no-op stub, so answer the way a human does — attach to the PTY
        // and inject `1`+Enter (approve) or ESC (deny). The keys answer
        // whatever prompt is on screen, so only the prompt this id was given
        // out for may get them: the card of a hook that died with an earlier
        // daemon, or of a prompt already answered, must not.
        let short = self.resolve_short(local_id)?;
        let asked = self.pending_perms.get(&short).filter(|p| p.request_id == request_id);
        if asked.is_some_and(|p| p.answered.is_some()) {
            self.say_not_pending(local_id, request_id).await;
            anyhow::bail!("permission {request_id} is answered already; no key was sent");
        }
        if let Some(needs) =
            asked.map(|p| p.needs.clone()).filter(|n| n.starts_with(screen_ask::NEEDS_PREFIX))
        {
            return self.answer_screen(sock, &short, (local_id, request_id), &needs, allow).await;
        }
        if asked.is_some_and(|p| p.repeated) && !socket::menu_is_open(sock, &short).await {
            self.note_answered(&short, false);
            self.close_card(local_id, request_id).await;
            self.say_not_pending(local_id, request_id).await;
            anyhow::bail!("{short} shows no prompt any more; no key was sent");
        }
        let on_screen = match asked {
            Some(p) => reply::still_needs(sock, &short, &p.needs).await,
            None => false,
        };
        if !on_screen {
            self.forget_permission(&short, local_id, request_id).await;
            self.say_not_pending(local_id, request_id).await;
            anyhow::bail!(
                "permission {request_id} is not the prompt {short} shows now; no key was sent"
            );
        }
        if let Err(e) = socket::attach_permission_response(sock, &short, allow).await {
            self.forget_permission(&short, local_id, request_id).await;
            return Err(e);
        }
        self.note_answered(&short, true);
        tracing::info!(%short, %request_id, allow, "answered permission prompt via attach (fallback)");
        Ok(())
    }

    /// Answers a question that was read off the screen, with a key only into that very question.
    async fn answer_screen(
        &mut self,
        sock: &Path,
        short: &str,
        (local_id, request_id): (&str, &str),
        needs: &str,
        allow: bool,
    ) -> anyhow::Result<()> {
        let pressed = match self.screen_asks.still_open(short, needs) {
            Some(ask) => screen_ask::answer(sock, short, &ask, allow).await,
            None => Ok(false),
        };
        self.screen_asks.answered(short);
        if !matches!(pressed, Ok(true)) {
            self.forget_permission(short, local_id, request_id).await;
            pressed?;
            self.say_not_pending(local_id, request_id).await;
            anyhow::bail!(
                "permission {request_id} is not the prompt {short} shows now; no key was sent"
            );
        }
        self.note_answered(short, true);
        tracing::info!(%short, %request_id, allow, "answered a permission dialog on the screen");
        Ok(())
    }

    /// Closes a card whose answer did not get through. If its prompt is still
    /// open, the next poll raises it again under a new id.
    async fn forget_permission(&mut self, short: &str, local_id: &str, request_id: &str) {
        if self.pending_perms.get(short).is_some_and(|p| p.request_id == request_id) {
            if self.pending_perms[short].repeated {
                self.note_answered(short, false);
            } else {
                self.pending_perms.remove(short);
            }
        }
        self.close_card(local_id, request_id).await;
    }

    async fn close_card(&self, local_id: &str, request_id: &str) {
        self.emit(AdapterEvent::PermissionResolved {
            local_id: local_id.to_owned(),
            request_id: request_id.to_owned(),
        })
        .await;
    }

    /// Whoever pressed a button hears that it reached nothing.
    async fn say_not_pending(&self, local_id: &str, request_id: &str) {
        self.emit(AdapterEvent::PermissionNotPending {
            local_id: local_id.to_owned(),
            request_id: request_id.to_owned(),
        })
        .await;
    }

    /// `typed` is false for a repeated card that got no key.
    fn note_answered(&mut self, short: &str, typed: bool) {
        if let Some(p) = self.pending_perms.get_mut(short) {
            p.answered = Some(std::time::Instant::now());
            p.misses = if typed { 0 } else { p.misses + 1 };
        }
    }

    fn pending_trust_short(&self, request_id: &str) -> Option<String> {
        self.pending_perms
            .iter()
            .find(|(_, p)| {
                p.request_id == request_id && p.needs.starts_with(super::trust_prompt::NEEDS_PREFIX)
            })
            .map(|(short, _)| short.clone())
    }

    /// What the open trust card of `short` asked for.
    fn asked_trust_scope(&self, short: &str) -> Option<super::trust_prompt::Scope> {
        let needs = &self.pending_perms.get(short)?.needs;
        super::trust_prompt::parse_needs(needs).map(|(scope, _)| scope)
    }

    /// Trust moves the dialog onto its accept option and confirms, so Claude
    /// Code records the trust itself. Cancel stops the worker and clears its
    /// job the way Remove does, so no later reply can revive it. Either acts
    /// on the dialog only while the session is still at its startup and a
    /// fresh repaint shows the dialog as the last thing drawn: otherwise Trust
    /// is refused without a key, and Cancel only stops the worker.
    async fn answer_trust(
        &mut self,
        sock: PathBuf,
        local_id: &str,
        short: String,
        allow: bool,
    ) -> CommandOutcome {
        let at_startup = self.trust_still_at_startup(&short);
        if !at_startup {
            self.attach.disarm_trust(&short);
        }
        if allow {
            anyhow::ensure!(
                at_startup,
                "session {short} is past its startup; not answering a folder-trust dialog"
            );
            let agreed = self.asked_trust_scope(&short).unwrap_or_default();
            let screen = socket::attach_trust_dialog(&sock, &short, Some(agreed)).await?;
            if screen != socket::TrustScreen::Dialog {
                self.attach.disarm_trust(&short);
                anyhow::bail!(
                    "the folder-trust dialog is no longer what {short} shows; no key was sent"
                );
            }
            tracing::info!(%short, %local_id, "accepted the folder-trust dialog");
            return Ok(Handled::Done);
        }
        let (remover, events, id) = (self.remover(), self.events.clone(), local_id.to_owned());
        self.run_in_lane(local_id, None, async move {
            let confirmed = at_startup
                && socket::attach_trust_dialog(&sock, &short, None)
                    .await
                    .is_ok_and(|s| s == socket::TrustScreen::Dialog);
            if !confirmed {
                remover.stop_worker(&sock, &short).await;
                tracing::warn!(%short, local_id = %id, "unconfirmed folder-trust card declined; worker stopped, job kept");
                return Ok(()).into();
            }
            let rm = remover.remove_job(&sock, &short, &id, RemoveInitiator::User).await;
            crate::configsweep::remove_session_files(&short);
            tracing::info!(%short, local_id = %id, ok = rm.is_ok(), "folder trust declined; job cleared");
            let reason = EndReason::Other { detail: super::trust_prompt::DECLINED.to_owned() };
            let _ = events.send(AdapterEvent::SessionEnded { local_id: id, reason }).await;
            rm.into()
        });
        Ok(Handled::Deferred)
    }

    fn remover(&self) -> removal::Remover {
        removal::Remover {
            claude_bin: self.cfg.claude_bin.clone(),
            foreign_shorts: self.foreign_shorts.clone(),
            events: self.events.clone(),
        }
    }

    fn launcher(&self) -> spawn::Launcher {
        spawn::Launcher {
            server: self.server.clone(),
            machine_key: self.machine_key.clone(),
            events: self.events.clone(),
            jobs_root: self.cfg.jobs_root.clone(),
            projects_root: self.cfg.projects_root.clone(),
            hook_socket_path: self.cfg.hook_socket_path.clone(),
            delivered: Arc::clone(&self.delivered),
            fork_parent_by_short: Arc::clone(&self.fork_parent_by_short),
            pulls: self.pulls.clone(),
        }
    }

    pub(super) fn enqueue_remove(
        &mut self,
        sock: PathBuf,
        local_id: &str,
        command_id: Option<uuid::Uuid>,
        initiator: RemoveInitiator,
    ) -> anyhow::Result<Handled> {
        let short = self.resolve_short_for_removal(local_id)?;
        if !Self::removal_allowed(&self.foreign_shorts, &short, initiator) {
            tracing::info!(
                %short, %local_id,
                "skipping automatic removal of a claude job cctui did not start"
            );
            return Ok(Handled::Done);
        }
        let (remover, removals, id) =
            (self.remover(), Arc::clone(&self.removals), local_id.to_owned());
        self.run_in_lane(local_id, command_id, async move {
            let _turn = removals.acquire().await;
            let rm = remover.remove_job(&sock, &short, &id, initiator).await;
            crate::configsweep::remove_session_files(&short);
            rm.into()
        });
        Ok(Handled::Deferred)
    }

    /// Nothing is stopped or deleted before every look at the files and the job
    /// says that the session may go.
    async fn enqueue_purge(&mut self, order: PurgeOrder) -> Result<(), PurgeKept> {
        let roots = purge::Roots::of(&self.cfg);
        if let purge::Look::Gone(outcome) = purge::look(&roots, &order, SystemTime::now())? {
            let (id, command) = (order.local_id, order.command_id);
            crate::adapter_runtime::report_purge(&self.events, id, command, outcome).await;
            return Ok(());
        }
        let short =
            self.resolve_short_for_removal(&order.local_id).map_err(|_| PurgeKept::BadId)?;
        if self.foreign_shorts.contains(&short) {
            return Err(PurgeKept::ForeignJob);
        }
        purge::own_job(&self.cfg.jobs_root, &short, &order.local_id)?;
        let sock = self.ensure_socket().await.map_err(|err| {
            tracing::warn!(%err, "purge: no claude daemon to end the worker");
            PurgeKept::Failed
        })?;
        let (remover, removals, events) =
            (self.remover(), Arc::clone(&self.removals), self.events.clone());
        let local_id = order.local_id.clone();
        self.run_in_lane(&local_id, None, async move {
            let _turn = removals.acquire().await;
            let (id, command) = (order.local_id.clone(), order.command_id);
            // The wait had no limit, and the session may have gone on meanwhile.
            let settled = match purge::look_again(&roots, &order, SystemTime::now()) {
                Ok(purge::Look::There) => None,
                Ok(purge::Look::Gone(outcome)) => Some(outcome),
                Err(why) => Some(PurgeOutcome::Kept { why }),
            };
            if let Some(outcome) = settled {
                crate::adapter_runtime::report_purge(&events, id, command, outcome).await;
                return Ok(()).into();
            }
            let workers = removal::Remover::workers(&short);
            let job = remover
                .remove_job(&sock, &short, &order.local_id, RemoveInitiator::Automatic)
                .await;
            let job = match job {
                Ok(()) => removal::Remover::ensure_ended(&short, &workers).await,
                Err(err) => Err(err),
            };
            let outcome = match job {
                Ok(()) => {
                    let outcome = purge::delete(&roots, &order);
                    if matches!(outcome, PurgeOutcome::Done { .. }) {
                        crate::configsweep::remove_session_files(&short);
                    }
                    outcome
                }
                Err(err) => {
                    tracing::warn!(%short, %err, "purge: the job could not be removed");
                    PurgeOutcome::Kept { why: PurgeKept::Failed }
                }
            };
            crate::adapter_runtime::report_purge(&events, id, command, outcome).await;
            Ok(()).into()
        });
        Ok(())
    }

    /// `reply` is the command of `job`.
    fn enqueue_reply(&mut self, mut job: reply::ReplyJob, reply: AdapterCommand) {
        let command_id = reply.command_id();
        let local_id = job.local_id().to_owned();
        self.spoken_to.insert(local_id.clone(), Instant::now());
        job.patience = Some(self.lanes.patience(&local_id, &self.shutdown, command_id));
        let (voice, hop_id) = (Arc::clone(&self.voice), local_id.clone());
        let (shutdown, waiting) = (self.shutdown.clone(), Arc::clone(&self.waiting_replies));
        let events = self.events.clone();
        self.run_in_lane(&local_id, command_id, async move {
            let delivered = Box::pin(job.deliver()).await;
            let off = delivered.as_ref().err().and_then(|e| e.downcast_ref::<lanes::CalledOff>());
            if off.is_some_and(|off| off.untyped)
                && shutdown.is_cancelled()
                && let Some(result) = waiting.keep(reply, true)
            {
                let _ = events.send(result).await;
            }
            match &delivered {
                Ok(()) => voice.hop(&hop_id, "delivered"),
                Err(err) => job.say_undelivered(err).await,
            }
            delivered.into()
        });
    }

    fn deliver_turns(&mut self, local_id: &str, mut jobs: Vec<(reply::ReplyJob, PeerTurn)>) {
        for (job, _) in &mut jobs {
            job.patience = Some(self.lanes.patience(local_id, &self.shutdown, None));
        }
        self.deferred_peer.handed(local_id, jobs.iter().map(|(_, turn)| turn.clone()).collect());
        self.run_in_lane(local_id, None, lanes::deliver_in_order(jobs));
    }

    async fn report_command(
        events: &mpsc::Sender<AdapterEvent>,
        command_id: Option<uuid::Uuid>,
        res: anyhow::Result<()>,
    ) {
        let Some(command_id) = command_id else { return };
        let (ok, error) = match res {
            Ok(()) => (true, None),
            Err(err) => (false, Some(err.to_string())),
        };
        if events.send(AdapterEvent::CommandResult { command_id, ok, error }).await.is_err() {
            tracing::warn!(%command_id, ok, "command result dropped: adapter event channel closed");
        }
    }

    fn resolve_short(&self, local_id: &str) -> anyhow::Result<String> {
        self.short_by_session
            .get(local_id)
            .ok_or_else(|| anyhow::anyhow!("unknown session {local_id}"))
    }

    /// Resolve a short for removal, tolerating sessions that have already left
    /// the live roster. Removal most often targets *completed*
    /// sessions, but `short_by_session` only holds live ones — it's cleared
    /// when a session exits. Claude-code's short is the first group of the
    /// session UUID (state.json `daemonShort`), so fall back to deriving it.
    /// A wrong guess just makes `claude rm` a no-op (ENOJOB), so this stays
    /// best-effort rather than erroring.
    fn resolve_short_for_removal(&self, local_id: &str) -> anyhow::Result<String> {
        if let Some(short) = self.short_by_session.get(local_id) {
            return Ok(short);
        }
        let candidate = local_id.split('-').next().unwrap_or(local_id);
        JobShort::parse(candidate)
            .map(|j| j.as_str().to_string())
            .ok_or_else(|| anyhow::anyhow!("cannot resolve short for {local_id}"))
    }

    /// Locate the control socket, booting the on-demand claude daemon if it's
    /// missing and waiting (up to ~12s) for the socket to appear. Used on the
    /// command path, where failing to find a socket means a dropped spawn/
    /// reply rather than just a skipped poll. `claude daemon run`
    /// needs a few seconds to start the supervisor and bind the socket, so the
    /// window is generous.
    async fn ensure_socket(&self) -> anyhow::Result<PathBuf> {
        if let super::discovery::Availability::Live(sock)
        | super::discovery::Availability::Busy(sock) = self.cfg.discovery.availability().await
        {
            return Ok(sock);
        }
        self.kickstarter.kick(true);
        for _ in 0..120 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let super::discovery::Availability::Live(sock)
            | super::discovery::Availability::Busy(sock) =
                self.cfg.discovery.availability().await
            {
                return Ok(sock);
            }
        }
        anyhow::bail!("no claude daemon socket present (kickstart did not bring it up in time)");
    }

    /// Refresh an installed managed claude-daemon unit that drifted from the
    /// bundled template (rewrite + daemon-reload, no restart). Without this a
    /// machine whose supervisor never goes down keeps the old unit, since
    /// `ensure` only runs when the socket is missing. Best-effort.
    async fn refresh_managed_unit(&self) {
        if !self.cfg.supervise_daemon || !super::claude_service::manager_available() {
            return;
        }
        let bin = self.cfg.claude_bin.clone();
        match tokio::task::spawn_blocking(move || super::claude_service::refresh_installed(&bin))
            .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => tracing::warn!(%err, "failed to refresh the claude daemon unit"),
            Err(err) => tracing::warn!(%err, "managed claude daemon unit refresh task failed"),
        }
    }

    /// Pick up a `claude` CLI auto-update the running daemon missed. Cycles
    /// only when both our roster and the daemon's own worker count agree
    /// nothing is running; a mismatch over live work is logged and left alone.
    async fn maybe_cycle_stale_daemon(&self) {
        use super::version_gate::{CycleMethod, Decision};

        // The direct-spawn fallback (containers) is excluded: those workers run
        // `--no-auto-update`, so they never drift, and we keep no pid to stop.
        if !self.cfg.supervise_daemon || !super::claude_service::manager_available() {
            return;
        }
        if let Some(Decision::Cycle { running, local, escalated: _ }) =
            self.version_gate.check(self.roster.len(), self.native_live).await
        {
            let method = if tokio::task::spawn_blocking(super::claude_service::service_active)
                .await
                .unwrap_or(false)
            {
                CycleMethod::ManagedService
            } else {
                CycleMethod::StopAny
            };
            self.cycle_daemon(method, &running, &local).await;
        }
    }

    #[allow(clippy::cognitive_complexity)]
    async fn cycle_daemon(&self, method: super::version_gate::CycleMethod, run: &str, new: &str) {
        tracing::info!(%run, %new, ?method, "cycling idle claude daemon onto the new CLI");
        if let Err(err) = self.version_gate.cycle(method).await {
            tracing::warn!(%err, ?method, "failed to cycle the stale claude daemon");
            return;
        }
        match self.ensure_socket().await {
            Ok(sock) => tracing::info!(sock = %sock.display(), %new, "claude daemon back up"),
            Err(err) => tracing::warn!(%err, "claude daemon did not come back after the cycle"),
        }
    }

    async fn poll_once(&mut self) -> anyhow::Result<()> {
        let availability = self.cfg.discovery.availability().await;
        if let super::discovery::Availability::Busy(sock) = &availability {
            tracing::debug!(sock = %sock.display(), "claude daemon is slow; retaining workers and attach sockets");
            self.probe_liveness(sock).await;
            return Ok(());
        }
        let super::discovery::Availability::Live(sock) = availability else {
            // Boot the daemon (rate-limited) so it self-heals before the next
            // dispatch; every known session has ended.
            self.kickstarter.kick(false);
            self.flush_roster(EndReason::Other { detail: "daemon gone".into() }).await;
            // Roster churn: the socket vanished and sessions were
            // flushed. When it comes back the workers are re-pinned and the
            // tail resumes from the persisted offset — but a re-home can leave
            // a gap (briefly tailing a file no longer appended, or a send
            // dropped during the churn). Arm an immediate reconcile on the
            // next successful poll so the gap self-heals without waiting for
            // the periodic cycle.
            self.churned = true;
            return Ok(());
        };

        let resp: ListResponse = match socket::call(&sock, &json!({"proto": 1, "op": "list"})).await
        {
            Ok(resp) => resp,
            Err(err) => {
                self.probe_liveness(&sock).await;
                return Err(err);
            }
        };
        self.liveness.set_host(&sock);
        let mut canary_roster: Vec<_> = resp.jobs.iter().map(LiveSnapshot::canary_view).collect();
        self.apply_snapshot(resp.jobs).await;
        for worker in &mut canary_roster {
            worker.asks = self.asks_for_trust(&worker.short);
        }
        self.check_canaries(&canary_roster).await;
        self.probe_liveness(&sock).await;
        let reattached = self.churned;
        if self.churned {
            self.churned = false;
            self.reconcile_tail(true).await;
        }
        self.flush_deferred_peer(&sock).await;
        let interval = Self::reseed_interval();
        if reseed_due(self.last_reseed, interval, reattached) {
            self.reseed_gateway_env(interval);
            self.last_reseed = Some(Instant::now());
        }
        Ok(())
    }

    async fn defer_peer(&mut self, local_id: &str, turn: PeerTurn) {
        if let Some(dropped) = self.deferred_peer.push(local_id, turn) {
            tracing::warn!(%local_id, "deferred peer queue full; dropped the oldest");
            self.peer_lost(local_id, &dropped, "too many messages were waiting").await;
        }
        tracing::info!(%local_id, "peer turn deferred");
    }

    async fn peer_lost(&self, local_id: &str, turn: &PeerTurn, why: &str) {
        self.emit(crate::adapters::message(local_id, peer_queue::lost_payload(turn, why))).await;
    }

    async fn drop_stale_ask(&self, local_id: &str) {
        drop_stale_ask(&self.pending_asks, &self.events, local_id).await;
    }

    /// Whether the last poll saw a question form of `local_id` that no hook
    /// reported.
    fn lists_a_form(&self, local_id: &str) -> bool {
        self.short_by_session
            .get(local_id)
            .and_then(|short| self.last_status.get(&short))
            .is_some_and(|status| status.asking)
    }

    async fn flush_deferred_peer(&mut self, sock: &std::path::Path) {
        // The last poll before the process ends: a turn taken off the disk now
        // would die with its lane.
        if self.shutdown.is_cancelled() {
            return;
        }
        let ready: Vec<String> = self
            .deferred_peer
            .due(Instant::now())
            .into_iter()
            .filter(|id| !self.lanes.is_busy(id))
            .filter(|id| !self.pending_asks.lock().is_ok_and(|m| m.contains_key(id)))
            .filter(|id| !self.lists_a_form(id))
            .collect();
        for local_id in ready {
            let mut jobs = Vec::new();
            for turn in self.deferred_peer.take(&local_id) {
                let env = std::collections::BTreeMap::default();
                match self.reply_job(sock, &local_id, &turn.text, None, env, None) {
                    Ok(job) => jobs.push((job, turn)),
                    Err(err) => {
                        tracing::warn!(%local_id, %err, "deferred peer turn not delivered");
                        self.peer_lost(&local_id, &turn, &err.to_string()).await;
                    }
                }
            }
            self.deliver_turns(&local_id, jobs);
        }
    }

    async fn emit(&self, evt: AdapterEvent) {
        let _ = self.events.send(evt).await;
    }

    async fn check_canaries(&self, roster: &[super::canary::Observed]) {
        for super::canary::Notice { local_id, text, post } in super::canary::observe(roster) {
            tracing::warn!(%local_id, %text, post, "hook canary");
            if !post {
                continue;
            }
            self.emit(AdapterEvent::Message {
                local_id,
                payload: super::canary::marker_payload(&text),
                turn_id: None,
            })
            .await;
        }
    }

    /// Emit an event parsed out of transcript bytes read for the FIRST time.
    /// Only this path may stamp a turn id: a replay window
    /// (`resend_window` / `reconcile_tail` / backfill) re-reads bytes that
    /// belong to an older turn, and stamping them with whatever turn happens
    /// to be in flight mints a row the server sees as new.
    async fn emit_fresh(&self, evt: AdapterEvent) {
        if let AdapterEvent::Message { local_id, payload, .. } = &evt
            && payload.get("role").and_then(serde_json::Value::as_str) == Some("user")
        {
            let text = payload.get("text").and_then(serde_json::Value::as_str).unwrap_or_default();
            self.voice.tailed(local_id, text);
        }
        let _ = self.events.send(self.unmask_delivered(self.stamp_turn(evt))).await;
    }

    /// Give a user event the id of the turn cctui injected, when one is still
    /// in flight. Only `role:"user"` events are stamped: the several encodings
    /// Claude stores one turn in must share a key, while two assistant messages
    /// in the same turn must not.
    fn stamp_turn(&self, mut evt: AdapterEvent) -> AdapterEvent {
        if let AdapterEvent::Message { local_id, payload, turn_id } = &mut evt
            && turn_id.is_none()
            && payload.get("role").and_then(serde_json::Value::as_str) == Some("user")
            && let Some(id) = self.turn_for(
                local_id,
                payload.get("text").and_then(serde_json::Value::as_str).unwrap_or_default(),
            )
        {
            *turn_id = Some(id);
        }
        evt
    }

    fn note_turn(&self, local_id: &str, text: &str, turn_id: Option<uuid::Uuid>) {
        let Ok(mut map) = self.pending_turns.lock() else { return };
        let Some(id) = turn_id else {
            map.remove(local_id);
            return;
        };
        let text = delivered::fingerprint(text);
        let pending = map.entry(local_id.to_owned()).or_default();
        // The same reply, handed over a second time.
        pending.retain(|turn| turn.id != id);
        pending.push(PendingTurn { id, at: Instant::now(), text, read: None });
        if pending.len() > MAX_PENDING_TURNS {
            pending.remove(0);
        }
    }

    fn turn_for(&self, local_id: &str, text: &str) -> Option<uuid::Uuid> {
        let mut map = self.pending_turns.lock().ok()?;
        let pending = map.get_mut(local_id)?;
        let own = delivered::fingerprint(text)
            .and_then(|text| pending.iter().rposition(|turn| turn.awaits(text)));
        let latest = pending.last().filter(|turn| turn.at.elapsed() <= TURN_ID_WINDOW);
        let latest = latest.map(|turn| turn.id);
        let own = own.map(|own| {
            let turn = &mut pending[own];
            turn.read.get_or_insert_with(Instant::now);
            turn.id
        });
        drop(map);
        own.or(latest)
    }
}

/// Path of the managed hook settings file: `$XDG_CONFIG_HOME/cctui/
/// ask-hook-settings.json` (falling back to `~/.config`).
/// Map a numeric kill signal to the string name Claude's control-socket `kill`
/// op accepts. The op validates `signal` against the zod enum
/// `["SIGTERM","SIGKILL"]`, so a numeric value is rejected outright.
/// Only `SIGKILL` (9) maps to a hard kill; everything else (notably the
/// interrupt route's `15`) maps to the graceful `SIGTERM`.
const fn kill_signal_name(signal: i32) -> &'static str {
    if signal == 9 { "SIGKILL" } else { "SIGTERM" }
}

/// Every command but diagnose, the live-view toggle and resume marks needs a
/// live control socket: if the on-demand claude daemon has shut down it is
/// booted and awaited rather than failing the command outright.
#[async_trait::async_trait]
impl SessionDriver for Driver {
    fn adapter_id(&self) -> &'static str {
        "claude-code"
    }

    async fn resume_marks(&mut self, marks: Vec<(String, u64)>) -> CommandOutcome {
        self.apply_resume_marks(marks).await;
        Ok(Handled::Done)
    }

    async fn ack_marks(&mut self, marks: Vec<(String, u64)>) -> CommandOutcome {
        self.apply_mark_acks(marks);
        Ok(Handled::Done)
    }

    async fn diagnose(&mut self, local_id: String, request_id: uuid::Uuid) -> CommandOutcome {
        self.handle_diagnose(&local_id, request_id).await?;
        Ok(Handled::Done)
    }

    async fn send_message(&mut self, local_id: String, text: String) -> CommandOutcome {
        let ask_up = self.pending_asks.lock().is_ok_and(|m| m.contains_key(&local_id));
        // Behind the turns that already wait, never past them.
        let waits = ask_up || self.deferred_peer.contains_key(&local_id);
        if defers_for_ask(waits, &text) {
            self.defer_peer(&local_id, text.into()).await;
            return Ok(Handled::Done);
        }
        let turn = PeerTurn::from(text);
        let sock = match self.ensure_socket().await {
            Ok(sock) => sock,
            Err(err) => {
                self.defer_peer(&local_id, turn).await;
                return Err(err);
            }
        };
        let env = std::collections::BTreeMap::default();
        let job = match self.reply_job(&sock, &local_id, &turn.text, None, env, None) {
            Ok(job) => job,
            Err(err) => {
                self.peer_lost(&local_id, &turn, &err.to_string()).await;
                return Err(err);
            }
        };
        self.deliver_turns(&local_id, vec![(job, turn)]);
        Ok(Handled::Deferred)
    }

    async fn reply(
        &mut self,
        local_id: String,
        text: String,
        ask_picks: Option<Vec<Vec<usize>>>,
        env: std::collections::BTreeMap<String, String>,
        command_id: Option<uuid::Uuid>,
        turn_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.voice.start(&local_id, &text, command_id);
        let sock = self.ensure_socket().await?;
        self.voice.hop(&local_id, "control socket located");
        self.recover_auth_for_reply(&sock, &local_id, &env, false).await?;
        let reply = AdapterCommand::Reply {
            local_id: local_id.clone(),
            recover_auth: false,
            text: text.clone(),
            ask_picks: ask_picks.clone(),
            env: std::collections::BTreeMap::new(),
            command_id,
            turn_id,
            prompt_id: None,
        };
        let job = match self.reply_job(&sock, &local_id, &text, ask_picks, env, turn_id) {
            Ok(job) => job,
            Err(err) => {
                if err.is::<reply::NotHere>() {
                    self.emit(reply::notice(&local_id, reply::NOT_HERE_TEXT)).await;
                }
                return Err(err);
            }
        };
        self.enqueue_reply(job, reply);
        Ok(Handled::Deferred)
    }

    async fn recover_auth(
        &mut self,
        local_id: &str,
        env: &std::collections::BTreeMap<String, String>,
    ) -> CommandOutcome {
        let sock = self.ensure_socket().await?;
        self.recover_auth_for_reply(&sock, local_id, env, true).await?;
        Ok(Handled::Done)
    }

    async fn kill(&mut self, local_id: String, signal: Option<i32>) -> CommandOutcome {
        let sock = self.ensure_socket().await?;
        self.kill_session(&sock, &local_id, signal).await?;
        Ok(Handled::Done)
    }

    async fn interrupt(
        &mut self,
        local_id: String,
        _command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let sock = self.ensure_socket().await?;
        // The control socket has no turn-interrupt op: attach to the worker
        // PTY and inject the ESC that aborts a turn in the TUI.
        let short = self.resolve_short(&local_id)?;
        socket::attach_interrupt(&sock, &short).await?;
        tracing::info!(%short, "interrupted in-flight turn via attach+ESC");
        self.drop_stale_ask(&local_id).await;
        Ok(Handled::Done)
    }

    async fn resume(
        &mut self,
        local_id: String,
        working_dir: Option<String>,
        env: std::collections::BTreeMap<String, String>,
        _command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let sock = self.ensure_socket().await?;
        let short =
            self.resolve_short(&local_id).or_else(|_| self.resolve_short_for_removal(&local_id))?;
        // `claude rm` deletes state.json but keeps the transcript, so an
        // archived session resumes from (local_id, working_dir) alone.
        self.resume_worker(&sock, &short, &local_id, Some(&local_id), working_dir.as_deref(), &env)
            .await?;
        tracing::info!(%short, %local_id, "resumed session via explicit command");
        Ok(Handled::Done)
    }

    async fn permission_response(
        &mut self,
        local_id: String,
        request_id: String,
        allow: bool,
    ) -> CommandOutcome {
        if self.answer_hook(&local_id, &request_id, allow) {
            return Ok(Handled::Done);
        }
        let sock = self.ensure_socket().await?;
        if let Some(short) = self.pending_trust_short(&request_id) {
            anyhow::ensure!(
                self.resolve_short(&local_id)? == short,
                "the permission request belongs to another session"
            );
            return self.answer_trust(sock, &local_id, short, allow).await;
        }
        self.answer_permission(&sock, &local_id, &request_id, allow).await?;
        Ok(Handled::Done)
    }

    async fn remove(
        &mut self,
        local_id: String,
        command_id: Option<uuid::Uuid>,
        initiator: RemoveInitiator,
    ) -> CommandOutcome {
        let sock = self.ensure_socket().await?;
        self.enqueue_remove(sock, &local_id, command_id, initiator)
    }

    async fn purge(&mut self, order: PurgeOrder) -> Option<PurgeOutcome> {
        match self.enqueue_purge(order).await {
            Ok(()) => None,
            Err(why) => Some(PurgeOutcome::Kept { why }),
        }
    }

    /// The control-socket reply can take as long as a cold worker bring-up
    /// (or never come), so it is awaited off the poll path.
    async fn spawn(
        &mut self,
        spec: cctui_proto::adapter::SessionSpec,
        command_id: Option<uuid::Uuid>,
        session_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let working_dir = spec.working_dir.as_deref().unwrap_or_default();
        if let Some(refusal) = crate::machine_health::spawn_refusal(working_dir) {
            tracing::error!(%refusal, "claude spawn: refusing on a machine with denied grants");
            anyhow::bail!("{refusal}");
        }
        let sock = self.ensure_socket().await?;
        let session_id = session_id.map(|id| id.to_string());
        let plan = self.plan_spawn(&sock, &spec, session_id.as_deref())?;
        plan.run_detached(self.events.clone(), command_id);
        Ok(Handled::Deferred)
    }

    async fn fork(
        &mut self,
        parent_local_id: String,
        spec: cctui_proto::adapter::SessionSpec,
        command_id: Option<uuid::Uuid>,
        session_id: Option<String>,
        extract: Option<cctui_proto::adapter::ForkExtract>,
    ) -> CommandOutcome {
        let sock = self.ensure_socket().await?;
        let plan = self.plan_fork(
            &sock,
            &parent_local_id,
            &spec,
            session_id.as_deref(),
            extract.as_ref(),
        )?;
        plan.run_detached(self.events.clone(), command_id);
        Ok(Handled::Deferred)
    }

    async fn rename(&mut self, local_id: String, name: String) -> CommandOutcome {
        self.ensure_socket().await?;
        let short = self.resolve_short(&local_id)?;
        // No control-socket rename op exists; the status poll reads the name
        // back from state.json.
        StateJson::write_name(&self.cfg.jobs_root, &short, &name)
            .with_context(|| format!("rename session {short} -> {name}"))?;
        tracing::info!(%short, %name, "renamed session via state.json");
        Ok(Handled::Done)
    }

    async fn set_model(
        &mut self,
        local_id: String,
        _model: Option<String>,
        _effort: Option<String>,
        _command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.ensure_socket().await?;
        // Neither the control socket nor this path reaches the Agent SDK's
        // `setModel()`; fork-with-`--model` is the supported substitute.
        tracing::warn!(%local_id, "claude: in-place model/effort switch not supported; fork to change model");
        anyhow::bail!(
            "in-place model/effort switch is not supported for claude sessions — fork to change model"
        );
    }
}
