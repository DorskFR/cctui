use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

use crate::adapter::{AdapterCommand, AdapterEvent, BootstrapFile};
use crate::api::DaemonAdapterConfig;
use crate::features::Feature;

/// How a server with no `CCTUI_PREVIEW_HOST` refuses a preview. Matched
/// verbatim by the daemon CLI and the webui, which explain the setup rather
/// than waiting for a preview that can never appear.
pub const PREVIEWS_DISABLED: &str = "previews are disabled on this instance";

// --- Daemon → Server ---

/// Exactly one of `data` (base64, up to [`READ_FILE_INLINE_BYTES`]) or
/// `blob_hash` is set. `sha256` is the content hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFileOk {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_hash: Option<String>,
}

/// Maps to HTTP 403 / 413 / 404 / 500.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFileErrorKind {
    Denied,
    TooLarge,
    NotFound,
    Io,
}

/// A refused read, with the folders the daemon checked the path against so a
/// client can list them without parsing `message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFileRefusal {
    pub kind: ReadFileErrorKind,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_folders: Vec<String>,
}

/// Larger files go through the blob store.
pub const READ_FILE_INLINE_BYTES: u64 = 1024 * 1024;

pub const READ_FILE_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Daemon → server frames on `/api/v1/daemon/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
// Boxing `Event` would touch every construct/match site of this non-hot-path enum.
#[allow(clippy::large_enum_variant)]
pub enum DaemonFrameUp {
    Event {
        adapter_id: String,
        event: AdapterEvent,
    },
    /// Registration hint for when `SessionStarted` is not available yet.
    SessionRegistered {
        adapter_id: String,
        local_id: String,
    },
    /// Liveness ping. Optional fields are omitted by daemons that lack them.
    Heartbeat {
        sent_at: chrono::DateTime<chrono::Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bandwidth: Option<crate::bandwidth::BandwidthSummary>,
        /// `None` leaves the stored flag unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        update_hook: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resources: Option<crate::resources::MachineResources>,
        /// Shorts of the claude jobs on disk or running, answered by [`DaemonFrameDown::ArchivedJobs`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claude_jobs: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<crate::harness::HarnessReport>,
        /// Omitted by daemons that cannot parse [`DaemonFrameDown::TranscriptAck`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mark_acks: Option<bool>,
        /// Supports targeted worker authentication recovery before a reply.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_recovery: Option<bool>,
        /// Answers [`DaemonFrameDown::TranscriptAudit`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcript_audit: Option<bool>,
        /// Answers [`AdapterCommand::Purge`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_purge: Option<bool>,
        /// Fetches a [`crate::adapter::BootstrapFile`] that carries a `blob`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blob_fetch: Option<bool>,
        /// Starts a session once, however often the same start arrives.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_repeats: Option<bool>,
        /// The daemon binds permission answers to a particular pending request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bound_permission_requests: Option<bool>,
    },
    /// Reply to [`DaemonFrameDown::StageFiles`].
    StageFilesResult {
        request_id: uuid::Uuid,
        ok: bool,
        #[serde(default)]
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Reply to [`DaemonFrameDown::ListDirs`].
    ListDirsResult {
        request_id: uuid::Uuid,
        ok: bool,
        #[serde(default)]
        dirs: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Reply to [`DaemonFrameDown::GitInfo`].
    GitInfoResult {
        request_id: uuid::Uuid,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        info: Option<crate::git::GitInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Reply to [`DaemonFrameDown::ReadFile`].
    ReadFileResult {
        request_id: uuid::Uuid,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<ReadFileOk>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_kind: Option<ReadFileErrorKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// Folders a `Denied` was checked against. Empty from older daemons.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allowed_folders: Vec<String>,
    },
    /// Reply to [`DaemonFrameDown::TranscriptAudit`]: a report, or an error.
    TranscriptAuditResult {
        request_id: uuid::Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report: Option<crate::api::privacy_scan::TranscriptAuditReport>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// One chunk of an up-frame split by [`crate::chunk`]. `transfer_id` is the
    /// payload hash; `data` is base64. `codec: Some("zstd")` means the joined
    /// payload must be decompressed before parsing.
    Chunk {
        transfer_id: String,
        chunk_index: u32,
        total_chunks: u32,
        data: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codec: Option<String>,
    },
    /// A compressed up-frame small enough not to need chunking.
    Compressed {
        codec: String,
        data: String,
    },
    /// Frames coalesced for better compression, processed in order.
    /// Register a local dev server port as a preview for `session_id`;
    /// answered by `PreviewOpened`.
    PreviewOpen {
        request_id: uuid::Uuid,
        session_id: String,
        port: u16,
        /// Set when a reconnecting daemon re-announces a preview it still holds,
        /// so the server re-binds that id instead of minting a new one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_id: Option<String>,
    },
    PreviewClose {
        session_id: String,
        port: u16,
    },
    /// Response head for a tunnelled `PreviewRequest` (`101` for a
    /// completed WebSocket upgrade); body follows as `PreviewChunk`s.
    PreviewResponse {
        stream_id: String,
        status: u16,
        #[serde(default)]
        headers: Vec<PreviewHeader>,
    },
    PreviewChunk(PreviewChunk),
    PreviewError {
        stream_id: String,
        error: String,
    },
    Batch {
        frames: Vec<Self>,
    },
}

/// W3C trace context of the span that built a frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceCarrier {
    pub traceparent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracestate: Option<String>,
}

/// Server → daemon frames on `/api/v1/daemon/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DaemonFrameDown {
    /// Declarative state, sent on connect and on every change.
    Reconcile {
        adapters: Vec<DaemonAdapterConfig>,
        #[serde(default)]
        secret_scrub: SecretScrubConfig,
    },
    Command {
        adapter_id: String,
        command: Box<AdapterCommand>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace: Option<TraceCarrier>,
    },
    /// Event `seq` is durably stored; the daemon may trim its spool.
    Ack {
        seq: u64,
    },
    /// Stage mid-chat attachments; answered by [`DaemonFrameUp::StageFilesResult`].
    StageFiles {
        request_id: uuid::Uuid,
        adapter_id: String,
        local_id: String,
        uploads: Vec<BootstrapFile>,
    },
    /// One level of sub-directories of `path` (`~` expanded).
    ListDirs {
        request_id: uuid::Uuid,
        path: String,
    },
    /// Git facts for `path`. `include_dirty` runs `git status`.
    GitInfo {
        request_id: uuid::Uuid,
        path: String,
        #[serde(default)]
        include_dirty: bool,
    },
    /// Read one file within the daemon's allow-list (temp dirs, `$HOME`, `cwd`).
    /// Files over `max_bytes` fail with [`ReadFileErrorKind::TooLarge`].
    ReadFile {
        request_id: uuid::Uuid,
        path: String,
        max_bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// Audit this machine's local harness transcripts with the detectors of
    /// the last `Reconcile`, rewriting them unless `dry_run`. Sent only to
    /// daemons that report `transcript_audit`.
    TranscriptAudit {
        request_id: uuid::Uuid,
        dry_run: bool,
    },
    /// `None` means no usable prefix; restart from chunk 0.
    ChunkAck {
        transfer_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        highest_contiguous_chunk: Option<u32>,
    },
    /// `local_id` → stored transcript byte offset, sent right after `Reconcile`.
    ResumeMarks {
        session_marks: Vec<(String, u64)>,
        /// Superseded by [`Self::ArchivedJobs`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        archived: Vec<String>,
    },
    /// `local_id` → transcript byte offset now durably stored, sent as each
    /// mark lands. Sent only to daemons that advertise `mark_acks`.
    TranscriptAck {
        adapter_id: String,
        session_marks: Vec<(String, u64)>,
    },
    /// Archived sessions among the reported `claude_jobs`; the daemon removes
    /// their jobs. Sent only to daemons that report `claude_jobs`.
    ArchivedJobs {
        session_ids: Vec<String>,
    },
    /// Re-run codex `model/list`; the result arrives as
    /// [`AdapterEvent::HarnessModels`](crate::adapter::AdapterEvent::HarnessModels).
    RefreshCodexModels {},
    /// Run the update hook for `version`. No reply: the hook restarts the server,
    /// so progress is posted to `/api/v1/daemon/update-hook/{run_id}`.
    RunUpdateHook {
        run_id: uuid::Uuid,
        version: String,
        release_url: String,
        /// What the server reports afterwards, when that is not `version`: a
        /// release of the web page alone carries an earlier server.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serves: Option<String>,
    },
    /// Sent only to daemons that report `harness`.
    PreviewOpened {
        request_id: uuid::Uuid,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The server dropped a preview (session ended, owner closed it).
    PreviewClosed {
        session_id: String,
        port: u16,
    },
    /// One browser request to tunnel to `127.0.0.1:port`. `path` carries the
    /// query string; `upgrade` asks for a WebSocket passthrough, in which
    /// case chunks in both directions are WebSocket messages.
    PreviewRequest {
        stream_id: String,
        port: u16,
        method: String,
        path: String,
        #[serde(default)]
        headers: Vec<PreviewHeader>,
        #[serde(default)]
        upgrade: bool,
        #[serde(default)]
        has_body: bool,
    },
    PreviewChunk(PreviewChunk),
    PreviewAbort {
        stream_id: String,
    },
    HarnessUpdatePolicy {
        policy: crate::harness::HarnessUpdatePolicy,
    },
    /// Restart `harness`'s long-lived process onto the installed CLI as soon
    /// as it has no live worker; never while one runs.
    DrainRestart {
        harness: String,
    },
    /// `child` now answers to `parent`; `None`: it is detached and reports to
    /// nobody. A daemon that does not know the frame ignores it.
    ChildOwner {
        child: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    /// Switchable features that are off, sent on connect before [`Self::Reconcile`].
    ///
    /// Plain names so an unknown one cannot fail the frame; no frame means
    /// every feature is on.
    Features {
        #[serde(default)]
        off: Vec<String>,
    },
    /// The session that has an app of this machine from now on, or none.
    Lent {
        app: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        loan: Option<LentTicket>,
    },
}

/// What proves to a lent app that a call comes from the session it is lent to. The daemon hands it
/// only to a program that this session started.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LentTicket {
    pub session_id: String,
    pub ticket: uuid::Uuid,
}

impl std::fmt::Debug for LentTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LentTicket").field("session_id", &self.session_id).finish_non_exhaustive()
    }
}

impl DaemonFrameDown {
    /// The switchable features that own this frame: it is served while any of
    /// them is on. Empty is core, never refused.
    #[must_use]
    pub fn features(&self) -> &'static [Feature] {
        match self {
            Self::Command { command, .. } => command_features(command.as_ref()),
            // Uploaded attachments and attached context memories share this frame.
            Self::StageFiles { .. } => &[Feature::Uploads, Feature::Context],
            Self::ListDirs { .. } | Self::GitInfo { .. } | Self::ReadFile { .. } => {
                &[Feature::Files]
            }
            Self::RunUpdateHook { .. }
            | Self::HarnessUpdatePolicy { .. }
            | Self::DrainRestart { .. } => &[Feature::SelfUpdate],
            Self::ChildOwner { .. } => &[Feature::ChildSessions],
            Self::PreviewOpened { .. }
            | Self::PreviewClosed { .. }
            | Self::PreviewRequest { .. }
            | Self::PreviewChunk(_)
            | Self::PreviewAbort { .. } => &[Feature::Previews],
            Self::Reconcile { .. }
            | Self::Ack { .. }
            | Self::ChunkAck { .. }
            | Self::ResumeMarks { .. }
            | Self::TranscriptAck { .. }
            | Self::ArchivedJobs { .. }
            | Self::RefreshCodexModels {}
            | Self::TranscriptAudit { .. }
            | Self::Lent { .. }
            | Self::Features { .. } => &[],
        }
    }
}

/// [`DaemonFrameDown::features`] for one adapter command.
#[must_use]
pub const fn command_features(command: &AdapterCommand) -> &'static [Feature] {
    match command {
        AdapterCommand::Spawn { spec, .. } if spec.parent_local_id.is_some() => {
            &[Feature::ChildSessions]
        }
        AdapterCommand::Spawn { .. }
        | AdapterCommand::Fork { .. }
        | AdapterCommand::Resume { .. } => &[Feature::MachineSpawn],
        AdapterCommand::WatchPty { .. } => &[Feature::Terminal],
        AdapterCommand::ResumeMarks { .. }
        | AdapterCommand::AckMarks { .. }
        | AdapterCommand::SendMessage { .. }
        | AdapterCommand::Kill { .. }
        | AdapterCommand::Reply { .. }
        | AdapterCommand::Interrupt { .. }
        | AdapterCommand::PermissionResponse { .. }
        | AdapterCommand::Rename { .. }
        | AdapterCommand::Remove { .. }
        | AdapterCommand::SetModel { .. }
        | AdapterCommand::Diagnose { .. }
        | AdapterCommand::WatchText { .. }
        | AdapterCommand::GuardTransition { .. }
        | AdapterCommand::Purge { .. } => &[],
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewHeader {
    pub name: String,
    pub value: String,
}

/// One piece of a tunnelled body, base64 in `data`.
///
/// For HTTP bodies `text` is false and `end` closes the body; for WebSocket
/// passthrough each chunk is one message (`text` picks the opcode) and `end`
/// is the close frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewChunk {
    pub stream_id: String,
    #[serde(default)]
    pub data: String,
    #[serde(default)]
    pub text: bool,
    #[serde(default)]
    pub end: bool,
}

/// Largest decoded payload carried by one `PreviewChunk`.
pub const PREVIEW_CHUNK_BYTES: usize = 64 * 1024;

/// User patterns only; compiled defaults live in `cctui-crypto`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecretScrubConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub patterns: Vec<ScrubPattern>,
    /// The daemon also scrubs the harness's local transcript files.
    #[serde(default)]
    pub local_transcripts: bool,
}

/// Validated server-side.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrubPattern {
    pub name: String,
    pub regex: String,
}

// --- Dispatcher ↔ Server ---

/// Dispatch intent sent to an enrolled dispatcher. `payload` is forwarded verbatim.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireDispatchSpec {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<u32>,
    /// Bearer capability; never logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_url: Option<String>,
    /// Derives the worker job name. `None` = `session_id`, i.e. no dedup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    /// Operator-authored profile name. `None` = `payload.profile`, then the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub payload: serde_json::Value,
    /// W3C `traceparent` of the server span that forwarded the dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
}

/// Server → dispatcher frames on `/api/v1/dispatcher/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DispatcherFrameDown {
    Dispatch {
        request_id: uuid::Uuid,
        spec: WireDispatchSpec,
    },
    Status {
        request_id: uuid::Uuid,
        handle: String,
    },
    Cancel {
        request_id: uuid::Uuid,
        handle: String,
    },
    /// Ask whether a dispatch of `spec` would join a live worker; nothing is
    /// created. Sent only to a dispatcher that announced
    /// [`DISPATCHER_FEATURE_DEDUP_CHECK`].
    DedupCheck {
        request_id: uuid::Uuid,
        spec: WireDispatchSpec,
    },
}

/// [`DispatcherFrameUp::Capabilities`] feature: the dispatcher answers
/// [`DispatcherFrameDown::DedupCheck`].
pub const DISPATCHER_FEATURE_DEDUP_CHECK: &str = "dedup_check";

/// Dispatcher → server frames on `/api/v1/dispatcher/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DispatcherFrameUp {
    Hello {
        kind: String,
        version: String,
    },
    Heartbeat {
        sent_at: chrono::DateTime<chrono::Utc>,
    },
    /// `status` is `dispatched` / `deduplicated` / `redispatched`.
    DispatchResult {
        request_id: uuid::Uuid,
        session_id: String,
        handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// 1-based place among the profile's queued workers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queue_position: Option<u32>,
        /// Rule of Two exposure the worker's profile declares.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exposure: Option<crate::api::DispatchExposure>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// `state` is `running` / `queued` / `complete` / `failed` / `gone`.
    StatusResult {
        request_id: uuid::Uuid,
        handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<String>,
        /// Why it `failed`, or what a `queued` worker waits for
        /// ([`crate::api::worker_jobs::RoomWait`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// How the worker container ended, alongside a `failed` state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_exit: Option<crate::api::WorkerExit>,
    },
    CancelResult {
        request_id: uuid::Uuid,
        handle: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Optional protocol features, sent right after `Hello`.
    Capabilities {
        #[serde(default)]
        features: Vec<String>,
    },
    /// Answer to `DedupCheck`.
    ///
    /// `handle` is the live worker a dispatch would be `deduplicated` onto;
    /// `None` means it would not deduplicate (or the check failed: `error`).
    DedupCheckResult {
        request_id: uuid::Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queue_position: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exposure: Option<crate::api::DispatchExposure>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

// --- Agent → Server (stream events) ---

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// `meta` marks text injected into the agent rather than typed by the human.
    /// `seq` is the per-session insert order; use it, not `ts`, for ordering.
    Text {
        content: String,
        #[serde(default)]
        meta: bool,
        /// `thinking` | `redacted_thinking` | `attachment` | `system_marker` |
        /// `turn_annotation` | `queue_op`. `None` is visible prose.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// For `queue_op`: `queued` | `dequeued` | `removed` | `cleared`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation: Option<String>,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<crate::models::TokenUsage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
        /// `None` for assistant text and turns cctui did not originate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<uuid::Uuid>,
        /// Runaway output was elided from this assistant text. A `meta` row
        /// carrying it is the warning that accompanies the elided text.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        degraded: bool,
    },
    ToolCall {
        tool: String,
        input: serde_json::Value,
        /// `server_tool_use` for provider-executed tools.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// The harness's call id; its result carries the same one. Absent from
        /// daemons and rows that predate it, where pairing falls back to order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
    },
    ToolResult {
        /// Absent on the wire: a result's tool name lives on the `tool_call`
        /// that opened it, and the canonical shape `normalize.rs` serves carries
        /// only the summary.
        #[serde(default)]
        tool: String,
        output_summary: String,
        /// `server_tool_result` for provider-executed tools.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// Id of the `tool_call` this result answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        #[serde(default)]
        error: bool,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
    },
    Heartbeat {
        tokens_in: u64,
        tokens_out: u64,
        cost_usd: f64,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
    },
    Reply {
        content: String,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<uuid::Uuid>,
    },
    /// `/clear` boundary; the session id rotates under the same worker.
    ContextReset {
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
    },
    /// `/compact` boundary with its summary text.
    CompactSummary {
        content: String,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
    },
    /// Post-turn summary, rendered as footer text on the last assistant message.
    TurnSummary {
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_category: Option<String>,
        #[serde(default)]
        needs_action: bool,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
    },
    TurnEnd {
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
    },
}

impl AgentEvent {
    /// `None` before persistence.
    #[must_use]
    pub const fn seq(&self) -> Option<i64> {
        match self {
            Self::Text { seq, .. }
            | Self::ToolCall { seq, .. }
            | Self::ToolResult { seq, .. }
            | Self::Heartbeat { seq, .. }
            | Self::Reply { seq, .. }
            | Self::ContextReset { seq, .. }
            | Self::CompactSummary { seq, .. }
            | Self::TurnSummary { seq, .. }
            | Self::TurnEnd { seq, .. } => *seq,
        }
    }

    pub const fn set_seq(&mut self, value: i64) {
        let slot = match self {
            Self::Text { seq, .. }
            | Self::ToolCall { seq, .. }
            | Self::ToolResult { seq, .. }
            | Self::Heartbeat { seq, .. }
            | Self::Reply { seq, .. }
            | Self::ContextReset { seq, .. }
            | Self::CompactSummary { seq, .. }
            | Self::TurnSummary { seq, .. }
            | Self::TurnEnd { seq, .. } => seq,
        };
        *slot = Some(value);
    }

    /// No-op for variants other than `Text` and `Reply`.
    pub const fn set_turn_id(&mut self, value: uuid::Uuid) {
        match self {
            Self::Text { turn_id, .. } | Self::Reply { turn_id, .. } => *turn_id = Some(value),
            _ => {}
        }
    }
}

// --- TUI → Server ---

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TuiCommand {
    Subscribe {
        session_id: String,
    },
    Unsubscribe {
        session_id: String,
    },
    /// The daemon attaches its viewer PTY only while at least one client watches.
    WatchTerminal {
        session_id: String,
        watch: bool,
    },
    /// The daemon forwards assistant text deltas only while at least one
    /// client watches; the voice loop is the intended watcher.
    WatchText {
        session_id: String,
        watch: bool,
    },
    /// Whether somebody is at this client. One that never says counts as attended.
    Present {
        present: bool,
    },
    /// `client_msg_id` requests a [`ServerEvent::MessageAck`].
    Message {
        session_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_msg_id: Option<String>,
        /// 0-based option picks per question; `content` stays the text fallback.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask_picks: Option<Vec<Vec<usize>>>,
        /// The prompt the picks are for, as it was sent with it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
        /// Client-minted `UUIDv7`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<uuid::Uuid>,
        /// The words came, at least partly, from speech-to-text.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dictated: bool,
        /// The person typed or dictated all of it: nothing was pasted or put in.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        typed: bool,
        #[serde(default, skip_serializing_if = "crate::api::auto_followup::SendFollowup::is_auto")]
        followup: crate::api::auto_followup::SendFollowup,
    },
    PermissionResponse {
        session_id: String,
        request_id: String,
        behavior: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option_id: Option<String>,
        // Refuse unless the receiving daemon has advertised bound permission requests.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        require_bound: bool,
    },
}

/// A [`TuiCommand`] frame with the W3C `traceparent` of the client span that
/// sent it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TracedTuiCommand {
    #[serde(flatten)]
    pub command: TuiCommand,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
}

// --- Server → TUI ---

/// Transition a scheduled draft launch just made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ScheduledLaunchState {
    Scheduled,
    Cancelled,
    Launched,
    /// Failed with a retry still to come.
    Failed,
    /// Failed for good; the draft keeps its row.
    Dead,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Stream {
        session_id: String,
        data: AgentEvent,
    },
    Status {
        session_id: String,
        status: crate::models::SessionStatus,
    },
    SessionRegistered {
        session: crate::models::Session,
    },
    SessionDeregistered {
        session_id: String,
    },
    PermissionRequest {
        session_id: String,
        request_id: String,
        tool_name: String,
        description: String,
        input_preview: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<crate::adapter::PermissionChoice>,
    },
    PermissionResolved {
        session_id: String,
        request_id: String,
    },
    AskQuestion {
        session_id: String,
        question: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        questions: Option<serde_json::Value>,
        /// Assistant text preceding the question in the same turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preamble: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    AskResolved {
        session_id: String,
    },
    PlanRequest {
        session_id: String,
        plan: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preamble: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    PlanResolved {
        session_id: String,
    },
    /// Ends a subscribe's replay of the session's pending prompts: what was
    /// replayed is everything still pending. Sent once the session's live
    /// stream is attached, so history fetched after it misses nothing.
    PromptsReplayed {
        session_id: String,
    },
    /// Ends the replay, on connect, of every pending prompt this socket may
    /// see: what was replayed is everything still pending. Never broadcast.
    PromptsSynced {},
    /// Outcome of a client-initiated command.
    CommandResult {
        command_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// Scopes delivery to the session owner.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    SessionEnded {
        session_id: String,
        reason: crate::models::SessionEndReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// Sent only to the originating socket. `ok` means queued to a daemon, not delivered.
    MessageAck {
        session_id: String,
        client_msg_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// Delivery is confirmed by [`ServerEvent::CommandResult`] under this id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<uuid::Uuid>,
    },
    ArchiveManifest {
        machine_id: uuid::Uuid,
        count: i64,
    },
    /// Sent on tier transitions.
    MachineLiveness {
        machine_id: uuid::Uuid,
        liveness: crate::models::MachineLiveness,
    },
    MachineResources {
        machine_id: uuid::Uuid,
        resources: crate::resources::MachineResources,
    },
    /// `usage` is the row the accounts usage routes return.
    AccountUsage {
        account_id: uuid::Uuid,
        usage: serde_json::Value,
    },
    DispatcherLiveness {
        dispatcher_id: uuid::Uuid,
        liveness: crate::models::MachineLiveness,
    },
    ArchiveUploaded {
        machine_id: uuid::Uuid,
        project_dir: String,
        session_id: String,
        size_bytes: i64,
        sha256: String,
    },
    /// Synced GitHub state changed; clients refetch the located rows over HTTP.
    GithubEvent {
        kind: crate::github::GithubEventKind,
        payload: crate::github::GithubEventPayload,
    },
    /// The per-account soft limit refused this session's request (429).
    SoftLimitReached {
        session_id: String,
        account_id: uuid::Uuid,
        account_name: String,
        reason: String,
        retry_after_secs: i64,
        /// The session's own budget is spent, not the account's: it goes with
        /// the session to every account.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        own_budget: bool,
    },
    SoftLimitCleared {
        session_id: String,
    },
    /// The server spent a usage-limit reset on an account under its auto-redeem
    /// policy. `outcome` is the upstream result (`reset`, `already_redeemed`, …).
    LimitResetRedeemed {
        account_id: uuid::Uuid,
        account_name: String,
        provider: String,
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credit_id: Option<String>,
    },
    /// The account's tool-call policy blocked a tool call. `rule` holds the rule
    /// name and a masked match; raw input is never carried.
    ToolCallBlocked {
        session_id: String,
        tool_name: String,
        rule: String,
    },
    /// Base64 PTY bytes. Not persisted.
    PtyChunk {
        session_id: String,
        data: String,
    },
    /// A sign-in URL the session's terminal printed. Not persisted.
    SignInLink {
        session_id: String,
        url: String,
    },
    /// The session's workflow-guard step changed (or was first reported).
    GuardStepState {
        session_id: String,
        state: crate::guard_step::GuardStepState,
    },
    /// A slice of streamed assistant text, relayed only to sockets watching
    /// the session's text. Not persisted; the final `Stream` block wins.
    TextDelta {
        session_id: String,
        item_id: String,
        delta: String,
    },
    /// A scheduled draft launch changed state. `launch_at` is the schedule the
    /// draft now carries, absent once it is gone.
    ScheduledLaunch {
        draft_id: String,
        /// Whose drafts list this belongs to; the draft row may already be gone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_id: Option<uuid::Uuid>,
        state: ScheduledLaunchState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch_at: Option<chrono::DateTime<chrono::Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
    },
    /// A session moved in or out of a room, so the list regroups and the card
    /// badges reload rather than guess.
    RoomMembers {
        room_id: uuid::Uuid,
        /// Whose rooms these are; scopes delivery to the owner.
        user_id: uuid::Uuid,
    },
    /// A cctuiverse link of this session or room changed state, or its held or
    /// review queue changed.
    CctuiverseChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room_id: Option<uuid::Uuid>,
        /// The link's owner; scopes delivery.
        user_id: uuid::Uuid,
    },
    /// This user's hidden users/machines list changed; refetch the session list.
    HiddenOwnersChanged {
        user_id: uuid::Uuid,
    },
    /// An app that can be lent runs on this machine, and this session has it, or none.
    LendingChanged {
        user_id: uuid::Uuid,
        /// The id of its plugin.
        app: String,
        machine_id: uuid::Uuid,
        session_id: Option<String>,
    },
    /// The session's "needs you" list changed. Carries the whole list: a tab
    /// that missed an earlier frame must not have to reconstruct it.
    UserActions {
        session_id: String,
        actions: Vec<crate::api::UserAction>,
    },
    /// The session stored an outcome; the newest one is what the list shows.
    SessionOutcome {
        session_id: String,
        outcome: crate::api::outcome::SessionOutcome,
    },
    /// The whole record on every change; a terminal `state` drops the card.
    Notification {
        notification: Box<crate::api::notifications::Notification>,
    },
    NotificationsUnread {
        user_id: uuid::Uuid,
        count: i64,
    },
    /// A lifecycle event was recorded; scoped like the `/events` list.
    Event {
        event: crate::api::events::EventRecord,
    },
    /// `to` registered and continues `from`; `from` is archived when `archived`.
    SessionSuperseded {
        followup_id: uuid::Uuid,
        from: String,
        to: String,
        reason: crate::thread::FollowupReason,
        instruction: String,
        archived: bool,
        archive_error: Option<String>,
        /// What became of the children of `from`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        children: Option<crate::thread::ChildrenHandedOver>,
        at: chrono::DateTime<chrono::Utc>,
    },
    /// The follow-up of `from` never started; `from` is untouched.
    FollowupFailed {
        followup_id: uuid::Uuid,
        from: String,
        reason: crate::thread::FollowupReason,
        instruction: String,
        error: String,
    },
    /// A call with this session began, ended or changed its device. Who may know
    /// what asks for it.
    VoiceCallsChanged {
        session_id: String,
    },
    /// Application-level liveness tick; browsers cannot observe WS pings.
    Heartbeat {},
    /// This socket lagged. Refetch the session, or everything when `None`.
    /// Never broadcast.
    Resync {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_event_tagged_serialization() {
        let event = AgentEvent::Text {
            content: "hello".into(),
            meta: false,
            kind: None,
            operation: None,
            ts: 1_234_567_890,
            message_id: None,
            usage: None,
            seq: None,
            turn_id: None,
            degraded: false,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"text""#));
        assert!(json.contains(r#""content":"hello""#));
    }

    #[test]
    fn agent_event_seq_roundtrips_and_defaults_to_none() {
        // Legacy payload (no seq field) decodes as None.
        let legacy = r#"{"type":"turn_end","ts":5}"#;
        let ev: AgentEvent = serde_json::from_str(legacy).unwrap();
        assert_eq!(ev.seq(), None);

        // A stamped seq survives a wire roundtrip and is readable via `seq()`.
        let mut ev = AgentEvent::Text {
            content: "hi".into(),
            meta: false,
            kind: None,
            operation: None,
            ts: 10,
            message_id: None,
            usage: None,
            seq: None,
            turn_id: None,
            degraded: false,
        };
        ev.set_seq(42);
        assert_eq!(ev.seq(), Some(42));
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains(r#""seq":42"#));
        let back: AgentEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back.seq(), Some(42));
    }

    #[test]
    fn agent_event_seq_orders_ask_turn_when_ts_ties_or_inverts() {
        // Reload scenario: a late-flushed AskUserQuestion card+preamble
        // carry a `ts` at/after the user's answer, but their insert `seq` is
        // lower. Ordering by `seq` restores causal order; ordering by `ts` does
        // not. `seq` is the DB insert sequence, always a strict total order.
        let preamble = AgentEvent::Text {
            content: "Here is my analysis.".into(),
            meta: false,
            kind: None,
            operation: None,
            ts: 100, // ties the answer's ts
            message_id: None,
            usage: None,
            seq: Some(1),
            turn_id: None,
            degraded: false,
        };
        let card = AgentEvent::ToolCall {
            tool: "AskUserQuestion".into(),
            input: serde_json::json!({}),
            kind: None,
            tool_use_id: None,
            ts: 100, // ties, and flushed late
            seq: Some(2),
        };
        let answer = AgentEvent::Text {
            content: "▷ User: option A".into(),
            meta: false,
            kind: None,
            operation: None,
            ts: 100,
            message_id: None,
            usage: None,
            seq: Some(3),
            turn_id: None,
            degraded: false,
        };
        // Deliberately shuffled so a stable ts-only sort would leave the answer
        // ahead of its own question.
        let mut events = [answer, preamble, card];
        events.sort_by_key(super::AgentEvent::seq);
        let seqs: Vec<Option<i64>> = events.iter().map(AgentEvent::seq).collect();
        assert_eq!(seqs, vec![Some(1), Some(2), Some(3)]);
        assert!(matches!(&events[2], AgentEvent::Text { content, .. } if content.contains("User")));
    }

    #[test]
    fn followup_events_round_trip_under_their_wire_names() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-21T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let superseded = ServerEvent::SessionSuperseded {
            followup_id: uuid::Uuid::nil(),
            from: "a".into(),
            to: "b".into(),
            reason: crate::thread::FollowupReason::Cold,
            instruction: "go on".into(),
            archived: false,
            archive_error: Some("pinned".into()),
            children: None,
            at,
        };
        let json = serde_json::to_value(&superseded).unwrap();
        assert_eq!(json["type"], "session_superseded");
        assert_eq!((json["from"].as_str(), json["to"].as_str()), (Some("a"), Some("b")));
        assert_eq!(json["reason"], "cold");
        assert_eq!(json["archive_error"], "pinned");
        let back: ServerEvent = serde_json::from_value(json).unwrap();
        assert!(matches!(
            back,
            ServerEvent::SessionSuperseded { archived: false, at: t, .. } if t == at
        ));

        let failed = ServerEvent::FollowupFailed {
            followup_id: uuid::Uuid::nil(),
            from: "a".into(),
            reason: crate::thread::FollowupReason::Inbox,
            instruction: "go on".into(),
            error: "no daemon".into(),
        };
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["type"], "followup_failed");
        assert_eq!(
            (json["reason"].as_str(), json["error"].as_str()),
            (Some("inbox"), Some("no daemon"))
        );
        let back: ServerEvent = serde_json::from_value(json).unwrap();
        assert!(matches!(
            back,
            ServerEvent::FollowupFailed { instruction, .. } if instruction == "go on"
        ));
    }

    #[test]
    fn tui_command_tagged_serialization() {
        let cmd = TuiCommand::Subscribe { session_id: "test-session".into() };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""type":"subscribe""#));
    }

    #[test]
    fn agent_event_reply_serialization() {
        let event =
            AgentEvent::Reply { content: "acknowledged".into(), ts: 100, seq: None, turn_id: None };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"reply""#));
        assert!(json.contains(r#""content":"acknowledged""#));
    }

    #[test]
    fn agent_event_tool_call_serialization() {
        let event = AgentEvent::ToolCall {
            tool: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
            kind: None,
            tool_use_id: Some("toolu_1".into()),
            ts: 42,
            seq: None,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"tool_call""#));
        assert!(json.contains(r#""tool":"Bash""#));
        assert!(json.contains(r#""tool_use_id":"toolu_1""#));
    }

    #[test]
    fn a_tool_event_without_an_id_decodes_and_reencodes_without_one() {
        let wire = r#"{"type":"tool_call","tool":"Bash","input":{},"ts":1}"#;
        let event: AgentEvent = serde_json::from_str(wire).expect("an old daemon's call decodes");
        assert!(matches!(&event, AgentEvent::ToolCall { tool_use_id: None, .. }));
        assert!(!serde_json::to_string(&event).unwrap().contains("tool_use_id"));
    }

    /// The shape the server actually serves for a persisted result, verbatim
    /// from `GET /sessions/{id}/conversation` in production: no `tool` key.
    #[test]
    fn a_served_tool_result_decodes_without_a_tool_name() {
        let wire = r#"{"error":false,"output_summary":"done\n\n/tmp/cctui-result.json","seq":198220567,"ts":1790839055775,"type":"tool_result"}"#;
        let event: AgentEvent =
            serde_json::from_str(wire).expect("a served tool_result must decode");
        match event {
            AgentEvent::ToolResult { tool, output_summary, error, ts, seq, .. } => {
                assert!(tool.is_empty(), "no tool name on the wire");
                assert!(output_summary.starts_with("done"));
                assert!(!error);
                assert_eq!(ts, 1_790_839_055_775);
                assert_eq!(seq, Some(198_220_567));
            }
            other => panic!("decoded as {other:?}"),
        }
    }

    #[test]
    fn agent_event_tool_result_serialization() {
        let event = AgentEvent::ToolResult {
            tool: "Bash".into(),
            output_summary: "file.txt".into(),
            kind: None,
            tool_use_id: Some("toolu_1".into()),
            error: false,
            ts: 42,
            seq: None,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"tool_result""#));
        assert!(json.contains(r#""output_summary":"file.txt""#));
        assert!(json.contains(r#""tool_use_id":"toolu_1""#));
    }

    #[test]
    fn agent_event_heartbeat_serialization() {
        let event = AgentEvent::Heartbeat {
            tokens_in: 100,
            tokens_out: 50,
            cost_usd: 0.01,
            ts: 42,
            seq: None,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"heartbeat""#));
        assert!(json.contains(r#""tokens_in":100"#));
    }

    #[test]
    fn agent_event_roundtrip_all_variants() {
        let variants = vec![
            AgentEvent::Text {
                content: "hello".into(),
                meta: false,
                kind: None,
                operation: None,
                ts: 1,
                message_id: None,
                usage: None,
                seq: None,
                turn_id: None,
                degraded: false,
            },
            AgentEvent::ToolCall {
                tool: "Read".into(),
                input: serde_json::json!({}),
                kind: None,
                tool_use_id: Some("toolu_2".into()),
                ts: 2,
                seq: None,
            },
            AgentEvent::ToolResult {
                tool: "Read".into(),
                output_summary: "ok".into(),
                kind: Some("server_tool_result".into()),
                tool_use_id: Some("toolu_2".into()),
                error: true,
                ts: 3,
                seq: None,
            },
            AgentEvent::Heartbeat {
                tokens_in: 10,
                tokens_out: 5,
                cost_usd: 0.001,
                ts: 4,
                seq: None,
            },
            AgentEvent::Reply { content: "done".into(), ts: 5, seq: None, turn_id: None },
            AgentEvent::TurnEnd { ts: 6, seq: None },
        ];
        for event in variants {
            let json = serde_json::to_string(&event).unwrap();
            let deserialized: AgentEvent = serde_json::from_str(&json).unwrap();
            let re_json = serde_json::to_string(&deserialized).unwrap();
            assert_eq!(json, re_json, "roundtrip failed for {json}");
        }
    }

    #[test]
    fn server_event_serialization() {
        let event = ServerEvent::Stream {
            session_id: "test-session".into(),
            data: AgentEvent::Text {
                content: "hi".into(),
                meta: false,
                kind: None,
                operation: None,
                ts: 1,
                message_id: None,
                usage: None,
                seq: None,
                turn_id: None,
                degraded: false,
            },
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"stream""#));
    }

    #[test]
    fn daemon_frame_up_event_serializes_tagged() {
        let f = DaemonFrameUp::Event {
            adapter_id: "claude-code".into(),
            event: AdapterEvent::SessionStarted {
                local_id: "abc".into(),
                meta: crate::adapter::SessionMeta::default(),
            },
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"event""#));
        assert!(json.contains(r#""adapter_id":"claude-code""#));
        let _back: DaemonFrameUp = serde_json::from_str(&json).unwrap();
    }

    /// Why `AdapterEvent::TurnEnd` is gated on
    /// [`crate::capability::TURN_END`]: an older server cannot skip a kind it
    /// does not know — the tag failure rejects the whole frame, and inside a
    /// batch it would take the real events beside it down too.
    #[test]
    fn an_unknown_event_kind_rejects_the_whole_frame() {
        let turn_end = r#"{"type":"event","adapter_id":"claude-code",
            "event":{"kind":"turn_end","local_id":"abc","ts":7}}"#;
        match serde_json::from_str::<DaemonFrameUp>(turn_end).expect("this build knows turn_end") {
            DaemonFrameUp::Event { event: AdapterEvent::TurnEnd { local_id, ts }, .. } => {
                assert_eq!(local_id, "abc");
                assert_eq!(ts, Some(7));
            }
            other => panic!("expected a turn_end event, got {other:?}"),
        }

        let from_the_future = r#"{"type":"event","adapter_id":"claude-code",
            "event":{"kind":"not_invented_yet","local_id":"abc"}}"#;
        assert!(
            serde_json::from_str::<DaemonFrameUp>(from_the_future).is_err(),
            "an unknown kind must be assumed lost, not tolerated"
        );

        let batch = r#"{"type":"batch","frames":[
            {"type":"session_registered","adapter_id":"claude-code","local_id":"abc"},
            {"type":"event","adapter_id":"claude-code",
             "event":{"kind":"not_invented_yet","local_id":"abc"}}]}"#;
        assert!(
            serde_json::from_str::<DaemonFrameUp>(batch).is_err(),
            "one unknown kind costs the whole batch"
        );
    }

    #[test]
    fn transcript_audit_round_trips_and_an_error_reply_omits_the_report() {
        let down =
            DaemonFrameDown::TranscriptAudit { request_id: uuid::Uuid::nil(), dry_run: true };
        let json = serde_json::to_string(&down).unwrap();
        assert!(json.contains(r#""type":"transcript_audit""#), "{json}");
        let back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, DaemonFrameDown::TranscriptAudit { dry_run: true, .. }));

        let mut report = crate::api::privacy_scan::TranscriptAuditReport {
            files_scanned: 3,
            ..Default::default()
        };
        report.by_category.insert("github_token".into(), 2);
        let up = DaemonFrameUp::TranscriptAuditResult {
            request_id: uuid::Uuid::nil(),
            report: Some(report.clone()),
            error: None,
        };
        let back: DaemonFrameUp =
            serde_json::from_str(&serde_json::to_string(&up).unwrap()).unwrap();
        assert!(
            matches!(back, DaemonFrameUp::TranscriptAuditResult { report: Some(r), .. } if r == report)
        );

        let failed = DaemonFrameUp::TranscriptAuditResult {
            request_id: uuid::Uuid::nil(),
            report: None,
            error: Some("busy".into()),
        };
        let json = serde_json::to_string(&failed).unwrap();
        assert!(!json.contains("report"), "{json}");
    }

    #[test]
    fn heartbeat_carries_bandwidth_and_accepts_legacy_payload() {
        let hb = DaemonFrameUp::Heartbeat {
            sent_at: chrono::Utc::now(),
            bandwidth: Some(crate::bandwidth::BandwidthSummary {
                forward: 900,
                blob_put: 42,
                ..Default::default()
            }),
            update_hook: Some(true),
            resources: Some(crate::resources::MachineResources {
                cpu_pct: 12.5,
                ..Default::default()
            }),
            claude_jobs: Some(vec!["deadbeef".into()]),
            harness: Some(crate::harness::HarnessReport::default()),
            mark_acks: Some(true),
            auth_recovery: Some(true),
            transcript_audit: Some(true),
            session_purge: Some(true),
            blob_fetch: Some(true),
            start_repeats: Some(true),
            bound_permission_requests: Some(true),
        };
        let json = serde_json::to_string(&hb).unwrap();
        assert!(json.contains(r#""forward":900"#), "{json}");
        assert!(json.contains(r#""claude_jobs":["deadbeef"]"#), "{json}");
        assert!(json.contains(r#""cpu_pct":12.5"#), "{json}");
        assert!(json.contains(r#""blob_put":42"#), "{json}");
        assert!(json.contains(r#""update_hook":true"#), "{json}");
        assert!(json.contains(r#""auth_recovery":true"#), "{json}");
        assert!(json.contains(r#""transcript_audit":true"#), "{json}");

        let legacy = r#"{"type":"heartbeat","sent_at":"2026-07-21T00:00:00Z"}"#;
        let back: DaemonFrameUp = serde_json::from_str(legacy).unwrap();
        match back {
            // A daemon that predates either field says nothing about both; the
            // server must not read that silence as "no hook".
            DaemonFrameUp::Heartbeat {
                bandwidth,
                update_hook,
                resources,
                claude_jobs,
                harness,
                mark_acks,
                auth_recovery,
                transcript_audit,
                session_purge,
                blob_fetch,
                start_repeats,
                ..
            } => {
                assert!(transcript_audit.is_none(), "a legacy daemon cannot audit transcripts");
                assert!(session_purge.is_none(), "nor delete a session");
                assert!(blob_fetch.is_none(), "nor fetch a file");
                assert!(start_repeats.is_none(), "nor know a start it had");
                assert!(harness.is_none());
                assert!(mark_acks.is_none(), "silence is not support");
                assert!(auth_recovery.is_none(), "legacy daemons cannot recover authentication");
                assert!(bandwidth.is_none());
                assert!(update_hook.is_none());
                assert!(resources.is_none());
                assert!(claude_jobs.is_none());
            }
            _ => panic!("expected Heartbeat"),
        }
    }

    #[test]
    fn transcript_ack_roundtrips_and_an_old_daemon_reads_it_as_unknown() {
        /// A daemon that predates the variant decodes the frames it knew and
        /// nothing else, which is why the server gates the ack on `mark_acks`.
        #[derive(serde::Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum OldFrameDown {
            Ack { seq: u64 },
        }

        let f = DaemonFrameDown::TranscriptAck {
            adapter_id: "claude-code".into(),
            session_marks: vec![("sess-1".into(), 4096)],
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"transcript_ack""#), "{json}");
        let back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
        match back {
            DaemonFrameDown::TranscriptAck { adapter_id, session_marks } => {
                assert_eq!(adapter_id, "claude-code");
                assert_eq!(session_marks, vec![("sess-1".to_owned(), 4096)]);
            }
            _ => panic!("expected TranscriptAck"),
        }
        let OldFrameDown::Ack { seq } =
            serde_json::from_str::<OldFrameDown>(r#"{"type":"ack","seq":7}"#).unwrap();
        assert_eq!(seq, 7, "the stub must decode what an old daemon really knew");
        assert!(serde_json::from_str::<OldFrameDown>(&json).is_err());
    }

    #[test]
    fn run_update_hook_roundtrips() {
        let f = DaemonFrameDown::RunUpdateHook {
            run_id: uuid::Uuid::nil(),
            version: "0.7.319".into(),
            release_url: "https://github.com/DorskFR/cctui/releases/tag/v0.7.319".into(),
            serves: None,
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"run_update_hook""#), "{json}");
        assert!(!json.contains("serves"), "{json}");
        let back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
        match back {
            DaemonFrameDown::RunUpdateHook { version, .. } => assert_eq!(version, "0.7.319"),
            _ => panic!("expected RunUpdateHook"),
        }
    }

    #[test]
    fn harness_update_policy_roundtrips() {
        let f = DaemonFrameDown::HarnessUpdatePolicy {
            policy: crate::harness::HarnessUpdatePolicy { enabled: true, ..Default::default() },
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"harness_update_policy""#), "{json}");
        match serde_json::from_str::<DaemonFrameDown>(&json).unwrap() {
            DaemonFrameDown::HarnessUpdatePolicy { policy } => assert!(policy.enabled),
            _ => panic!("expected HarnessUpdatePolicy"),
        }
    }

    #[test]
    fn drain_restart_roundtrips() {
        let f = DaemonFrameDown::DrainRestart { harness: "claude-code".to_owned() };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"drain_restart""#), "{json}");
        match serde_json::from_str::<DaemonFrameDown>(&json).unwrap() {
            DaemonFrameDown::DrainRestart { harness } => assert_eq!(harness, "claude-code"),
            _ => panic!("expected DrainRestart"),
        }
    }

    #[test]
    fn features_frame_roundtrips_and_tolerates_unknown_names_and_fields() {
        let f = DaemonFrameDown::Features { off: vec!["rooms".to_owned()] };
        let json = serde_json::to_string(&f).unwrap();
        assert_eq!(json, r#"{"type":"features","off":["rooms"]}"#);
        let newer = r#"{"type":"features","off":["rooms","from_the_future"],"extra":1}"#;
        match serde_json::from_str::<DaemonFrameDown>(newer).unwrap() {
            DaemonFrameDown::Features { off } => assert_eq!(off, ["rooms", "from_the_future"]),
            other => panic!("expected Features, got {other:?}"),
        }
        match serde_json::from_str::<DaemonFrameDown>(r#"{"type":"features"}"#).unwrap() {
            DaemonFrameDown::Features { off } => assert!(off.is_empty()),
            other => panic!("expected Features, got {other:?}"),
        }
    }

    #[test]
    fn daemon_frame_down_reconcile_roundtrips() {
        let f = DaemonFrameDown::Reconcile {
            adapters: vec![],
            secret_scrub: SecretScrubConfig::default(),
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"reconcile""#));
        let _back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn secret_scrub_config_local_transcripts_defaults_off() {
        let old: SecretScrubConfig =
            serde_json::from_str(r#"{"enabled":true,"patterns":[]}"#).unwrap();
        assert!(old.enabled);
        assert!(!old.local_transcripts);
        let on: SecretScrubConfig = serde_json::from_str(r#"{"local_transcripts":true}"#).unwrap();
        assert!(on.local_transcripts);
        let json = serde_json::to_string(&on).unwrap();
        assert!(json.contains(r#""local_transcripts":true"#), "{json}");
    }

    #[test]
    fn daemon_frame_down_command_roundtrips() {
        let f = DaemonFrameDown::Command {
            adapter_id: "claude-code".into(),
            command: Box::new(AdapterCommand::Kill { local_id: "abc".into(), signal: None }),
            trace: None,
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"command""#));
        assert!(!json.contains("trace"), "{json}");
        let _back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
    }

    /// The `Command` shape of a daemon built before the trace carrier.
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum LegacyFrameDown {
        Command { adapter_id: String, command: Box<AdapterCommand> },
    }

    const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    #[test]
    fn a_traced_command_parses_on_a_daemon_without_the_carrier() {
        let f = DaemonFrameDown::Command {
            adapter_id: "claude-code".into(),
            command: Box::new(AdapterCommand::Kill { local_id: "abc".into(), signal: None }),
            trace: Some(TraceCarrier {
                traceparent: TRACEPARENT.into(),
                tracestate: Some("vendor=1".into()),
            }),
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(TRACEPARENT), "{json}");
        let LegacyFrameDown::Command { adapter_id, command } = serde_json::from_str(&json).unwrap();
        assert_eq!(adapter_id, "claude-code");
        assert!(matches!(*command, AdapterCommand::Kill { ref local_id, .. } if local_id == "abc"));
    }

    #[test]
    fn a_command_without_the_carrier_parses_with_no_trace() {
        let json =
            r#"{"type":"command","adapter_id":"codex","command":{"kind":"kill","local_id":"abc"}}"#;
        let back: DaemonFrameDown = serde_json::from_str(json).unwrap();
        let DaemonFrameDown::Command { adapter_id, trace, .. } = back else {
            panic!("expected Command")
        };
        assert_eq!(adapter_id, "codex");
        assert_eq!(trace, None);
    }

    #[test]
    fn the_carrier_roundtrips_with_and_without_tracestate() {
        for tracestate in [None, Some("vendor=1".to_owned())] {
            let carrier = TraceCarrier { traceparent: TRACEPARENT.into(), tracestate };
            let f = DaemonFrameDown::Command {
                adapter_id: "codex".into(),
                command: Box::new(AdapterCommand::Kill { local_id: "abc".into(), signal: None }),
                trace: Some(carrier.clone()),
            };
            let back: DaemonFrameDown =
                serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
            let DaemonFrameDown::Command { trace, .. } = back else { panic!("expected Command") };
            assert_eq!(trace, Some(carrier));
        }
    }

    #[test]
    fn daemon_frame_down_resume_marks_roundtrips() {
        let f = DaemonFrameDown::ResumeMarks {
            session_marks: vec![("sess-1".into(), 4096), ("sess-2".into(), 0)],
            archived: vec!["sess-3".into()],
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"resume_marks""#));
        let back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
        match back {
            DaemonFrameDown::ResumeMarks { session_marks, archived } => {
                assert_eq!(session_marks, vec![("sess-1".into(), 4096), ("sess-2".into(), 0)]);
                assert_eq!(archived, vec!["sess-3".to_string()]);
            }
            _ => panic!("expected ResumeMarks"),
        }
    }

    #[test]
    fn traced_tui_command_carries_an_optional_traceparent() {
        const TP: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let traced: TracedTuiCommand = serde_json::from_str(&format!(
            r#"{{"type":"message","session_id":"s1","content":"hi","ask_picks":[[1]],"dictated":true,"traceparent":"{TP}"}}"#
        ))
        .unwrap();
        assert_eq!(traced.traceparent.as_deref(), Some(TP));
        assert!(matches!(
            traced.command,
            TuiCommand::Message { ref ask_picks, dictated: true, .. } if ask_picks == &Some(vec![vec![1]])
        ));
        let plain: TracedTuiCommand = serde_json::from_str(
            r#"{"type":"permission_response","session_id":"s1","request_id":"r1","behavior":"allow"}"#,
        )
        .unwrap();
        assert_eq!(plain.traceparent, None);
        assert!(matches!(plain.command, TuiCommand::PermissionResponse { .. }));
        let json = serde_json::to_value(&plain).unwrap();
        assert_eq!(json["type"], "permission_response");
        assert!(json.get("traceparent").is_none());
        let bare: TuiCommand = serde_json::from_str(&format!(
            r#"{{"type":"subscribe","session_id":"s1","traceparent":"{TP}"}}"#
        ))
        .unwrap();
        assert!(matches!(bare, TuiCommand::Subscribe { .. }));
    }

    #[test]
    fn daemon_frame_down_archived_jobs_roundtrips() {
        let f = DaemonFrameDown::ArchivedJobs { session_ids: vec!["sess-3".into()] };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"archived_jobs""#));
        match serde_json::from_str::<DaemonFrameDown>(&json).unwrap() {
            DaemonFrameDown::ArchivedJobs { session_ids } => {
                assert_eq!(session_ids, vec!["sess-3".to_string()]);
            }
            _ => panic!("expected ArchivedJobs"),
        }
    }

    #[test]
    fn tui_command_message_serialization() {
        let cmd = TuiCommand::Message {
            session_id: "test-session".into(),
            content: "hello".into(),
            client_msg_id: None,
            ask_picks: None,
            turn_id: None,
            dictated: false,
            typed: false,
            followup: crate::api::auto_followup::SendFollowup::Auto,
            prompt_id: None,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""type":"message""#));
        assert!(json.contains(r#""content":"hello""#));
        let deserialized: TuiCommand = serde_json::from_str(&json).unwrap();
        match deserialized {
            TuiCommand::Message { content, .. } => assert_eq!(content, "hello"),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn tui_command_message_omits_client_msg_id_when_none() {
        // Old clients send no `client_msg_id`; the field is skipped on the wire
        // so the payload stays byte-compatible with readers.
        let cmd = TuiCommand::Message {
            session_id: "s".into(),
            content: "hi".into(),
            client_msg_id: None,
            ask_picks: None,
            turn_id: None,
            dictated: false,
            typed: false,
            followup: crate::api::auto_followup::SendFollowup::Auto,
            prompt_id: None,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(!json.contains("client_msg_id"), "None must be skipped: {json}");
    }

    #[test]
    fn tui_command_message_accepts_legacy_payload_without_client_msg_id() {
        // A frame from an older client (no field) must still decode (serde default).
        let legacy = r#"{"type":"message","session_id":"s","content":"hi"}"#;
        let cmd: TuiCommand = serde_json::from_str(legacy).unwrap();
        match cmd {
            TuiCommand::Message { client_msg_id, .. } => assert_eq!(client_msg_id, None),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn tui_command_message_carries_client_msg_id_when_set() {
        let cmd = TuiCommand::Message {
            session_id: "s".into(),
            content: "hi".into(),
            client_msg_id: Some("abc-123".into()),
            ask_picks: None,
            turn_id: None,
            dictated: false,
            typed: false,
            followup: crate::api::auto_followup::SendFollowup::Auto,
            prompt_id: None,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""client_msg_id":"abc-123""#));
        let back: TuiCommand = serde_json::from_str(&json).unwrap();
        match back {
            TuiCommand::Message { client_msg_id, .. } => {
                assert_eq!(client_msg_id.as_deref(), Some("abc-123"));
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn tui_command_message_carries_dictated_only_when_set() {
        let typed: TuiCommand =
            serde_json::from_str(r#"{"type":"message","session_id":"s","content":"hi"}"#).unwrap();
        assert!(matches!(typed, TuiCommand::Message { dictated: false, .. }));
        assert!(!serde_json::to_string(&typed).unwrap().contains("dictated"));
        let voiced: TuiCommand = serde_json::from_str(
            r#"{"type":"message","session_id":"s","content":"hi","dictated":true}"#,
        )
        .unwrap();
        assert!(matches!(voiced, TuiCommand::Message { dictated: true, .. }));
    }

    #[test]
    fn tui_command_message_carries_the_followup_opt_out_only_when_set() {
        use crate::api::auto_followup::SendFollowup;
        let typed: TuiCommand =
            serde_json::from_str(r#"{"type":"message","session_id":"s","content":"hi"}"#).unwrap();
        assert!(matches!(typed, TuiCommand::Message { followup: SendFollowup::Auto, .. }));
        assert!(!serde_json::to_string(&typed).unwrap().contains("followup"));
        let here: TuiCommand = serde_json::from_str(
            r#"{"type":"message","session_id":"s","content":"hi","followup":"never"}"#,
        )
        .unwrap();
        assert!(matches!(here, TuiCommand::Message { followup: SendFollowup::Never, .. }));
    }

    #[test]
    fn server_event_message_ack_roundtrips() {
        let ev = ServerEvent::MessageAck {
            session_id: "s".into(),
            client_msg_id: "abc-123".into(),
            ok: false,
            error: Some("no daemon connected for machine …".into()),
            command_id: None,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains(r#""type":"message_ack""#));
        assert!(json.contains(r#""ok":false"#));
        assert!(json.contains(r#""client_msg_id":"abc-123""#));
        let _back: ServerEvent = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn dispatcher_frame_down_dispatch_roundtrips() {
        let f = DispatcherFrameDown::Dispatch {
            request_id: uuid::Uuid::nil(),
            spec: WireDispatchSpec {
                session_id: "sess-1".into(),
                timeout_minutes: Some(30),
                reply_url: None,
                dedup_key: None,
                profile: None,
                payload: serde_json::json!({"name": "demo"}),
                traceparent: None,
            },
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"dispatch""#));
        assert!(!json.contains("reply_url"), "None reply_url must be skipped: {json}");
        let _back: DispatcherFrameDown = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn dispatcher_frame_up_roundtrips() {
        let frames = vec![
            DispatcherFrameUp::Hello { kind: "docker".into(), version: "0.0.0".into() },
            DispatcherFrameUp::Heartbeat { sent_at: chrono::Utc::now() },
            DispatcherFrameUp::DispatchResult {
                request_id: uuid::Uuid::nil(),
                session_id: "sess-1".into(),
                handle: "container/cctui-worker-abc".into(),
                namespace: None,
                status: Some("dispatched".into()),
                queue_position: None,
                exposure: None,
                error: None,
            },
            DispatcherFrameUp::StatusResult {
                request_id: uuid::Uuid::nil(),
                handle: "container/cctui-worker-abc".into(),
                state: Some("running".into()),
                error: None,
                worker_exit: None,
            },
            DispatcherFrameUp::CancelResult {
                request_id: uuid::Uuid::nil(),
                handle: "container/cctui-worker-abc".into(),
                ok: true,
                error: None,
            },
        ];
        for f in frames {
            let json = serde_json::to_string(&f).unwrap();
            let _back: DispatcherFrameUp = serde_json::from_str(&json).unwrap();
        }
    }

    #[test]
    fn dedup_check_frames_roundtrip() {
        let down = DispatcherFrameDown::DedupCheck {
            request_id: uuid::Uuid::nil(),
            spec: WireDispatchSpec {
                session_id: "sess-1".into(),
                timeout_minutes: None,
                reply_url: None,
                dedup_key: Some("triage-PROJ-1".into()),
                profile: None,
                payload: serde_json::json!({}),
                traceparent: None,
            },
        };
        let json = serde_json::to_string(&down).unwrap();
        assert!(json.contains(r#""type":"dedup_check""#), "{json}");
        assert!(matches!(
            serde_json::from_str::<DispatcherFrameDown>(&json).unwrap(),
            DispatcherFrameDown::DedupCheck { .. }
        ));

        let caps = serde_json::to_string(&DispatcherFrameUp::Capabilities {
            features: vec![DISPATCHER_FEATURE_DEDUP_CHECK.into()],
        })
        .unwrap();
        assert_eq!(caps, r#"{"type":"capabilities","features":["dedup_check"]}"#);

        let miss =
            r#"{"type":"dedup_check_result","request_id":"00000000-0000-0000-0000-000000000000"}"#;
        let Ok(DispatcherFrameUp::DedupCheckResult { handle, error, .. }) =
            serde_json::from_str::<DispatcherFrameUp>(miss)
        else {
            panic!("a bare dedup_check_result parses");
        };
        assert_eq!((handle, error), (None, None));
    }

    #[test]
    fn a_dispatch_result_carries_the_exposure_and_reads_without_it() {
        let old = r#"{"type":"dispatch_result","request_id":"00000000-0000-0000-0000-000000000000","session_id":"s","handle":"jobs/w","status":"dispatched"}"#;
        let exposure_of = |json: &str| match serde_json::from_str::<DispatcherFrameUp>(json) {
            Ok(DispatcherFrameUp::DispatchResult { exposure, .. }) => exposure,
            other => panic!("expected a DispatchResult: {other:?}"),
        };
        assert!(exposure_of(old).is_none());
        let declared = crate::api::DispatchExposure {
            untrusted_input: true,
            sensitive_data: false,
            outward: true,
            human_gate: Some(crate::api::HumanGate::NoPush),
        };
        let frame = DispatcherFrameUp::DispatchResult {
            request_id: uuid::Uuid::nil(),
            session_id: "s".into(),
            handle: "jobs/w".into(),
            namespace: None,
            status: Some("dispatched".into()),
            queue_position: None,
            exposure: Some(declared),
            error: None,
        };
        let json = serde_json::to_string(&frame).unwrap();
        assert_eq!(exposure_of(&json), Some(declared));
    }

    #[test]
    fn a_status_result_carries_the_worker_exit_and_reads_without_it() {
        let old = r#"{"type":"status_result","request_id":"00000000-0000-0000-0000-000000000000","handle":"jobs/w","state":"failed"}"#;
        let DispatcherFrameUp::StatusResult { worker_exit, .. } =
            serde_json::from_str(old).unwrap()
        else {
            panic!("expected StatusResult");
        };
        assert!(worker_exit.is_none());
        let exit = crate::api::WorkerExit {
            exit_code: Some(137),
            log_tail: Some("boom".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&DispatcherFrameUp::StatusResult {
            request_id: uuid::Uuid::nil(),
            handle: "jobs/w".into(),
            state: Some("failed".into()),
            error: None,
            worker_exit: Some(exit.clone()),
        })
        .unwrap();
        let DispatcherFrameUp::StatusResult { worker_exit, .. } =
            serde_json::from_str(&json).unwrap()
        else {
            panic!("expected StatusResult");
        };
        assert_eq!(worker_exit, Some(exit));
    }

    #[test]
    fn daemon_frame_down_list_dirs_roundtrips() {
        let f = DaemonFrameDown::ListDirs { request_id: uuid::Uuid::nil(), path: "/home".into() };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"list_dirs""#));
        let _back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn daemon_frame_down_refresh_codex_models_roundtrips() {
        let json = serde_json::to_string(&DaemonFrameDown::RefreshCodexModels {}).unwrap();
        assert!(json.contains(r#""type":"refresh_codex_models""#));
        let back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, DaemonFrameDown::RefreshCodexModels {}));
    }

    #[test]
    fn daemon_frame_up_list_dirs_result_roundtrips() {
        let f = DaemonFrameUp::ListDirsResult {
            request_id: uuid::Uuid::nil(),
            ok: true,
            dirs: vec!["projects".into()],
            error: None,
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""type":"list_dirs_result""#));
        assert!(!json.contains("error"), "None error must be skipped: {json}");
        let _back: DaemonFrameUp = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn daemon_read_file_frames_roundtrip() {
        let down = DaemonFrameDown::ReadFile {
            request_id: uuid::Uuid::nil(),
            path: "~/out/report.md".into(),
            max_bytes: READ_FILE_MAX_BYTES,
            cwd: Some("/home/u/proj".into()),
        };
        let json = serde_json::to_string(&down).unwrap();
        assert!(json.contains(r#""type":"read_file""#));
        let _back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
        let legacy = r#"{"type":"read_file","request_id":"00000000-0000-0000-0000-000000000000","path":"/x","max_bytes":1}"#;
        let back: DaemonFrameDown = serde_json::from_str(legacy).unwrap();
        assert!(matches!(back, DaemonFrameDown::ReadFile { cwd: None, .. }));

        let up = DaemonFrameUp::ReadFileResult {
            request_id: uuid::Uuid::nil(),
            ok: true,
            file: Some(ReadFileOk {
                name: "report.md".into(),
                size: 3,
                sha256: "ab".into(),
                media_type: Some("text/markdown".into()),
                data: Some("YWJj".into()),
                blob_hash: None,
            }),
            error_kind: None,
            error: None,
            allowed_folders: Vec::new(),
        };
        let json = serde_json::to_string(&up).unwrap();
        assert!(json.contains(r#""type":"read_file_result""#));
        assert!(!json.contains("blob_hash"), "None fields must be skipped: {json}");
        let _back: DaemonFrameUp = serde_json::from_str(&json).unwrap();

        let err = DaemonFrameUp::ReadFileResult {
            request_id: uuid::Uuid::nil(),
            ok: false,
            file: None,
            error_kind: Some(ReadFileErrorKind::TooLarge),
            error: Some("too big".into()),
            allowed_folders: Vec::new(),
        };
        let json = serde_json::to_string(&err).unwrap();
        assert!(json.contains(r#""error_kind":"too_large""#));
        assert!(!json.contains("allowed_folders"), "an empty list is skipped: {json}");
        let _back: DaemonFrameUp = serde_json::from_str(&json).unwrap();

        let denied = DaemonFrameUp::ReadFileResult {
            request_id: uuid::Uuid::nil(),
            ok: false,
            file: None,
            error_kind: Some(ReadFileErrorKind::Denied),
            error: Some("/x is outside the allowed roots: /tmp".into()),
            allowed_folders: vec!["/tmp".into(), "/srv/app".into()],
        };
        let json = serde_json::to_string(&denied).unwrap();
        assert!(json.contains(r#""allowed_folders":["/tmp","/srv/app"]"#), "{json}");
        let back: DaemonFrameUp = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, DaemonFrameUp::ReadFileResult { allowed_folders, .. }
                if allowed_folders == ["/tmp", "/srv/app"]));

        let legacy_result = r#"{"type":"read_file_result","request_id":"00000000-0000-0000-0000-000000000000","ok":false,"error_kind":"denied","error":"nope"}"#;
        let back: DaemonFrameUp = serde_json::from_str(legacy_result).unwrap();
        assert!(
            matches!(back, DaemonFrameUp::ReadFileResult { allowed_folders, .. }
                if allowed_folders.is_empty()),
            "an older daemon simply lists nothing"
        );
    }

    #[test]
    fn daemon_git_info_frames_roundtrip() {
        let down = DaemonFrameDown::GitInfo {
            request_id: uuid::Uuid::nil(),
            path: "~/repo".into(),
            include_dirty: false,
        };
        let json = serde_json::to_string(&down).unwrap();
        assert!(json.contains(r#""type":"git_info""#));
        let _back: DaemonFrameDown = serde_json::from_str(&json).unwrap();
        // Legacy senders omit include_dirty.
        let legacy = r#"{"type":"git_info","request_id":"00000000-0000-0000-0000-000000000000","path":"/x"}"#;
        let back: DaemonFrameDown = serde_json::from_str(legacy).unwrap();
        assert!(matches!(back, DaemonFrameDown::GitInfo { include_dirty: false, .. }));

        let up = DaemonFrameUp::GitInfoResult {
            request_id: uuid::Uuid::nil(),
            ok: true,
            info: Some(crate::git::GitInfo {
                is_repo: true,
                branch: Some("main".into()),
                ..Default::default()
            }),
            error: None,
        };
        let json = serde_json::to_string(&up).unwrap();
        assert!(json.contains(r#""type":"git_info_result""#));
        assert!(!json.contains("detached_sha"), "None fields must be skipped: {json}");
        let _back: DaemonFrameUp = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn watch_terminal_command_and_pty_chunk_event_roundtrip() {
        let cmd = TuiCommand::WatchTerminal { session_id: "s1".into(), watch: true };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""type":"watch_terminal""#));
        assert!(json.contains(r#""watch":true"#));
        let _back: TuiCommand = serde_json::from_str(&json).unwrap();

        let ev = ServerEvent::PtyChunk { session_id: "s1".into(), data: "aGk=".into() };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains(r#""type":"pty_chunk""#));
        assert!(json.contains(r#""data":"aGk=""#));
        let _back: ServerEvent = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn watch_text_command_and_text_delta_event_roundtrip() {
        let cmd = TuiCommand::WatchText { session_id: "s1".into(), watch: true };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""type":"watch_text""#));
        let _back: TuiCommand = serde_json::from_str(&json).unwrap();

        let ev = ServerEvent::TextDelta {
            session_id: "s1".into(),
            item_id: "m:0".into(),
            delta: "Hel".into(),
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains(r#""type":"text_delta""#));
        assert!(json.contains(r#""delta":"Hel""#));
        let _back: ServerEvent = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn server_event_message_ack_omits_error_when_ok() {
        let ev = ServerEvent::MessageAck {
            session_id: "s".into(),
            client_msg_id: "abc-123".into(),
            ok: true,
            error: None,
            command_id: None,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(!json.contains("error"), "None error must be skipped: {json}");
    }

    #[test]
    fn server_event_heartbeat_serializes_with_type_tag() {
        let json = serde_json::to_string(&ServerEvent::Heartbeat {}).unwrap();
        assert_eq!(json, r#"{"type":"heartbeat"}"#);
        let back: ServerEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, ServerEvent::Heartbeat {}));
    }

    #[test]
    fn server_event_resync_serializes_with_optional_session() {
        let all = serde_json::to_string(&ServerEvent::Resync { session_id: None }).unwrap();
        assert_eq!(all, r#"{"type":"resync"}"#);
        let one =
            serde_json::to_string(&ServerEvent::Resync { session_id: Some("s".into()) }).unwrap();
        assert_eq!(one, r#"{"type":"resync","session_id":"s"}"#);
        let back: ServerEvent = serde_json::from_str(&one).unwrap();
        assert!(matches!(back, ServerEvent::Resync { session_id: Some(s) } if s == "s"));
    }

    #[test]
    fn server_event_prompts_replayed_is_tagged_with_its_session() {
        let frame = ServerEvent::PromptsReplayed { session_id: "s".into() };
        let json = serde_json::to_string(&frame).unwrap();
        assert_eq!(json, r#"{"type":"prompts_replayed","session_id":"s"}"#);
        let back: ServerEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, ServerEvent::PromptsReplayed { session_id } if session_id == "s"));
    }

    #[test]
    fn server_event_prompts_synced_carries_only_its_tag() {
        let json = serde_json::to_string(&ServerEvent::PromptsSynced {}).unwrap();
        assert_eq!(json, r#"{"type":"prompts_synced"}"#);
        let back: ServerEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, ServerEvent::PromptsSynced {}));
    }

    #[test]
    fn preview_frames_round_trip_with_tags() {
        let down = DaemonFrameDown::PreviewRequest {
            stream_id: "s1".into(),
            port: 5173,
            method: "GET".into(),
            path: "/a?b=1".into(),
            headers: vec![PreviewHeader { name: "accept".into(), value: "*/*".into() }],
            upgrade: true,
            has_body: false,
        };
        let json = serde_json::to_string(&down).unwrap();
        assert!(json.contains("\"type\":\"preview_request\""));
        assert!(matches!(
            serde_json::from_str::<DaemonFrameDown>(&json).unwrap(),
            DaemonFrameDown::PreviewRequest { upgrade: true, port: 5173, .. }
        ));
        let up = DaemonFrameUp::PreviewChunk(PreviewChunk {
            stream_id: "s1".into(),
            data: "aGk=".into(),
            text: true,
            end: false,
        });
        let json = serde_json::to_string(&up).unwrap();
        assert!(json.contains("\"type\":\"preview_chunk\""));
        let DaemonFrameUp::PreviewChunk(chunk) = serde_json::from_str(&json).unwrap() else {
            panic!("expected chunk");
        };
        assert!(chunk.text && !chunk.end);
        let minimal: DaemonFrameUp =
            serde_json::from_str(r#"{"type":"preview_chunk","stream_id":"x","end":true}"#).unwrap();
        assert!(matches!(minimal, DaemonFrameUp::PreviewChunk(PreviewChunk { end: true, .. })));
    }

    fn down(value: serde_json::Value) -> DaemonFrameDown {
        serde_json::from_value(value).unwrap()
    }

    fn command(command: serde_json::Value) -> DaemonFrameDown {
        let mut frame = serde_json::json!({ "type": "command", "adapter_id": "claude-code" });
        frame["command"] = command;
        down(frame)
    }

    #[test]
    fn every_daemon_frame_maps_to_the_features_that_own_it() {
        use serde_json::json;
        let id = "00000000-0000-0000-0000-000000000007";
        let cases: Vec<(DaemonFrameDown, &[Feature])> = vec![
            (down(json!({ "type": "reconcile", "adapters": [] })), &[]),
            (down(json!({ "type": "ack", "seq": 1 })), &[]),
            (down(json!({ "type": "chunk_ack", "transfer_id": "t" })), &[]),
            (down(json!({ "type": "resume_marks", "session_marks": [] })), &[]),
            (
                down(json!({ "type": "transcript_ack", "adapter_id": "a", "session_marks": [] })),
                &[],
            ),
            (down(json!({ "type": "archived_jobs", "session_ids": [] })), &[]),
            (down(json!({ "type": "refresh_codex_models" })), &[]),
            (down(json!({ "type": "features", "off": [] })), &[]),
            (down(json!({ "type": "transcript_audit", "request_id": id, "dry_run": true })), &[]),
            (
                down(json!({
                    "type": "stage_files", "request_id": id, "adapter_id": "a",
                    "local_id": "s", "uploads": []
                })),
                &[Feature::Uploads, Feature::Context],
            ),
            (
                down(json!({ "type": "list_dirs", "request_id": id, "path": "/" })),
                &[Feature::Files],
            ),
            (down(json!({ "type": "git_info", "request_id": id, "path": "/" })), &[Feature::Files]),
            (
                down(
                    json!({ "type": "read_file", "request_id": id, "path": "/a", "max_bytes": 1 }),
                ),
                &[Feature::Files],
            ),
            (
                down(json!({
                    "type": "run_update_hook", "run_id": id, "version": "1", "release_url": "u"
                })),
                &[Feature::SelfUpdate],
            ),
            (
                down(json!({ "type": "harness_update_policy", "policy": {} })),
                &[Feature::SelfUpdate],
            ),
            (
                down(json!({ "type": "drain_restart", "harness": "claude-code" })),
                &[Feature::SelfUpdate],
            ),
            (
                down(json!({ "type": "preview_opened", "request_id": id, "ok": true })),
                &[Feature::Previews],
            ),
            (
                down(json!({ "type": "preview_closed", "session_id": "s", "port": 5173 })),
                &[Feature::Previews],
            ),
            (
                down(json!({
                    "type": "preview_request", "stream_id": "x", "port": 5173,
                    "method": "GET", "path": "/"
                })),
                &[Feature::Previews],
            ),
            (down(json!({ "type": "preview_chunk", "stream_id": "x" })), &[Feature::Previews]),
            (down(json!({ "type": "preview_abort", "stream_id": "x" })), &[Feature::Previews]),
        ];
        for (frame, expected) in cases {
            assert_eq!(frame.features(), expected, "{frame:?}");
        }
    }

    #[test]
    fn every_adapter_command_maps_to_the_features_that_own_it() {
        use serde_json::json;
        let id = "00000000-0000-0000-0000-000000000007";
        let spec = json!({ "adapter_id": "claude-code" });
        let child = json!({ "adapter_id": "claude-code", "parent_local_id": "parent" });
        let cases: Vec<(DaemonFrameDown, &[Feature])> = vec![
            (command(json!({ "kind": "spawn", "spec": spec })), &[Feature::MachineSpawn]),
            (command(json!({ "kind": "spawn", "spec": child })), &[Feature::ChildSessions]),
            (
                command(json!({ "kind": "fork", "parent_local_id": "s", "spec": spec })),
                &[Feature::MachineSpawn],
            ),
            (command(json!({ "kind": "resume", "local_id": "s" })), &[Feature::MachineSpawn]),
            (
                command(json!({ "kind": "watch_pty", "local_id": "s", "watch": true })),
                &[Feature::Terminal],
            ),
            (command(json!({ "kind": "resume_marks", "marks": [] })), &[]),
            (command(json!({ "kind": "ack_marks", "marks": [] })), &[]),
            (command(json!({ "kind": "send_message", "local_id": "s", "text": "t" })), &[]),
            (command(json!({ "kind": "kill", "local_id": "s" })), &[]),
            (command(json!({ "kind": "reply", "local_id": "s", "text": "t" })), &[]),
            (command(json!({ "kind": "interrupt", "local_id": "s" })), &[]),
            (
                command(json!({
                    "kind": "permission_response", "local_id": "s", "request_id": "r", "allow": true
                })),
                &[],
            ),
            (command(json!({ "kind": "rename", "local_id": "s", "name": "n" })), &[]),
            (command(json!({ "kind": "remove", "local_id": "s" })), &[]),
            (command(json!({ "kind": "set_model", "local_id": "s", "model": "m" })), &[]),
            (command(json!({ "kind": "diagnose", "local_id": "s", "request_id": id })), &[]),
            (command(json!({ "kind": "watch_text", "local_id": "s", "watch": true })), &[]),
            (command(json!({ "kind": "guard_transition", "local_id": "s", "step": "1" })), &[]),
        ];
        for (frame, expected) in cases {
            assert_eq!(frame.features(), expected, "{frame:?}");
        }
    }
}
