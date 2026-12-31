//! The single routing seam for all WS-bound traffic.
//!
//! The bus owns all WS delivery state: point-to-point commands toward the pod
//! terminating a WS ([`Bus::command_daemon`], [`Bus::command_dispatcher_local`]),
//! correlated round-trips ([`Bus::request_daemon`], [`Bus::request_dispatcher`])
//! and cluster-wide pub/sub ([`Bus::publish`], [`Bus::subscribe_session`],
//! [`Bus::subscribe_server`]).
//!
//! Behind it sits a [`Transport`]: [`NoopTransport`] for a single replica, or
//! a host-supplied peer transport for multiple replicas. Persistence is not
//! the bus's job; it moves delivery only.

use std::sync::Arc;

use cctui_proto::adapter::{AdapterCommand, BootstrapFile};
use cctui_proto::api::privacy_scan::TranscriptAuditReport;
use cctui_proto::diagnose::SessionDiagnose;
use cctui_proto::git::GitInfo;
use cctui_proto::ws::{
    AgentEvent, DaemonFrameDown, DispatcherFrameDown, DispatcherFrameUp, ReadFileOk,
    ReadFileRefusal, ServerEvent, TraceCarrier,
};
use dashmap::DashMap;
use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::Instrument;
use uuid::Uuid;

mod host;
pub use host::{diagnose, dispatch, git_info, list_dirs, read_file, stage_files};

/// Owns a parked reply while its caller is sending or waiting.
struct PendingReply<'a, T> {
    map: &'a DashMap<Uuid, oneshot::Sender<T>>,
    request_id: Uuid,
}

impl<T> Drop for PendingReply<'_, T> {
    fn drop(&mut self) {
        self.map.remove(&self.request_id);
    }
}

/// Outcome of a mid-chat file-stage request: the staged absolute
/// paths on success, or an error string on failure.
type StageFilesOutcome = Result<Vec<String>, String>;

/// Outcome of a working-dir autocomplete listing (spawn dialog): the
/// directory names on success, or an error string on failure.
type ListDirsOutcome = Result<Vec<String>, String>;

/// Outcome of a git-info lookup (spawn dialog branch badge).
type GitInfoOutcome = Result<GitInfo, String>;

/// Outcome of a file read: the payload on success, or the refusal kind + a
/// message on failure.
type ReadFileOutcome = Result<ReadFileOk, ReadFileRefusal>;

type TranscriptAuditOutcome = Result<TranscriptAuditReport, String>;

/// How long [`Bus::request_daemon`] waits for the daemon's `StageFilesResult`
/// before giving up. Staging is local filesystem work after a small base64
/// decode, so this is generous-but-bounded.
const STAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Slowest link a file is still fetched over in time.
const FETCH_BYTES_PER_SEC: u64 = 512 * 1024;

/// [`STAGE_TIMEOUT`] plus the time the daemon may take to fetch what `uploads`
/// only names.
#[must_use]
pub fn stage_timeout(uploads: &[BootstrapFile]) -> std::time::Duration {
    let fetched: u64 = uploads.iter().filter_map(|u| u.blob.as_ref()).map(|b| b.size).sum();
    STAGE_TIMEOUT + std::time::Duration::from_secs(fetched / FETCH_BYTES_PER_SEC)
}

/// How long [`Bus::request_daemon`] waits for the daemon's `ListDirsResult`.
/// Autocomplete is interactive — better to fail fast than to hold the
/// typeahead open.
const LIST_DIRS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long a daemon has to answer a ping while a person waits, for a start that can be queued: an
/// answer that comes later gets it out of the queue, see [`Bus::resolve_pong`].
pub const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// The same for any other start. A link that steadily needs longer than [`ANSWER_TIMEOUT`] would
/// never get one otherwise.
pub const PATIENT_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long [`Bus::request_daemon`] waits for the daemon's `ReadFileResult`.
/// A large file is PUT to the blob store before the reply, so this is sized
/// for a 32 MiB upload over a slow link.
const READ_FILE_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(1);

/// How long [`Bus::request_daemon`] waits for a machine's transcript audit:
/// it reads, and may rewrite, every local transcript the harnesses kept.
pub const TRANSCRIPT_AUDIT_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(5);

/// How long [`Bus::request_dispatcher`] awaits a dispatcher's status, cancel or
/// dedup-check reply.
const DISPATCHER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long [`Bus::request_dispatcher`] awaits a `Dispatch` reply.
///
/// Above the kube dispatcher's worst case of registering the run (15 s) and
/// waiting out a same-name terminal Job's deletion (30 s) on top of its API
/// reads. A peer forwarding a dispatch must wait at least this long.
pub const DISPATCH_REPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

/// How long [`Bus::request_daemon`] waits for the adapter's diagnose report.
/// Aggregation over in-memory state plus one bounded socket probe —
/// fast, but the reply rides the adapter's command loop, so leave headroom.
const DIAGNOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Capacity of the per-session stream channels (mirrors the pre-bus
/// `registry.rs` broadcast) and of the server event channel.
const CHANNEL_CAPACITY: usize = 256;

/// How long an interrupt may wait for room on a connection's priority lane,
/// which only fills while the socket itself is not draining.
const PRIORITY_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long an ordinary command may wait for room on a connection's queue.
const COMMAND_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Delivery failures surfaced by the bus.
///
/// Preserves the retired dispatch errors and their client-facing messages.
#[derive(Debug, thiserror::Error)]
pub enum BusError {
    #[error("session not found")]
    NotFound,
    #[error("session has no adapter_id (legacy path)")]
    NoAdapter,
    #[error("session has no machine_uuid yet")]
    NoMachine,
    #[error("no daemon connected for machine {0}")]
    NoDaemon(Uuid),
    #[error("no dispatcher connected for {0}")]
    NoDispatcher(Uuid),
    #[error("daemon channel closed")]
    Closed,
    #[error("permission_unbound")]
    PermissionUnbound,
    #[error("peer disconnected before replying")]
    Disconnected,
    #[error("timed out waiting for the daemon")]
    Timeout,
    /// The peer that holds the connection got the frame and did not answer in
    /// time: the daemon may have it.
    #[error("the server connected to the daemon did not answer in time")]
    Unanswered,
    #[error("daemon could not stage files: {0}")]
    Staging(String),
    #[error("daemon could not list the directory: {0}")]
    ListDirs(String),
    #[error("daemon could not read git info: {0}")]
    GitInfo(String),
    #[error("daemon could not read the file: {}", .0.message)]
    ReadFile(ReadFileRefusal),
    #[error("daemon could not audit its transcripts: {0}")]
    TranscriptAudit(String),
    #[error("db error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("reconcile build error: {0}")]
    Reconcile(String),
    /// A cross-replica transport failure that doesn't map onto one of the
    /// meaning-bearing variants above: the peer replied with an
    /// unclassified error or an unreadable body. The frame was NOT delivered.
    #[error("bus transport error: {0}")]
    Transport(String),
}

/// A correlated daemon round-trip over the daemon WebSocket.
///
/// The bus mints the `request_id`, parks the reply oneshot internally, and fires
/// it when the WS read loop reports the matching result frame.
#[derive(Debug)]
pub enum DaemonRequest {
    /// Stage mid-chat attachment files → `StageFilesResult`.
    StageFiles { adapter_id: String, local_id: String, uploads: Vec<BootstrapFile> },
    /// Working-directory autocomplete listing → `ListDirsResult`.
    ListDirs { path: String },
    /// Git facts for a directory → `GitInfoResult`.
    GitInfo { path: String, include_dirty: bool },
    /// One file's bytes (inline or via the blob store) → `ReadFileResult`.
    ReadFile { path: String, max_bytes: u64, cwd: Option<String> },
    /// Session diagnose snapshot. Unlike the two above this rides
    /// the generic `Command` frame into the adapter (the facts live in the
    /// adapter's driver, not the supervisor) and the reply comes back as an
    /// `AdapterEvent::Diagnose` on the event stream, correlated by the bus's
    /// request id.
    Diagnose { adapter_id: String, local_id: String },
    /// Local transcript audit, rewriting unless `dry_run` → `TranscriptAuditResult`.
    TranscriptAudit { dry_run: bool },
    /// A WebSocket ping behind every frame queued so far. The daemon handles a frame before it
    /// reads the next, so the pong says that it took them all. `session` picks the connection.
    Answer { session: Option<String>, within: std::time::Duration },
}

/// Reply to a [`DaemonRequest`], variant-matched to the request.
#[derive(Debug)]
pub enum DaemonResponse {
    StagedFiles(Vec<String>),
    Dirs(Vec<String>),
    GitInfo(GitInfo),
    File(ReadFileOk),
    Diagnose(Box<SessionDiagnose>),
    TranscriptAudit(Box<TranscriptAuditReport>),
    Answered(Answered),
}

/// The connection a pong came over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Answered {
    pub conn: Uuid,
    /// Its daemon recognises a start it was sent before.
    pub knows_repeats: bool,
}

/// Everything the bus publishes cluster-wide: an envelope over the per-session
/// agent stream and the server event fan-out.
#[derive(Debug, Clone)]
pub enum BusEvent {
    /// Per-session agent stream, delivered to [`Bus::subscribe_session`]
    /// subscribers of `session_id`. No in-process producer publishes these yet
    /// (the daemon ingest path streams via `ServerEvent::Stream`, exactly as
    /// before — the pre-bus `stream_tx` had no producer either); the variant
    /// is the seam route through.
    #[allow(dead_code)]
    Session { session_id: String, event: AgentEvent },
    /// Cluster-wide server event (permission prompts, asks, plans, acks,
    /// liveness, session registered/deregistered, …), delivered to every
    /// [`Bus::subscribe_server`] subscriber.
    Server(ServerEvent),
    /// Never relayed to a browser.
    Voice(VoiceEvent),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum VoiceEvent {
    Watch {
        session_id: String,
        watcher: Uuid,
        on: bool,
        /// With `on` false: the reader may be back soon, so what is written
        /// meanwhile is kept for it.
        #[serde(default)]
        lingers: bool,
    },
    /// What an answer under way said before `watcher` came. A block that is
    /// over is left out: its finished message says it.
    SoFar(Box<SoFar>),
    Request {
        session_id: String,
        request_id: String,
        user_text: String,
        /// Hidden by the user in this conversation, so an echo of one is masked.
        #[serde(default)]
        literals: Vec<String>,
    },
    /// `item_id` is `gw:{request_id}:{block index}`.
    Delta { session_id: String, item_id: String, delta: String },
    /// The block is over. A stream that breaks off has none.
    DeltaEnd { session_id: String, item_id: String },
    /// The session has something to say to the user when it is quiet.
    Queued { session_id: String, note_id: String, text: String, urgent: bool, replaces: bool },
    /// A live voice conversation goes on in a connection to pod `from`: the pod
    /// that held it lets go, and answers with `TakenOver` for this `claim`.
    TakeOver { from: Uuid, claim: Uuid, scope: String, conversation: String },
    /// The device that speaks for a user from now on: the greatest `ticket`
    /// wins, and a pod that knows of a greater one answers with that.
    Speaks { from: Uuid, scope: String, conversation: String, ticket: i64, device: Option<String> },
    /// The user ended this call, on the device that spoke.
    Ended { from: Uuid, scope: String, conversation: String },
    /// A call that goes on, told again and again by the pod that holds it. It
    /// counts as gone after `for_ms` without another word of it.
    Call(Box<RunningCall>),
    /// The user ended this call from device `by`: for `for_ms` it is not let in
    /// again.
    HungUp { from: Uuid, scope: String, conversation: String, by: Option<String>, for_ms: u64 },
    /// News of an app that can be lent.
    Lending(Box<crate::lending::News>),
    /// What the device before had not said yet, for the one of `scope` that
    /// speaks now.
    HandOff {
        scope: String,
        session_id: String,
        /// The end of what the user has heard of the session.
        heard: String,
        lines: Vec<String>,
    },
    /// Utterances dealt with; `None` while a last message is on its way, and
    /// then the count follows.
    TakenOver {
        claim: Uuid,
        utterances: Option<u32>,
        /// With the count: what was not heard yet. Only the voice connections read it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<serde_json::Value>,
    },
    /// The daemon has the message kept under `id` and waits for its agent to take it.
    Held { id: Uuid },
    /// What became of a message `scope` said, which was kept under `id`.
    Settled {
        scope: String,
        id: Uuid,
        /// Where it went, or was to go.
        session_id: String,
        fate: VoiceFate,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceFate {
    /// The machine is out of reach; it is sent once that is back.
    Waiting,
    Arrived,
    /// It is not sent any more: these words are the user's again.
    Lost {
        text: String,
    },
}

pub const VOICE_WATCH_REFRESH: std::time::Duration = std::time::Duration::from_secs(20);
/// A crashed pod's watch lapses after this.
const VOICE_WATCH_TTL: std::time::Duration = std::time::Duration::from_mins(1);
/// How long after its last reader a session's answers are still kept.
const VOICE_LINGER: std::time::Duration = std::time::Duration::from_mins(10);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunningCall {
    pub from: Uuid,
    pub scope: String,
    pub conversation: String,
    pub ticket: i64,
    pub device: Option<String>,
    pub session: String,
    pub for_ms: u64,
}

/// What a reader that came in the middle of an answer missed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SoFar {
    pub watcher: Uuid,
    pub session_id: String,
    pub request_id: String,
    pub user_text: String,
    #[serde(default)]
    pub literals: Vec<String>,
    /// The open block's `gw:{request_id}:{block index}` and its text.
    pub open: Option<(String, String)>,
}

/// One reader of a session's text.
#[derive(Debug)]
struct VoiceWatch {
    watcher: Uuid,
    until: std::time::Instant,
    /// Gone, but its answers are still kept for it.
    reads: bool,
}

/// A [`ServerEvent`] with its JSON wire form, encoded once at publish so every
/// socket relays the same bytes instead of re-serializing per subscriber.
#[derive(Debug, Clone)]
pub struct ServerFrame {
    pub event: Arc<ServerEvent>,
    pub json: Arc<str>,
}

impl ServerFrame {
    pub fn encode(event: ServerEvent) -> Option<Self> {
        match serde_json::to_string(&event) {
            Ok(json) => Some(Self { event: Arc::new(event), json: json.into() }),
            Err(err) => {
                tracing::warn!(%err, "failed to serialize ServerEvent");
                None
            }
        }
    }
}

/// The routing backend behind the [`Bus`].
///
/// The bus always tries local
/// delivery first (this pod's connection registries / broadcast channels);
/// the transport is its escape hatch to the rest of the cluster.
///
/// Contract for future transports (peer-HTTP, NATS):
///   * `forward_daemon` / `forward_dispatcher` / `request_*` are invoked ONLY
///     when the local lookup missed. A cross-replica transport forwards the
///     frame/request to the peer pod owning the WS and returns its outcome;
///     when no peer owns it either, return the same `NoDaemon`/`NoDispatcher`
///     miss the caller would have seen locally.
///   * `relay` is invoked on EVERY publish, alongside local broadcast. A
///     cross-replica transport re-publishes the event to peer pods (which
///     deliver it to their local subscribers only — no re-relay, or events
///     would loop).
#[async_trait::async_trait]
pub trait Transport: Send + Sync {
    /// Route a fire-and-forget daemon command that found no local WS.
    async fn forward_daemon(&self, machine: Uuid, frame: DaemonFrameDown) -> Result<(), BusError>;

    /// Route a fire-and-forget dispatcher command that found no local WS.
    async fn forward_dispatcher(
        &self,
        dispatcher: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<(), BusError>;

    /// Route a correlated daemon round-trip that found no local WS.
    async fn request_daemon(
        &self,
        machine: Uuid,
        request: DaemonRequest,
    ) -> Result<DaemonResponse, BusError>;

    /// Route a correlated dispatcher round-trip that found no local WS.
    async fn request_dispatcher(
        &self,
        dispatcher: Uuid,
        request_id: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<DispatcherFrameUp, BusError>;

    /// Relay a locally-published event to peer pods (local delivery already
    /// happened). Fire-and-forget: publish is infallible for callers.
    fn relay(&self, event: &BusEvent);

    /// Whether a live peer pod announced `session_id`.
    async fn session_elsewhere(&self, session_id: &str) -> bool;
}

/// Local-only delivery for a single replica.
///
/// Lookup misses remain errors and publications reach local subscribers only.
/// Multi-replica hosts supply their own transport.
pub struct NoopTransport;

#[async_trait::async_trait]
impl Transport for NoopTransport {
    async fn forward_daemon(&self, machine: Uuid, _frame: DaemonFrameDown) -> Result<(), BusError> {
        Err(BusError::NoDaemon(machine))
    }

    async fn forward_dispatcher(
        &self,
        dispatcher: Uuid,
        _frame: DispatcherFrameDown,
    ) -> Result<(), BusError> {
        Err(BusError::NoDispatcher(dispatcher))
    }

    async fn request_daemon(
        &self,
        machine: Uuid,
        _request: DaemonRequest,
    ) -> Result<DaemonResponse, BusError> {
        Err(BusError::NoDaemon(machine))
    }

    async fn request_dispatcher(
        &self,
        dispatcher: Uuid,
        _request_id: Uuid,
        _frame: DispatcherFrameDown,
    ) -> Result<DispatcherFrameUp, BusError> {
        Err(BusError::NoDispatcher(dispatcher))
    }

    fn relay(&self, _event: &BusEvent) {}

    async fn session_elsewhere(&self, _session_id: &str) -> bool {
        false
    }
}

struct Inner {
    /// Per-machine outbound channel into the connected daemon's WS task.
    /// Absent entry = daemon not terminated by this pod. A machine id names a
    /// GROUP, not a connection — every dispatched worker pod authenticates as
    /// the user's shared `dispatch` machine — so this is only sound for
    /// machine-scoped frames (Reconcile, discovery, update). Session-scoped
    /// frames must go through [`Inner::session_conn`].
    daemons: DashMap<Uuid, mpsc::Sender<DaemonFrameDown>>,
    /// Every live daemon WS this pod terminates, keyed by its own connection
    /// id, with the machine it authenticated as.
    conns: DashMap<Uuid, (Uuid, mpsc::Sender<DaemonFrameDown>)>,
    /// Each connection's priority lane, keyed by connection id: frames its
    /// outbound pump sends before anything queued on the ordinary channel.
    priority: DashMap<Uuid, mpsc::Sender<DaemonFrameDown>>,
    /// Each connection's pings, sent once its ordinary channel is empty.
    pings: DashMap<Uuid, mpsc::Sender<Uuid>>,
    pending_pongs: DashMap<Uuid, oneshot::Sender<()>>,
    /// Connections whose daemon recognises a repeated start.
    knows_repeats: DashMap<Uuid, ()>,
    bound_permission_requests: DashMap<Uuid, ()>,
    /// Connection ids per machine, so a shared identity can be recognised as
    /// ambiguous instead of silently resolving to whichever pod connected last.
    machine_conns: DashMap<Uuid, std::collections::HashSet<Uuid>>,
    /// Machines whose identity one daemon owns alone: their overlapping
    /// connections are that daemon's reconnect, so the newest one wins.
    exclusive: DashMap<Uuid, ()>,
    /// Which connection announced each session — the routing address for every
    /// session-scoped frame.
    session_conn: DashMap<String, Uuid>,
    /// Per-dispatcher outbound channel into the connected enrolled
    /// dispatcher's WS task. Peer of `daemons`.
    dispatchers: DashMap<Uuid, mpsc::Sender<DispatcherFrameDown>>,
    /// In-flight stage-files round-trips awaiting a daemon `StageFilesResult`,
    /// keyed by the request id the bus minted.
    pending_stage: DashMap<Uuid, oneshot::Sender<StageFilesOutcome>>,
    /// In-flight autocomplete listings awaiting a daemon `ListDirsResult`.
    pending_listdirs: DashMap<Uuid, oneshot::Sender<ListDirsOutcome>>,
    /// In-flight git-info lookups awaiting a daemon `GitInfoResult`.
    pending_gitinfo: DashMap<Uuid, oneshot::Sender<GitInfoOutcome>>,
    /// In-flight file reads awaiting a daemon `ReadFileResult`.
    pending_readfile: DashMap<Uuid, oneshot::Sender<ReadFileOutcome>>,
    pending_transcript_audit: DashMap<Uuid, oneshot::Sender<TranscriptAuditOutcome>>,
    /// In-flight session-diagnose round-trips awaiting the adapter's
    /// `AdapterEvent::Diagnose` reply.
    pending_diagnose: DashMap<Uuid, oneshot::Sender<Box<SessionDiagnose>>>,
    /// In-flight Dispatch/Status/Cancel round-trips awaiting a
    /// [`DispatcherFrameUp`] reply.
    pending_dispatcher: DashMap<Uuid, oneshot::Sender<DispatcherFrameUp>>,
    /// Cluster-wide server event fan-out (the former `state.tui_tx`).
    server_tx: broadcast::Sender<ServerFrame>,
    /// Per-session agent stream channels (the former
    /// `SessionHandle::stream_tx`). Entries live exactly as long as the
    /// session's registry handle: created on register, removed on deregister.
    session_streams: DashMap<String, broadcast::Sender<AgentEvent>>,
    /// Live count of browsers watching each session's read-only terminal.
    /// Gates the daemon PTY stream: on the 0↔1 transition the ws
    /// handler tells the daemon to start/stop the viewer attach, so an unwatched
    /// session carries no extra stream. Process-local — a multi-pod deploy would
    /// need this on the transport, but the fan-out already assumes single-pod.
    pty_watchers: DashMap<String, usize>,
    /// Sockets watching a session's streamed assistant text, by session id.
    text_watchers: DashMap<String, usize>,
    /// Sockets on this pod with each session open, by session id.
    view_watchers: DashMap<String, usize>,
    /// Those of `view_watchers` nobody is at.
    away_watchers: DashMap<String, usize>,
    voice_watches: DashMap<String, Vec<VoiceWatch>>,
    voice_tx: broadcast::Sender<VoiceEvent>,
    lending: crate::lending::Lending,
    closing: tokio::sync::watch::Sender<bool>,
    /// Counts the connections daemons made.
    registered: tokio::sync::watch::Sender<u64>,
    transport: Box<dyn Transport>,
}

/// Cheap-to-clone handle to the delivery seam. One per process, on `AppState`.
#[derive(Clone)]
pub struct Bus {
    inner: Arc<Inner>,
}

// Mutation results are optional hints for callers that need transition reporting.
#[allow(clippy::must_use_candidate)]
impl Bus {
    #[must_use]
    pub fn new(transport: Box<dyn Transport>) -> Self {
        Self {
            inner: Arc::new(Inner {
                daemons: DashMap::new(),
                conns: DashMap::new(),
                priority: DashMap::new(),
                pings: DashMap::new(),
                pending_pongs: DashMap::new(),
                knows_repeats: DashMap::new(),
                bound_permission_requests: DashMap::new(),
                machine_conns: DashMap::new(),
                exclusive: DashMap::new(),
                session_conn: DashMap::new(),
                dispatchers: DashMap::new(),
                pending_stage: DashMap::new(),
                pending_listdirs: DashMap::new(),
                pending_gitinfo: DashMap::new(),
                pending_readfile: DashMap::new(),
                pending_transcript_audit: DashMap::new(),
                pending_diagnose: DashMap::new(),
                pending_dispatcher: DashMap::new(),
                server_tx: broadcast::channel(CHANNEL_CAPACITY).0,
                session_streams: DashMap::new(),
                pty_watchers: DashMap::new(),
                text_watchers: DashMap::new(),
                view_watchers: DashMap::new(),
                away_watchers: DashMap::new(),
                voice_watches: DashMap::new(),
                voice_tx: broadcast::channel(CHANNEL_CAPACITY * 4).0,
                lending: crate::lending::Lending::default(),
                closing: tokio::sync::watch::Sender::new(false),
                registered: tokio::sync::watch::Sender::new(0),
                transport,
            }),
        }
    }

    // ---- connection registry (daemon / dispatcher WS handlers) ----

    /// Register the outbound channel of a freshly connected daemon WS under its
    /// own `conn_id`. The machine entry is overwritten (newest connection
    /// wins); the per-connection entry is additive, so sibling connections
    /// sharing the machine identity stay addressable.
    pub fn register_daemon(&self, machine: Uuid, conn_id: Uuid, tx: mpsc::Sender<DaemonFrameDown>) {
        self.inner.conns.insert(conn_id, (machine, tx.clone()));
        self.inner.machine_conns.entry(machine).or_default().insert(conn_id);
        self.inner.daemons.insert(machine, tx);
        self.inner.registered.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// [`Self::register_daemon`] for a machine identity no other daemon shares.
    pub fn register_exclusive_daemon(
        &self,
        machine: Uuid,
        conn_id: Uuid,
        tx: mpsc::Sender<DaemonFrameDown>,
    ) {
        self.inner.exclusive.insert(machine, ());
        self.register_daemon(machine, conn_id, tx);
    }

    pub fn register_daemon_priority(&self, conn_id: Uuid, tx: mpsc::Sender<DaemonFrameDown>) {
        self.inner.priority.insert(conn_id, tx);
    }

    pub fn register_daemon_pings(&self, conn_id: Uuid, tx: mpsc::Sender<Uuid>) {
        self.inner.pings.insert(conn_id, tx);
    }

    /// Whether this is news.
    pub fn note_knows_repeats(&self, conn_id: Uuid) -> bool {
        self.inner.knows_repeats.insert(conn_id, ()).is_none()
    }

    pub fn note_bound_permission_requests(&self, conn_id: Uuid) {
        self.inner.bound_permission_requests.insert(conn_id, ());
    }

    /// A shared machine must not advertise another connection's capability.
    #[must_use]
    pub fn has_bound_permission_requests(&self, machine: Uuid) -> bool {
        self.inner.exclusive.contains_key(&machine)
            && self.daemon_connected(machine)
            && self.inner.machine_conns.get(&machine).is_some_and(|conns| {
                conns.len() == 1
                    && conns.iter().all(|id| self.inner.bound_permission_requests.contains_key(id))
            })
    }

    /// `false` when nobody waits for this pong any more: the daemon was only slow, and what was
    /// held back from it can go out.
    pub fn resolve_pong(&self, ping: Uuid) -> bool {
        answer(&self.inner.pending_pongs, ping, ())
    }

    /// Pings `tx`'s connection, or the one that replaces it meanwhile: a daemon that reconnects
    /// leaves the old one open until it times out.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn ping(
        &self,
        tx: &mpsc::Sender<DaemonFrameDown>,
        within: std::time::Duration,
    ) -> Result<Answered, BusError> {
        let answered = async {
            let mut registered = self.inner.registered.subscribe();
            let mut tx = tx.clone();
            loop {
                let (conn, machine) = self.conn_of(&tx).ok_or(BusError::Closed)?;
                tokio::select! {
                    biased;
                    pong = self.pong(conn, &tx) => {
                        pong?;
                        let knows_repeats = self.inner.knows_repeats.contains_key(&conn);
                        return Ok(Answered { conn, knows_repeats });
                    }
                    newer = self.replaced(machine, &tx, &mut registered) => tx = newer,
                }
            }
        };
        tokio::time::timeout(within, answered).await.map_err(|_| BusError::Timeout)?
    }

    fn conn_of(&self, tx: &mpsc::Sender<DaemonFrameDown>) -> Option<(Uuid, Uuid)> {
        self.inner
            .conns
            .iter()
            .find(|e| e.value().1.same_channel(tx))
            .map(|e| (*e.key(), e.value().0))
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn pong(&self, conn: Uuid, tx: &mpsc::Sender<DaemonFrameDown>) -> Result<(), BusError> {
        // Cloned out: a guard of the map must not be held while waiting.
        let lane = self.inner.pings.get(&conn).map(|r| r.clone());
        let Some(lane) = lane else { return Ok(()) };
        let ping = Uuid::new_v4();
        let (pong_tx, pong_rx) = oneshot::channel();
        self.inner.pending_pongs.insert(ping, pong_tx);
        let _pending = PendingReply { map: &self.inner.pending_pongs, request_id: ping };
        lane.send(ping).await.map_err(|_| BusError::Closed)?;
        unless_closed(tx, pong_rx).await.map_err(|_| BusError::Closed)
    }

    /// Waits for a newer connection than `tx` of a machine that has one at a time.
    #[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
    async fn replaced(
        &self,
        machine: Uuid,
        tx: &mpsc::Sender<DaemonFrameDown>,
        registered: &mut tokio::sync::watch::Receiver<u64>,
    ) -> mpsc::Sender<DaemonFrameDown> {
        loop {
            registered.borrow_and_update();
            let newest = self.inner.daemons.get(&machine).map(|r| r.clone());
            if self.inner.exclusive.contains_key(&machine)
                && let Some(newest) = newest.filter(|newest| !newest.same_channel(tx))
            {
                return newest;
            }
            if registered.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Asks the daemon that a frame for `session`, or else for `machine`, would go to.
    #[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
    pub async fn daemon_answers(
        &self,
        machine: Uuid,
        session: Option<&str>,
        within: std::time::Duration,
    ) -> Result<Answered, BusError> {
        let request = DaemonRequest::Answer { session: session.map(str::to_owned), within };
        let answer = match session {
            Some(session) => self.request_daemon_for_session(machine, session, request).await?,
            None => self.request_daemon(machine, request).await?,
        };
        match answer {
            DaemonResponse::Answered(answered) => Ok(answered),
            other => Err(BusError::Transport(format!("unexpected answer: {other:?}"))),
        }
    }

    /// Drop a closing connection: its own entry and its session bindings
    /// unconditionally (nothing else can own them), but `machine`'s entry only
    /// if it is STILL `tx` — during a reconnect race the daemon's new
    /// connection may already have overwritten the map with its own channel,
    /// and an unconditional remove would delete that live channel. On a shared
    /// machine, when the entry was ours and a sibling connection survives, the
    /// entry passes to that sibling; an exclusive machine's older connections
    /// are superseded, never handed the entry back. Returns whether the entry
    /// was removed, so the caller can mirror it into presence.
    pub fn unregister_daemon(
        &self,
        machine: Uuid,
        conn_id: Uuid,
        tx: &mpsc::Sender<DaemonFrameDown>,
    ) -> bool {
        self.inner.conns.remove(&conn_id);
        self.inner.priority.remove(&conn_id);
        self.inner.pings.remove(&conn_id);
        self.inner.knows_repeats.remove(&conn_id);
        self.inner.bound_permission_requests.remove(&conn_id);
        let shared = !self.inner.exclusive.contains_key(&machine);
        let last = self.inner.machine_conns.remove_if_mut(&machine, |_, conns| {
            conns.remove(&conn_id);
            conns.is_empty()
        });
        if last.is_some() {
            self.inner.exclusive.remove(&machine);
        }
        self.inner.session_conn.retain(|_, owner| *owner != conn_id);
        if self.inner.daemons.remove_if(&machine, |_, current| current.same_channel(tx)).is_none() {
            return false;
        }
        if !shared {
            return true;
        }
        let survivor = self.inner.machine_conns.get(&machine).and_then(|conns| {
            conns.iter().find_map(|id| self.inner.conns.get(id).map(|entry| entry.1.clone()))
        });
        survivor.is_none_or(|sibling| {
            self.inner.daemons.entry(machine).or_insert(sibling);
            false
        })
    }

    /// Bind `session_id` to the connection that announced it. Called from the
    /// daemon WS read loop on every `SessionRegistered`/`SessionStarted`, so a
    /// session that migrates between pods follows its newest announcement.
    pub fn bind_session_conn(&self, session_id: &str, conn_id: Uuid) {
        self.inner.session_conn.insert(session_id.to_owned(), conn_id);
    }

    /// Drop `session_id`'s binding if `conn_id` still holds it.
    pub fn unbind_session_conn(&self, session_id: &str, conn_id: Uuid) {
        self.inner.session_conn.remove_if(session_id, |_, owner| *owner == conn_id);
    }

    /// The channel a SESSION-scoped frame must take. The connection that
    /// announced the session when known and authenticated as the session's
    /// owning `machine`; otherwise the machine entry, but only
    /// while that machine has at most one live connection here or its
    /// identity is exclusive. With several
    /// connections and no binding, any choice is a coin flip that silently
    /// delivers one session's command to another's worker, so refuse instead.
    fn session_channel(
        &self,
        machine: Uuid,
        session_id: &str,
    ) -> Option<mpsc::Sender<DaemonFrameDown>> {
        if let Some(tx) = self.bound_channel(machine, session_id) {
            return Some(tx);
        }
        let ambiguous = !self.inner.exclusive.contains_key(&machine)
            && self.inner.machine_conns.get(&machine).is_some_and(|conns| conns.len() > 1);
        if ambiguous {
            tracing::warn!(
                %machine,
                %session_id,
                "refusing to route a session command: the machine identity is shared by \
                 several live daemon connections and this session announced none of them",
            );
            return None;
        }
        self.inner.daemons.get(&machine).map(|r| r.clone())
    }

    fn bound_channel(
        &self,
        machine: Uuid,
        session_id: &str,
    ) -> Option<mpsc::Sender<DaemonFrameDown>> {
        let conn_id = self.inner.session_conn.get(session_id).map(|r| *r)?;
        let entry = self.inner.conns.get(&conn_id)?;
        (entry.0 == machine).then(|| entry.1.clone())
    }

    /// [`Self::session_channel`] for callers that may still forward: a session
    /// announced on a peer goes there, never to this pod's connection for the
    /// shared machine identity, which would be another worker's.
    async fn routable_session_channel(
        &self,
        machine: Uuid,
        session_id: &str,
    ) -> Option<mpsc::Sender<DaemonFrameDown>> {
        if let Some(tx) = self.bound_channel(machine, session_id) {
            return Some(tx);
        }
        if self.inner.transport.session_elsewhere(session_id).await {
            return None;
        }
        self.session_channel(machine, session_id)
    }

    /// The priority lane of the connection whose ordinary channel is `tx`.
    fn priority_lane(
        &self,
        tx: &mpsc::Sender<DaemonFrameDown>,
    ) -> Option<mpsc::Sender<DaemonFrameDown>> {
        let conn_id =
            self.inner.conns.iter().find(|e| e.value().1.same_channel(tx)).map(|e| *e.key())?;
        self.inner.priority.get(&conn_id).map(|r| r.clone())
    }

    /// Put `frame` on `tx`'s connection. An interrupt takes the priority lane
    /// when the connection has one, so it never queues behind the commands
    /// already waiting on `tx`.
    async fn deliver(
        &self,
        tx: mpsc::Sender<DaemonFrameDown>,
        frame: DaemonFrameDown,
    ) -> Result<(), BusError> {
        if is_interrupt(&frame)
            && let Some(lane) = self.priority_lane(&tx)
        {
            return match lane.try_send(frame) {
                Ok(()) => Ok(()),
                Err(mpsc::error::TrySendError::Full(frame)) => {
                    tokio::time::timeout(PRIORITY_SEND_TIMEOUT, lane.send(frame))
                        .await
                        .map_err(|_| BusError::Timeout)?
                        .map_err(|_| BusError::Closed)
                }
                Err(mpsc::error::TrySendError::Closed(_)) => Err(BusError::Closed),
            };
        }
        tokio::time::timeout(COMMAND_SEND_TIMEOUT, tx.send(frame))
            .await
            .map_err(|_| BusError::Timeout)?
            .map_err(|_| BusError::Closed)
    }

    /// Whether THIS pod terminates `machine`'s daemon WS. One that closed stays in the map
    /// until its task has cleaned up.
    #[must_use]
    pub fn daemon_connected(&self, machine: Uuid) -> bool {
        self.inner.daemons.get(&machine).is_some_and(|tx| !tx.is_closed())
    }

    /// The connection behind `machine`'s entry on THIS pod.
    #[must_use]
    pub fn machine_conn(&self, machine: Uuid) -> Option<Uuid> {
        let tx = self.inner.daemons.get(&machine).map(|r| r.clone())?;
        self.inner.conns.iter().find(|e| e.value().1.same_channel(&tx)).map(|e| *e.key())
    }

    /// The connection of THIS pod that announced `session_id` for `machine`.
    #[must_use]
    pub fn session_conn(&self, machine: Uuid, session_id: &str) -> Option<Uuid> {
        let conn = self.inner.session_conn.get(session_id).map(|r| *r)?;
        self.inner.conns.get(&conn).is_some_and(|entry| entry.0 == machine).then_some(conn)
    }

    /// Register the outbound channel of a freshly connected enrolled
    /// dispatcher WS (newest connection wins, mirroring the daemon hub).
    pub fn register_dispatcher(&self, dispatcher: Uuid, tx: mpsc::Sender<DispatcherFrameDown>) {
        self.inner.dispatchers.insert(dispatcher, tx);
    }

    /// [`Self::unregister_daemon`] for dispatchers: same-channel guard,
    /// returns whether an entry was removed.
    pub fn unregister_dispatcher(
        &self,
        dispatcher: Uuid,
        tx: &mpsc::Sender<DispatcherFrameDown>,
    ) -> bool {
        self.inner
            .dispatchers
            .remove_if(&dispatcher, |_, current| current.same_channel(tx))
            .is_some()
    }

    /// Unconditionally drop a dispatcher's live connection — used when the
    /// dispatcher identity is deleted so it can't keep operating under a
    /// removed identity (it'll fail to re-auth on reconnect).
    pub fn evict_dispatcher(&self, dispatcher: Uuid) {
        self.inner.dispatchers.remove(&dispatcher);
    }

    /// Whether THIS pod terminates `dispatcher`'s WS.
    #[must_use]
    pub fn dispatcher_connected(&self, dispatcher: Uuid) -> bool {
        self.inner.dispatchers.contains_key(&dispatcher)
    }

    // ---- live-view PTY watcher refcount ----

    /// Register a browser as watching `session`'s live terminal. Returns `true`
    /// only on the 0→1 transition — the caller then tells the daemon to start
    /// streaming.
    pub fn pty_watch_inc(&self, session: &str) -> bool {
        watch_inc(&self.inner.pty_watchers, session)
    }

    /// Drop a watcher. Returns `true` only on the →0 transition (last watcher
    /// left) — the caller then tells the daemon to stop streaming.
    pub fn pty_watch_dec(&self, session: &str) -> bool {
        watch_dec(&self.inner.pty_watchers, session)
    }

    /// Same edges as [`Self::pty_watch_inc`], for streamed assistant text.
    pub fn text_watch_inc(&self, session: &str) -> bool {
        watch_inc(&self.inner.text_watchers, session)
    }

    pub fn text_watch_dec(&self, session: &str) -> bool {
        watch_dec(&self.inner.text_watchers, session)
    }

    /// Same edges as [`Self::pty_watch_inc`], for a client having the session open.
    pub fn view_watch_inc(&self, session: &str) -> bool {
        watch_inc(&self.inner.view_watchers, session)
    }

    pub fn view_watch_dec(&self, session: &str) -> bool {
        watch_dec(&self.inner.view_watchers, session)
    }

    /// Counts a socket that has the session open as one nobody is at, or no longer.
    pub fn view_away(&self, session: &str, away: bool) {
        if away {
            watch_inc(&self.inner.away_watchers, session);
        } else {
            watch_dec(&self.inner.away_watchers, session);
        }
    }

    /// Whether somebody is at one of this pod's sockets with the session open.
    #[must_use]
    pub fn attended(&self, session: &str) -> bool {
        let count = |watchers: &DashMap<String, usize>| watchers.get(session).map_or(0, |n| *n);
        count(&self.inner.view_watchers) > count(&self.inner.away_watchers)
    }

    /// The pod stops. An endless HTTP answer would hold the drain to its limit,
    /// where a `WebSocket` does not.
    pub fn close_streams(&self) {
        self.inner.closing.send_replace(true);
    }

    /// Resolves once [`Self::close_streams`] was called.
    pub async fn streams_close(&self) {
        let mut closing = self.inner.closing.subscribe();
        let _ = closing.wait_for(|closing| *closing).await;
    }

    /// Sessions some socket on this pod has open.
    #[must_use]
    pub fn viewed_sessions(&self) -> Vec<String> {
        self.inner.view_watchers.iter().map(|e| e.key().clone()).collect()
    }

    // ---- live voice, cluster-wide ----

    pub fn publish_voice(&self, event: VoiceEvent) {
        self.publish(BusEvent::Voice(event));
    }

    #[must_use]
    pub fn subscribe_voice(&self) -> broadcast::Receiver<VoiceEvent> {
        self.inner.voice_tx.subscribe()
    }

    /// Cheap precheck before a session lookup: false when no voice socket is open anywhere.
    #[must_use]
    pub fn any_voice_watch(&self) -> bool {
        !self.inner.voice_watches.is_empty()
    }

    #[must_use]
    pub fn voice_watched(&self, session: &str) -> bool {
        self.voice_watched_at(session, std::time::Instant::now())
    }

    /// Who reads `session` now, without those that only linger.
    #[must_use]
    pub fn voice_watchers(&self, session: &str) -> Vec<Uuid> {
        let now = std::time::Instant::now();
        let reads = |w: &&VoiceWatch| w.reads && w.until > now;
        let watches = self.inner.voice_watches.get(session);
        watches.map(|w| w.iter().filter(reads).map(|w| w.watcher).collect()).unwrap_or_default()
    }

    fn voice_watched_at(&self, session: &str, now: std::time::Instant) -> bool {
        let live = |w: &mut Vec<VoiceWatch>| {
            w.retain(|w| w.until > now);
            !w.is_empty()
        };
        let watched =
            self.inner.voice_watches.get_mut(session).is_some_and(|mut w| live(w.value_mut()));
        if !watched {
            self.inner.voice_watches.remove_if(session, |_, w| w.is_empty());
        }
        watched
    }

    #[must_use]
    pub fn lending(&self) -> &crate::lending::Lending {
        &self.inner.lending
    }

    /// Every pod hears the same news and tells its own sockets.
    fn note_lending(&self, event: &VoiceEvent) {
        if let VoiceEvent::Lending(news) = event {
            self.tell_lending(news);
        }
    }

    fn tell_lending(&self, news: &crate::lending::News) {
        if let Some(c) = self.inner.lending.note(news, std::time::Instant::now()) {
            // The pod that holds the machine's connection passes it on; the others have none.
            if let Some(daemon) = self.inner.daemons.get(&c.at.machine)
                && daemon.try_send(c.ticket()).is_err()
            {
                tracing::warn!(machine = %c.at.machine, "a loan was not told to its machine");
            }
            self.deliver_local(BusEvent::Server(c.told()));
        }
    }

    fn note_voice_watch(
        &self,
        session: &str,
        watcher: Uuid,
        (on, lingers): (bool, bool),
        now: std::time::Instant,
    ) {
        let mut entry = self.inner.voice_watches.entry(session.to_owned()).or_default();
        entry.retain(|w| w.watcher != watcher);
        if on || lingers {
            let keep = if on { VOICE_WATCH_TTL } else { VOICE_LINGER };
            entry.push(VoiceWatch { watcher, until: now + keep, reads: on });
        }
        let empty = entry.is_empty();
        drop(entry);
        if empty {
            self.inner.voice_watches.remove_if(session, |_, w| w.is_empty());
        }
    }

    // ---- point-to-point commands / round-trips ----

    /// Fire-and-forget a [`DaemonFrameDown`] toward `machine`'s daemon WS
    /// (`Reply`, `PermissionResponse`, `Kill`, `Interrupt`, `SetModel`,
    /// `Rename` write-through, `Reconcile` push, …). Local lookup first; a
    /// miss goes to the [`Transport`] (a hard miss under [`NoopTransport`]).
    pub async fn command_daemon(
        &self,
        machine: Uuid,
        frame: DaemonFrameDown,
    ) -> Result<(), BusError> {
        let (frame, span) = traced(machine, frame);
        async {
            let Some(tx) = self.inner.daemons.get(&machine).map(|r| r.clone()) else {
                return self.inner.transport.forward_daemon(machine, frame).await;
            };
            self.deliver(tx, frame).await
        }
        .instrument(span)
        .await
    }

    /// [`Self::command_daemon`] for a frame that belongs to ONE session:
    /// resolved against the announcing connection rather than the machine.
    pub async fn command_daemon_for_session(
        &self,
        machine: Uuid,
        session_id: &str,
        frame: DaemonFrameDown,
    ) -> Result<(), BusError> {
        let (frame, span) = traced(machine, frame);
        async {
            let Some(tx) = self.routable_session_channel(machine, session_id).await else {
                return self.inner.transport.forward_daemon(machine, frame).await;
            };
            self.deliver(tx, frame).await
        }
        .instrument(span)
        .await
    }

    /// Deliver only on a connection that advertised bound permissions. A peer
    /// channel cannot be verified here, so an unverified route is refused.
    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    pub async fn command_bound_permission(
        &self,
        machine: Uuid,
        session_id: &str,
        frame: DaemonFrameDown,
    ) -> Result<(), BusError> {
        let tx = self
            .routable_session_channel(machine, session_id)
            .await
            .ok_or(BusError::PermissionUnbound)?;
        let verified = self.inner.conns.iter().any(|entry| {
            entry.value().1.same_channel(&tx)
                && self.inner.bound_permission_requests.contains_key(entry.key())
        });
        if !verified {
            return Err(BusError::PermissionUnbound);
        }
        let (frame, span) = traced(machine, frame);
        self.deliver(tx, frame).instrument(span).await
    }

    /// [`Self::request_daemon`] for a round-trip that belongs to ONE session.
    pub async fn request_daemon_for_session(
        &self,
        machine: Uuid,
        session_id: &str,
        request: DaemonRequest,
    ) -> Result<DaemonResponse, BusError> {
        let Some(tx) = self.routable_session_channel(machine, session_id).await else {
            return self.inner.transport.request_daemon(machine, request).await;
        };
        self.request_daemon_via(tx, request).await
    }

    /// [`Self::command_daemon_local`] for a frame that belongs to ONE session.
    pub async fn command_daemon_local_for_session(
        &self,
        machine: Uuid,
        session_id: &str,
        frame: DaemonFrameDown,
    ) -> Result<(), BusError> {
        let Some(tx) = self.session_channel(machine, session_id) else {
            return Err(BusError::NoDaemon(machine));
        };
        let (frame, span) = traced(machine, frame);
        self.deliver(tx, frame).instrument(span).await
    }

    /// [`Self::request_daemon_local`] for a round-trip that belongs to ONE
    /// session.
    pub async fn request_daemon_local_for_session(
        &self,
        machine: Uuid,
        session_id: &str,
        request: DaemonRequest,
    ) -> Result<DaemonResponse, BusError> {
        let Some(tx) = self.session_channel(machine, session_id) else {
            return Err(BusError::NoDaemon(machine));
        };
        self.request_daemon_via(tx, request).await
    }

    /// [`Self::command_daemon`] restricted to THIS pod's registry — a miss is a
    /// hard [`BusError::NoDaemon`], never the transport. Used by the internal
    /// peer-ingest endpoints, whose loop guard is exactly "deliver
    /// locally or fail; never re-forward".
    pub async fn command_daemon_local(
        &self,
        machine: Uuid,
        frame: DaemonFrameDown,
    ) -> Result<(), BusError> {
        let Some(tx) = self.inner.daemons.get(&machine).map(|r| r.clone()) else {
            return Err(BusError::NoDaemon(machine));
        };
        let (frame, span) = traced(machine, frame);
        self.deliver(tx, frame).instrument(span).await
    }

    /// Fire-and-forget a [`DispatcherFrameDown`] toward an enrolled dispatcher
    /// connected to THIS pod (peer-ingest loop guard).
    pub async fn command_dispatcher_local(
        &self,
        dispatcher: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<(), BusError> {
        let Some(tx) = self.inner.dispatchers.get(&dispatcher).map(|r| r.clone()) else {
            return Err(BusError::NoDispatcher(dispatcher));
        };
        tx.send(frame).await.map_err(|_| BusError::Closed)
    }

    /// Correlated daemon round-trip: mint a request id, park the reply
    /// oneshot, send the frame, and await the matching result (fired by the
    /// daemon WS read loop via [`Self::resolve_stage_files`] /
    /// [`Self::resolve_list_dirs`]) within the request's timeout.
    pub async fn request_daemon(
        &self,
        machine: Uuid,
        request: DaemonRequest,
    ) -> Result<DaemonResponse, BusError> {
        let Some(tx) = self.inner.daemons.get(&machine).map(|r| r.clone()) else {
            return self.inner.transport.request_daemon(machine, request).await;
        };
        self.request_daemon_via(tx, request).await
    }

    /// [`Self::request_daemon`] restricted to THIS pod's registry (peer-ingest
    /// loop guard) — a miss is a hard [`BusError::NoDaemon`].
    pub async fn request_daemon_local(
        &self,
        machine: Uuid,
        request: DaemonRequest,
    ) -> Result<DaemonResponse, BusError> {
        let Some(tx) = self.inner.daemons.get(&machine).map(|r| r.clone()) else {
            return Err(BusError::NoDaemon(machine));
        };
        self.request_daemon_via(tx, request).await
    }

    /// The correlated round-trip against an already-resolved local daemon
    /// channel: mint the request id, park the oneshot, send, await with the
    /// request's timeout.
    async fn request_daemon_via(
        &self,
        tx: mpsc::Sender<DaemonFrameDown>,
        request: DaemonRequest,
    ) -> Result<DaemonResponse, BusError> {
        let request_id = Uuid::new_v4();
        let inner = &self.inner;
        match request {
            DaemonRequest::StageFiles { adapter_id, local_id, uploads } => {
                let budget = stage_timeout(&uploads);
                let frame =
                    DaemonFrameDown::StageFiles { request_id, adapter_id, local_id, uploads };
                round_trip(&tx, &inner.pending_stage, request_id, frame, budget)
                    .await?
                    .map(DaemonResponse::StagedFiles)
                    .map_err(BusError::Staging)
            }
            DaemonRequest::ListDirs { path } => {
                let frame = DaemonFrameDown::ListDirs { request_id, path };
                round_trip(&tx, &inner.pending_listdirs, request_id, frame, LIST_DIRS_TIMEOUT)
                    .await?
                    .map(DaemonResponse::Dirs)
                    .map_err(BusError::ListDirs)
            }
            DaemonRequest::GitInfo { path, include_dirty } => {
                let frame = DaemonFrameDown::GitInfo { request_id, path, include_dirty };
                round_trip(&tx, &inner.pending_gitinfo, request_id, frame, LIST_DIRS_TIMEOUT)
                    .await?
                    .map(DaemonResponse::GitInfo)
                    .map_err(BusError::GitInfo)
            }
            DaemonRequest::ReadFile { path, max_bytes, cwd } => {
                let frame = DaemonFrameDown::ReadFile { request_id, path, max_bytes, cwd };
                round_trip(&tx, &inner.pending_readfile, request_id, frame, READ_FILE_TIMEOUT)
                    .await?
                    .map(DaemonResponse::File)
                    .map_err(BusError::ReadFile)
            }
            DaemonRequest::TranscriptAudit { dry_run } => {
                let frame = DaemonFrameDown::TranscriptAudit { request_id, dry_run };
                let pending = &inner.pending_transcript_audit;
                round_trip(&tx, pending, request_id, frame, TRANSCRIPT_AUDIT_TIMEOUT)
                    .await?
                    .map(|report| DaemonResponse::TranscriptAudit(Box::new(report)))
                    .map_err(BusError::TranscriptAudit)
            }
            DaemonRequest::Answer { within, .. } => {
                self.ping(&tx, within).await.map(DaemonResponse::Answered)
            }
            DaemonRequest::Diagnose { adapter_id, local_id } => {
                // Rides the generic Command frame: only the adapter's driver
                // can see the per-session facts. The reply arrives as an
                // `AdapterEvent::Diagnose` (routes::daemon fires
                // `resolve_diagnose` with the echoed request id).
                let frame = DaemonFrameDown::Command {
                    adapter_id,
                    command: Box::new(AdapterCommand::Diagnose { local_id, request_id }),
                    trace: current_carrier(),
                };
                round_trip(&tx, &inner.pending_diagnose, request_id, frame, DIAGNOSE_TIMEOUT)
                    .await
                    .map(DaemonResponse::Diagnose)
            }
        }
    }

    /// Correlated dispatcher round-trip (Dispatch/Status/Cancel).
    /// The caller mints `request_id` and embeds it in `frame`; the bus parks
    /// the reply oneshot under it and awaits the matching
    /// [`DispatcherFrameUp`] (fired by the dispatcher WS read loop via
    /// [`Self::resolve_dispatcher_reply`]).
    pub async fn request_dispatcher(
        &self,
        dispatcher: Uuid,
        request_id: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<DispatcherFrameUp, BusError> {
        let Some(tx) = self.inner.dispatchers.get(&dispatcher).map(|r| r.clone()) else {
            return self.inner.transport.request_dispatcher(dispatcher, request_id, frame).await;
        };
        self.request_dispatcher_via(tx, request_id, frame).await
    }

    /// [`Self::request_dispatcher`] restricted to THIS pod's registry
    /// (peer-ingest loop guard) — a miss is a hard
    /// [`BusError::NoDispatcher`].
    pub async fn request_dispatcher_local(
        &self,
        dispatcher: Uuid,
        request_id: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<DispatcherFrameUp, BusError> {
        let Some(tx) = self.inner.dispatchers.get(&dispatcher).map(|r| r.clone()) else {
            return Err(BusError::NoDispatcher(dispatcher));
        };
        self.request_dispatcher_via(tx, request_id, frame).await
    }

    async fn request_dispatcher_via(
        &self,
        tx: mpsc::Sender<DispatcherFrameDown>,
        request_id: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<DispatcherFrameUp, BusError> {
        let budget = if matches!(frame, DispatcherFrameDown::Dispatch { .. }) {
            DISPATCH_REPLY_TIMEOUT
        } else {
            DISPATCHER_TIMEOUT
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        self.inner.pending_dispatcher.insert(request_id, reply_tx);
        let _pending = PendingReply { map: &self.inner.pending_dispatcher, request_id };

        tx.send(frame).await.map_err(|_| BusError::Closed)?;
        match tokio::time::timeout(budget, reply_rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err(BusError::Disconnected),
            Err(_) => Err(BusError::Timeout),
        }
    }

    // ---- inbound correlation (WS read loops fire the parked oneshots) ----

    /// Fire the oneshot a stage-files round-trip is awaiting. Returns `false`
    /// for an unknown request id (the route already timed out).
    pub fn resolve_stage_files(&self, request_id: Uuid, outcome: StageFilesOutcome) -> bool {
        answer(&self.inner.pending_stage, request_id, outcome)
    }

    /// Fire the oneshot a list-dirs round-trip is awaiting. Returns `false`
    /// for an unknown request id.
    pub fn resolve_list_dirs(&self, request_id: Uuid, outcome: ListDirsOutcome) -> bool {
        answer(&self.inner.pending_listdirs, request_id, outcome)
    }

    /// Fire the oneshot a git-info round-trip is awaiting. Returns `false`
    /// for an unknown request id.
    pub fn resolve_git_info(&self, request_id: Uuid, outcome: GitInfoOutcome) -> bool {
        answer(&self.inner.pending_gitinfo, request_id, outcome)
    }

    /// Fire the oneshot a read-file round-trip is awaiting. Returns `false`
    /// for an unknown request id.
    pub fn resolve_read_file(&self, request_id: Uuid, outcome: ReadFileOutcome) -> bool {
        answer(&self.inner.pending_readfile, request_id, outcome)
    }

    /// Fire the oneshot a transcript audit is awaiting. Returns `false` for an
    /// unknown request id.
    pub fn resolve_transcript_audit(
        &self,
        request_id: Uuid,
        outcome: TranscriptAuditOutcome,
    ) -> bool {
        answer(&self.inner.pending_transcript_audit, request_id, outcome)
    }

    /// Fire the oneshot a session-diagnose round-trip is awaiting.
    /// Returns `false` for an unknown request id (the route already timed
    /// out, or a spooled reply was replayed after a daemon reconnect).
    pub fn resolve_diagnose(&self, request_id: Uuid, report: Box<SessionDiagnose>) -> bool {
        answer(&self.inner.pending_diagnose, request_id, report)
    }

    /// Fire the oneshot a dispatcher round-trip is awaiting. Returns `false`
    /// for an unknown request id.
    pub fn resolve_dispatcher_reply(&self, request_id: Uuid, frame: DispatcherFrameUp) -> bool {
        answer(&self.inner.pending_dispatcher, request_id, frame)
    }

    // ---- pub/sub ----

    /// Publish an event to this pod's subscribers, handing it to the
    /// transport for cross-pod relay (a no-op under [`NoopTransport`]).
    /// Infallible for callers: "nobody listening" is not an error, matching
    /// the pre-bus `let _ = tx.send(..)` discipline.
    pub fn publish(&self, event: BusEvent) {
        self.inner.transport.relay(&event);
        self.deliver_local(event);
    }

    /// Deliver an event to THIS pod's subscribers only, without handing it to
    /// the transport. This is the peer-ingest half of [`Self::publish`]:
    /// events relayed from another pod land here, so they can never
    /// be re-relayed and loop around the mesh.
    pub fn deliver_local(&self, event: BusEvent) {
        match event {
            BusEvent::Session { session_id, event: agent_event } => {
                if let Some(tx) = self.inner.session_streams.get(&session_id) {
                    let _ = tx.send(agent_event);
                }
            }
            BusEvent::Server(server_event) => {
                if self.inner.server_tx.receiver_count() == 0 {
                    return;
                }
                if let Some(frame) = ServerFrame::encode(server_event) {
                    let _ = self.inner.server_tx.send(frame);
                }
            }
            BusEvent::Voice(voice_event) => {
                if let VoiceEvent::Watch { session_id, watcher, on, lingers } = &voice_event {
                    let how = (*on, *lingers);
                    self.note_voice_watch(session_id, *watcher, how, std::time::Instant::now());
                }
                self.note_lending(&voice_event);
                let _ = self.inner.voice_tx.send(voice_event);
            }
        }
    }

    /// Convenience for the dominant call shape: publish a [`ServerEvent`].
    pub fn publish_server(&self, event: ServerEvent) {
        self.publish(BusEvent::Server(event));
    }

    /// Subscribe to a registered session's agent stream. `None` for sessions
    /// with no live stream channel (historical/terminated) — this is expected,
    /// mirroring the pre-bus `registry.subscribe`.
    #[must_use]
    pub fn subscribe_session(&self, session_id: &str) -> Option<broadcast::Receiver<AgentEvent>> {
        self.inner.session_streams.get(session_id).map(|tx| tx.subscribe())
    }

    /// Subscribe to the cluster-wide server event stream.
    #[must_use]
    pub fn subscribe_server(&self) -> broadcast::Receiver<ServerFrame> {
        self.inner.server_tx.subscribe()
    }

    /// Create (or reuse) the stream channel for a registering session and
    /// return its sender. Reuse-on-reregister keeps current WS subscribers
    /// from seeing the broadcast channel close and losing their stream until
    /// they manually reopen the pane — the pre-bus `registry.register`
    /// semantics.
    pub fn register_session_stream(&self, session_id: &str) -> broadcast::Sender<AgentEvent> {
        self.inner
            .session_streams
            .entry(session_id.to_owned())
            .or_insert_with(|| broadcast::channel(CHANNEL_CAPACITY).0)
            .clone()
    }

    /// Drop a deregistering session's stream channel; live subscribers see
    /// `Closed` once the last sender is gone, as they did when the registry
    /// handle owned the channel.
    pub fn deregister_session_stream(&self, session_id: &str) {
        self.inner.session_streams.remove(session_id);
    }
}

fn watch_inc(watchers: &DashMap<String, usize>, session: &str) -> bool {
    let mut entry = watchers.entry(session.to_owned()).or_insert(0);
    *entry += 1;
    *entry == 1
}

fn watch_dec(watchers: &DashMap<String, usize>, session: &str) -> bool {
    use dashmap::mapref::entry::Entry;
    match watchers.entry(session.to_owned()) {
        Entry::Occupied(mut e) => {
            let v = e.get_mut();
            *v = v.saturating_sub(1);
            if *v == 0 {
                e.remove();
                true
            } else {
                false
            }
        }
        Entry::Vacant(_) => false,
    }
}

/// Park a reply slot in `pending`, send `frame` and wait for the reply. The
/// slot is dropped however this ends, a cancelled wait included.
async fn round_trip<T>(
    tx: &mpsc::Sender<DaemonFrameDown>,
    pending: &DashMap<Uuid, oneshot::Sender<T>>,
    request_id: Uuid,
    frame: DaemonFrameDown,
    timeout: std::time::Duration,
) -> Result<T, BusError> {
    let (reply_tx, reply_rx) = oneshot::channel();
    pending.insert(request_id, reply_tx);
    let _pending = PendingReply { map: pending, request_id };
    tx.send(frame).await.map_err(|_| BusError::Closed)?;
    match tokio::time::timeout(timeout, unless_closed(tx, reply_rx)).await {
        Ok(Ok(reply)) => Ok(reply),
        Ok(Err(_)) => Err(BusError::Closed),
        Err(_) => Err(BusError::Timeout),
    }
}

/// Fire the oneshot parked under `request_id`. `false` when none is: the
/// request already timed out. A receiver that is gone is ignored.
fn answer<T>(pending: &DashMap<Uuid, oneshot::Sender<T>>, request_id: Uuid, reply: T) -> bool {
    pending
        .remove(&request_id)
        .map(|(_, reply_tx)| {
            let _ = reply_tx.send(reply);
        })
        .is_some()
}

/// A parked daemon reply, abandoned as soon as the connection the request went
/// out on closes: a reply can only come back on that connection.
async fn unless_closed<T>(
    tx: &mpsc::Sender<DaemonFrameDown>,
    reply_rx: oneshot::Receiver<T>,
) -> Result<T, oneshot::error::RecvError> {
    tokio::select! {
        biased;
        reply = reply_rx => reply,
        () = tx.closed() => {
            let (abandoned, reply_rx) = oneshot::channel::<T>();
            drop(abandoned);
            reply_rx.await
        }
    }
}

/// The calling span's W3C context, to stamp on a frame as it is built: frames
/// queue, so the context at socket-write time is not the caller's.
#[must_use]
pub fn current_carrier() -> Option<TraceCarrier> {
    cctui_telemetry::current_traceparent()
        .map(|(traceparent, tracestate)| TraceCarrier { traceparent, tracestate })
}

/// Open the `ws.send` producer span for a `Command` and stamp its context on
/// the frame. A frame that already carries a trace (relayed by a peer pod)
/// keeps its original one.
fn traced(machine: Uuid, mut frame: DaemonFrameDown) -> (DaemonFrameDown, tracing::Span) {
    if !cctui_telemetry::enabled() || !matches!(frame, DaemonFrameDown::Command { .. }) {
        return (frame, tracing::Span::none());
    }
    let span = tracing::info_span!(
        "ws.send",
        otel.kind = "producer",
        messaging.system = "cctui-ws",
        messaging.operation = "publish",
        messaging.destination.name = %machine,
    );
    if let DaemonFrameDown::Command { trace, .. } = &mut frame
        && trace.is_none()
    {
        *trace = span.in_scope(current_carrier);
    }
    (frame, span)
}

fn is_interrupt(frame: &DaemonFrameDown) -> bool {
    matches!(frame, DaemonFrameDown::Command { command, .. }
        if matches!(command.as_ref(), AdapterCommand::Interrupt { .. }))
}

/// The session a down-frame belongs to, when it is session-scoped.
#[must_use]
pub fn frame_session(frame: &DaemonFrameDown) -> Option<&str> {
    match frame {
        DaemonFrameDown::Command { command, .. } => command.local_id(),
        DaemonFrameDown::TranscriptAck { session_marks, .. } => {
            session_marks.first().map(|(id, _)| id.as_str())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bus() -> Bus {
        Bus::new(Box::new(NoopTransport))
    }

    fn text_event(content: &str) -> AgentEvent {
        AgentEvent::Text {
            content: content.into(),
            meta: false,
            kind: None,
            operation: None,
            ts: 0,
            message_id: None,
            usage: None,
            seq: None,
            turn_id: None,
            degraded: false,
        }
    }

    #[tokio::test]
    async fn command_daemon_delivers_locally() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);

        bus.command_daemon(
            machine,
            DaemonFrameDown::Reconcile {
                adapters: Vec::new(),
                secret_scrub: cctui_proto::ws::SecretScrubConfig::default(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(rx.recv().await, Some(DaemonFrameDown::Reconcile { .. })));
    }

    #[tokio::test]
    async fn a_relayed_command_keeps_its_original_trace() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);
        let carrier = TraceCarrier {
            traceparent: "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".into(),
            tracestate: None,
        };
        let DaemonFrameDown::Command { adapter_id, command, .. } = reply("s1") else {
            unreachable!()
        };
        let frame = DaemonFrameDown::Command { adapter_id, command, trace: Some(carrier.clone()) };
        bus.command_daemon_local(machine, frame).await.unwrap();
        let Some(DaemonFrameDown::Command { trace, .. }) = rx.recv().await else {
            panic!("expected Command")
        };
        assert_eq!(trace, Some(carrier));
    }

    #[tokio::test]
    async fn an_untraced_caller_sends_no_carrier() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);
        bus.command_daemon(machine, reply("s1")).await.unwrap();
        let Some(DaemonFrameDown::Command { trace, .. }) = rx.recv().await else {
            panic!("expected Command")
        };
        assert_eq!(trace, None);
    }

    fn reply(local_id: &str) -> DaemonFrameDown {
        DaemonFrameDown::Command {
            adapter_id: "claude-code".into(),
            command: Box::new(AdapterCommand::Reply {
                local_id: local_id.into(),
                recover_auth: false,
                text: "hi".into(),
                ask_picks: None,
                env: std::collections::BTreeMap::new(),
                command_id: None,
                turn_id: None,
                prompt_id: None,
            }),
            trace: None,
        }
    }

    fn interrupt(local_id: &str) -> DaemonFrameDown {
        DaemonFrameDown::Command {
            adapter_id: "claude-code".into(),
            command: Box::new(AdapterCommand::Interrupt {
                local_id: local_id.into(),
                command_id: None,
            }),
            trace: None,
        }
    }

    #[tokio::test]
    async fn an_interrupt_takes_the_priority_lane_past_a_full_queue() {
        let bus = bus();
        let (machine, conn) = (Uuid::new_v4(), Uuid::new_v4());
        let (tx, _rx) = mpsc::channel(1);
        tx.try_send(reply("s1")).unwrap();
        let (priority_tx, mut priority_rx) = mpsc::channel(4);
        bus.register_daemon(machine, conn, tx);
        bus.register_daemon_priority(conn, priority_tx);
        bus.bind_session_conn("s1", conn);

        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            bus.command_daemon_for_session(machine, "s1", interrupt("s1")),
        )
        .await
        .expect("an interrupt must not wait for the ordinary queue")
        .unwrap();
        assert!(matches!(
            priority_rx.try_recv(),
            Ok(DaemonFrameDown::Command { command, .. })
                if matches!(*command, AdapterCommand::Interrupt { .. })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_to_a_connection_that_stopped_draining_gives_up_within_a_bound() {
        let bus = bus();
        let (machine, conn) = (Uuid::new_v4(), Uuid::new_v4());
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(reply("s0")).unwrap();
        bus.register_daemon(machine, conn, tx);
        bus.bind_session_conn("s1", conn);

        let sent = tokio::time::timeout(
            std::time::Duration::from_mins(1),
            bus.command_daemon_for_session(machine, "s1", reply("s1")),
        )
        .await
        .expect("a send to a connection that never drains must not wait forever");
        assert!(matches!(sent, Err(BusError::Timeout)), "{sent:?}");
        assert_eq!(replied_to(&rx.try_recv().unwrap()), "s0");
        assert!(rx.try_recv().is_err(), "the refused command was not queued behind the stall");
    }

    #[tokio::test]
    async fn without_a_priority_lane_an_interrupt_keeps_the_ordinary_channel() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(4);
        bus.register_daemon(machine, Uuid::new_v4(), tx);
        bus.command_daemon(machine, interrupt("s1")).await.unwrap();
        assert!(matches!(rx.try_recv(), Ok(DaemonFrameDown::Command { .. })));
    }

    #[tokio::test]
    async fn only_interrupts_take_the_priority_lane() {
        let bus = bus();
        let (machine, conn) = (Uuid::new_v4(), Uuid::new_v4());
        let (tx, mut rx) = mpsc::channel(4);
        let (priority_tx, mut priority_rx) = mpsc::channel(4);
        bus.register_daemon(machine, conn, tx);
        bus.register_daemon_priority(conn, priority_tx);
        bus.command_daemon(machine, reply("s1")).await.unwrap();
        assert!(priority_rx.try_recv().is_err());
        assert_eq!(replied_to(&rx.try_recv().unwrap()), "s1");
    }

    #[tokio::test]
    async fn closing_a_connection_drops_its_priority_lane() {
        let bus = bus();
        let (machine, conn) = (Uuid::new_v4(), Uuid::new_v4());
        let (tx, _rx) = mpsc::channel(4);
        let (priority_tx, _priority_rx) = mpsc::channel(4);
        bus.register_daemon(machine, conn, tx.clone());
        bus.register_daemon_priority(conn, priority_tx);
        bus.unregister_daemon(machine, conn, &tx);
        assert!(bus.priority_lane(&tx).is_none());
    }

    fn replied_to(frame: &DaemonFrameDown) -> String {
        let DaemonFrameDown::Command { command, .. } = frame else { panic!("expected Command") };
        let AdapterCommand::Reply { local_id, .. } = &**command else { panic!("expected Reply") };
        local_id.clone()
    }

    /// Two dispatched worker pods share one `dispatch` machine identity: each
    /// session's command must reach the connection that announced it, never
    /// whichever pod connected last.
    #[tokio::test]
    async fn session_commands_route_to_the_announcing_connection() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx_a, mut rx_a) = mpsc::channel(8);
        let (tx_b, mut rx_b) = mpsc::channel(8);
        let conn_a = Uuid::new_v4();
        let conn_b = Uuid::new_v4();
        bus.register_daemon(machine, conn_a, tx_a);
        bus.register_daemon(machine, conn_b, tx_b);
        bus.bind_session_conn("sess-a", conn_a);
        bus.bind_session_conn("sess-b", conn_b);

        bus.command_daemon_for_session(machine, "sess-a", reply("sess-a")).await.unwrap();
        bus.command_daemon_for_session(machine, "sess-b", reply("sess-b")).await.unwrap();

        assert_eq!(replied_to(&rx_a.recv().await.unwrap()), "sess-a");
        assert_eq!(replied_to(&rx_b.recv().await.unwrap()), "sess-b");
        assert!(rx_a.try_recv().is_err(), "conn A must not see conn B's session");
        assert!(rx_b.try_recv().is_err(), "conn B must not see conn A's session");
    }

    /// A binding from a connection of another machine never overrides the
    /// session's owning machine.
    #[tokio::test]
    async fn a_foreign_connections_binding_does_not_capture_the_session() {
        let bus = bus();
        let owner = Uuid::new_v4();
        let intruder = Uuid::new_v4();
        let (tx_a, mut rx_a) = mpsc::channel(8);
        let (tx_b, mut rx_b) = mpsc::channel(8);
        let conn_b = Uuid::new_v4();
        bus.register_daemon(owner, Uuid::new_v4(), tx_a);
        bus.register_daemon(intruder, conn_b, tx_b);
        bus.bind_session_conn("sess", conn_b);

        bus.command_daemon_for_session(owner, "sess", reply("sess")).await.unwrap();
        assert_eq!(replied_to(&rx_a.recv().await.unwrap()), "sess");
        assert!(rx_b.try_recv().is_err(), "the intruder must not receive the session's frames");
    }

    /// The ordinary single-connection machine: an unannounced session still
    /// routes exactly as it did before per-connection routing existed.
    #[tokio::test]
    async fn single_connection_machine_keeps_the_machine_fallback() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);

        bus.command_daemon_for_session(machine, "never-announced", reply("never-announced"))
            .await
            .unwrap();
        assert_eq!(replied_to(&rx.recv().await.unwrap()), "never-announced");
    }

    /// Owns `peer_session` on a peer pod; records what it was asked to forward.
    struct PeerOwns {
        peer_session: &'static str,
        forwarded: std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>,
    }

    #[async_trait::async_trait]
    impl Transport for PeerOwns {
        async fn forward_daemon(&self, _: Uuid, frame: DaemonFrameDown) -> Result<(), BusError> {
            let session = frame_session(&frame).map(ToOwned::to_owned);
            self.forwarded.lock().unwrap().push(session);
            Ok(())
        }
        async fn forward_dispatcher(
            &self,
            d: Uuid,
            _: DispatcherFrameDown,
        ) -> Result<(), BusError> {
            Err(BusError::NoDispatcher(d))
        }
        async fn request_daemon(
            &self,
            m: Uuid,
            _: DaemonRequest,
        ) -> Result<DaemonResponse, BusError> {
            Err(BusError::NoDaemon(m))
        }
        async fn request_dispatcher(
            &self,
            d: Uuid,
            _: Uuid,
            _: DispatcherFrameDown,
        ) -> Result<DispatcherFrameUp, BusError> {
            Err(BusError::NoDispatcher(d))
        }
        fn relay(&self, _: &BusEvent) {}
        async fn session_elsewhere(&self, session_id: &str) -> bool {
            session_id == self.peer_session
        }
    }

    /// Two replicas, each terminating one pod of the shared `dispatch`
    /// identity: a session announced on the peer must be forwarded there, not
    /// handed to this replica's lone connection, which is another worker.
    #[tokio::test]
    async fn a_session_announced_on_a_peer_is_forwarded_not_sent_to_the_local_pod() {
        let forwarded = std::sync::Arc::default();
        let bus = Bus::new(Box::new(PeerOwns {
            peer_session: "theirs",
            forwarded: std::sync::Arc::clone(&forwarded),
        }));
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        let conn = Uuid::new_v4();
        bus.register_daemon(machine, conn, tx);
        bus.bind_session_conn("mine", conn);

        bus.command_daemon_for_session(machine, "theirs", reply("theirs")).await.unwrap();
        bus.command_daemon_for_session(machine, "theirs", child_spawn("theirs")).await.unwrap();
        assert!(rx.try_recv().is_err(), "the local pod must not receive the peer's session");
        assert_eq!(
            *forwarded.lock().unwrap(),
            vec![Some("theirs".to_owned()), Some("theirs".to_owned())]
        );

        bus.command_daemon_for_session(machine, "mine", reply("mine")).await.unwrap();
        bus.command_daemon_for_session(machine, "unannounced", reply("unannounced")).await.unwrap();
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_ok(), "an unannounced session keeps the sole-connection fallback");
        assert_eq!(forwarded.lock().unwrap().len(), 2);
    }

    /// A shared identity with no binding is ambiguous: refuse loudly rather
    /// than deliver one worker's command to another's.
    /// An ordinary machine's overlapping connections are one daemon's
    /// reconnect: an unannounced session's command takes the newest one
    /// instead of being refused, locally and on a forwarded delivery.
    #[tokio::test]
    async fn an_exclusive_machines_newest_connection_takes_unannounced_sessions() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (old_tx, mut old_rx) = mpsc::channel(8);
        let (new_tx, mut new_rx) = mpsc::channel(8);
        bus.register_exclusive_daemon(machine, Uuid::new_v4(), old_tx);
        let new_conn = Uuid::new_v4();
        bus.register_exclusive_daemon(machine, new_conn, new_tx.clone());

        bus.command_daemon_for_session(machine, "unannounced", reply("unannounced")).await.unwrap();
        bus.command_daemon_local_for_session(machine, "archived", reply("archived")).await.unwrap();
        assert_eq!(replied_to(&new_rx.recv().await.unwrap()), "unannounced");
        assert_eq!(replied_to(&new_rx.recv().await.unwrap()), "archived");
        assert!(old_rx.try_recv().is_err(), "the superseded connection gets nothing");

        assert!(bus.unregister_daemon(machine, new_conn, &new_tx));
        let (shared_a, _rx_a) = mpsc::channel(8);
        let (shared_b, _rx_b) = mpsc::channel(8);
        let other = Uuid::new_v4();
        bus.register_daemon(other, Uuid::new_v4(), shared_a);
        bus.register_daemon(other, Uuid::new_v4(), shared_b);
        let err = bus
            .command_daemon_local_for_session(other, "unannounced", reply("unannounced"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, BusError::NoDaemon(m) if m == other),
            "a shared identity still refuses"
        );
    }

    #[tokio::test]
    async fn unbound_session_on_a_shared_machine_is_no_daemon() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx_a, mut rx_a) = mpsc::channel(8);
        let (tx_b, mut rx_b) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx_a);
        bus.register_daemon(machine, Uuid::new_v4(), tx_b);

        let err = bus
            .command_daemon_for_session(machine, "never-announced", reply("never-announced"))
            .await
            .unwrap_err();
        assert!(matches!(err, BusError::NoDaemon(m) if m == machine));
        assert!(rx_a.try_recv().is_err());
        assert!(rx_b.try_recv().is_err());
    }

    fn child_spawn(parent: &str) -> DaemonFrameDown {
        DaemonFrameDown::Command {
            adapter_id: "codex".into(),
            command: Box::new(AdapterCommand::Spawn {
                spec: cctui_proto::adapter::SessionSpec {
                    adapter_id: cctui_proto::adapter::AdapterId::new("codex"),
                    working_dir: Some("/workspace".into()),
                    prompt: Some("review".into()),
                    name: None,
                    permission_mode: None,
                    effort: None,
                    model: None,
                    service_tier: None,
                    env: std::collections::BTreeMap::new(),
                    bootstrap: serde_json::Value::Null,
                    parent_local_id: Some(parent.to_owned()),
                    hook_policy: None,
                },
                command_id: Some(Uuid::new_v4()),
                session_id: Some(Uuid::new_v4()),
            }),
            trace: None,
        }
    }

    /// A `CctuiAgent` child must boot next to its parent: the spawn frame
    /// follows the parent's announcing connection, not the pod that connected
    /// last under the shared `dispatch` identity.
    #[tokio::test]
    async fn a_child_spawn_lands_on_the_parents_connection() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx_parent, mut rx_parent) = mpsc::channel(8);
        let (tx_newest, mut rx_newest) = mpsc::channel(8);
        let conn_parent = Uuid::new_v4();
        bus.register_daemon(machine, conn_parent, tx_parent);
        bus.bind_session_conn("parent", conn_parent);
        bus.register_daemon(machine, Uuid::new_v4(), tx_newest);

        let frame = child_spawn("parent");
        assert_eq!(frame_session(&frame), Some("parent"));
        bus.command_daemon_for_session(machine, "parent", frame).await.unwrap();
        assert!(matches!(rx_parent.recv().await, Some(DaemonFrameDown::Command { .. })));
        assert!(rx_newest.try_recv().is_err());
    }

    /// One pod's exit must not unbind its neighbour's sessions, and the
    /// surviving connection becomes the machine's sole — hence unambiguous —
    /// daemon again.
    #[tokio::test]
    async fn closing_a_connection_drops_only_its_own_bindings() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx_a, _rx_a) = mpsc::channel::<DaemonFrameDown>(8);
        let (tx_b, mut rx_b) = mpsc::channel(8);
        let conn_a = Uuid::new_v4();
        let conn_b = Uuid::new_v4();
        bus.register_daemon(machine, conn_a, tx_a.clone());
        bus.register_daemon(machine, conn_b, tx_b.clone());
        bus.bind_session_conn("sess-a", conn_a);
        bus.bind_session_conn("sess-b", conn_b);

        // A's WS closes. B is the newest connection, so the machine entry is
        // still B's and A's cleanup must leave it alone.
        assert!(!bus.unregister_daemon(machine, conn_a, &tx_a));

        bus.command_daemon_for_session(machine, "sess-b", reply("sess-b")).await.unwrap();
        assert_eq!(replied_to(&rx_b.recv().await.unwrap()), "sess-b");

        // A's binding is gone, but the machine now has one live connection, so
        // the fallback applies again.
        bus.command_daemon_for_session(machine, "sess-a", reply("sess-a")).await.unwrap();
        assert_eq!(replied_to(&rx_b.recv().await.unwrap()), "sess-a");

        assert!(bus.unregister_daemon(machine, conn_b, &tx_b));
        let err =
            bus.command_daemon_for_session(machine, "sess-b", reply("sess-b")).await.unwrap_err();
        assert!(matches!(err, BusError::NoDaemon(m) if m == machine));
    }

    #[tokio::test]
    async fn the_newest_connection_closing_first_hands_the_machine_to_a_sibling() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx_a, mut rx_a) = mpsc::channel::<DaemonFrameDown>(8);
        let (tx_b, _rx_b) = mpsc::channel::<DaemonFrameDown>(8);
        let conn_a = Uuid::new_v4();
        let conn_b = Uuid::new_v4();
        bus.register_daemon(machine, conn_a, tx_a.clone());
        bus.register_daemon(machine, conn_b, tx_b.clone());

        assert!(!bus.unregister_daemon(machine, conn_b, &tx_b));
        assert!(bus.daemon_connected(machine));
        bus.command_daemon(
            machine,
            DaemonFrameDown::Reconcile {
                adapters: Vec::new(),
                secret_scrub: cctui_proto::ws::SecretScrubConfig::default(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(rx_a.recv().await, Some(DaemonFrameDown::Reconcile { .. })));

        assert!(bus.unregister_daemon(machine, conn_a, &tx_a));
        assert!(!bus.daemon_connected(machine));
    }

    #[tokio::test]
    async fn an_exclusive_machine_never_falls_back_to_its_superseded_connection() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (old_tx, mut old_rx) = mpsc::channel::<DaemonFrameDown>(8);
        let (new_tx, _new_rx) = mpsc::channel::<DaemonFrameDown>(8);
        let old_conn = Uuid::new_v4();
        let new_conn = Uuid::new_v4();
        bus.register_exclusive_daemon(machine, old_conn, old_tx.clone());
        bus.register_exclusive_daemon(machine, new_conn, new_tx.clone());

        assert!(bus.unregister_daemon(machine, new_conn, &new_tx));
        assert!(!bus.daemon_connected(machine));
        assert_eq!(bus.machine_conn(machine), None);
        assert!(old_rx.try_recv().is_err());
        assert!(!bus.unregister_daemon(machine, old_conn, &old_tx));
    }

    /// A session that migrates to a new pod follows its newest announcement.
    #[tokio::test]
    async fn rebinding_a_session_moves_it_to_the_new_connection() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx_a, mut rx_a) = mpsc::channel(8);
        let (tx_b, mut rx_b) = mpsc::channel(8);
        let conn_a = Uuid::new_v4();
        let conn_b = Uuid::new_v4();
        bus.register_daemon(machine, conn_a, tx_a);
        bus.register_daemon(machine, conn_b, tx_b);

        bus.bind_session_conn("sess", conn_a);
        bus.command_daemon_for_session(machine, "sess", reply("sess")).await.unwrap();
        assert!(rx_a.recv().await.is_some());

        bus.bind_session_conn("sess", conn_b);
        bus.command_daemon_for_session(machine, "sess", reply("sess")).await.unwrap();
        assert!(rx_b.recv().await.is_some());
        assert!(rx_a.try_recv().is_err());
    }

    /// Correlated round-trips take the same per-connection address.
    #[tokio::test]
    async fn session_round_trips_route_to_the_announcing_connection() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx_a, mut rx_a) = mpsc::channel(8);
        let (tx_b, mut rx_b) = mpsc::channel::<DaemonFrameDown>(8);
        let conn_a = Uuid::new_v4();
        bus.register_daemon(machine, conn_a, tx_a);
        bus.register_daemon(machine, Uuid::new_v4(), tx_b);
        bus.bind_session_conn("sess-a", conn_a);

        let bus2 = bus.clone();
        let fake = tokio::spawn(async move {
            let Some(DaemonFrameDown::StageFiles { request_id, .. }) = rx_a.recv().await else {
                panic!("expected StageFiles on conn A");
            };
            assert!(bus2.resolve_stage_files(request_id, Ok(vec!["/tmp/a.txt".into()])));
        });

        let response = bus
            .request_daemon_for_session(
                machine,
                "sess-a",
                DaemonRequest::StageFiles {
                    adapter_id: "claude-code".into(),
                    local_id: "sess-a".into(),
                    uploads: Vec::new(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(response, DaemonResponse::StagedFiles(p) if p == vec!["/tmp/a.txt"]));
        fake.await.unwrap();
        assert!(rx_b.try_recv().is_err(), "the sibling connection must see nothing");
    }

    #[test]
    fn pty_watch_refcount_signals_only_on_edge_transitions() {
        let bus = bus();
        assert!(bus.pty_watch_inc("s"), "0→1 must signal start");
        assert!(!bus.pty_watch_inc("s"), "1→2 must not re-signal");
        assert!(!bus.pty_watch_inc("s"), "2→3 must not re-signal");
        assert!(!bus.pty_watch_dec("s"), "3→2 must not signal stop");
        assert!(!bus.pty_watch_dec("s"), "2→1 must not signal stop");
        assert!(bus.pty_watch_dec("s"), "1→0 must signal stop");
        assert!(!bus.pty_watch_dec("s"), "stray dec on unwatched must not signal");
        assert!(bus.pty_watch_inc("s"), "0→1 again must signal start");
    }

    #[test]
    fn text_watch_refcount_is_independent_of_the_pty_one() {
        let bus = bus();
        assert!(bus.text_watch_inc("s"), "0→1 must signal start");
        assert!(bus.pty_watch_inc("s"), "a pty watch on the same session is its own count");
        assert!(!bus.text_watch_inc("s"), "1→2 must not re-signal");
        assert!(!bus.text_watch_dec("s"), "2→1 must not signal stop");
        assert!(bus.text_watch_dec("s"), "1→0 must signal stop");
        assert!(!bus.text_watch_dec("s"), "stray dec must not signal");
        assert!(bus.pty_watch_dec("s"), "the pty count was untouched");
    }

    #[test]
    fn view_watch_refcount_lists_open_sessions_until_the_last_socket_leaves() {
        let bus = bus();
        assert!(bus.view_watch_inc("s"), "0→1 must signal");
        assert!(!bus.view_watch_inc("s"), "1→2 must not re-signal");
        assert!(bus.text_watch_inc("s"), "a text watch is its own count");
        assert_eq!(bus.viewed_sessions(), vec!["s".to_owned()]);
        assert!(!bus.view_watch_dec("s"), "2→1 must not signal");
        assert!(bus.view_watch_dec("s"), "1→0 must signal");
        assert!(bus.viewed_sessions().is_empty());
    }

    #[test]
    fn a_voice_watch_counts_until_it_is_released_or_lapses() {
        let bus = bus();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let t0 = std::time::Instant::now();
        assert!(!bus.any_voice_watch());
        assert!(!bus.voice_watched_at("s", t0));
        bus.note_voice_watch("s", a, (true, false), t0);
        bus.note_voice_watch("s", b, (true, false), t0 + VOICE_WATCH_REFRESH);
        assert!(bus.any_voice_watch());
        assert!(bus.voice_watched_at("s", t0));
        assert!(!bus.voice_watched_at("other", t0));
        bus.note_voice_watch("s", b, (false, false), t0);
        assert!(bus.voice_watched_at("s", t0), "a's watch still holds");
        assert!(!bus.voice_watched_at("s", t0 + VOICE_WATCH_TTL), "an unrefreshed watch lapses");
        assert!(!bus.any_voice_watch(), "a lapsed session is dropped");
        bus.note_voice_watch("s", a, (true, false), t0);
        bus.note_voice_watch("s", a, (true, false), t0 + VOICE_WATCH_TTL);
        assert!(bus.voice_watched_at("s", t0 + VOICE_WATCH_TTL), "a refresh extends it");
        bus.note_voice_watch("s", a, (false, false), t0);
        assert!(!bus.any_voice_watch());
    }

    #[test]
    fn a_reader_that_left_lingers_without_reading() {
        let bus = bus();
        let (a, t0) = (Uuid::new_v4(), std::time::Instant::now());
        bus.note_voice_watch("s", a, (true, false), t0);
        assert_eq!(bus.voice_watchers("s"), [a]);
        bus.note_voice_watch("s", a, (false, true), t0);
        assert!(bus.voice_watchers("s").is_empty());
        assert!(bus.voice_watched_at("s", t0 + VOICE_LINGER / 2), "its answers are kept");
        assert!(!bus.voice_watched_at("s", t0 + VOICE_LINGER));
    }

    #[tokio::test]
    async fn a_published_voice_watch_reaches_the_watched_set_and_subscribers() {
        let bus = bus();
        let mut rx = bus.subscribe_voice();
        let watch = VoiceEvent::Watch {
            session_id: "s".into(),
            watcher: Uuid::new_v4(),
            on: true,
            lingers: false,
        };
        bus.deliver_local(BusEvent::Voice(watch.clone()));
        assert!(bus.voice_watched("s"));
        assert_eq!(rx.try_recv().unwrap(), watch);
    }

    #[tokio::test]
    async fn command_daemon_miss_is_no_daemon_under_noop() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let err = bus
            .command_daemon(
                machine,
                DaemonFrameDown::Reconcile {
                    adapters: Vec::new(),
                    secret_scrub: cctui_proto::ws::SecretScrubConfig::default(),
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, BusError::NoDaemon(m) if m == machine));
    }

    #[tokio::test]
    async fn command_daemon_closed_channel_errors() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, rx) = mpsc::channel(1);
        bus.register_daemon(machine, Uuid::new_v4(), tx);
        assert!(bus.daemon_connected(machine));
        drop(rx);
        assert!(!bus.daemon_connected(machine), "nobody takes anything from it any more");
        let err = bus
            .command_daemon(
                machine,
                DaemonFrameDown::Reconcile {
                    adapters: Vec::new(),
                    secret_scrub: cctui_proto::ws::SecretScrubConfig::default(),
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, BusError::Closed));
    }

    /// disconnect cleanup only removes the entry when it is still the
    /// same channel — a reconnect's newer channel must survive the stale WS
    /// task's cleanup.
    #[tokio::test]
    async fn unregister_daemon_guards_reconnect_race() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (old_tx, _old_rx) = mpsc::channel::<DaemonFrameDown>(1);
        let (new_tx, mut new_rx) = mpsc::channel::<DaemonFrameDown>(8);

        let old_conn = Uuid::new_v4();
        bus.register_daemon(machine, old_conn, old_tx.clone());
        // Reconnect: newest connection wins.
        bus.register_daemon(machine, Uuid::new_v4(), new_tx);
        // Old task's cleanup: entry is no longer ours — must NOT remove it.
        assert!(!bus.unregister_daemon(machine, old_conn, &old_tx));
        assert!(bus.daemon_connected(machine));

        bus.command_daemon(
            machine,
            DaemonFrameDown::Reconcile {
                adapters: Vec::new(),
                secret_scrub: cctui_proto::ws::SecretScrubConfig::default(),
            },
        )
        .await
        .unwrap();
        assert!(new_rx.recv().await.is_some());
    }

    /// The full stage-files round-trip against a fake daemon: the WS read loop
    /// side is `resolve_stage_files`, exactly what `routes::daemon` does.
    #[tokio::test]
    async fn request_daemon_stage_files_round_trip() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);

        let bus2 = bus.clone();
        let fake_daemon = tokio::spawn(async move {
            let Some(DaemonFrameDown::StageFiles { request_id, .. }) = rx.recv().await else {
                panic!("expected StageFiles");
            };
            assert!(bus2.resolve_stage_files(request_id, Ok(vec!["/tmp/a.txt".into()])));
        });

        let response = bus
            .request_daemon(
                machine,
                DaemonRequest::StageFiles {
                    adapter_id: "claude-code".into(),
                    local_id: "sess-1".into(),
                    uploads: Vec::new(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(response, DaemonResponse::StagedFiles(p) if p == vec!["/tmp/a.txt"]));
        fake_daemon.await.unwrap();
    }

    #[tokio::test]
    async fn stage_files_fails_fast_when_its_connection_closes() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);

        let fake_daemon = tokio::spawn(async move {
            let Some(DaemonFrameDown::StageFiles { request_id, .. }) = rx.recv().await else {
                panic!("expected StageFiles");
            };
            drop(rx);
            request_id
        });

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            bus.request_daemon(
                machine,
                DaemonRequest::StageFiles {
                    adapter_id: "claude-code".into(),
                    local_id: "sess-1".into(),
                    uploads: Vec::new(),
                },
            ),
        )
        .await
        .expect("a closed connection must not wait out the stage timeout");
        assert!(matches!(outcome, Err(BusError::Closed)));
        let request_id = fake_daemon.await.unwrap();
        assert!(!bus.resolve_stage_files(request_id, Ok(Vec::new())));
    }

    #[tokio::test]
    async fn request_daemon_list_dirs_error_surfaces() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);

        let bus2 = bus.clone();
        tokio::spawn(async move {
            let Some(DaemonFrameDown::ListDirs { request_id, .. }) = rx.recv().await else {
                panic!("expected ListDirs");
            };
            bus2.resolve_list_dirs(request_id, Err("no such directory".into()));
        });

        let err = bus
            .request_daemon(machine, DaemonRequest::ListDirs { path: "/nope".into() })
            .await
            .unwrap_err();
        assert!(matches!(err, BusError::ListDirs(m) if m == "no such directory"));
    }

    #[tokio::test]
    async fn request_daemon_transcript_audit_round_trip_and_error() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);

        let bus2 = bus.clone();
        tokio::spawn(async move {
            let Some(DaemonFrameDown::TranscriptAudit { request_id, dry_run: true }) =
                rx.recv().await
            else {
                panic!("expected a dry-run TranscriptAudit");
            };
            let report = TranscriptAuditReport { files_scanned: 4, ..Default::default() };
            bus2.resolve_transcript_audit(request_id, Ok(report));
            let Some(DaemonFrameDown::TranscriptAudit { request_id, dry_run: false }) =
                rx.recv().await
            else {
                panic!("expected an applying TranscriptAudit");
            };
            bus2.resolve_transcript_audit(request_id, Err("disk full".into()));
        });

        let ok = bus
            .request_daemon(machine, DaemonRequest::TranscriptAudit { dry_run: true })
            .await
            .unwrap();
        assert!(matches!(ok, DaemonResponse::TranscriptAudit(r) if r.files_scanned == 4));
        let err = bus
            .request_daemon(machine, DaemonRequest::TranscriptAudit { dry_run: false })
            .await
            .unwrap_err();
        assert!(matches!(err, BusError::TranscriptAudit(m) if m == "disk full"));
        assert!(!bus.resolve_transcript_audit(Uuid::new_v4(), Err(String::new())));
    }

    #[tokio::test]
    async fn resolve_unknown_request_id_reports_false() {
        let bus = bus();
        assert!(!bus.resolve_stage_files(Uuid::new_v4(), Ok(Vec::new())));
        assert!(!bus.resolve_list_dirs(Uuid::new_v4(), Ok(Vec::new())));
        assert!(!bus.resolve_diagnose(Uuid::new_v4(), Box::new(dummy_report("s1"))));
    }

    fn dummy_report(local_id: &str) -> cctui_proto::diagnose::SessionDiagnose {
        use cctui_proto::diagnose::{DiagnoseFact, SessionDiagnose};
        SessionDiagnose {
            local_id: local_id.into(),
            short: None,
            generated_at_ms: 1,
            adapter: "claude-code".into(),
            effective_state: DiagnoseFact::missing("activity", "n/a"),
            last_hook_event: DiagnoseFact::missing("hook", "n/a"),
            attach: DiagnoseFact::missing("attach", "n/a"),
            pty_output: DiagnoseFact::missing("pty", "n/a"),
            claude_socket: DiagnoseFact::missing("discovery", "n/a"),
            transcript: DiagnoseFact::missing("filesystem", "n/a"),
            prompts: DiagnoseFact::missing("hook", "n/a"),
            permission_mode: DiagnoseFact::missing("spawn", "n/a"),
            dispatch: DiagnoseFact::missing("dispatch", "n/a"),
            gateway: DiagnoseFact::missing("daemon-config", "n/a"),
            codex: None,
            opencode: None,
            acp: None,
        }
    }

    /// The diagnose round-trip: the request goes down as a generic
    /// `Command` frame carrying `AdapterCommand::Diagnose` with the bus-minted
    /// request id, and `resolve_diagnose` (fired by the WS read loop on the
    /// echoed `AdapterEvent::Diagnose`) completes it.
    #[tokio::test]
    async fn request_daemon_diagnose_round_trip() {
        let bus = bus();
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_daemon(machine, Uuid::new_v4(), tx);

        let bus2 = bus.clone();
        let fake_daemon = tokio::spawn(async move {
            let Some(DaemonFrameDown::Command { adapter_id, command, .. }) = rx.recv().await else {
                panic!("expected Command");
            };
            assert_eq!(adapter_id, "claude-code");
            let AdapterCommand::Diagnose { local_id, request_id } = *command else {
                panic!("expected AdapterCommand::Diagnose");
            };
            assert_eq!(local_id, "sess-1");
            assert!(bus2.resolve_diagnose(request_id, Box::new(dummy_report(&local_id))));
        });

        let response = bus
            .request_daemon(
                machine,
                DaemonRequest::Diagnose {
                    adapter_id: "claude-code".into(),
                    local_id: "sess-1".into(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(response, DaemonResponse::Diagnose(r) if r.local_id == "sess-1"));
        fake_daemon.await.unwrap();
    }

    #[tokio::test]
    async fn dispatcher_round_trip_and_offline() {
        let bus = bus();
        let dispatcher = Uuid::new_v4();

        // Offline: fails fast with the miss error.
        let request_id = Uuid::new_v4();
        let err = bus
            .request_dispatcher(
                dispatcher,
                request_id,
                DispatcherFrameDown::Status { request_id, handle: "h".into() },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, BusError::NoDispatcher(d) if d == dispatcher));

        // Online: reply correlates by request id.
        let (tx, mut rx) = mpsc::channel(8);
        bus.register_dispatcher(dispatcher, tx);
        let bus2 = bus.clone();
        let fake = tokio::spawn(async move {
            let Some(DispatcherFrameDown::Status { request_id, .. }) = rx.recv().await else {
                panic!("expected Status");
            };
            assert!(bus2.resolve_dispatcher_reply(
                request_id,
                DispatcherFrameUp::StatusResult {
                    request_id,
                    handle: "h".into(),
                    state: Some("complete".into()),
                    error: None,
                    worker_exit: None,
                },
            ));
        });
        let request_id = Uuid::new_v4();
        let reply = bus
            .request_dispatcher(
                dispatcher,
                request_id,
                DispatcherFrameDown::Status { request_id, handle: "h".into() },
            )
            .await
            .unwrap();
        assert!(
            matches!(reply, DispatcherFrameUp::StatusResult { state: Some(s), .. } if s == "complete")
        );
        fake.await.unwrap();
    }

    #[tokio::test]
    async fn publish_server_reaches_subscribers() {
        let bus = bus();
        let mut rx = bus.subscribe_server();
        bus.publish(BusEvent::Server(ServerEvent::SessionDeregistered {
            session_id: "sess-1".into(),
        }));
        let frame = rx.try_recv().unwrap();
        assert!(matches!(
            &*frame.event,
            ServerEvent::SessionDeregistered { session_id } if session_id == "sess-1"
        ));
        assert_eq!(&*frame.json, r#"{"type":"session_deregistered","session_id":"sess-1"}"#);
    }

    #[tokio::test]
    async fn publish_server_encodes_once_for_every_subscriber() {
        let bus = bus();
        let mut receivers: Vec<_> = (0..10).map(|_| bus.subscribe_server()).collect();
        bus.publish_server(ServerEvent::PtyChunk {
            session_id: "sess-1".into(),
            data: "x".repeat(200 * 1024),
        });
        let first = receivers[0].try_recv().unwrap();
        for rx in &mut receivers[1..] {
            let frame = rx.try_recv().unwrap();
            assert!(Arc::ptr_eq(&frame.json, &first.json));
        }
    }

    #[tokio::test]
    async fn session_stream_register_subscribe_publish() {
        let bus = bus();
        // No stream registered → historical session → None.
        assert!(bus.subscribe_session("sess-1").is_none());

        bus.register_session_stream("sess-1");
        let mut rx = bus.subscribe_session("sess-1").unwrap();
        bus.publish(BusEvent::Session { session_id: "sess-1".into(), event: text_event("hello") });
        assert!(
            matches!(rx.try_recv().unwrap(), AgentEvent::Text { content, .. } if content == "hello")
        );

        // Publishing to an unknown session is a silent no-op.
        bus.publish(BusEvent::Session { session_id: "ghost".into(), event: text_event("x") });
    }

    /// Re-registration reuses the existing channel so live subscribers keep
    /// their stream (the pre-bus `registry.register` semantics); deregistration
    /// closes it.
    #[tokio::test]
    async fn session_stream_reuse_and_close() {
        let bus = bus();
        let first = bus.register_session_stream("sess-1");
        let mut rx = bus.subscribe_session("sess-1").unwrap();

        let again = bus.register_session_stream("sess-1");
        assert!(first.same_channel(&again));
        again.send(text_event("still here")).unwrap();
        assert!(rx.try_recv().is_ok());

        drop(first);
        drop(again);
        bus.deregister_session_stream("sess-1");
        assert!(bus.subscribe_session("sess-1").is_none());
        assert!(matches!(rx.try_recv(), Err(broadcast::error::TryRecvError::Closed)));
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use std::time::Duration;

    fn pending_daemon(bus: &Bus) -> usize {
        bus.inner.pending_stage.len()
            + bus.inner.pending_listdirs.len()
            + bus.inner.pending_gitinfo.len()
            + bus.inner.pending_readfile.len()
            + bus.inner.pending_diagnose.len()
            + bus.inner.pending_transcript_audit.len()
    }

    #[tokio::test]
    async fn canceling_a_dispatcher_request_removes_its_parked_reply() {
        let bus = Bus::new(Box::new(NoopTransport));
        let dispatcher = Uuid::new_v4();
        let request_id = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(1);
        bus.register_dispatcher(dispatcher, tx);
        let request = {
            let bus = bus.clone();
            tokio::spawn(async move {
                bus.request_dispatcher(
                    dispatcher,
                    request_id,
                    DispatcherFrameDown::Status { request_id, handle: "job/test".into() },
                )
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert_eq!(bus.inner.pending_dispatcher.len(), 1);
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(
            bus.inner.pending_dispatcher.is_empty(),
            "cancelled callers cannot retain reply senders"
        );
    }

    #[tokio::test]
    async fn canceling_daemon_requests_removes_every_kind_of_parked_reply() {
        let bus = Bus::new(Box::new(NoopTransport));
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(1);
        bus.register_daemon(machine, Uuid::new_v4(), tx);
        for operation in [
            DaemonRequest::StageFiles {
                adapter_id: "codex".into(),
                local_id: "run-test".into(),
                uploads: vec![],
            },
            DaemonRequest::ListDirs { path: "/tmp".into() },
            DaemonRequest::GitInfo { path: "/tmp".into(), include_dirty: false },
            DaemonRequest::ReadFile { path: "/tmp/result".into(), max_bytes: 1024, cwd: None },
            DaemonRequest::Diagnose { adapter_id: "codex".into(), local_id: "run-test".into() },
        ] {
            let request = {
                let bus = bus.clone();
                tokio::spawn(async move { bus.request_daemon(machine, operation).await })
            };
            tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
            assert_eq!(pending_daemon(&bus), 1);
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());
            assert_eq!(
                pending_daemon(&bus),
                0,
                "cancelled callers cannot retain daemon reply senders"
            );
        }
    }
}

/// Deliver a command using persisted execution session addressing.
pub async fn dispatch_session(
    pool: &sqlx::PgPool,
    bus: &Bus,
    session_id: &str,
    command: AdapterCommand,
) -> Result<(), BusError> {
    let (adapter_id, machine_uuid) = resolve_session(pool, session_id).await?;
    bus.command_daemon_for_session(
        machine_uuid,
        session_id,
        DaemonFrameDown::Command { adapter_id, command: Box::new(command), trace: None },
    )
    .await
}

/// Resolve the adapter and machine owning an execution session.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn resolve_session(
    pool: &sqlx::PgPool,
    session_id: &str,
) -> Result<(String, Uuid), BusError> {
    let row: Option<(Option<String>, Option<Uuid>)> =
        sqlx::query_as("SELECT adapter_id, machine_uuid FROM sessions WHERE id = $1")
            .bind(session_id)
            .fetch_optional(pool)
            .await?;
    let (adapter_id, machine_uuid) = row.ok_or(BusError::NotFound)?;
    let adapter_id = adapter_id.ok_or(BusError::NoAdapter)?;
    let machine_uuid = machine_uuid.ok_or(BusError::NoMachine)?;
    Ok((adapter_id, machine_uuid))
}
