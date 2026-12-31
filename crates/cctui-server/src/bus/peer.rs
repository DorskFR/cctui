//! `PeerHttpTransport`: cross-replica routing and event fan-out over
//! pod-to-pod HTTP.
//!
//! * **route**: a local registry miss looks up the live owning peer in
//!   `ws_presence` and POSTs the frame to its `/internal/bus/route`; no live
//!   owner yields the same `NoDaemon`/`NoDispatcher` miss as locally. An
//!   owner that cannot be connected to is a replaced pod: its row is dropped
//!   and the request waits briefly for the reconnect to name a new owner.
//! * **relay**: every locally-published [`BusEvent`] is batched and sent to
//!   every live pod's `/internal/bus/publish`, best-effort; the DB stays the
//!   source of truth for refetch.
//!
//! Receiving endpoints deliver locally only, so nothing is re-forwarded. Auth is
//! a shared secret minted once into `cluster_secrets`, compared in constant
//! time; no user or machine token can reach these endpoints.

use cctui_proto::adapter::{AdapterCommand, BootstrapFile};
use cctui_proto::git::GitInfo;
use cctui_proto::ws::{
    AgentEvent, DaemonFrameDown, DispatcherFrameDown, DispatcherFrameUp, ReadFileErrorKind,
    ReadFileOk, ServerEvent,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cctui_server_kernel::bus::frame_session;
use tokio::sync::mpsc;
use uuid::Uuid;

use cctui_server_extras::presence::{self, Kind};
use cctui_server_kernel::bus::{
    BusError, BusEvent, DaemonRequest, DaemonResponse, Transport, VoiceEvent,
};

/// Timeout for a forwarded fire-and-forget command (the peer only has to drop
/// the frame on a local channel).
const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// What a forwarded stage-files round-trip gets on top of the peer's own in-bus
/// wait, for the transfer of the upload body.
const STAGE_FORWARD_HEADROOM: std::time::Duration = std::time::Duration::from_secs(10);
/// Timeout for a forwarded list-dirs round-trip (peer waits 3s).
const LIST_DIRS_FORWARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
/// Timeout for a forwarded session-diagnose round-trip (peer waits 10s).
const DIAGNOSE_FORWARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// Outlasts the bus's 60 s `READ_FILE_TIMEOUT`.
const READ_FILE_FORWARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(70);
/// On top of the time the daemon has to answer a ping.
const ANSWER_FORWARD_HEADROOM: std::time::Duration = std::time::Duration::from_secs(2);
const TRANSCRIPT_AUDIT_FORWARD_TIMEOUT: std::time::Duration =
    cctui_server_kernel::bus::TRANSCRIPT_AUDIT_TIMEOUT
        .saturating_add(std::time::Duration::from_secs(10));
/// Timeout for a forwarded dispatcher status, cancel or dedup round-trip (peer waits 30s).
const DISPATCHER_FORWARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(35);
/// Outlasts the bus's `DISPATCH_REPLY_TIMEOUT` for a forwarded `Dispatch`.
const DISPATCH_FORWARD_TIMEOUT: std::time::Duration =
    cctui_server_kernel::bus::DISPATCH_REPLY_TIMEOUT
        .saturating_add(std::time::Duration::from_secs(5));
const fn dispatcher_forward_budget(frame: &DispatcherFrameDown) -> std::time::Duration {
    if matches!(frame, DispatcherFrameDown::Dispatch { .. }) {
        DISPATCH_FORWARD_TIMEOUT
    } else {
        DISPATCHER_FORWARD_TIMEOUT
    }
}
/// Timeout for one relay POST to one peer. Publish is best-effort; a slow peer
/// must not back the relay queue up for long.
const RELAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Max events drained into one relay batch.
const RELAY_BATCH: usize = 64;
/// Capacity of the relay ingress and of each peer's queue. Overflow is
/// dropped: peers recover dropped events from the DB on resubscribe.
const RELAY_QUEUE: usize = 4096;
/// How long a pod that did not answer may take to accept a connection.
const LISTENS_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a fetched peer-pod list is reused before re-querying `pods`.
const PEER_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
/// Timeout for one auth-cache purge or guard forget POST to one peer.
const AUTH_PURGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// Attempts per peer for an auth-cache purge holding a retry slot.
const AUTH_PURGE_ATTEMPTS: u32 = 3;
/// Wait before the second attempt, doubled before each later one.
const AUTH_PURGE_BACKOFF: std::time::Duration = std::time::Duration::from_millis(200);
/// Auth-cache purges that may be retrying at once; the rest get one attempt.
static AUTH_PURGE_RETRY_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
/// How long a route waits for a replacement owner after the recorded one was
/// unreachable (the daemon's reconnect to a live pod lands within this), and
/// how often the owner row is re-read meanwhile.
const REOWN_WAIT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 1 } else { 3 });
const REOWN_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// Marks a route request sent to a peer no presence row named, so a peer that
/// does hold the connection restores its own row.
pub const PROBE_HEADER: &str = "x-cctui-bus-probe";

/// A reply sent again reaches the agent twice, so its caller must know that the
/// first one may have arrived. Launches are queued on a miss and keep it.
const fn is_reply(request: &RouteRequest) -> bool {
    let RouteRequest::DaemonCommand { frame: DaemonFrameDown::Command { command, .. }, .. } =
        request
    else {
        return false;
    };
    matches!(**command, AdapterCommand::Reply { .. })
}

const fn is_miss(err: &BusError) -> bool {
    matches!(err, BusError::NoDaemon(_) | BusError::NoDispatcher(_))
}

// ---- wire types (shared with `crate::routes::internal`) ----

/// Body of `POST /internal/bus/route`: one frame/round-trip addressed at a WS
/// the receiving pod is believed to hold.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RouteRequest {
    DaemonCommand {
        machine: Uuid,
        frame: DaemonFrameDown,
    },
    DaemonStageFiles {
        machine: Uuid,
        adapter_id: String,
        local_id: String,
        uploads: Vec<BootstrapFile>,
    },
    DaemonListDirs {
        machine: Uuid,
        path: String,
    },
    DaemonGitInfo {
        machine: Uuid,
        path: String,
        include_dirty: bool,
    },
    DaemonReadFile {
        machine: Uuid,
        path: String,
        max_bytes: u64,
        cwd: Option<String>,
    },
    /// Session-diagnose round-trip: the receiving pod runs the full
    /// command-down / event-up correlation locally and returns the report.
    DaemonDiagnose {
        machine: Uuid,
        adapter_id: String,
        local_id: String,
    },
    DaemonTranscriptAudit {
        machine: Uuid,
        dry_run: bool,
    },
    DaemonAnswer {
        machine: Uuid,
        session: Option<String>,
        within: std::time::Duration,
    },
    DispatcherCommand {
        dispatcher: Uuid,
        frame: DispatcherFrameDown,
    },
    /// Correlated dispatcher round-trip; `request_id` is the caller-minted
    /// correlation id already embedded in `frame`.
    DispatcherRequest {
        dispatcher: Uuid,
        request_id: Uuid,
        frame: DispatcherFrameDown,
    },
}

impl RouteRequest {
    #[must_use]
    pub const fn machine(&self) -> Option<Uuid> {
        match self {
            Self::DaemonCommand { machine, .. }
            | Self::DaemonStageFiles { machine, .. }
            | Self::DaemonListDirs { machine, .. }
            | Self::DaemonGitInfo { machine, .. }
            | Self::DaemonReadFile { machine, .. }
            | Self::DaemonDiagnose { machine, .. }
            | Self::DaemonAnswer { machine, .. }
            | Self::DaemonTranscriptAudit { machine, .. } => Some(*machine),
            Self::DispatcherCommand { .. } | Self::DispatcherRequest { .. } => None,
        }
    }

    #[must_use]
    pub fn session(&self) -> Option<&str> {
        match self {
            Self::DaemonCommand { frame, .. } => frame_session(frame),
            Self::DaemonStageFiles { local_id, .. } | Self::DaemonDiagnose { local_id, .. } => {
                Some(local_id)
            }
            Self::DaemonAnswer { session, .. } => session.as_deref(),
            _ => None,
        }
    }
}

/// Body of the `POST /internal/bus/route` response. Always HTTP 200 from the
/// handler; delivery failures ride the `Err` variant so [`BusError`] semantics
/// survive the hop.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RouteResponse {
    Ok,
    StagedFiles {
        paths: Vec<String>,
    },
    Dirs {
        dirs: Vec<String>,
    },
    GitInfo {
        info: GitInfo,
    },
    File {
        file: ReadFileOk,
    },
    Diagnose {
        report: Box<cctui_proto::diagnose::SessionDiagnose>,
    },
    TranscriptAudit {
        report: Box<cctui_proto::api::privacy_scan::TranscriptAuditReport>,
    },
    DispatcherReply {
        frame: DispatcherFrameUp,
    },
    Answered {
        answered: cctui_server_kernel::bus::Answered,
    },
    Err {
        code: WireErrorCode,
        message: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allowed_folders: Vec<String>,
    },
}

impl RouteResponse {
    pub fn from_error(err: &BusError) -> Self {
        let (code, message) = encode_error(err);
        let allowed_folders = match err {
            BusError::ReadFile(r) => r.allowed_folders.clone(),
            _ => Vec::new(),
        };
        Self::Err { code, message, allowed_folders }
    }
}

/// [`BusError`] variants that must survive the wire with their meaning intact
/// (callers match on them). Everything else collapses to `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireErrorCode {
    NoDaemon,
    NoDispatcher,
    Closed,
    Disconnected,
    Timeout,
    Staging,
    ListDirs,
    GitInfo,
    ReadFile { kind: ReadFileErrorKind },
    TranscriptAudit,
    Other,
}

/// Encode a [`BusError`] for the route response. Payload-carrying variants
/// (`Staging`/`ListDirs`) ship their inner message so [`decode_error`] can
/// rebuild the variant without double-wrapping the display prefix.
pub fn encode_error(err: &BusError) -> (WireErrorCode, String) {
    match err {
        BusError::NoDaemon(_) => (WireErrorCode::NoDaemon, err.to_string()),
        BusError::NoDispatcher(_) => (WireErrorCode::NoDispatcher, err.to_string()),
        BusError::Closed => (WireErrorCode::Closed, err.to_string()),
        BusError::Disconnected => (WireErrorCode::Disconnected, err.to_string()),
        BusError::Timeout => (WireErrorCode::Timeout, err.to_string()),
        BusError::Staging(msg) => (WireErrorCode::Staging, msg.clone()),
        BusError::ListDirs(msg) => (WireErrorCode::ListDirs, msg.clone()),
        BusError::GitInfo(msg) => (WireErrorCode::GitInfo, msg.clone()),
        BusError::ReadFile(r) => (WireErrorCode::ReadFile { kind: r.kind }, r.message.clone()),
        BusError::TranscriptAudit(msg) => (WireErrorCode::TranscriptAudit, msg.clone()),
        BusError::NotFound
        | BusError::PermissionUnbound
        | BusError::NoAdapter
        | BusError::NoMachine
        | BusError::Db(_)
        | BusError::Reconcile(_)
        | BusError::Unanswered
        | BusError::Transport(_) => (WireErrorCode::Other, err.to_string()),
    }
}

/// Reconstruct a [`BusError`] from a peer's error response. `target` is the
/// machine/dispatcher uuid the caller addressed (the wire doesn't re-carry it).
pub fn decode_error(
    code: WireErrorCode,
    message: String,
    allowed_folders: Vec<String>,
    target: Uuid,
) -> BusError {
    match code {
        WireErrorCode::NoDaemon => BusError::NoDaemon(target),
        WireErrorCode::NoDispatcher => BusError::NoDispatcher(target),
        WireErrorCode::Closed => BusError::Closed,
        WireErrorCode::Disconnected => BusError::Disconnected,
        WireErrorCode::Timeout => BusError::Timeout,
        WireErrorCode::Staging => BusError::Staging(message),
        WireErrorCode::ListDirs => BusError::ListDirs(message),
        WireErrorCode::GitInfo => BusError::GitInfo(message),
        WireErrorCode::ReadFile { kind } => {
            BusError::ReadFile(cctui_proto::ws::ReadFileRefusal { kind, message, allowed_folders })
        }
        WireErrorCode::TranscriptAudit => BusError::TranscriptAudit(message),
        // An unclassified peer-side failure still means the frame was not
        // delivered; surface the peer's message verbatim.
        WireErrorCode::Other => BusError::Transport(message),
    }
}

/// Wire form of [`BusEvent`] for `POST /internal/bus/publish` (a batch of
/// these). `BusEvent` itself stays wire-agnostic; this owns the serde shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireBusEvent {
    Session { session_id: String, event: AgentEvent },
    Server { event: ServerEvent },
    Voice { event: VoiceEvent },
}

/// An event as a peer receives it: a newer pod may send a kind this one has
/// never heard of, which must not cost the rest of its batch.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum RelayedEvent {
    Known(Box<WireBusEvent>),
    Unknown(serde::de::IgnoredAny),
}

impl From<&BusEvent> for WireBusEvent {
    fn from(ev: &BusEvent) -> Self {
        match ev {
            BusEvent::Session { session_id, event } => {
                Self::Session { session_id: session_id.clone(), event: event.clone() }
            }
            BusEvent::Server(event) => Self::Server { event: event.clone() },
            BusEvent::Voice(event) => Self::Voice { event: event.clone() },
        }
    }
}

impl From<WireBusEvent> for BusEvent {
    fn from(ev: WireBusEvent) -> Self {
        match ev {
            WireBusEvent::Session { session_id, event } => Self::Session { session_id, event },
            WireBusEvent::Server { event } => Self::Server(event),
            WireBusEvent::Voice { event } => Self::Voice(event),
        }
    }
}

/// The session a down-frame belongs to, when it is session-scoped.
/// Format a peer IP + port as an HTTP authority (IPv6 literals need brackets).
fn peer_base(ip: &str, port: u16) -> String {
    if ip.contains(':') { format!("http://[{ip}]:{port}") } else { format!("http://{ip}:{port}") }
}

// ---- the transport ----

/// Cross-replica transport over pod-to-pod HTTP. Constructed in `main` when
/// `CCTUI_POD_IP` is set; local dev / single replicas keep [`super::NoopTransport`].
pub struct PeerHttpTransport {
    pool: PgPool,
    client: reqwest::Client,
    /// This pod's name — excluded from peer lookups so we never forward to
    /// ourselves.
    pod: String,
    /// The port every replica's HTTP server listens on (identical across the
    /// deployment, same assumption the forwarder made).
    port: u16,
    /// The cluster-internal shared secret (Bearer on every internal call).
    secret: String,
    /// Queue into the background relay worker, as pre-serialized events.
    relay_tx: mpsc::Sender<Arc<str>>,
    /// Events dropped because the relay ingress was full.
    relay_dropped: AtomicU64,
}

impl PeerHttpTransport {
    pub fn new(
        pool: PgPool,
        client: reqwest::Client,
        pod: String,
        port: u16,
        secret: String,
    ) -> Self {
        let (relay_tx, relay_rx) = mpsc::channel(RELAY_QUEUE);
        tokio::spawn(relay_worker(
            pool.clone(),
            client.clone(),
            pod.clone(),
            port,
            secret.clone(),
            relay_rx,
        ));
        Self { pool, client, pod, port, secret, relay_tx, relay_dropped: AtomicU64::new(0) }
    }

    /// The miss error for `kind` — what the caller would have seen locally.
    const fn miss(kind: Kind, target: Uuid) -> BusError {
        match kind {
            Kind::Daemon | Kind::Session => BusError::NoDaemon(target),
            Kind::Dispatcher => BusError::NoDispatcher(target),
        }
    }

    /// The owner row for `target`: the pod that announced the session when the
    /// frame names one, else the pod owning the machine or dispatcher. A machine
    /// id can be shared by several daemons, so its row alone would pick an
    /// arbitrary one.
    async fn resolve(&self, target: Target) -> Option<Owner> {
        if let Some(session) = target.session
            && let Some(ip) =
                presence::peer_owner_ip(&self.pool, &self.pod, Kind::Session, session).await
        {
            return Some(Owner { kind: Kind::Session, id: session, ip });
        }
        presence::peer_owner_ip(&self.pool, &self.pod, target.kind, target.id)
            .await
            .map(|ip| Owner { kind: target.kind, id: target.id, ip })
    }

    /// Route through the recorded owner, else [`Self::probe`] the live peers.
    async fn route(
        &self,
        target: Target,
        request: &RouteRequest,
        timeout: std::time::Duration,
    ) -> Result<RouteResponse, BusError> {
        let mut tried = Vec::new();
        if let Some(owner) = self.resolve(target).await
            && let Some(outcome) = self.via_owner(owner, target, request, timeout, &mut tried).await
        {
            return outcome;
        }
        self.probe(target, request, timeout, tried).await
    }

    /// Deliver through the recorded owner. `None` is a miss the caller may
    /// probe past, with every peer asked noted in `tried`. An owner that
    /// cannot be reached at all is a replaced pod: its row is forgotten (only
    /// while it still names that IP) and the request waits up to
    /// [`REOWN_WAIT`] for the daemon's reconnect to record a new owner, then
    /// is retried once there.
    async fn via_owner(
        &self,
        owner: Owner,
        target: Target,
        request: &RouteRequest,
        timeout: std::time::Duration,
        tried: &mut Vec<String>,
    ) -> Option<Result<RouteResponse, BusError>> {
        tried.push(owner.ip.clone());
        match self.post(&owner, target, request, timeout, false).await {
            Ok(Some(response)) => return Some(Ok(response)),
            Ok(None) => {}
            Err(err) if is_miss(&err) => return None,
            Err(err) => return Some(Err(err)),
        }
        self.forget(&owner, target).await;
        let fresh = self.await_replacement(target, &owner.ip).await?;
        tried.push(fresh.ip.clone());
        match self.post(&fresh, target, request, timeout, false).await {
            Ok(Some(response)) => Some(Ok(response)),
            Ok(None) => {
                self.forget(&fresh, target).await;
                None
            }
            Err(err) if is_miss(&err) => None,
            Err(err) => Some(Err(err)),
        }
    }

    /// Offer `request` to every live peer not yet `tried`, in turn. A presence
    /// row can be lost while its connection lives on, and each peer delivers
    /// only to a connection it holds, so the first that does wins.
    async fn probe(
        &self,
        target: Target,
        request: &RouteRequest,
        timeout: std::time::Duration,
        mut tried: Vec<String>,
    ) -> Result<RouteResponse, BusError> {
        let owners = tried.len();
        let mut peers = presence::live_peer_pods(&self.pool, &self.pod).await;
        peers.retain(|ip| !tried.contains(ip));
        let mut unreachable = Vec::new();
        for ip in peers {
            let peer = Owner { kind: target.kind, id: target.id, ip };
            tried.push(peer.ip.clone());
            match self.post(&peer, target, request, timeout, true).await {
                Ok(Some(response)) => {
                    tracing::info!(
                        peer = %peer.ip,
                        target = %target.id,
                        kind = target.kind.as_str(),
                        "peer bus probe reached a connection no live presence row named",
                    );
                    return Ok(response);
                }
                Ok(None) => unreachable.push(peer.ip),
                Err(err) if is_miss(&err) => {}
                Err(err) => return Err(err),
            }
        }
        tracing::warn!(
            target = %target.id,
            kind = target.kind.as_str(),
            session = ?target.session,
            owner_rows = owners,
            ?tried,
            ?unreachable,
            "peer bus route missed: no peer holds a connection for the target",
        );
        Err(Self::miss(target.kind, target.id))
    }

    async fn forget(&self, owner: &Owner, target: Target) {
        let dropped = presence::forget_owner(&self.pool, owner.kind, owner.id, &owner.ip).await;
        tracing::warn!(
            owner = %owner.ip,
            target = %target.id,
            kind = target.kind.as_str(),
            dropped,
            "peer bus owner unreachable"
        );
    }

    /// Re-read the owner until one naming another IP than `stale` appears or
    /// [`REOWN_WAIT`] runs out.
    async fn await_replacement(&self, target: Target, stale: &str) -> Option<Owner> {
        await_replacement(stale, REOWN_WAIT, REOWN_POLL, || self.resolve(target)).await
    }

    /// Whether anything takes a new connection at `ip`.
    async fn listens(&self, ip: &str) -> bool {
        let connect = tokio::net::TcpStream::connect((ip, self.port));
        matches!(tokio::time::timeout(LISTENS_WAIT, connect).await, Ok(Ok(_)))
    }

    /// One POST to one owner. `Err` is a final bus error; `Ok(None)` is a
    /// connection-level failure (nothing listens at the owner's IP) the caller
    /// may retry elsewhere. A `probe` tells the peer no presence row named it.
    async fn post(
        &self,
        owner: &Owner,
        target: Target,
        request: &RouteRequest,
        timeout: std::time::Duration,
        probe: bool,
    ) -> Result<Option<RouteResponse>, BusError> {
        let url = format!("{}/internal/bus/route", peer_base(&owner.ip, self.port));
        let mut builder =
            self.client.post(&url).bearer_auth(&self.secret).timeout(timeout).json(request);
        if probe {
            builder = builder.header(PROBE_HEADER, "1");
        }
        let response = match builder.send().await {
            Ok(r) => r,
            Err(err) if err.is_connect() => return Ok(None),
            Err(err) => {
                tracing::warn!(
                    %err,
                    owner = %owner.ip,
                    target = %target.id,
                    kind = target.kind.as_str(),
                    "peer bus route failed"
                );
                if is_reply(request) {
                    // A pod that died without a word has passed nothing on. One that broke the
                    // connection off may have.
                    return if err.is_timeout() && !self.listens(&owner.ip).await {
                        Ok(None)
                    } else {
                        Err(BusError::Unanswered)
                    };
                }
                return Err(Self::miss(target.kind, target.id));
            }
        };
        if !response.status().is_success() {
            tracing::warn!(
                status = %response.status(),
                owner = %owner.ip,
                target = %target.id,
                probe,
                "peer bus route rejected"
            );
            return Err(Self::miss(target.kind, target.id));
        }
        match response.json::<RouteResponse>().await {
            Ok(RouteResponse::Err { code, message, allowed_folders }) => {
                if matches!(code, WireErrorCode::NoDaemon | WireErrorCode::NoDispatcher) {
                    tracing::warn!(
                        peer = %owner.ip,
                        owner_row = owner.kind.as_str(),
                        target = %target.id,
                        kind = target.kind.as_str(),
                        session = ?target.session,
                        probe,
                        %message,
                        "peer bus route missed: the peer holds no matching connection",
                    );
                }
                Err(decode_error(code, message, allowed_folders, target.id))
            }
            Ok(ok) => Ok(Some(ok)),
            Err(err) => {
                tracing::warn!(%err, owner = %owner.ip, "peer bus route response unreadable");
                if is_reply(request) {
                    return Err(BusError::Unanswered);
                }
                Err(BusError::Transport(format!("peer response unreadable: {err}")))
            }
        }
    }
}

/// The WS a route request is addressed to. `session` is the announced session
/// a daemon frame names, whose own owner row wins over the machine's.
#[derive(Debug, Clone, Copy)]
struct Target {
    kind: Kind,
    id: Uuid,
    session: Option<Uuid>,
}

impl Target {
    fn machine(id: Uuid, session: Option<&str>) -> Self {
        let session = session.and_then(|s| Uuid::parse_str(s).ok());
        Self { kind: Kind::Daemon, id, session }
    }

    const fn dispatcher(id: Uuid) -> Self {
        Self { kind: Kind::Dispatcher, id, session: None }
    }
}

/// A resolved owner row: which row named `ip`, so forgetting a dead owner
/// touches that row and no other.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Owner {
    kind: Kind,
    id: Uuid,
    ip: String,
}

/// Poll `lookup` every `poll` until it names an owner other than `stale`, or
/// `wait` has elapsed. `None` from `lookup` (no owner yet) keeps polling: the
/// daemon's reconnect registers its new owner a moment after the old pod's row
/// is gone.
async fn await_replacement<F, Fut>(
    stale: &str,
    wait: std::time::Duration,
    poll: std::time::Duration,
    mut lookup: F,
) -> Option<Owner>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<Owner>>,
{
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        tokio::time::sleep(poll).await;
        if let Some(owner) = lookup().await
            && owner.ip != stale
        {
            return Some(owner);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
    }
}

#[async_trait::async_trait]
impl Transport for PeerHttpTransport {
    async fn forward_daemon(&self, machine: Uuid, frame: DaemonFrameDown) -> Result<(), BusError> {
        let target = Target::machine(machine, frame_session(&frame));
        let request = RouteRequest::DaemonCommand { machine, frame };
        match self.route(target, &request, COMMAND_TIMEOUT).await? {
            RouteResponse::Ok => Ok(()),
            other => Err(BusError::Transport(format!("unexpected peer reply: {other:?}"))),
        }
    }

    async fn forward_dispatcher(
        &self,
        dispatcher: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<(), BusError> {
        let request = RouteRequest::DispatcherCommand { dispatcher, frame };
        match self.route(Target::dispatcher(dispatcher), &request, COMMAND_TIMEOUT).await? {
            RouteResponse::Ok => Ok(()),
            other => Err(BusError::Transport(format!("unexpected peer reply: {other:?}"))),
        }
    }

    async fn request_daemon(
        &self,
        machine: Uuid,
        request: DaemonRequest,
    ) -> Result<DaemonResponse, BusError> {
        let session = match &request {
            DaemonRequest::StageFiles { local_id, .. }
            | DaemonRequest::Diagnose { local_id, .. } => Some(local_id.clone()),
            DaemonRequest::Answer { session, .. } => session.clone(),
            _ => None,
        };
        let target = Target::machine(machine, session.as_deref());
        let (request, timeout) = match request {
            DaemonRequest::StageFiles { adapter_id, local_id, uploads } => {
                let budget =
                    cctui_server_kernel::bus::stage_timeout(&uploads) + STAGE_FORWARD_HEADROOM;
                (RouteRequest::DaemonStageFiles { machine, adapter_id, local_id, uploads }, budget)
            }
            DaemonRequest::ListDirs { path } => {
                (RouteRequest::DaemonListDirs { machine, path }, LIST_DIRS_FORWARD_TIMEOUT)
            }
            DaemonRequest::GitInfo { path, include_dirty } => (
                RouteRequest::DaemonGitInfo { machine, path, include_dirty },
                LIST_DIRS_FORWARD_TIMEOUT,
            ),
            DaemonRequest::ReadFile { path, max_bytes, cwd } => (
                RouteRequest::DaemonReadFile { machine, path, max_bytes, cwd },
                READ_FILE_FORWARD_TIMEOUT,
            ),
            DaemonRequest::Diagnose { adapter_id, local_id } => (
                RouteRequest::DaemonDiagnose { machine, adapter_id, local_id },
                DIAGNOSE_FORWARD_TIMEOUT,
            ),
            DaemonRequest::Answer { session, within } => (
                RouteRequest::DaemonAnswer { machine, session, within },
                within + ANSWER_FORWARD_HEADROOM,
            ),
            DaemonRequest::TranscriptAudit { dry_run } => (
                RouteRequest::DaemonTranscriptAudit { machine, dry_run },
                TRANSCRIPT_AUDIT_FORWARD_TIMEOUT,
            ),
        };
        match self.route(target, &request, timeout).await? {
            RouteResponse::StagedFiles { paths } => Ok(DaemonResponse::StagedFiles(paths)),
            RouteResponse::Dirs { dirs } => Ok(DaemonResponse::Dirs(dirs)),
            RouteResponse::GitInfo { info } => Ok(DaemonResponse::GitInfo(info)),
            RouteResponse::File { file } => Ok(DaemonResponse::File(file)),
            RouteResponse::Diagnose { report } => Ok(DaemonResponse::Diagnose(report)),
            RouteResponse::TranscriptAudit { report } => {
                Ok(DaemonResponse::TranscriptAudit(report))
            }
            RouteResponse::Answered { answered } => Ok(DaemonResponse::Answered(answered)),
            other => Err(BusError::Transport(format!("unexpected peer reply: {other:?}"))),
        }
    }

    async fn request_dispatcher(
        &self,
        dispatcher: Uuid,
        request_id: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<DispatcherFrameUp, BusError> {
        let budget = dispatcher_forward_budget(&frame);
        let request = RouteRequest::DispatcherRequest { dispatcher, request_id, frame };
        let target = Target::dispatcher(dispatcher);
        match self.route(target, &request, budget).await? {
            RouteResponse::DispatcherReply { frame } => Ok(frame),
            other => Err(BusError::Transport(format!("unexpected peer reply: {other:?}"))),
        }
    }

    async fn session_elsewhere(&self, session_id: &str) -> bool {
        let Ok(session) = Uuid::parse_str(session_id) else { return false };
        presence::peer_owner_ip(&self.pool, &self.pod, Kind::Session, session).await.is_some()
    }

    fn relay(&self, event: &BusEvent) {
        let json = match serde_json::to_string(&WireBusEvent::from(event)) {
            Ok(json) => Arc::<str>::from(json),
            Err(err) => {
                tracing::warn!(%err, "bus event not serializable for relay");
                return;
            }
        };
        if let Err(mpsc::error::TrySendError::Full(_)) = self.relay_tx.try_send(json) {
            note_drop(&self.relay_dropped, "ingress");
        }
    }
}

fn note_drop(counter: &AtomicU64, peer: &str) {
    let dropped = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if dropped.is_power_of_two() {
        tracing::warn!(%peer, dropped, "peer bus relay queue full, dropping events");
    }
}

/// Background fan-out: route each relayed event into every live peer's own
/// queue. Best-effort — the DB remains the recovery path (clients refetch on
/// resubscribe).
async fn relay_worker(
    pool: PgPool,
    client: reqwest::Client,
    pod: String,
    port: u16,
    secret: String,
    mut rx: mpsc::Receiver<Arc<str>>,
) {
    let mut fanout = RelayFanout::default();
    let mut peers_fetched_at: Option<std::time::Instant> = None;
    while let Some(event) = rx.recv().await {
        if peers_fetched_at.is_none_or(|t| t.elapsed() > PEER_CACHE_TTL) {
            let peers = presence::live_peer_pods(&pool, &pod).await;
            fanout.sync_peers(&peers, |ip| {
                spawn_peer_relay(client.clone(), peer_base(ip, port), secret.clone())
            });
            peers_fetched_at = Some(std::time::Instant::now());
        }
        fanout.push(&event);
    }
}

struct PeerQueue {
    tx: mpsc::Sender<Arc<str>>,
    dropped: AtomicU64,
}

/// One bounded queue per live peer, so a slow peer sheds its own backlog
/// without stalling the others.
#[derive(Default)]
struct RelayFanout {
    peers: HashMap<String, PeerQueue>,
}

impl RelayFanout {
    /// Keep a queue for exactly `live` peers. Dropping a departed peer's sender
    /// ends its task.
    fn sync_peers(
        &mut self,
        live: &[String],
        mut spawn: impl FnMut(&str) -> mpsc::Sender<Arc<str>>,
    ) {
        self.peers.retain(|ip, _| live.contains(ip));
        for ip in live {
            if !self.peers.contains_key(ip) {
                let tx = spawn(ip);
                self.peers.insert(ip.clone(), PeerQueue { tx, dropped: AtomicU64::new(0) });
            }
        }
    }

    fn push(&self, event: &Arc<str>) {
        for (ip, peer) in &self.peers {
            if let Err(mpsc::error::TrySendError::Full(_)) = peer.tx.try_send(Arc::clone(event)) {
                note_drop(&peer.dropped, ip);
            }
        }
    }
}

fn spawn_peer_relay(
    client: reqwest::Client,
    base: String,
    secret: String,
) -> mpsc::Sender<Arc<str>> {
    let (tx, rx) = mpsc::channel(RELAY_QUEUE);
    tokio::spawn(peer_relay(client, base, secret, rx));
    tx
}

/// The body of one publish: a JSON array of events that are JSON already.
fn batch_body(events: &[Arc<str>]) -> String {
    format!("[{}]", events.join(","))
}

/// Drain one peer's queue in batches, `POSTing` each as a JSON array.
///
/// While old and new pods run side by side, an old one cannot read a kind of
/// event added since, and a release up to 0.36.0-beta.46 then refuses the whole
/// batch without taking anything of it. So a refused batch goes again with each
/// event in a batch of its own: only what the old pod does not know is lost. A
/// new kind of event needs nothing more, as long as old pods can do without it.
async fn peer_relay(
    client: reqwest::Client,
    base: String,
    secret: String,
    mut rx: mpsc::Receiver<Arc<str>>,
) {
    let url = format!("{base}/internal/bus/publish");
    let mut batch = Vec::with_capacity(RELAY_BATCH);
    let post = |events: &[Arc<str>]| {
        client
            .post(&url)
            .bearer_auth(&secret)
            .timeout(RELAY_TIMEOUT)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(batch_body(events))
            .send()
    };
    while rx.recv_many(&mut batch, RELAY_BATCH).await > 0 {
        match post(&batch).await {
            Ok(r) if r.status().is_success() => {}
            Ok(r) if r.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY => {
                let mut unread = 0;
                for event in batch.chunks(1) {
                    match post(event).await {
                        Ok(r) if r.status().is_success() => {}
                        Ok(_) => unread += 1,
                        Err(err) => {
                            tracing::warn!(peer = %base, %err, "peer bus publish failed");
                            break;
                        }
                    }
                }
                tracing::info!(peer = %base, unread, "peer pod does not know some events");
            }
            Ok(r) => {
                tracing::warn!(peer = %base, status = %r.status(), "peer bus publish rejected");
            }
            Err(err) => tracing::warn!(peer = %base, %err, "peer bus publish failed"),
        }
        batch.clear();
    }
}

/// Sends auth-cache purges straight to every live peer's `/internal/auth/purge`.
///
/// Bypasses the batched event relay so a revocation is never queued behind an
/// event backlog.
pub struct PeerAuthPurge {
    pool: PgPool,
    client: reqwest::Client,
    pod: String,
    port: u16,
    secret: String,
}

impl PeerAuthPurge {
    pub const fn new(
        pool: PgPool,
        client: reqwest::Client,
        pod: String,
        port: u16,
        secret: String,
    ) -> Self {
        Self { pool, client, pod, port, secret }
    }
}

impl cctui_server_kernel::auth::PurgeRelay for PeerAuthPurge {
    fn relay(&self, purge: cctui_server_kernel::auth::CachePurge) {
        let pool = self.pool.clone();
        let client = self.client.clone();
        let pod = self.pod.clone();
        let port = self.port;
        let secret = self.secret.clone();
        tokio::spawn(async move {
            let read = || presence::read_live_peer_pods(&pool, &pod);
            relay_auth_purge(&AUTH_PURGE_RETRY_SLOTS, read, port, &client, &secret, &purge).await;
        });
    }
}

/// Read the live peers, then POST `purge` to each. A failed read is retried
/// like a failed POST, under the same retry slot.
async fn relay_auth_purge<F, Fut>(
    slots: &tokio::sync::Semaphore,
    mut read_peers: F,
    port: u16,
    client: &reqwest::Client,
    secret: &str,
    purge: &cctui_server_kernel::auth::CachePurge,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Vec<String>, sqlx::Error>>,
{
    let slot = slots.try_acquire().ok();
    let attempts = if slot.is_some() { AUTH_PURGE_ATTEMPTS } else { 1 };
    let mut backoff = AUTH_PURGE_BACKOFF;
    for attempt in 1..=attempts {
        match read_peers().await {
            Ok(peers) => {
                let bases: Vec<String> = peers.iter().map(|ip| peer_base(ip, port)).collect();
                post_auth_purge(client, &bases, secret, purge, attempts).await;
                break;
            }
            Err(err) if attempt == attempts => {
                tracing::warn!(%err, attempt, "auth purge not relayed: peers unreadable");
            }
            Err(_) => {
                tokio::time::sleep(backoff).await;
                backoff *= 2;
            }
        }
    }
    drop(slot);
}

#[cfg(test)]
/// POST `purge` to every peer in `bases` concurrently, retrying a transient
/// failure. A peer still failing keeps its entry until the cache TTL.
async fn send_auth_purge(
    client: &reqwest::Client,
    bases: &[String],
    secret: &str,
    purge: &cctui_server_kernel::auth::CachePurge,
) {
    send_auth_purge_within(&AUTH_PURGE_RETRY_SLOTS, client, bases, secret, purge).await;
}

#[cfg(test)]
/// [`send_auth_purge`] retrying only while it holds one of `slots`, so a burst
/// of revocations cannot pile up relay tasks that outlive one attempt.
async fn send_auth_purge_within(
    slots: &tokio::sync::Semaphore,
    client: &reqwest::Client,
    bases: &[String],
    secret: &str,
    purge: &cctui_server_kernel::auth::CachePurge,
) {
    let slot = slots.try_acquire().ok();
    let attempts = if slot.is_some() { AUTH_PURGE_ATTEMPTS } else { 1 };
    post_auth_purge(client, bases, secret, purge, attempts).await;
    drop(slot);
}

async fn post_auth_purge(
    client: &reqwest::Client,
    bases: &[String],
    secret: &str,
    purge: &cctui_server_kernel::auth::CachePurge,
    attempts: u32,
) {
    futures_util::future::join_all(
        bases.iter().map(|base| purge_peer(client, base, secret, purge, attempts)),
    )
    .await;
}

async fn purge_peer(
    client: &reqwest::Client,
    base: &str,
    secret: &str,
    purge: &cctui_server_kernel::auth::CachePurge,
    attempts: u32,
) {
    let mut backoff = AUTH_PURGE_BACKOFF;
    for attempt in 1..=attempts {
        let sent = client
            .post(format!("{base}/internal/auth/purge"))
            .bearer_auth(secret)
            .timeout(AUTH_PURGE_TIMEOUT)
            .json(purge)
            .send()
            .await;
        let transient = match &sent {
            Ok(r) if r.status().is_success() => return,
            Ok(r) => {
                r.status().is_server_error() || r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
            }
            Err(_) => true,
        };
        if !transient || attempt == attempts {
            match sent {
                Ok(r) => tracing::warn!(peer = %base, status = %r.status(), attempt,
                    "peer auth purge rejected"),
                Err(err) => tracing::warn!(peer = %base, %err, attempt, "peer auth purge failed"),
            }
            return;
        }
        tokio::time::sleep(backoff).await;
        backoff *= 2;
    }
}

/// POST `body` to `/internal/{path}` on every peer in `bases` concurrently,
/// logging failures only.
async fn post_to_peers<T: Serialize + Sync>(
    client: &reqwest::Client,
    bases: &[String],
    secret: &str,
    path: &str,
    body: &T,
) {
    futures_util::future::join_all(bases.iter().map(|base| async move {
        let sent = client
            .post(format!("{base}/internal/{path}"))
            .bearer_auth(secret)
            .timeout(AUTH_PURGE_TIMEOUT)
            .json(body)
            .send()
            .await;
        match sent {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => tracing::warn!(peer = %base, status = %r.status(), path, "peer post rejected"),
            Err(err) => tracing::warn!(peer = %base, %err, path, "peer post failed"),
        }
    }))
    .await;
}

/// Sends guard-step forgets straight to every live peer's
/// `/internal/guard/forget`. A peer that predates the route answers 404 and
/// keeps its entry until it restarts.
pub struct PeerGuardForget {
    pool: PgPool,
    client: reqwest::Client,
    pod: String,
    port: u16,
    secret: String,
}

impl PeerGuardForget {
    pub const fn new(
        pool: PgPool,
        client: reqwest::Client,
        pod: String,
        port: u16,
        secret: String,
    ) -> Self {
        Self { pool, client, pod, port, secret }
    }
}

impl cctui_server_sessions::guard_step::ForgetRelay for PeerGuardForget {
    fn relay(&self, forget: cctui_server_sessions::guard_step::GuardForget) {
        let pool = self.pool.clone();
        let client = self.client.clone();
        let pod = self.pod.clone();
        let port = self.port;
        let secret = self.secret.clone();
        tokio::spawn(async move {
            let peers = presence::live_peer_pods(&pool, &pod).await;
            let bases: Vec<String> = peers.iter().map(|ip| peer_base(ip, port)).collect();
            post_to_peers(&client, &bases, &secret, "guard/forget", &forget).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forwarded_dispatch_outlasts_the_owners_reply_budget() {
        let spec: cctui_proto::ws::WireDispatchSpec =
            serde_json::from_value(serde_json::json!({"session_id": "s", "payload": {}})).unwrap();
        let dispatch = DispatcherFrameDown::Dispatch { request_id: Uuid::nil(), spec };
        assert!(
            dispatcher_forward_budget(&dispatch) > cctui_server_kernel::bus::DISPATCH_REPLY_TIMEOUT
        );
        let status = DispatcherFrameDown::Status { request_id: Uuid::nil(), handle: "h".into() };
        assert_eq!(dispatcher_forward_budget(&status), DISPATCHER_FORWARD_TIMEOUT);
    }

    async fn stub_peer(delay: std::time::Duration, received: Arc<AtomicU64>) -> String {
        let app = axum::Router::new().route(
            "/internal/bus/publish",
            axum::routing::post(move |axum::Json(batch): axum::Json<Vec<WireBusEvent>>| {
                let received = received.clone();
                async move {
                    tokio::time::sleep(delay).await;
                    received.fetch_add(u64::try_from(batch.len()).unwrap(), Ordering::SeqCst);
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr.to_string()
    }

    #[tokio::test]
    async fn a_hung_peer_sheds_its_own_backlog_without_starving_a_healthy_one() {
        let slow_rx = Arc::new(AtomicU64::new(0));
        let fast_rx = Arc::new(AtomicU64::new(0));
        let slow = stub_peer(std::time::Duration::from_secs(10), slow_rx.clone()).await;
        let fast = stub_peer(std::time::Duration::ZERO, fast_rx.clone()).await;
        let client = crate::build_http_client();
        let mut fanout = RelayFanout::default();
        fanout.sync_peers(&[slow.clone(), fast.clone()], |addr| {
            spawn_peer_relay(client.clone(), format!("http://{addr}"), "s".into())
        });

        let event = BusEvent::Server(ServerEvent::AskResolved { session_id: "sess-1".into() });
        let json: Arc<str> = serde_json::to_string(&WireBusEvent::from(&event)).unwrap().into();
        let total = 10_000u64;
        for i in 0..total {
            fanout.push(&json);
            if i % 256 == 0 {
                tokio::task::yield_now().await;
            }
        }

        let slow_dropped = fanout.peers[&slow].dropped.load(Ordering::SeqCst);
        let slow_room = u64::try_from(RELAY_QUEUE + 2 * RELAY_BATCH).unwrap();
        assert!(slow_dropped >= total - slow_room, "{slow_dropped}");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while fast_rx.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(fast_rx.load(Ordering::SeqCst) > 0, "healthy peer received nothing");
        assert_eq!(slow_rx.load(Ordering::SeqCst), 0);

        fanout.sync_peers(std::slice::from_ref(&fast), |_| unreachable!());
        assert!(!fanout.peers.contains_key(&slow));
    }

    /// A pod of an older version refuses a batch with a kind of event it does not
    /// know, and still gets all the others.
    #[tokio::test]
    async fn an_event_an_old_pod_does_not_know_costs_it_no_other() {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Old {
            Server { event: ServerEvent },
        }
        let (tx, mut got) = mpsc::unbounded_channel();
        let app = axum::Router::new().route(
            "/internal/bus/publish",
            axum::routing::post(move |axum::Json(batch): axum::Json<Vec<Old>>| {
                for Old::Server { event } in batch {
                    let ServerEvent::AskResolved { session_id } = event else { continue };
                    tx.send(session_id).unwrap();
                }
                std::future::ready(())
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let resolved =
            |id: &str| BusEvent::Server(ServerEvent::AskResolved { session_id: id.into() });
        let speaks = BusEvent::Voice(VoiceEvent::Speaks {
            from: Uuid::nil(),
            scope: "me".into(),
            conversation: "c".into(),
            ticket: 1,
            device: None,
        });
        let (queue, rx) = mpsc::channel(8);
        for event in [resolved("a"), speaks, resolved("b"), resolved("c")] {
            let json = serde_json::to_string(&WireBusEvent::from(&event)).unwrap();
            queue.try_send(Arc::from(json)).unwrap();
        }
        drop(queue);
        peer_relay(crate::build_http_client(), format!("http://{addr}"), "s".into(), rx).await;
        let mut ids = Vec::new();
        while let Ok(id) = got.try_recv() {
            ids.push(id);
        }
        assert_eq!(ids, ["a", "b", "c"], "each once and in order");
    }

    #[test]
    fn a_batch_with_an_unknown_event_is_read_but_for_that_one() {
        let known = WireBusEvent::from(&BusEvent::Server(ServerEvent::AskResolved {
            session_id: "a".into(),
        }));
        let known = serde_json::to_string(&known).unwrap();
        let body = batch_body(&[
            r#"{"kind":"voice","event":{"type":"of_next_year","x":[1]}}"#.into(),
            known.into(),
            r#"{"kind":"weather"}"#.into(),
        ]);
        let events: Vec<RelayedEvent> = serde_json::from_str(&body).unwrap();
        assert!(matches!(
            events[..],
            [RelayedEvent::Unknown(_), RelayedEvent::Known(_), RelayedEvent::Unknown(_)]
        ));
    }

    /// News of a lent app that a pod before it doesn't know costs only itself.
    #[test]
    fn unknown_news_of_a_loan_is_skipped_alone() {
        use cctui_server_kernel::lending::{At, News};
        let at = At { machine: uuid::Uuid::nil(), app: "demo".into() };
        let over = News::Over { at, loan: uuid::Uuid::nil() };
        let known = BusEvent::Voice(VoiceEvent::Lending(Box::new(over)));
        let known = serde_json::to_string(&WireBusEvent::from(&known)).unwrap();
        let later = known.replace("\"over\"", "\"of_a_later_version\"");
        assert_ne!(later, known);
        let batch = batch_body(&[later.into(), known.into()]);
        let events: Vec<RelayedEvent> = serde_json::from_str(&batch).unwrap();
        assert!(matches!(events[..], [RelayedEvent::Unknown(_), RelayedEvent::Known(_)]));
    }

    /// During a rollout a pod without `delta_end` and `literals` reads the batch of
    /// one that has them, and the other way round.
    #[test]
    fn a_pod_before_the_end_of_a_block_reads_the_words_around_it() {
        #[derive(Debug, Deserialize)]
        #[serde(tag = "op", rename_all = "snake_case")]
        enum OldVoice {
            Request { user_text: String },
            Delta { delta: String },
        }
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum OldKnown {
            Voice { event: OldVoice },
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OldRelayed {
            Known(Box<OldKnown>),
            Unknown(serde::de::IgnoredAny),
        }
        let s = || "s".to_owned();
        let delta = |item_id: &str, delta: &str| VoiceEvent::Delta {
            session_id: s(),
            item_id: item_id.into(),
            delta: delta.into(),
        };
        let sent = [
            VoiceEvent::Request {
                session_id: s(),
                request_id: "r".into(),
                user_text: "go".into(),
                literals: vec!["hush".into()],
            },
            delta("gw:r:0", "Hi"),
            VoiceEvent::DeltaEnd { session_id: s(), item_id: "gw:r:0".into() },
            delta("gw:r:1", "there"),
        ]
        .map(|e| serde_json::to_string(&WireBusEvent::from(&BusEvent::Voice(e))).unwrap().into());
        let read: Vec<OldRelayed> = serde_json::from_str(&batch_body(&sent)).unwrap();
        let read: Vec<_> = read
            .into_iter()
            .map(|e| match e {
                OldRelayed::Known(known) => match *known {
                    OldKnown::Voice { event: OldVoice::Request { user_text } } => user_text,
                    OldKnown::Voice { event: OldVoice::Delta { delta } } => delta,
                },
                OldRelayed::Unknown(_) => "skipped".into(),
            })
            .collect();
        assert_eq!(read, ["go", "Hi", "skipped", "there"]);

        let old = r#"[{"kind":"voice","event":{"op":"request","session_id":"s","request_id":"r","user_text":"go"}}]"#;
        let read: Vec<RelayedEvent> = serde_json::from_str(old).unwrap();
        let [RelayedEvent::Known(known)] = &read[..] else { panic!("{read:?}") };
        assert!(
            matches!(&**known, WireBusEvent::Voice { event: VoiceEvent::Request { literals, .. } } if literals.is_empty())
        );
    }

    /// Cross-replica forwarding keys on the session, so a machine-scoped
    /// frame and a session-scoped one must be told apart from the frame alone.
    #[test]
    fn frame_session_reads_the_target_of_session_scoped_frames() {
        let reply = DaemonFrameDown::Command {
            adapter_id: "claude-code".into(),
            command: Box::new(cctui_proto::adapter::AdapterCommand::Reply {
                local_id: "sess-1".into(),
                recover_auth: false,
                text: "hi".into(),
                ask_picks: None,
                env: std::collections::BTreeMap::new(),
                command_id: None,
                turn_id: None,
                prompt_id: None,
            }),
            trace: None,
        };
        assert_eq!(frame_session(&reply), Some("sess-1"));

        let reconcile = DaemonFrameDown::Reconcile {
            adapters: Vec::new(),
            secret_scrub: cctui_proto::ws::SecretScrubConfig::default(),
        };
        assert_eq!(frame_session(&reconcile), None);

        let spawn = DaemonFrameDown::Command {
            adapter_id: "claude-code".into(),
            command: Box::new(cctui_proto::adapter::AdapterCommand::ResumeMarks {
                marks: Vec::new(),
            }),
            trace: None,
        };
        assert_eq!(frame_session(&spawn), None, "adapter-wide commands stay machine-scoped");

        let ack = DaemonFrameDown::TranscriptAck {
            adapter_id: "claude-code".into(),
            session_marks: vec![("sess-1".into(), 4096)],
        };
        assert_eq!(frame_session(&ack), Some("sess-1"), "an ack belongs to its session's daemon");
    }

    #[test]
    fn error_codes_round_trip_meaningfully() {
        let machine = Uuid::new_v4();
        let cases: Vec<BusError> = vec![
            BusError::NoDaemon(machine),
            BusError::Closed,
            BusError::Disconnected,
            BusError::Timeout,
            BusError::Staging("disk full".into()),
            BusError::ListDirs("no such directory".into()),
        ];
        for err in cases {
            let (code, message) = encode_error(&err);
            let back = decode_error(code, message, Vec::new(), machine);
            assert_eq!(
                std::mem::discriminant(&err),
                std::mem::discriminant(&back),
                "{err:?} -> {back:?}"
            );
            assert_eq!(err.to_string(), back.to_string());
        }
    }

    #[test]
    fn dispatcher_miss_decodes_with_target() {
        let dispatcher = Uuid::new_v4();
        let (code, message) = encode_error(&BusError::NoDispatcher(dispatcher));
        let back = decode_error(code, message, Vec::new(), dispatcher);
        assert!(matches!(back, BusError::NoDispatcher(d) if d == dispatcher));
    }

    #[test]
    fn unclassified_errors_collapse_to_transport() {
        let (code, message) = encode_error(&BusError::Reconcile("boom".into()));
        assert_eq!(code, WireErrorCode::Other);
        let back = decode_error(code, message, Vec::new(), Uuid::new_v4());
        assert!(matches!(back, BusError::Transport(m) if m.contains("boom")));
    }

    #[test]
    fn wire_bus_event_round_trips() {
        let ev = BusEvent::Server(ServerEvent::AskResolved { session_id: "sess-1".into() });
        let wire = WireBusEvent::from(&ev);
        let json = serde_json::to_string(&wire).unwrap();
        assert!(json.contains(r#""kind":"server""#));
        let back: WireBusEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            BusEvent::from(back),
            BusEvent::Server(ServerEvent::AskResolved { session_id }) if session_id == "sess-1"
        ));

        let ev = BusEvent::Session {
            session_id: "sess-2".into(),
            event: AgentEvent::TurnEnd { ts: 7, seq: None },
        };
        let wire = WireBusEvent::from(&ev);
        let json = serde_json::to_string(&wire).unwrap();
        assert!(json.contains(r#""kind":"session""#));
        let back: WireBusEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            BusEvent::from(back),
            BusEvent::Session { session_id, event: AgentEvent::TurnEnd { ts: 7, .. } }
                if session_id == "sess-2"
        ));

        let delta = VoiceEvent::Delta {
            session_id: "sess-3".into(),
            item_id: "gw:r:0".into(),
            delta: "Hi".into(),
        };
        let json =
            serde_json::to_string(&WireBusEvent::from(&BusEvent::Voice(delta.clone()))).unwrap();
        assert!(json.contains(r#""kind":"voice""#), "{json}");
        let back: WireBusEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(BusEvent::from(back), BusEvent::Voice(ev) if ev == delta));
    }

    #[test]
    fn peer_base_brackets_ipv6() {
        assert_eq!(peer_base("10.0.0.1", 8700), "http://10.0.0.1:8700");
        assert_eq!(peer_base("fd00::1", 8700), "http://[fd00::1]:8700");
    }

    #[test]
    fn route_request_serde_shape() {
        let req = RouteRequest::DaemonListDirs { machine: Uuid::nil(), path: "/home".into() };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains(r#""op":"daemon_list_dirs""#));
        let _back: RouteRequest = serde_json::from_str(&json).unwrap();

        let resp = RouteResponse::Err {
            code: WireErrorCode::NoDaemon,
            message: "no daemon connected".into(),
            allowed_folders: Vec::new(),
        };
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains(r#""outcome":"err""#));
        assert!(json.contains(r#""code":"no_daemon""#));
        let _back: RouteResponse = serde_json::from_str(&json).unwrap();
        assert!(!json.contains("allowed_folders"), "an empty list stays off the wire: {json}");
    }

    #[test]
    fn forwarded_read_denial_keeps_allowed_folders() {
        let machine = Uuid::new_v4();
        let err = BusError::ReadFile(cctui_proto::ws::ReadFileRefusal {
            kind: ReadFileErrorKind::Denied,
            message: "outside allowed folders".into(),
            allowed_folders: vec!["/tmp".into(), "/srv/app".into()],
        });
        let json = serde_json::to_string(&RouteResponse::from_error(&err)).unwrap();
        let RouteResponse::Err { code, message, allowed_folders } =
            serde_json::from_str(&json).unwrap()
        else {
            panic!("not an err: {json}")
        };
        let back = decode_error(code, message, allowed_folders, machine);
        assert!(matches!(back, BusError::ReadFile(r)
            if r.kind == ReadFileErrorKind::Denied && r.allowed_folders == ["/tmp", "/srv/app"]));
    }

    #[test]
    fn read_denial_from_an_older_peer_still_decodes() {
        let json = r#"{"outcome":"err","code":{"read_file":{"kind":"denied"}},"message":"no"}"#;
        let RouteResponse::Err { code, message, allowed_folders } =
            serde_json::from_str(json).unwrap()
        else {
            panic!("not an err")
        };
        assert!(allowed_folders.is_empty());
        let back = decode_error(code, message, allowed_folders, Uuid::new_v4());
        assert!(matches!(back, BusError::ReadFile(r) if r.message == "no"));
    }

    fn cached_ctx() -> cctui_server_kernel::auth::AuthContext {
        cctui_server_kernel::auth::AuthContext {
            user_id: Uuid::new_v4(),
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: std::iter::once(cctui_server_kernel::auth::Scope::Read).collect(),
            expires_at: None,
        }
    }

    /// A replica serving the real `/internal/auth/purge` handler, with `hash`
    /// cached as live. Returns its state and base URL.
    async fn replica_with_cached(hash: &str) -> (crate::state::AppState, String) {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        let mut state = crate::state::AppState::for_test(pool);
        state.internal_secret = Some(Arc::from("shared"));
        state.auth_config.seed_cache(hash, cached_ctx());
        let app = axum::Router::new()
            .route("/internal/auth/purge", axum::routing::post(crate::routes::internal::auth_purge))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (state, format!("http://{addr}"))
    }

    struct DirectPeers {
        client: reqwest::Client,
        bases: Vec<String>,
    }

    impl cctui_server_kernel::auth::PurgeRelay for DirectPeers {
        fn relay(&self, purge: cctui_server_kernel::auth::CachePurge) {
            let client = self.client.clone();
            let bases = self.bases.clone();
            tokio::spawn(async move { send_auth_purge(&client, &bases, "shared", &purge).await });
        }
    }

    #[tokio::test]
    async fn a_revoke_on_one_replica_drops_the_key_from_the_other() {
        let (replica_b, base) = replica_with_cached("revoked").await;
        replica_b.auth_config.seed_cache("other", cached_ctx());

        let replica_a =
            crate::state::AppState::for_test(PgPool::connect_lazy("postgres://invalid").unwrap());
        replica_a
            .auth_config
            .set_peers(Arc::new(DirectPeers { client: reqwest::Client::new(), bases: vec![base] }));
        replica_a.auth_config.purge("revoked");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while replica_b.auth_config.is_cached("revoked") {
            assert!(tokio::time::Instant::now() < deadline, "peer purge never landed");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(replica_b.auth_config.is_cached("other"), "only the revoked hash is dropped");

        replica_a.auth_config.purge_all();
        while replica_b.auth_config.is_cached("other") {
            assert!(tokio::time::Instant::now() < deadline, "peer purge-all never landed");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_purge_with_the_wrong_secret_is_refused() {
        let (replica, base) = replica_with_cached("h").await;
        let purge = cctui_server_kernel::auth::CachePurge::Key { key_hash: "h".into() };
        send_auth_purge(&reqwest::Client::new(), &[base], "wrong", &purge).await;
        assert!(replica.auth_config.is_cached("h"));
    }

    async fn guard_replica() -> String {
        let mut state =
            crate::state::AppState::for_test(PgPool::connect_lazy("postgres://invalid").unwrap());
        state.internal_secret = Some(Arc::from("shared"));
        let app = axum::Router::new()
            .route(
                "/internal/guard/forget",
                axum::routing::post(crate::routes::internal::guard_forget),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_guard_forget_reaches_the_peer_route_with_the_shared_secret() {
        let base = guard_replica().await;
        let step = cctui_proto::guard_step::GuardStepState { step: 2, ..Default::default() };
        let forget = cctui_server_sessions::guard_step::GuardForget {
            session_id: "peer-guard-forget".into(),
        };
        cctui_server_sessions::guard_step::record(forget.session_id.clone(), step);

        post_to_peers(
            &reqwest::Client::new(),
            std::slice::from_ref(&base),
            "wrong",
            "guard/forget",
            &forget,
        )
        .await;
        assert!(
            cctui_server_sessions::guard_step::get("peer-guard-forget").is_some(),
            "wrong secret refused"
        );

        post_to_peers(&reqwest::Client::new(), &[base], "shared", "guard/forget", &forget).await;
        assert_eq!(cctui_server_sessions::guard_step::get("peer-guard-forget"), None);
    }

    fn owner(ip: &str) -> Owner {
        Owner { kind: Kind::Daemon, id: Uuid::nil(), ip: ip.into() }
    }

    /// The wait returns as soon as a row names another IP; the stale IP being
    /// re-read (a late heartbeat) or no row at all (reconnect in flight) keeps
    /// polling until the deadline.
    #[tokio::test(start_paused = true)]
    async fn await_replacement_returns_the_first_owner_that_is_not_the_stale_one() {
        let reads = Arc::new(AtomicU64::new(0));
        let seen = reads.clone();
        let found = await_replacement("10.0.0.1", REOWN_WAIT, REOWN_POLL, move || {
            let n = seen.fetch_add(1, Ordering::SeqCst);
            async move {
                match n {
                    0 => None,
                    1 => Some(owner("10.0.0.1")),
                    _ => Some(owner("10.0.0.2")),
                }
            }
        })
        .await;
        assert_eq!(found, Some(owner("10.0.0.2")));
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn await_replacement_gives_up_at_the_deadline_when_only_the_stale_owner_is_seen() {
        let started = tokio::time::Instant::now();
        let found = await_replacement("10.0.0.1", REOWN_WAIT, REOWN_POLL, || async {
            Some(owner("10.0.0.1"))
        })
        .await;
        assert_eq!(found, None);
        assert!(started.elapsed() >= REOWN_WAIT);
        assert!(started.elapsed() < REOWN_WAIT + REOWN_POLL * 2);
    }

    #[tokio::test(start_paused = true)]
    async fn await_replacement_gives_up_at_the_deadline_without_any_owner() {
        let found = await_replacement("10.0.0.1", REOWN_WAIT, REOWN_POLL, || async { None }).await;
        assert_eq!(found, None);
    }

    /// `/internal/bus/route` that answers `Ok` and counts calls, bound on the
    /// given loopback address so two "pods" can share the transport's port.
    async fn stub_route_peer(ip: &str, received: Arc<AtomicU64>) -> u16 {
        let app = axum::Router::new().route(
            "/internal/bus/route",
            axum::routing::post(move |axum::Json(_): axum::Json<RouteRequest>| {
                let received = received.clone();
                async move {
                    received.fetch_add(1, Ordering::SeqCst);
                    axum::Json(RouteResponse::Ok)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        port
    }

    async fn presence_pool() -> Option<PgPool> {
        let url = crate::routes::gateway::test_db_url("peer-route")?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    async fn set_owner(pool: &PgPool, machine: Uuid, pod: &str, ip: &str) {
        sqlx::query(
            "INSERT INTO ws_presence (kind, entity_id, pod, pod_ip, connected_at, heartbeat_at) \
             VALUES ('daemon', $1, $2, $3, now(), now()) \
             ON CONFLICT (kind, entity_id) DO UPDATE SET \
               pod = EXCLUDED.pod, pod_ip = EXCLUDED.pod_ip, heartbeat_at = now()",
        )
        .bind(machine)
        .bind(pod)
        .bind(ip)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn owner_ip(pool: &PgPool, machine: Uuid) -> Option<String> {
        sqlx::query_scalar(
            "SELECT pod_ip FROM ws_presence WHERE kind = 'daemon' AND entity_id = $1",
        )
        .bind(machine)
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    fn reconcile() -> DaemonFrameDown {
        DaemonFrameDown::Reconcile {
            adapters: Vec::new(),
            secret_scrub: cctui_proto::ws::SecretScrubConfig::default(),
        }
    }

    /// The recorded owner is a replaced pod (nothing listens on its IP): its
    /// row goes, and the daemon's reconnect — landing on a live pod during the
    /// wait — gets the request instead of a `NoDaemon` refusal.
    #[tokio::test]
    async fn an_unreachable_owner_is_forgotten_and_the_reconnected_owner_gets_the_retry() {
        let Some(pool) = presence_pool().await else { return };
        let received = Arc::new(AtomicU64::new(0));
        let port = stub_route_peer("127.0.0.1", received.clone()).await;
        let transport = PeerHttpTransport::new(
            pool.clone(),
            crate::build_http_client(),
            "cct1642-self".into(),
            port,
            "s".into(),
        );
        let machine = Uuid::new_v4();
        set_owner(&pool, machine, "cct1642-dead", "127.0.0.2").await;
        tokio::spawn({
            let pool = pool.clone();
            async move {
                tokio::time::sleep(REOWN_WAIT / 4).await;
                set_owner(&pool, machine, "cct1642-live", "127.0.0.1").await;
            }
        });

        transport.forward_daemon(machine, reconcile()).await.unwrap();
        assert_eq!(received.load(Ordering::SeqCst), 1);
        assert_eq!(owner_ip(&pool, machine).await.as_deref(), Some("127.0.0.1"));
        sqlx::query("DELETE FROM ws_presence WHERE entity_id = $1")
            .bind(machine)
            .execute(&pool)
            .await
            .unwrap();
    }

    fn reply_frame() -> DaemonFrameDown {
        DaemonFrameDown::Command {
            adapter_id: "claude-code".into(),
            command: Box::new(AdapterCommand::Reply {
                local_id: "s1".into(),
                recover_auth: false,
                text: "water the plants".into(),
                ask_picks: None,
                env: std::collections::BTreeMap::new(),
                command_id: None,
                turn_id: None,
                prompt_id: None,
            }),
            trace: None,
        }
    }

    /// It has the frame and may have passed it on: a caller that hears "no
    /// daemon" would send the words a second time.
    #[tokio::test]
    async fn a_reply_the_owner_took_without_answering_is_no_miss() {
        let Some(pool) = presence_pool().await else { return };
        let silent = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = silent.local_addr().unwrap().port();
        let transport = PeerHttpTransport::new(
            pool,
            crate::build_http_client(),
            "unanswered-self".into(),
            port,
            "s".into(),
        );
        let machine = Uuid::new_v4();
        let owner = Owner { kind: Kind::Daemon, id: machine, ip: "127.0.0.1".into() };
        let soon = std::time::Duration::from_millis(300);
        let mut got = Vec::new();
        for frame in [reply_frame(), reconcile()] {
            let request = RouteRequest::DaemonCommand { machine, frame };
            let target = Target::machine(machine, None);
            got.push(transport.post(&owner, target, &request, soon, false).await);
        }
        assert!(matches!(got[0], Err(BusError::Unanswered)), "{:?}", got[0]);
        assert!(matches!(got[1], Err(BusError::NoDaemon(_))), "{:?}", got[1]);
    }

    /// The connection breaks off after the pod has read the request, or in its answer.
    #[tokio::test]
    async fn a_reply_whose_answer_broke_off_is_no_miss() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let Some(pool) = presence_pool().await else { return };
        for answer in ["", "HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\n{"] {
            let peer = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let port = peer.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = peer.accept().await {
                    let mut request = [0_u8; 8192];
                    let _ = stream.read(&mut request).await;
                    let _ = stream.write_all(answer.as_bytes()).await;
                }
            });
            let transport = PeerHttpTransport::new(
                pool.clone(),
                crate::build_http_client(),
                "broken-self".into(),
                port,
                "s".into(),
            );
            let machine = Uuid::new_v4();
            let owner = Owner { kind: Kind::Daemon, id: machine, ip: "127.0.0.1".into() };
            let request = RouteRequest::DaemonCommand { machine, frame: reply_frame() };
            let wait = std::time::Duration::from_secs(5);
            let got =
                transport.post(&owner, Target::machine(machine, None), &request, wait, false).await;
            assert!(matches!(got, Err(BusError::Unanswered)), "{answer:?}: {got:?}");
        }
    }

    /// The pod took the request and died: what it held goes to the pod the
    /// daemon has moved to.
    #[tokio::test]
    async fn a_reply_to_an_owner_that_died_meanwhile_is_no_answer_lost() {
        let Some(pool) = presence_pool().await else { return };
        let dying = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = dying.local_addr().unwrap().port();
        let taken = tokio::spawn(async move {
            let (stream, _) = dying.accept().await.unwrap();
            drop(dying);
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            drop(stream);
        });
        let transport = PeerHttpTransport::new(
            pool,
            crate::build_http_client(),
            "died-self".into(),
            port,
            "s".into(),
        );
        let machine = Uuid::new_v4();
        let owner = Owner { kind: Kind::Daemon, id: machine, ip: "127.0.0.1".into() };
        let request = RouteRequest::DaemonCommand { machine, frame: reply_frame() };
        let soon = std::time::Duration::from_millis(300);
        let got =
            transport.post(&owner, Target::machine(machine, None), &request, soon, false).await;
        assert!(matches!(got, Ok(None)), "{got:?}");
        taken.abort();
    }

    /// No reconnect within the wait: the stale row is still dropped and the
    /// caller gets the same `NoDaemon` miss a local registry miss yields.
    #[tokio::test]
    async fn an_unreachable_owner_without_a_replacement_is_dropped_and_misses() {
        let Some(pool) = presence_pool().await else { return };
        let port = stub_route_peer("127.0.0.1", Arc::new(AtomicU64::new(0))).await;
        let transport = PeerHttpTransport::new(
            pool.clone(),
            crate::build_http_client(),
            "cct1642-self".into(),
            port,
            "s".into(),
        );
        let machine = Uuid::new_v4();
        set_owner(&pool, machine, "cct1642-dead", "127.0.0.2").await;

        let err = transport.forward_daemon(machine, reconcile()).await.unwrap_err();
        assert!(matches!(err, BusError::NoDaemon(m) if m == machine), "{err:?}");
        assert_eq!(owner_ip(&pool, machine).await, None);
    }

    /// A replica serving the real `/internal/bus/route`, bound on its own
    /// loopback `ip` so no other test's stub peer answers in its place.
    async fn route_replica(pool: &PgPool, pod: &str, ip: &str) -> (crate::state::AppState, u16) {
        let mut state = crate::state::AppState::for_test(pool.clone());
        state.presence = Arc::new(cctui_server_extras::presence::PodIdentity::for_test(pod, ip));
        state.internal_secret = Some(Arc::from("cct1747"));
        let app = axum::Router::new()
            .route("/internal/bus/route", axum::routing::post(crate::routes::internal::bus_route))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (state, port)
    }

    fn top_level_spawn(machine_id: Uuid) -> cctui_server_dispatch::launch::MachineSpawn {
        let token_key = Uuid::new_v4();
        cctui_server_dispatch::launch::MachineSpawn {
            machine_id,
            command_id: Uuid::new_v4(),
            token_key,
            spec: serde_json::from_value(serde_json::json!({
                "adapter_id": "claude-code", "working_dir": "/tmp", "prompt": "hi"
            }))
            .unwrap(),
            failed: cctui_server_kernel::commands::FailedSpawnRow {
                session_id: token_key.to_string(),
                machine_id,
                user_id: Uuid::new_v4(),
                adapter_id: "claude-code".into(),
                working_dir: "/tmp".into(),
                name: None,
                model: None,
                effort: None,
            },
            route_session: None,
            answer_within: cctui_server_kernel::bus::ANSWER_TIMEOUT,
        }
    }

    async fn spawned_command(rx: &mut mpsc::Receiver<DaemonFrameDown>) -> Option<Uuid> {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the spawn reached the daemon")?;
        let DaemonFrameDown::Command { command, .. } = frame else { return None };
        let cctui_proto::adapter::AdapterCommand::Spawn { command_id, .. } = *command else {
            return None;
        };
        command_id
    }

    async fn daemon_owner(pool: &PgPool, machine: Uuid) -> Option<String> {
        sqlx::query_scalar("SELECT pod FROM ws_presence WHERE kind = 'daemon' AND entity_id = $1")
            .bind(machine)
            .fetch_optional(pool)
            .await
            .unwrap()
    }

    /// Two replicas share one database; the daemon's WS lives on A and the
    /// spawn lands on B. B forwards to A through the owner row, and once that
    /// row is lost while the connection lives on, B's probe still reaches A,
    /// which restores its row.
    #[tokio::test]
    async fn a_spawn_on_the_replica_without_the_daemon_reaches_it() {
        let Some(pool) = presence_pool().await else { return };
        let ip_a = "127.0.0.47";
        let pod_a = format!("cct1747-a-{}", Uuid::new_v4().simple());
        let (replica_a, port_a) = route_replica(&pool, &pod_a, ip_a).await;
        let machine = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        replica_a.bus.register_daemon(machine, Uuid::new_v4(), tx);
        cctui_server_extras::presence::register(&replica_a, Kind::Daemon, machine).await;

        let bus_b = cctui_server_kernel::bus::Bus::new(Box::new(PeerHttpTransport::new(
            pool.clone(),
            crate::build_http_client(),
            format!("cct1747-b-{}", Uuid::new_v4().simple()),
            port_a,
            "cct1747".into(),
        )));
        let pending = dashmap::DashMap::new();
        let waiters: cctui_server_kernel::commands::CommandWaiters = Arc::default();
        let launch = async |spawn: cctui_server_dispatch::launch::MachineSpawn| {
            cctui_server_dispatch::launch::launch_machine(&bus_b, &pending, &waiters, spawn).await
        };

        let spawn = top_level_spawn(machine);
        let command = spawn.command_id;
        launch(spawn).await.expect("spawn via the owner row");
        assert_eq!(spawned_command(&mut rx).await, Some(command));

        sqlx::query("DELETE FROM ws_presence WHERE entity_id = $1")
            .bind(machine)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO pods (pod, pod_ip, started_at, heartbeat_at) \
             VALUES ($1, $2, now(), now())",
        )
        .bind(&pod_a)
        .bind(ip_a)
        .execute(&pool)
        .await
        .unwrap();
        let spawn = top_level_spawn(machine);
        let command = spawn.command_id;
        let probed = launch(spawn).await;

        sqlx::query("DELETE FROM pods WHERE pod = $1").bind(&pod_a).execute(&pool).await.unwrap();
        let restored = daemon_owner(&pool, machine).await;
        sqlx::query("DELETE FROM ws_presence WHERE entity_id = $1")
            .bind(machine)
            .execute(&pool)
            .await
            .unwrap();
        probed.expect("spawn via the probe with no owner row");
        assert_eq!(spawned_command(&mut rx).await, Some(command));
        assert_eq!(restored, Some(pod_a), "the probed replica restores its presence row");
    }

    async fn count_for_session(pool: &PgPool, sql: &'static str, session: &str) -> i64 {
        sqlx::query_scalar(sql).bind(session).fetch_one(pool).await.unwrap()
    }

    /// A user owning dispatcher `name` whose connection announced the dedup check.
    async fn seed_announced_dispatcher(pool: &PgPool, uid: Uuid, dispatcher: Uuid, name: &str) {
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $2)")
            .bind(uid)
            .bind(name)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO dispatchers (id, user_id, name, kind, features) \
             VALUES ($1, $2, $3, 'kubernetes', $4)",
        )
        .bind(dispatcher)
        .bind(uid)
        .bind(name)
        .bind(vec![cctui_proto::ws::DISPATCHER_FEATURE_DEDUP_CHECK.to_owned()])
        .execute(pool)
        .await
        .unwrap();
    }

    /// The dispatcher's WS lives on A and the dispatch lands on B. B reads the
    /// announced check from the shared dispatcher row, asks A over the route,
    /// and answers `deduplicated` before minting, registering or recording.
    #[tokio::test]
    async fn a_dispatch_on_the_replica_without_the_dispatcher_is_deduplicated_before_any_prep() {
        use cctui_server_dispatch::dispatch::{Credential, execute_dispatch};
        use cctui_server_kernel::auth::{AuthContext, Scope};
        let Some(pool) = presence_pool().await else { return };
        let pod_a = format!("cct1749-a-{}", Uuid::new_v4().simple());
        let (replica_a, port_a) = route_replica(&pool, &pod_a, "127.0.0.49").await;
        let (uid, dispatcher) = (Uuid::new_v4(), Uuid::new_v4());
        let name = format!("cct1749-{}", dispatcher.simple());
        seed_announced_dispatcher(&pool, uid, dispatcher, &name).await;
        let (tx, mut rx) = mpsc::channel(8);
        replica_a.bus.register_dispatcher(dispatcher, tx);
        presence::register(&replica_a, Kind::Dispatcher, dispatcher).await;
        let bus_a = replica_a.bus.clone();
        let fake = tokio::spawn(async move {
            let Some(DispatcherFrameDown::DedupCheck { request_id, spec }) = rx.recv().await else {
                return None;
            };
            let reply = DispatcherFrameUp::DedupCheckResult {
                request_id,
                handle: Some("jobs/worker/first-session".into()),
                namespace: Some("cctui".into()),
                queue_position: None,
                exposure: None,
                error: None,
            };
            assert!(bus_a.resolve_dispatcher_reply(request_id, reply));
            spec.dedup_key
        });

        let mut replica_b = crate::state::AppState::for_test(pool.clone());
        replica_b.bus = cctui_server_kernel::bus::Bus::new(Box::new(PeerHttpTransport::new(
            pool.clone(),
            crate::build_http_client(),
            format!("cct1749-b-{}", Uuid::new_v4().simple()),
            port_a,
            "cct1747".into(),
        )));
        let ctx = AuthContext {
            user_id: uid,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: [Scope::Read, Scope::Dispatch].into_iter().collect(),
            expires_at: None,
        };
        let request = cctui_proto::api::DispatchRequest {
            dispatcher: name.clone(),
            session_id: Some("cct1749-logical".into()),
            timeout: Some(1),
            reply_url: None,
            notify_url: None,
            notify_secret: None,
            payload: serde_json::json!({"prompt_file": "review"}),
            account: None,
            provider: None,
            accounts: Vec::new(),
            label_ids: Vec::new(),
        };
        let outcome = execute_dispatch(&replica_b, &ctx, Credential::Server, request).await;
        let asked = tokio::time::timeout(std::time::Duration::from_secs(5), fake).await;

        let session = outcome.as_ref().map(|(_, r)| r.session_id.clone()).unwrap_or_default();
        let keys = "SELECT count(*) FROM auth_keys WHERE session_id = $1";
        let records = "SELECT count(*) FROM dispatch_records WHERE session_id = $1";
        let handles = "SELECT count(*) FROM dispatch_handles WHERE session_id = $1";
        let left = [
            count_for_session(&pool, keys, &session).await,
            count_for_session(&pool, records, &session).await,
            count_for_session(&pool, handles, &session).await,
        ];
        sqlx::query("DELETE FROM ws_presence WHERE entity_id = $1")
            .bind(dispatcher)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM dispatchers WHERE id = $1")
            .bind(dispatcher)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.unwrap();

        let (status, axum::Json(reply)) =
            outcome.unwrap_or_else(|(code, e)| panic!("dispatch refused ({code}): {}", e.error));
        assert_eq!(status, axum::http::StatusCode::ACCEPTED);
        assert_eq!(reply.status, "deduplicated");
        assert_eq!(reply.handle, "jobs/worker/first-session");
        assert_eq!(
            asked.expect("A's dispatcher was asked").unwrap(),
            Some(format!("{uid}:cct1749-logical")),
            "the key is the caller's own"
        );
        assert_eq!(left, [0, 0, 0], "no worker key, record or handle row for the session");
    }

    async fn flaky_peer(
        failures: usize,
        status: axum::http::StatusCode,
    ) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        let app = axum::Router::new().route(
            "/internal/auth/purge",
            axum::routing::post(move || {
                let n = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move {
                    if n < failures { status } else { axum::http::StatusCode::NO_CONTENT }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), calls)
    }

    fn calls(counter: &std::sync::atomic::AtomicUsize) -> usize {
        counter.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[tokio::test]
    async fn a_transient_peer_failure_is_retried() {
        let (base, counter) = flaky_peer(1, axum::http::StatusCode::SERVICE_UNAVAILABLE).await;
        let purge = cctui_server_kernel::auth::CachePurge::Key { key_hash: "h".into() };
        send_auth_purge(&reqwest::Client::new(), &[base], "shared", &purge).await;
        assert_eq!(calls(&counter), 2, "one failure, then the purge lands");
    }

    #[tokio::test]
    async fn a_failing_peer_gets_a_bounded_number_of_attempts() {
        let (base, counter) =
            flaky_peer(usize::MAX, axum::http::StatusCode::SERVICE_UNAVAILABLE).await;
        let purge = cctui_server_kernel::auth::CachePurge::All;
        send_auth_purge(&reqwest::Client::new(), &[base], "shared", &purge).await;
        assert_eq!(calls(&counter), 3);
    }

    #[tokio::test]
    async fn a_refused_purge_is_not_retried() {
        let (base, counter) = flaky_peer(usize::MAX, axum::http::StatusCode::UNAUTHORIZED).await;
        let purge = cctui_server_kernel::auth::CachePurge::All;
        send_auth_purge(&reqwest::Client::new(), &[base], "wrong", &purge).await;
        assert_eq!(calls(&counter), 1);
    }

    #[tokio::test]
    async fn without_a_free_retry_slot_a_purge_is_sent_once() {
        let (base, counter) =
            flaky_peer(usize::MAX, axum::http::StatusCode::SERVICE_UNAVAILABLE).await;
        let purge = cctui_server_kernel::auth::CachePurge::All;
        let busy = tokio::sync::Semaphore::new(0);
        send_auth_purge_within(&busy, &reqwest::Client::new(), &[base], "shared", &purge).await;
        assert_eq!(calls(&counter), 1);
    }

    #[tokio::test]
    async fn a_failed_peer_list_read_is_retried_not_dropped() {
        let (base, counter) = flaky_peer(0, axum::http::StatusCode::NO_CONTENT).await;
        let port: u16 = base.rsplit(':').next().unwrap().parse().unwrap();
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let read = || {
            let n = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move {
                if n == 0 { Err(sqlx::Error::PoolTimedOut) } else { Ok(vec!["127.0.0.1".into()]) }
            }
        };
        let purge = cctui_server_kernel::auth::CachePurge::All;
        let slots = tokio::sync::Semaphore::new(1);
        relay_auth_purge(&slots, read, port, &reqwest::Client::new(), "shared", &purge).await;
        assert_eq!(calls(&reads), 2, "the failed read is tried again");
        assert_eq!(calls(&counter), 1, "and the purge still goes out");
    }

    #[tokio::test]
    async fn a_peer_list_that_never_reads_gets_a_bounded_number_of_attempts() {
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let read = || {
            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Err::<Vec<String>, _>(sqlx::Error::PoolTimedOut) }
        };
        let purge = cctui_server_kernel::auth::CachePurge::All;
        let slots = tokio::sync::Semaphore::new(1);
        relay_auth_purge(&slots, read, 1, &reqwest::Client::new(), "shared", &purge).await;
        assert_eq!(calls(&reads), 3);
    }

    #[tokio::test]
    async fn an_unreachable_peer_does_not_stall_the_others() {
        let (replica, base) = replica_with_cached("h").await;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let purge = cctui_server_kernel::auth::CachePurge::Key { key_hash: "h".into() };
        send_auth_purge(&reqwest::Client::new(), &[dead, base], "shared", &purge).await;
        assert!(!replica.auth_config.is_cached("h"));
    }
}
