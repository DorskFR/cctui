//! One `opencode serve` subprocess per cctui session.
//!
//! Serve-per-session (not one shared server) because the provider credential is
//! a per-session gateway token injected through the child's env, and opencode
//! resolves `{env:…}` once per server process — a shared server could only ever
//! hold one session's credential.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Arc;

use anyhow::{Context, Result};
use cctui_proto::adapter::{AdapterEvent, EndReason, SessionMeta};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::backend::{Generation, Incoming, NewSession, Signal};
use super::client::OpenCodeClient;
use super::config::{ModelRef, SessionHome, default_state_root, session_config};
use super::events::{OcEvent, SseDecoder};
use super::normalize::{self, Kind};
use super::persist::{self, SessionStore};
use super::v2;
use crate::adapter_runtime::InterruptQueue;
use crate::adapters::degenerate::DEGRADED_DETAIL;
#[cfg(test)]
use crate::adapters::process_group::group_alive;
use crate::adapters::traffic_rings::{TRANSPORT_HTTP, TRANSPORT_SSE, TrafficRings};
use crate::adapters::{
    StatusFields, command_result, message, now_unix_ms, process_group, session_ended,
};

/// A just-started server accepts the connection before its handlers are wired
/// and never answers that first request; probes are bounded so the startup poll
/// keeps retrying instead of blocking on it.
const HEALTH_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

const VERSION_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A connected server sends a heartbeat well inside this window, also while a
/// command prints nothing, so silence this long means the stream is dead.
const STREAM_INACTIVITY: std::time::Duration = std::time::Duration::from_mins(2);

pub type LiveRegistry = Arc<Mutex<HashMap<String, LiveSession>>>;

/// What an interrupt needs to reach a live session without its command loop.
struct LiveInterrupt {
    client: Arc<OpenCodeClient>,
    queue: InterruptQueue,
}

static LIVE_INTERRUPTS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, LiveInterrupt>>> =
    std::sync::LazyLock::new(std::sync::Mutex::default);

fn live_interrupts() -> std::sync::MutexGuard<'static, HashMap<String, LiveInterrupt>> {
    LIVE_INTERRUPTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Aborts the turn over HTTP right away, even with the driver busy in another
/// request, then queues the driver's own teardown ahead of its commands.
/// `false` when `local_id` has no live driver.
pub async fn interrupt_live(local_id: &str) -> bool {
    let entry = live_interrupts().get(local_id).map(|l| (Arc::clone(&l.client), l.queue.clone()));
    let Some((client, queue)) = entry else { return false };
    if let Err(err) = client.interrupt(local_id).await {
        tracing::warn!(%err, session = %local_id, "opencode abort failed");
    }
    queue.push(local_id, std::iter::empty());
    true
}

/// `meta` is retained so a reconnect can replay the original `SessionStarted`.
#[derive(Debug, Clone)]
pub struct LiveSession {
    pub commands: mpsc::Sender<SessionCommand>,
    pub meta: SessionMeta,
}

#[derive(Debug)]
pub enum SessionCommand {
    Prompt {
        session_id: String,
        text: String,
        command_id: Option<Uuid>,
    },
    Kill {
        session_id: String,
    },
    Fork {
        parent: String,
        prompt: Option<String>,
        name: Option<String>,
        command_id: Option<Uuid>,
    },
    Permission {
        session_id: String,
        request_id: String,
        allow: bool,
    },
    /// Gather a point-in-time snapshot of the live driver's internal state for
    /// the adapter-neutral diagnose report and return it on `reply`.
    Diagnose {
        reply: mpsc::Sender<OpenCodeLiveSnapshot>,
    },
}

impl SessionCommand {
    #[must_use]
    pub const fn command_id(&self) -> Option<Uuid> {
        match self {
            Self::Prompt { command_id, .. } | Self::Fork { command_id, .. } => *command_id,
            Self::Kill { .. } | Self::Permission { .. } | Self::Diagnose { .. } => None,
        }
    }
}

/// Point-in-time snapshot of a live opencode session's driver state, gathered
/// on demand for the diagnose report and the live view.
#[derive(Debug, Clone, Default)]
pub struct OpenCodeLiveSnapshot {
    pub server_url: Option<String>,
    pub server_pid: Option<u32>,
    pub server_version: Option<String>,
    pub api_generation: Option<Generation>,
    pub owned_sessions: Vec<String>,
    pub in_flight: bool,
    pub sse_connected: bool,
    pub last_sse_event_ms: Option<i64>,
    pub pending_permissions: Vec<String>,
    pub protocol_errors: Vec<cctui_proto::diagnose::TrafficError>,
    pub stderr_tail: Vec<cctui_proto::diagnose::TrafficStderrLine>,
    pub rpc_tail: Vec<cctui_proto::diagnose::TrafficFrame>,
}

/// Liveness of the `GET /event` stream, shared with the pump task: the whole
/// adapter goes quiet when that stream is down, and "no events" has to be
/// distinguishable from "no traffic at all".
#[derive(Debug, Default)]
pub struct SseStatus {
    connected: std::sync::atomic::AtomicBool,
    last_event_ms: std::sync::atomic::AtomicI64,
}

impl SseStatus {
    fn set_connected(&self, connected: bool) {
        self.connected.store(connected, std::sync::atomic::Ordering::Relaxed);
    }

    fn note_event(&self) {
        self.last_event_ms.store(now_unix_ms(), std::sync::atomic::Ordering::Relaxed);
    }

    fn connected(&self) -> bool {
        self.connected.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn last_event_ms(&self) -> Option<i64> {
        let ms = self.last_event_ms.load(std::sync::atomic::Ordering::Relaxed);
        (ms > 0).then_some(ms)
    }
}

/// Adapter-level knobs from `adapters_enabled.config`.
#[derive(Debug, Clone)]
pub struct OpenCodeConfig {
    pub bin: String,
    pub hostname: String,
    pub state_root: std::path::PathBuf,
    pub startup_timeout_ms: u64,
    pub default_agent: Option<String>,
    pub default_model: Option<String>,
}

impl Default for OpenCodeConfig {
    fn default() -> Self {
        Self {
            bin: "opencode".to_owned(),
            hostname: "127.0.0.1".to_owned(),
            state_root: default_state_root(),
            startup_timeout_ms: 60_000,
            default_agent: None,
            default_model: None,
        }
    }
}

impl OpenCodeConfig {
    #[must_use]
    pub fn from_value(v: &serde_json::Value) -> Self {
        let d = Self::default();
        Self {
            bin: str_of(v, "bin").unwrap_or(d.bin),
            hostname: str_of(v, "hostname").unwrap_or(d.hostname),
            state_root: str_of(v, "state_root").map_or(d.state_root, std::path::PathBuf::from),
            startup_timeout_ms: v
                .get("startup_timeout_ms")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(d.startup_timeout_ms),
            default_agent: str_of(v, "agent"),
            default_model: str_of(v, "model"),
        }
    }
}

fn str_of(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The installed binary's `--version`; an absent binary fails here instead of
/// at the first spawn.
pub async fn probe_version(bin: &str) -> Result<String> {
    let out = Command::new(bin)
        .arg("--version")
        .env("PATH", crate::childenv::child_path())
        .output()
        .await
        .with_context(|| format!("`{bin} --version` failed to run — is opencode installed?"))?;
    if !out.status.success() {
        anyhow::bail!("`{bin} --version` exited {}", out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub struct SpawnParams {
    pub cfg: OpenCodeConfig,
    pub key: String,
    pub cwd: String,
    pub env: std::collections::BTreeMap<String, String>,
    pub prompt: Option<String>,
    pub name: Option<String>,
    pub model: Option<String>,
    pub agent: Option<String>,
    pub attachments: Vec<String>,
    pub command_id: Option<Uuid>,
    /// Set for a `CctuiAgent` child so the session registers nested under the
    /// caller instead of as a top-level session.
    pub parent_local_id: Option<String>,
    /// `CctuiAgent` relay to declare in this session's config, when the server
    /// granted it spawn rights. `None` leaves the tool absent.
    pub agent_mcp: Option<crate::adapters::agent_mcp::AgentMcp>,
    /// Mirrored `skills/` roots for this session's `skills.paths`.
    pub skill_roots: Vec<std::path::PathBuf>,
    /// Memory notes the server attached to this launch.
    pub context: Vec<cctui_proto::api::SessionContextItem>,
    /// Limit hold + MCP-readiness wait, awaited between session creation and
    /// the first turn. `None` outside a real daemon run.
    pub preflight: Option<crate::preflight::Preflight>,
    pub permission_mode: Option<cctui_proto::adapter::PermissionMode>,
    /// Sessions this serve re-attaches instead of creating one.
    pub resume: Vec<(String, persist::Record)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stall {
    Reattach,
    Crashed,
}

// Four independent flags with nothing to group them: two are construction-time
// facts (`oneshot`, `turn_end_supported`), two are turn state.
#[allow(clippy::struct_excessive_bools)]
pub struct OpenCodeSession {
    params: SpawnParams,
    events: mpsc::Sender<AdapterEvent>,
    live: LiveRegistry,
    shutdown: CancellationToken,
    commands: mpsc::Receiver<SessionCommand>,
    commands_tx: mpsc::Sender<SessionCommand>,
    owned: HashSet<String>,
    v1: normalize::Tracker,
    v2: v2::normalize::Tracker,
    /// `CctuiAgent` child: `opencode serve` never exits on its own, so idle
    /// after assistant output — and any terminal error — must end the session.
    oneshot: bool,
    saw_assistant: bool,
    in_flight: bool,
    /// The sessions among `owned` that work on a turn, child sessions included.
    working: HashSet<String>,
    rings: Arc<TrafficRings>,
    sse: Arc<SseStatus>,
    server_url: Option<String>,
    server_pid: Option<u32>,
    server_version: Option<String>,
    version_gate: crate::adapters::version_gate::VersionGate,
    pending_permissions: HashMap<(String, String), String>,
    /// Sessions whose current turn emitted elided runaway output.
    degraded: HashSet<String>,
    /// Snapshotted at construction rather than read per turn.
    turn_end_supported: bool,
    client: Option<Arc<OpenCodeClient>>,
    interrupts: InterruptQueue,
    store: Arc<SessionStore>,
    /// Keeps a daemon update waiting while `in_flight`.
    busy: Option<crate::selfupdate::BusyTurn>,
    reexeced: bool,
}

impl OpenCodeSession {
    #[must_use]
    pub fn new(
        params: SpawnParams,
        events: mpsc::Sender<AdapterEvent>,
        live: LiveRegistry,
        shutdown: CancellationToken,
    ) -> Self {
        let (commands_tx, commands) = mpsc::channel(64);
        let oneshot = params.parent_local_id.is_some();
        Self {
            params,
            events,
            live,
            shutdown,
            commands,
            commands_tx,
            owned: HashSet::new(),
            v1: normalize::Tracker::default(),
            v2: v2::normalize::Tracker::default(),
            oneshot,
            saw_assistant: false,
            in_flight: false,
            working: HashSet::new(),
            rings: Arc::new(TrafficRings::new(TRANSPORT_HTTP)),
            sse: Arc::new(SseStatus::default()),
            server_url: None,
            server_pid: None,
            server_version: None,
            version_gate: crate::adapters::version_gate::VersionGate::default(),
            pending_permissions: HashMap::new(),
            degraded: HashSet::new(),
            turn_end_supported: crate::adapters::turn_end::supported(),
            client: None,
            interrupts: InterruptQueue::default(),
            store: persist::global(),
            busy: None,
            reexeced: false,
        }
    }

    #[must_use]
    pub fn with_store(mut self, store: Arc<SessionStore>) -> Self {
        self.store = store;
        self
    }

    /// The session ends once its first turn has produced output, as a
    /// `CctuiAgent` child does.
    #[must_use]
    pub const fn with_oneshot(mut self) -> Self {
        self.oneshot = true;
        self
    }

    pub async fn run(mut self) {
        let command_id = self.params.command_id.take();
        let failure = match self.run_inner(command_id).await {
            Ok(()) => None,
            Err(err) => {
                tracing::error!(%err, "opencode session ended in error");
                command_result(&self.events, command_id, Some(err.to_string())).await;
                Some(err.to_string())
            }
        };
        if let Some(detail) = failure {
            self.crash_all(&detail).await;
            self.end_unattached(&detail).await;
            return;
        }
        if self.reexeced {
            return;
        }
        for id in self.owned.clone() {
            self.unlist(&id).await;
            session_ended(&self.events, id, EndReason::Completed).await;
        }
    }

    #[allow(clippy::too_many_lines, clippy::similar_names, clippy::cognitive_complexity)]
    async fn run_inner(&mut self, command_id: Option<Uuid>) -> Result<()> {
        let cwd = std::path::PathBuf::from(&self.params.cwd);
        anyhow::ensure!(cwd.is_dir(), "working_dir does not exist: {}", self.params.cwd);

        probe_version(&self.params.cfg.bin).await?;

        let model = self
            .params
            .model
            .as_deref()
            .or(self.params.cfg.default_model.as_deref())
            .and_then(ModelRef::parse);
        let home = SessionHome::open(&self.params.cfg.state_root, &self.params.key)?;
        let mut config = super::config::with_agent_mcp(
            session_config(model.as_ref(), &self.params.env, &self.params.skill_roots),
            self.params.agent_mcp.as_ref(),
        );
        let shell = super::config::only_reads(self.agent().as_deref())
            .then(|| home.read_only_shell())
            .transpose()?;
        if let Some(shell) = &shell {
            config["shell"] = serde_json::json!(shell);
        }
        home.write_config(&config)?;

        let port = free_port(&self.params.cfg.hostname)?;
        let password = Uuid::new_v4().to_string();

        let mut cmd = Command::new(&self.params.cfg.bin);
        cmd.arg("serve")
            .arg("--hostname")
            .arg(&self.params.cfg.hostname)
            .arg("--port")
            .arg(port.to_string());
        for (k, v) in &self.params.env {
            cmd.env(k, v);
        }
        for (k, v) in home.env() {
            cmd.env(k, v);
        }
        if let Some(shell) = &shell {
            cmd.env("SHELL", shell);
        }
        cmd.env("OPENCODE_SERVER_PASSWORD", &password);
        crate::childenv::ScrubChildEnv::scrub_child_env(&mut cmd);
        // Own process group: `opencode serve` runs the model turn in children of
        // its own, and killing only the direct child leaves them generating (and
        // spending) — the whole group has to go.
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd
            .current_dir(&cwd)
            .env("PATH", crate::childenv::child_path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("spawn `{} serve`", self.params.cfg.bin))?;
        self.server_pid = child.id();
        if let (Some(relay), Some(pid)) = (&self.params.agent_mcp, child.id()) {
            crate::agenttool::bind_session_root(relay.session_key(), pid);
        }
        drain_child_logs(&mut child, &self.rings);

        let base = format!("http://{}:{port}", self.params.cfg.hostname);
        self.server_url = Some(base.clone());
        let mut client = OpenCodeClient::new(base, password).observed(Arc::clone(&self.rings));
        match self.await_health(&client).await {
            Ok(generation) => client.set_generation(generation),
            Err(err) => {
                shutdown_serve(&mut child).await;
                return Err(err);
            }
        }
        let client = Arc::new(client);
        self.client = Some(Arc::clone(&client));

        let created = if self.params.resume.is_empty() {
            match self.create(&client, model.as_ref(), command_id).await {
                Ok(id) => Some(id),
                Err(err) => {
                    shutdown_serve(&mut child).await;
                    return Err(err);
                }
            }
        } else {
            self.reattach(&client, model.as_ref()).await;
            if self.owned.is_empty() {
                shutdown_serve(&mut child).await;
                return Ok(());
            }
            None
        };

        let (evt_tx, mut evt_rx) = mpsc::channel(256);
        let mut stream = tokio::spawn(pump_sse(
            client.clone(),
            evt_tx,
            self.shutdown.clone(),
            Arc::clone(&self.sse),
            false,
        ));

        if let Some(id) = &created
            && let Some(preflight) = &self.params.preflight
        {
            preflight.run_bound(id).await;
        }

        if let Some(id) = &created
            && let Some(text) = self.first_turn()
            && !self.prompt_or_crash(&client, id, &text, model.as_ref(), None).await
        {
            stream.abort();
            shutdown_serve(&mut child).await;
            return Ok(());
        }

        let mut reattached = false;
        // The first thing a reconnected stream sends greets any client and does
        // not show that the server still works.
        let mut greeting = false;
        let reexec = crate::selfupdate::reexec_prep();
        let interrupts = self.interrupts.clone();
        loop {
            self.hold_update();
            if !self.in_flight {
                reattached = false;
            }
            if let Some(pending) = interrupts.try_next() {
                if !self.on_interrupt(&client, pending.local_id).await {
                    break;
                }
                continue;
            }
            tokio::select! {
                () = self.shutdown.cancelled() => break,
                pending = interrupts.next() => {
                    if !self.on_interrupt(&client, pending.local_id).await {
                        break;
                    }
                }
                () = reexec.cancelled() => {
                    self.on_reexec(&stream, &mut child).await;
                    return Ok(());
                }
                status = child.wait() => {
                    tracing::info!(?status, "opencode serve exited");
                    if self.in_flight {
                        self.crash_all(&format!("`opencode serve` exited mid-turn ({status:?})"))
                            .await;
                    }
                    break;
                }
                evt = evt_rx.recv() => {
                    let keep = match evt {
                        Some(Pumped::Event(evt)) => {
                            reattached &= std::mem::take(&mut greeting);
                            self.on_incoming(&client, *evt).await
                        }
                        Some(Pumped::Alive) => {
                            reattached &= std::mem::take(&mut greeting);
                            true
                        }
                        Some(Pumped::Resync) => {
                            greeting = true;
                            self.on_resync(&client).await
                        }
                        None => false,
                    };
                    if !keep {
                        break;
                    }
                }
                cmd = self.commands.recv() => {
                    let Some(cmd) = cmd else { break };
                    if !self.on_command(&client, cmd, model.as_ref()).await {
                        break;
                    }
                }
                () = tokio::time::sleep(STREAM_INACTIVITY), if self.in_flight => {
                    if self.on_stall(&client, reattached).await == Stall::Crashed {
                        break;
                    }
                    reattached = true;
                    stream.abort();
                    let (tx, rx) = mpsc::channel(256);
                    evt_rx = rx;
                    stream = tokio::spawn(pump_sse(client.clone(), tx, self.shutdown.clone(), Arc::clone(&self.sse), true));
                }
            }
        }

        stream.abort();
        self.fail_buffered_commands().await;
        self.abort_owned(&client).await;
        shutdown_serve(&mut child).await;
        Ok(())
    }

    async fn create(
        &mut self,
        client: &OpenCodeClient,
        model: Option<&ModelRef>,
        command_id: Option<Uuid>,
    ) -> Result<String> {
        let agent = self.agent();
        let session_id = client
            .open_session(&NewSession {
                title: self.params.name.as_deref(),
                agent: agent.as_deref(),
                model,
                directory: &self.params.cwd,
            })
            .await?;
        let parent = self.params.parent_local_id.clone();
        self.register(&session_id, parent, Some(self.params.cwd.clone())).await;
        command_result(&self.events, command_id, None).await;
        self.announce_model(&session_id, model).await;
        Ok(session_id)
    }

    /// Re-register the sessions a previous daemon process drove on this key.
    /// One opencode no longer knows ends here rather than lingering as live.
    async fn reattach(&mut self, client: &OpenCodeClient, model: Option<&ModelRef>) {
        for (local_id, record) in self.params.resume.clone() {
            match client.session_exists(&local_id).await {
                Ok(()) => {
                    self.register(&local_id, record.parent_local_id, Some(record.cwd)).await;
                    self.announce_model(&local_id, model).await;
                    tracing::info!(%local_id, "opencode: session re-attached after daemon restart");
                }
                Err(err) => {
                    tracing::warn!(%err, %local_id, "opencode: session lost across daemon restart");
                    self.unlist(&local_id).await;
                    crate::adapters::emit(
                        &self.events,
                        AdapterEvent::SessionEnded {
                            local_id,
                            reason: EndReason::Crashed {
                                detail: format!(
                                    "opencode no longer knows this session after the daemon \
                                     restarted: {err}"
                                ),
                            },
                        },
                    )
                    .await;
                }
            }
        }
    }

    async fn announce_model(&self, local_id: &str, model: Option<&ModelRef>) {
        if let Some(m) = model {
            self.send(AdapterEvent::SessionModel {
                local_id: local_id.to_owned(),
                model: m.qualified(),
            })
            .await;
        }
    }

    /// The execve does not kill `opencode serve`: it leads its own process
    /// group, so an unhandled re-exec leaves it running — and spending — with
    /// no daemon reading its output. No `abort_owned` here; the server it would
    /// be told about is about to be `SIGTERMed` anyway, and the round trip does
    /// not fit in the re-exec grace. The sessions stay recorded: the next
    /// process brings serve back and re-attaches them.
    async fn on_reexec(
        &mut self,
        stream: &tokio::task::JoinHandle<()>,
        child: &mut tokio::process::Child,
    ) {
        tracing::info!("opencode: daemon re-exec, taking `opencode serve` down");
        self.reexeced = true;
        stream.abort();
        if self.in_flight {
            let text = "the daemon restarted for an update and ended the turn at work";
            for id in self.owned.intersection(&self.working) {
                self.emit_error(id, text).await;
                let detail = "turn ended by a daemon update".to_owned();
                self.send(status(id, Some("error".to_owned()), Some(detail), None)).await;
            }
        }
        self.fail_buffered_commands().await;
        shutdown_serve(child).await;
    }

    fn hold_update(&mut self) {
        if self.in_flight {
            self.busy.get_or_insert_with(crate::selfupdate::BusyTurn::hold);
        } else {
            self.busy = None;
        }
    }

    async fn fail_buffered_commands(&mut self) {
        self.commands.close();
        while let Ok(cmd) = self.commands.try_recv() {
            if let Some(command_id) = cmd.command_id() {
                tracing::warn!(?cmd, "opencode: command dropped, session is ending");
                command_result(
                    &self.events,
                    Some(command_id),
                    Some("opencode session ended before the command ran".to_owned()),
                )
                .await;
            }
        }
    }

    /// Abort every in-flight turn before the server goes away: a killed session
    /// that only loses its supervisor keeps generating, and on a metered account
    /// keeps spending.
    async fn abort_owned(&self, client: &OpenCodeClient) {
        for id in &self.owned {
            if let Err(err) = client.interrupt(id).await {
                tracing::warn!(%err, session = %id, "opencode abort failed");
            }
        }
    }

    fn agent(&self) -> Option<String> {
        self.params.agent.clone().or_else(|| self.params.cfg.default_agent.clone())
    }

    async fn send(&self, event: AdapterEvent) {
        let _ = self.events.send(event).await;
    }

    /// The spawn prompt, behind the harness-neutral preamble. opencode has no
    /// instruction channel of its own, so the preamble rides the first turn —
    /// and is delivered even when the spawn carried no prompt at all.
    fn first_turn(&self) -> Option<String> {
        let files: Vec<&str> = self.params.attachments.iter().map(String::as_str).collect();
        let body = crate::adapters::uploads::with_file_list(
            self.params.prompt.as_deref().unwrap_or_default(),
            &files,
        );
        let preamble = crate::preamble::for_launch(
            Some(self.params.key.as_str()).filter(|k| !k.is_empty()),
            &self.params.context,
            self.params.agent_mcp.is_some(),
        );
        crate::preamble::merge(preamble, body)
    }

    async fn await_health(&mut self, client: &OpenCodeClient) -> Result<Generation> {
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_millis(self.params.cfg.startup_timeout_ms);
        let mut last: Option<String> = None;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(HEALTH_PROBE_TIMEOUT, client.detect()).await {
                Ok(Ok(info)) => {
                    tracing::info!(
                        generation = info.generation.label(),
                        version = %info.version,
                        "opencode serve is up"
                    );
                    if !info.version.is_empty() {
                        self.server_version = Some(info.version);
                    }
                    return Ok(info.generation);
                }
                Ok(Err(err)) => last = Some(err.to_string()),
                Err(_) => last = Some("health probe timed out".to_owned()),
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        anyhow::bail!(
            "`opencode serve` did not become healthy at {}: {}",
            client.base(),
            last.unwrap_or_else(|| "no response".to_owned())
        )
    }

    async fn register(
        &mut self,
        local_id: &str,
        parent_local_id: Option<String>,
        working_dir: Option<String>,
    ) {
        self.owned.insert(local_id.to_owned());
        // opencode mints `ses_…` only now, but the launch key is what the
        // server keyed the session row on and what the session's own tools
        // (`preview open`, the relay argv) were told they are.
        if !self.params.key.is_empty() && self.params.key != local_id {
            crate::agenttool::bind_session_alias(&self.params.key, local_id);
        }
        let started_at_ms = self
            .params
            .resume
            .iter()
            .find(|(id, _)| id == local_id)
            .map_or_else(crate::adapters::now_ms, |(_, r)| r.started_at_ms);
        if !self.oneshot
            && let Some(cwd) = working_dir.clone()
        {
            self.store.upsert(
                local_id,
                persist::Record {
                    key: self.params.key.clone(),
                    cwd,
                    agent: self.agent(),
                    model: self
                        .params
                        .model
                        .clone()
                        .or_else(|| self.params.cfg.default_model.clone()),
                    permission_mode: self.params.permission_mode,
                    parent_local_id: parent_local_id.clone(),
                    account_bound: self
                        .params
                        .env
                        .contains_key(crate::adapters::gateway_env::FIREWORKS_GATEWAY_KEYS[1]),
                    started_at_ms,
                },
            );
        }
        let meta = SessionMeta {
            working_dir,
            parent_local_id,
            extra: serde_json::json!({
                "harness": "opencode",
                "spawn_key": self.params.key,
                "started_at_ms": started_at_ms,
            }),
        };
        self.live.lock().await.insert(
            local_id.to_owned(),
            LiveSession { commands: self.commands_tx.clone(), meta: meta.clone() },
        );
        if let Some(client) = &self.client {
            live_interrupts().insert(
                local_id.to_owned(),
                LiveInterrupt { client: Arc::clone(client), queue: self.interrupts.clone() },
            );
        }
        self.send(AdapterEvent::SessionStarted { local_id: local_id.to_owned(), meta }).await;
    }

    /// Returns the failure text when the request never reached the model.
    async fn prompt(
        &mut self,
        client: &OpenCodeClient,
        session_id: &str,
        text: &str,
        model: Option<&ModelRef>,
    ) -> Option<String> {
        match client.send_prompt(session_id, text, model, self.agent()).await {
            Ok(()) => {
                self.in_flight = true;
                self.working.insert(session_id.to_owned());
                None
            }
            Err(err) => {
                tracing::error!(%err, %session_id, "opencode prompt failed");
                let detail = format!("prompt rejected by opencode serve: {err}");
                self.emit_error(session_id, &detail).await;
                self.send(status(session_id, Some("error".to_owned()), Some(detail.clone()), None))
                    .await;
                Some(detail)
            }
        }
    }

    /// Deliver a prompt and, for a one-shot child, end the session as crashed
    /// when it was rejected outright. Returns `false` when the driver should stop.
    async fn prompt_or_crash(
        &mut self,
        client: &OpenCodeClient,
        session_id: &str,
        text: &str,
        model: Option<&ModelRef>,
        command_id: Option<Uuid>,
    ) -> bool {
        let failure = self.prompt(client, session_id, text, model).await;
        command_result(&self.events, command_id, failure.clone()).await;
        let Some(detail) = failure else {
            return true;
        };
        if !self.oneshot {
            return true;
        }
        self.end_crashed(session_id.to_owned(), detail).await
    }

    /// One bounded retry — reattaching to the bus recovers a dropped stream,
    /// while re-sending the prompt would double-bill a turn that may still run.
    async fn on_stall(&mut self, client: &OpenCodeClient, reattached: bool) -> Stall {
        if reattached {
            tracing::error!("opencode event stream still silent after reattaching — crashing");
            self.abort_owned(client).await;
            self.crash_all(&stalled_detail()).await;
            self.in_flight = false;
            return Stall::Crashed;
        }
        tracing::warn!("no opencode events under an in-flight turn — reattaching");
        Stall::Reattach
    }

    async fn unlist(&self, local_id: &str) {
        self.live.lock().await.remove(local_id);
        self.store.remove(local_id);
        let mut interrupts = live_interrupts();
        if interrupts.get(local_id).is_some_and(|l| l.queue.same_queue(&self.interrupts)) {
            interrupts.remove(local_id);
        }
    }

    /// Stop presses end the session, as the command-path interrupt always has;
    /// the HTTP abort already went out from [`interrupt_live`].
    async fn on_interrupt(&mut self, client: &OpenCodeClient, session_id: String) -> bool {
        if !self.owned.contains(&session_id) {
            return true;
        }
        self.on_command(client, SessionCommand::Kill { session_id }, None).await
    }

    /// A serve that never came back takes the sessions it was to re-attach
    /// with it; leaving their records would retry them on every restart.
    async fn end_unattached(&mut self, detail: &str) {
        let recorded = self.store.snapshot();
        for (id, _) in std::mem::take(&mut self.params.resume) {
            if !recorded.contains_key(&id) {
                continue;
            }
            self.unlist(&id).await;
            let reason = EndReason::Crashed { detail: detail.to_owned() };
            session_ended(&self.events, id, reason).await;
        }
    }

    /// Report every still-owned session as crashed.
    async fn crash_all(&mut self, detail: &str) {
        for id in std::mem::take(&mut self.owned) {
            self.emit_error(&id, detail).await;
            self.unlist(&id).await;
            let reason = EndReason::Crashed { detail: detail.to_owned() };
            session_ended(&self.events, id, reason).await;
        }
    }

    /// Returns `false` when the driver should stop.
    #[allow(clippy::cognitive_complexity)]
    async fn on_command(
        &mut self,
        client: &OpenCodeClient,
        cmd: SessionCommand,
        model: Option<&ModelRef>,
    ) -> bool {
        match cmd {
            SessionCommand::Prompt { session_id, text, command_id } => {
                return self.prompt_or_crash(client, &session_id, &text, model, command_id).await;
            }
            SessionCommand::Kill { session_id } => {
                if let Err(err) = client.interrupt(&session_id).await {
                    tracing::warn!(%err, %session_id, "opencode abort failed");
                }
                self.in_flight = false;
                self.end_session(session_id, EndReason::Killed).await;
                if self.owned.is_empty() {
                    return false;
                }
            }
            SessionCommand::Fork { parent, prompt, name, command_id } => {
                self.on_fork(client, &parent, prompt, name, command_id, model).await;
            }
            SessionCommand::Permission { session_id, request_id, allow } => {
                let pending = self.pending_permissions.iter().find_map(|(key, id)| {
                    (key.0 == session_id && id == &request_id).then(|| key.clone())
                });
                if let Some(key) = pending {
                    if let Err(err) = client.reply_permission(&session_id, &key.1, allow).await {
                        tracing::warn!(%err, %session_id, "opencode permission response failed");
                    } else {
                        self.pending_permissions.remove(&key);
                        self.send(AdapterEvent::PermissionResolved {
                            local_id: session_id,
                            request_id,
                        })
                        .await;
                    }
                } else {
                    self.send(AdapterEvent::PermissionNotPending {
                        local_id: session_id,
                        request_id,
                    })
                    .await;
                }
            }
            SessionCommand::Diagnose { reply } => {
                let _ = reply.send(self.snapshot()).await;
            }
        }
        true
    }

    fn snapshot(&self) -> OpenCodeLiveSnapshot {
        let mut owned_sessions: Vec<String> = self.owned.iter().cloned().collect();
        owned_sessions.sort();
        let mut pending_permissions: Vec<String> =
            self.pending_permissions.values().cloned().collect();
        pending_permissions.sort();
        OpenCodeLiveSnapshot {
            server_url: self.server_url.clone(),
            server_pid: self.server_pid,
            server_version: self.server_version.clone(),
            api_generation: self.client.as_deref().map(OpenCodeClient::generation),
            owned_sessions,
            in_flight: self.in_flight,
            sse_connected: self.sse.connected(),
            last_sse_event_ms: self.sse.last_event_ms(),
            pending_permissions,
            protocol_errors: self.rings.protocol_errors(),
            stderr_tail: self.rings.stderr_tail(),
            rpc_tail: self.rings.rpc_tail(),
        }
    }

    async fn on_fork(
        &mut self,
        client: &OpenCodeClient,
        parent: &str,
        prompt: Option<String>,
        name: Option<String>,
        command_id: Option<Uuid>,
        model: Option<&ModelRef>,
    ) {
        let agent = self.agent();
        match client.fork_session(parent, model, agent.as_deref()).await {
            Ok(child) => {
                self.register(&child, Some(parent.to_owned()), Some(self.params.cwd.clone())).await;
                if let Some(name) = name {
                    self.send(status(&child, None, None, Some(name))).await;
                }
                command_result(&self.events, command_id, None).await;
                if let Some(text) = prompt.filter(|p| !p.trim().is_empty()) {
                    self.prompt(client, &child, &text, model).await;
                }
            }
            Err(err) => {
                tracing::error!(%err, %parent, "opencode fork failed");
                command_result(&self.events, command_id, Some(err.to_string())).await;
            }
        }
    }

    /// The turn is over (`session.idle` on v1, `session.execution.*` on v2).
    /// Returns whether the session lives on: a oneshot child that has produced
    /// its output is done, since `opencode serve` never exits on its own.
    async fn on_idle(&mut self, session_id: &str) -> bool {
        self.in_flight = false;
        self.working.remove(session_id);
        self.check_version().await;
        // Sent before the oneshot bail-out so a child's last turn still
        // reports one.
        crate::adapters::turn_end::emit_gated(&self.events, session_id, self.turn_end_supported)
            .await;
        let degraded = self.degraded.remove(session_id).then(|| DEGRADED_DETAIL.to_owned());
        if self.oneshot && self.saw_assistant {
            if let Some(detail) = degraded {
                self.end_session(session_id.to_owned(), EndReason::Other { detail }).await;
            }
            return false;
        }
        self.send(status(session_id, Some("idle".to_owned()), degraded, None)).await;
        true
    }

    /// `opencode serve` keeps the binary it started from. Restarting it would
    /// drop the session's live state, so a mismatch is only reported.
    async fn check_version(&mut self) {
        let Some(server) = self.server_version.clone() else { return };
        if !self.version_gate.due(std::time::Instant::now()) {
            return;
        }
        let local =
            tokio::time::timeout(VERSION_PROBE_TIMEOUT, probe_version(&self.params.cfg.bin))
                .await
                .ok()
                .and_then(Result::ok);
        if let Some((running, local)) = version_drift(
            &mut self.version_gate,
            &server,
            local.as_deref(),
            self.in_flight,
            std::time::Instant::now(),
        ) {
            tracing::warn!(
                %running,
                %local,
                key = %self.params.key,
                "opencode serve is older than the installed CLI; restart the session to pick it up"
            );
        }
    }

    /// The event stream came back after a gap: whatever it carried meanwhile
    /// is read back over HTTP. Returns `false` when the driver should stop.
    async fn on_resync(&mut self, client: &OpenCodeClient) -> bool {
        let mut sessions: Vec<String> = self.owned.iter().cloned().collect();
        sessions.sort();
        for session_id in sessions {
            let (signals, settled) = match client.generation() {
                Generation::V1 => match client.messages(&session_id).await {
                    Ok(messages) => (
                        self.v1.catch_up(&session_id, &messages),
                        normalize::turn_settled(&messages),
                    ),
                    Err(err) => {
                        tracing::warn!(%err, %session_id, "opencode: catch-up read failed");
                        continue;
                    }
                },
                Generation::V2 => match client.v2_messages(&session_id).await {
                    Ok(messages) => (
                        self.v2.catch_up(&session_id, &messages),
                        v2::normalize::turn_settled(&messages),
                    ),
                    Err(err) => {
                        tracing::warn!(%err, %session_id, "opencode: catch-up read failed");
                        continue;
                    }
                },
            };
            if !self.on_signals(&session_id, signals).await {
                return false;
            }
            if settled && self.in_flight && self.owned.contains(&session_id) {
                if client.generation() == Generation::V2 {
                    self.v2.settled_by_catch_up(&session_id);
                }
                if !self.on_idle(&session_id).await {
                    return false;
                }
            }
        }
        true
    }

    async fn on_incoming(&mut self, client: &OpenCodeClient, evt: Incoming) -> bool {
        match evt {
            Incoming::V1(evt) => self.on_event(client, evt).await,
            Incoming::V2(evt) => self.on_v2_event(evt).await,
        }
    }

    async fn on_event(&mut self, _client: &OpenCodeClient, evt: OcEvent) -> bool {
        let Some(session_id) = evt.session_id().map(str::to_owned) else { return true };
        if !self.owned.contains(&session_id) {
            return true;
        }
        let signals = self.v1.signals(&session_id, evt);
        self.on_signals(&session_id, signals).await
    }

    async fn on_v2_event(&mut self, evt: v2::events::Event) -> bool {
        let Some(session_id) = evt.session_id().map(str::to_owned) else { return true };
        if !self.owned.contains(&session_id) {
            return true;
        }
        let signals = self.v2.signals(&session_id, evt);
        self.on_signals(&session_id, signals).await
    }

    /// Returns `false` when the driver should stop.
    async fn on_signals(&mut self, session_id: &str, signals: Vec<Signal>) -> bool {
        for signal in signals {
            if !self.on_signal(session_id, signal).await {
                return false;
            }
        }
        true
    }

    async fn on_signal(&mut self, session_id: &str, signal: Signal) -> bool {
        match signal {
            Signal::Rows(rows) => self.emit_rows(session_id, rows).await,
            Signal::TextDelta { item_id, delta } => {
                self.send(AdapterEvent::TextDelta {
                    local_id: session_id.to_owned(),
                    item_id,
                    delta,
                })
                .await;
            }
            Signal::AssistantActive => {
                self.saw_assistant = true;
                self.working.insert(session_id.to_owned());
            }
            Signal::Usage(usage) => {
                self.send(*usage).await;
            }
            Signal::Tempo { tempo, detail } => {
                self.send(status(session_id, Some(tempo), detail, None)).await;
            }
            Signal::TurnEnded => return self.on_idle(session_id).await,
            Signal::Failed(text) => {
                self.in_flight = false;
                self.working.remove(session_id);
                self.degraded.remove(session_id);
                self.emit_error(session_id, &text).await;
                if self.oneshot {
                    return self.end_crashed(session_id.to_owned(), text).await;
                }
            }
            Signal::Deleted => {
                self.end_session(session_id.to_owned(), EndReason::Completed).await;
            }
            Signal::PermissionAsked { request_id, tool, input } => {
                let client_id = Uuid::new_v4().to_string();
                let key = (session_id.to_owned(), request_id);
                if let Some(request_id) = self.pending_permissions.insert(key, client_id.clone()) {
                    self.send(AdapterEvent::PermissionResolved {
                        local_id: session_id.to_owned(),
                        request_id,
                    })
                    .await;
                }
                self.send(AdapterEvent::PermissionRequest {
                    local_id: session_id.to_owned(),
                    request_id: client_id,
                    tool,
                    input,
                    options: Vec::new(),
                })
                .await;
            }
            Signal::PermissionReplied { request_id } => {
                let key = (session_id.to_owned(), request_id);
                if let Some(request_id) = self.pending_permissions.remove(&key) {
                    self.send(AdapterEvent::PermissionResolved {
                        local_id: session_id.to_owned(),
                        request_id,
                    })
                    .await;
                }
            }
        }
        true
    }

    async fn end_crashed(&mut self, session_id: String, detail: String) -> bool {
        self.end_session(session_id, EndReason::Crashed { detail }).await;
        false
    }

    async fn end_session(&mut self, session_id: String, reason: EndReason) {
        self.owned.remove(&session_id);
        self.unlist(&session_id).await;
        session_ended(&self.events, session_id, reason).await;
    }

    async fn emit_rows(&mut self, session_id: &str, rows: Vec<(Kind, serde_json::Value)>) {
        for (kind, payload) in rows {
            if payload.get("degraded").and_then(serde_json::Value::as_bool) == Some(true) {
                self.degraded.insert(session_id.to_owned());
            }
            let event = match kind {
                Kind::Message => message(session_id, payload),
                Kind::ToolUse => AdapterEvent::ToolUse { local_id: session_id.to_owned(), payload },
            };
            if self.events.send(event).await.is_err() {
                return;
            }
        }
    }

    async fn emit_error(&self, session_id: &str, text: &str) {
        let payload = serde_json::json!({
            "type": "text",
            "content": format!("· {text}"),
            "role": "assistant",
            "text": format!("· {text}"),
        });
        self.send(message(session_id, payload)).await;
    }
}

/// The `(running, local)` pair the first time a mismatch is seen.
fn version_drift(
    gate: &mut crate::adapters::version_gate::VersionGate,
    server: &str,
    local: Option<&str>,
    in_flight: bool,
    now: std::time::Instant,
) -> Option<(String, String)> {
    use crate::adapters::version_gate::{Decision, parse_cli_version};
    let running = parse_cli_version(server);
    let local = local.and_then(parse_cli_version);
    match gate.check(running.as_deref(), local.as_deref(), Some(in_flight), false, now) {
        Decision::Nothing => None,
        Decision::Deferred { running, local } | Decision::Cycle { running, local, .. } => {
            gate.first_warning_for(&running, &local).then_some((running, local))
        }
    }
}

fn stalled_detail() -> String {
    format!(
        "opencode event stream went silent for {}s under an in-flight turn, and reattaching to \
         it recovered nothing",
        STREAM_INACTIVITY.as_secs()
    )
}

fn status(
    local_id: &str,
    tempo: Option<String>,
    detail: Option<String>,
    name: Option<String>,
) -> AdapterEvent {
    StatusFields { state: tempo.clone(), tempo, detail, name, ..StatusFields::default() }
        .event(local_id)
}

enum Pumped {
    Event(Box<Incoming>),
    /// Bytes that gave no event: opencode v2 keeps a quiet stream alive with
    /// `: heartbeat` comments.
    Alive,
    /// Sent ahead of the first event of a reconnected stream.
    Resync,
}

#[allow(clippy::cognitive_complexity)]
async fn pump_sse(
    client: Arc<OpenCodeClient>,
    out: mpsc::Sender<Pumped>,
    shutdown: CancellationToken,
    sse: Arc<SseStatus>,
    mut resync: bool,
) {
    use futures_util::StreamExt;

    loop {
        if shutdown.is_cancelled() {
            return;
        }
        match client.event_stream().await {
            Ok(resp) => {
                sse.set_connected(true);
                if resync && out.send(Pumped::Resync).await.is_err() {
                    sse.set_connected(false);
                    return;
                }
                resync = true;
                let mut decoder = SseDecoder::new();
                let mut stream = resp.bytes_stream();
                loop {
                    tokio::select! {
                        () = shutdown.cancelled() => {
                            sse.set_connected(false);
                            return;
                        }
                        chunk = stream.next() => {
                            let Some(chunk) = chunk else { break };
                            let Ok(bytes) = chunk else { break };
                            let mut alive = true;
                            for data in decoder.push(&bytes) {
                                sse.note_event();
                                if let Some(rings) = client.rings() {
                                    rings.note_frame(
                                        TRANSPORT_SSE,
                                        "in",
                                        &sse_label(&data),
                                        &data,
                                    );
                                }
                                match client.decode_event(&data) {
                                    Ok(evt) => {
                                        alive = false;
                                        if out.send(Pumped::Event(Box::new(evt))).await.is_err() {
                                            sse.set_connected(false);
                                            return;
                                        }
                                    }
                                    Err(err) => {
                                        tracing::debug!(%err, "undecodable opencode event");
                                    }
                                }
                            }
                            if alive && out.send(Pumped::Alive).await.is_err() {
                                sse.set_connected(false);
                                return;
                            }
                        }
                    }
                }
                sse.set_connected(false);
                if let Some(rings) = client.rings() {
                    rings.note_protocol_error_on(TRANSPORT_SSE, "event stream closed");
                }
            }
            Err(err) => {
                sse.set_connected(false);
                tracing::warn!(%err, "opencode event stream unavailable");
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// The event `type`, so a ring line reads `session.idle` rather than the first
/// 400 characters of its payload.
fn sse_label(data: &str) -> String {
    serde_json::from_str::<serde_json::Value>(data)
        .ok()
        .as_ref()
        .and_then(|v| v.get("type"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("event")
        .to_owned()
}

/// Terminate the serve process *tree*, see `process_group` at spawn.
async fn shutdown_serve(child: &mut tokio::process::Child) {
    process_group::shutdown(child, "opencode serve").await;
}

fn drain_child_logs(child: &mut tokio::process::Child, rings: &Arc<TrafficRings>) {
    if let Some(stdout) = child.stdout.take() {
        let rings = Arc::clone(rings);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                rings.note_stderr(&line);
                tracing::debug!(target: "opencode_serve", "{line}");
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let rings = Arc::clone(rings);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                rings.note_stderr(&line);
                tracing::debug!(target: "opencode_serve_stderr", "{line}");
            }
        });
    }
}

fn free_port(hostname: &str) -> Result<u16> {
    let listener = std::net::TcpListener::bind((hostname, 0))
        .with_context(|| format!("bind {hostname}:0 for the opencode server"))?;
    Ok(listener.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_overrides() {
        let d = OpenCodeConfig::from_value(&serde_json::json!({}));
        assert_eq!(d.bin, "opencode");
        assert_eq!(d.hostname, "127.0.0.1");
        assert_eq!(d.startup_timeout_ms, 60_000);
        assert!(d.default_agent.is_none());

        let c = OpenCodeConfig::from_value(&serde_json::json!({
            "bin": "/usr/local/bin/opencode",
            "hostname": "127.0.0.2",
            "state_root": "/run/oc",
            "startup_timeout_ms": 5000,
            "agent": "cctui-reviewer",
            "model": "fireworks-ai/accounts/fireworks/models/kimi-k3",
        }));
        assert_eq!(c.bin, "/usr/local/bin/opencode");
        assert_eq!(c.state_root, std::path::PathBuf::from("/run/oc"));
        assert_eq!(c.startup_timeout_ms, 5000);
        assert_eq!(c.default_agent.as_deref(), Some("cctui-reviewer"));
        assert_eq!(
            c.default_model.as_deref(),
            Some("fireworks-ai/accounts/fireworks/models/kimi-k3")
        );
    }

    #[test]
    fn blank_config_strings_fall_back_to_defaults() {
        let c = OpenCodeConfig::from_value(&serde_json::json!({ "bin": "  ", "agent": "" }));
        assert_eq!(c.bin, "opencode");
        assert!(c.default_agent.is_none());
    }

    #[test]
    fn free_port_is_bindable() {
        let port = free_port("127.0.0.1").unwrap();
        assert!(port > 0);
    }

    #[test]
    fn an_sse_frame_is_labelled_by_its_event_type() {
        assert_eq!(sse_label(r#"{"type":"session.idle","properties":{}}"#), "session.idle");
        assert_eq!(sse_label("not json"), "event");
        assert_eq!(sse_label(r#"{"properties":{}}"#), "event");
    }

    /// The two paths must be distinguishable in one tail: HTTP calls flowing
    /// while the event stream is dead is exactly the failure this tagging
    /// exists to expose.
    #[test]
    fn http_calls_and_sse_events_land_on_one_ring_under_their_own_transports() {
        let rings = TrafficRings::new(TRANSPORT_HTTP);
        rings.note_frame(TRANSPORT_HTTP, "out", "POST /session/ses_1/prompt_async", "{}");
        rings.note_frame(TRANSPORT_SSE, "in", "session.idle", r#"{"type":"session.idle"}"#);
        rings.note_protocol_error_on(TRANSPORT_SSE, "event stream closed");

        let tail = rings.rpc_tail();
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].transport, TRANSPORT_HTTP);
        assert_eq!(tail[0].label, "POST /session/ses_1/prompt_async");
        assert_eq!(tail[1].transport, TRANSPORT_SSE);
        assert_eq!(rings.protocol_errors()[0].transport, TRANSPORT_SSE);
    }

    /// A tool's output is echoed into the SSE ring verbatim, so a
    /// user-configured pattern that the builtins do not know must still be
    /// masked before it reaches the diagnose report.
    #[test]
    fn a_user_configured_pattern_is_redacted_out_of_an_sse_tool_output() {
        crate::adapters::traffic_rings::set_ring_scrub(&[(
            "acme_key".to_owned(),
            "ACME-[0-9]{6}".to_owned(),
        )]);
        let rings = TrafficRings::new(TRANSPORT_HTTP);
        let event = serde_json::json!({
            "type": "message.part.updated",
            "properties": {
                "sessionID": "ses_1",
                "part": {
                    "type": "tool",
                    "state": { "status": "completed", "output": "printenv: ACME-424242" }
                }
            }
        })
        .to_string();
        rings.note_frame(TRANSPORT_SSE, "in", &sse_label(&event), &event);

        let frame = &rings.rpc_tail()[0];
        assert!(!frame.json.contains("ACME-424242"), "{}", frame.json);
        assert!(frame.json.contains("[REDACTED:acme_key"), "{}", frame.json);
        assert_eq!(frame.label, "message.part.updated");

        crate::adapters::traffic_rings::set_ring_scrub(&[]);
    }

    #[test]
    fn sse_status_reports_connection_and_last_event() {
        let sse = SseStatus::default();
        assert!(!sse.connected());
        assert!(sse.last_event_ms().is_none());

        sse.set_connected(true);
        sse.note_event();
        assert!(sse.connected());
        assert!(sse.last_event_ms().is_some_and(|ms| ms > 0));

        sse.set_connected(false);
        assert!(!sse.connected());
        assert!(sse.last_event_ms().is_some(), "a drop must not erase the last event");
    }

    /// End-to-end against a real `opencode` binary: point `CCTUI_OPENCODE_BIN`
    /// at one and run with `--ignored`. Ignored by default — CI images have no
    /// opencode.
    #[tokio::test]
    #[ignore = "requires a real opencode binary (CCTUI_OPENCODE_BIN)"]
    async fn spawns_a_real_server_and_creates_a_session() {
        let Ok(bin) = std::env::var("CCTUI_OPENCODE_BIN") else { return };
        let repo = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let command_id = Uuid::new_v4();

        let params = SpawnParams {
            cfg: OpenCodeConfig {
                bin,
                state_root: state.path().to_path_buf(),
                startup_timeout_ms: 90_000,
                ..OpenCodeConfig::default()
            },
            key: command_id.to_string(),
            cwd: repo.path().display().to_string(),
            env: std::collections::BTreeMap::new(),
            prompt: None,
            name: Some("probe".to_owned()),
            model: Some("fireworks-ai/accounts/fireworks/models/kimi-k3".to_owned()),
            agent: Some(super::super::config::REVIEWER_AGENT.to_owned()),
            attachments: Vec::new(),
            command_id: Some(command_id),
            parent_local_id: None,
            agent_mcp: None,
            preflight: None,
            skill_roots: Vec::new(),
            context: Vec::new(),
            permission_mode: None,
            resume: Vec::new(),
        };
        let live = LiveRegistry::default();
        let handle =
            tokio::spawn(OpenCodeSession::new(params, tx, live.clone(), shutdown.clone()).run());

        let mut started = None;
        let mut acked = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(2);
        while tokio::time::Instant::now() < deadline && !(acked && started.is_some()) {
            match tokio::time::timeout(std::time::Duration::from_mins(2), rx.recv()).await {
                Ok(Some(AdapterEvent::SessionStarted { local_id, .. })) => started = Some(local_id),
                Ok(Some(AdapterEvent::CommandResult { ok, error, .. })) => {
                    assert!(ok, "spawn failed: {error:?}");
                    acked = true;
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        shutdown.cancel();
        let _ = handle.await;

        let local_id = started.expect("no SessionStarted");
        assert!(local_id.starts_with("ses"), "unexpected session id {local_id}");
        assert!(acked, "spawn was never acked");
    }

    #[cfg(unix)]
    fn is_alive(pid: i32) -> bool {
        rustix::process::Pid::from_raw(pid)
            .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_serve_that_never_becomes_healthy_takes_its_process_group_down() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("grandchild.pid");
        let bin = dir.path().join("fake-opencode");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 0.0.0; exit 0; fi\n\
                 sleep 300 &\necho $! > '{}'\nwait\n",
                pidfile.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (mut session, _rx, _client) = test_session(None);
        session.params.cwd = dir.path().to_string_lossy().into_owned();
        session.params.prompt = None;
        session.params.cfg = OpenCodeConfig {
            bin: bin.to_string_lossy().into_owned(),
            state_root: dir.path().join("state"),
            startup_timeout_ms: 500,
            ..OpenCodeConfig::default()
        };

        let err = session.run_inner(None).await.expect_err("an unhealthy serve fails the spawn");
        assert!(err.to_string().contains("did not become healthy"), "{err}");
        let grandchild: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        for _ in 0..50 {
            if !is_alive(grandchild) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("grandchild {grandchild} of a failed spawn is still running");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_serve_takes_down_the_whole_process_tree() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 300 & echo $!; wait")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn().unwrap();

        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let grandchild: i32 = lines.next_line().await.unwrap().unwrap().trim().parse().unwrap();
        assert!(is_alive(grandchild));

        shutdown_serve(&mut child).await;
        for _ in 0..50 {
            if !is_alive(grandchild) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("grandchild {grandchild} survived shutdown_serve");
    }

    /// Answers one HTTP request with `true` and reports its request line.
    async fn one_shot_http() -> (String, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            let request_line = lines.next_line().await.unwrap().unwrap_or_default();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.is_empty() {
                    break;
                }
            }
            let response = concat!(
                "HTTP/1.1 200 OK\r\n",
                "content-type: application/json\r\n",
                "content-length: 4\r\n",
                "connection: close\r\n\r\n",
                "true",
            );
            write.write_all(response.as_bytes()).await.unwrap();
            let _ = seen_tx.send(request_line);
        });
        (base, seen_rx)
    }

    #[tokio::test]
    async fn an_interrupt_aborts_over_http_without_the_driver_loop() {
        let (base, seen) = one_shot_http().await;
        let local_id = format!("ses_{}", Uuid::new_v4().simple());
        let queue = InterruptQueue::default();
        live_interrupts().insert(
            local_id.clone(),
            LiveInterrupt {
                client: Arc::new(OpenCodeClient::new(base, "pw".to_owned())),
                queue: queue.clone(),
            },
        );
        assert!(interrupt_live(&local_id).await);
        let request_line =
            tokio::time::timeout(std::time::Duration::from_secs(5), seen).await.unwrap().unwrap();
        assert!(
            request_line.starts_with(&format!("POST /session/{local_id}/abort ")),
            "{request_line}"
        );
        assert_eq!(queue.try_next().map(|p| p.local_id), Some(local_id.clone()));
        live_interrupts().remove(&local_id);
        assert!(!interrupt_live(&local_id).await, "no live driver, no interrupt");
    }

    #[tokio::test]
    async fn a_queued_interrupt_ends_the_owned_session_like_the_command_path() {
        let (mut session, mut rx, client) = test_session(None);
        assert!(session.on_interrupt(&client, "ses_other".to_owned()).await);
        assert!(!session.on_interrupt(&client, "ses_1".to_owned()).await, "last owned session");
        let ended = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(evt) = rx.recv().await {
                if let AdapterEvent::SessionEnded { local_id, reason } = evt {
                    return (local_id, reason);
                }
            }
            panic!("no SessionEnded");
        })
        .await
        .unwrap();
        assert_eq!(ended.0, "ses_1");
        assert!(matches!(ended.1, EndReason::Killed));
    }

    fn test_session(
        parent_local_id: Option<String>,
    ) -> (OpenCodeSession, mpsc::Receiver<AdapterEvent>, Arc<OpenCodeClient>) {
        let (tx, rx) = mpsc::channel(64);
        let params = SpawnParams {
            cfg: OpenCodeConfig::default(),
            key: "key-1".to_owned(),
            cwd: ".".to_owned(),
            env: std::collections::BTreeMap::new(),
            prompt: Some("review the diff".to_owned()),
            name: None,
            model: None,
            agent: None,
            attachments: Vec::new(),
            command_id: None,
            parent_local_id,
            agent_mcp: None,
            preflight: None,
            skill_roots: Vec::new(),
            context: Vec::new(),
            permission_mode: None,
            resume: Vec::new(),
        };
        let mut session =
            OpenCodeSession::new(params, tx, LiveRegistry::default(), CancellationToken::new());
        session.owned.insert("ses_1".to_owned());
        let client =
            Arc::new(OpenCodeClient::new("http://127.0.0.1:1".to_owned(), "pw".to_owned()));
        (session, rx, client)
    }

    /// opencode has no instruction channel: the memory notice rides
    /// the first turn, above the prompt.
    #[test]
    fn attached_memory_reaches_an_opencode_session_on_its_first_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, _rx, _client) = test_session(None);
        session.params.cwd = dir.path().to_string_lossy().into_owned();
        session.params.key = format!("launch-{}", Uuid::new_v4());
        session.params.context = vec![cctui_proto::api::SessionContextItem {
            kind: "memory".to_owned(),
            name: "house-style".to_owned(),
            title: "House style".to_owned(),
            body: "be terse".to_owned(),
            version: 1,
        }];

        let turn = session.first_turn().expect("a first turn");
        assert!(turn.starts_with("<cctui-session-context>"), "{turn}");
        assert!(turn.contains("context: 1 attached"), "{turn}");
        assert!(turn.contains("House style"), "{turn}");
        assert!(turn.contains("review the diff"), "the prompt survives: {turn}");

        let staged = crate::adapters::uploads::session_dir(&session.params.key).join("context.md");
        assert!(std::fs::read_to_string(&staged).unwrap().contains("be terse"));
        let _ = std::fs::remove_dir_all(staged.parent().unwrap());
    }

    #[test]
    fn a_rule_reaches_an_opencode_session_inline_on_its_first_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, _rx, _client) = test_session(None);
        session.params.cwd = dir.path().to_string_lossy().into_owned();
        session.params.key = format!("launch-{}", Uuid::new_v4());
        session.params.context = vec![cctui_proto::api::SessionContextItem {
            kind: "rule".to_owned(),
            name: "worktrees".to_owned(),
            title: "Worktrees".to_owned(),
            body: "never switch branches".to_owned(),
            version: 1,
        }];

        let turn = session.first_turn().expect("a first turn");
        assert!(turn.starts_with("<cctui-session-context>"), "{turn}");
        assert!(turn.contains("### Worktrees\nnever switch branches"), "{turn}");
        assert!(turn.contains("review the diff"), "the prompt survives: {turn}");
    }

    #[test]
    fn files_attached_at_the_start_are_listed_with_dashes() {
        let (mut session, _rx, _client) = test_session(None);
        session.params.attachments = vec!["/up/a.png".to_owned(), "/up/b c.txt".to_owned()];
        assert_eq!(
            session.first_turn().as_deref(),
            Some("review the diff\n\nAttached files:\n- /up/a.png\n- /up/b c.txt")
        );
    }

    /// A spawn with no context is sent its prompt and nothing else.
    #[test]
    fn a_spawn_without_context_gets_only_its_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, _rx, _client) = test_session(None);
        session.params.cwd = dir.path().to_string_lossy().into_owned();
        assert_eq!(session.first_turn().as_deref(), Some("review the diff"));
        session.params.prompt = None;
        assert_eq!(session.first_turn(), None);
    }

    fn idle() -> OcEvent {
        OcEvent::SessionIdle {
            properties: super::super::events::SessionRef { session_id: "ses_1".to_owned() },
        }
    }

    fn assistant_message() -> OcEvent {
        OcEvent::MessageUpdated {
            properties: super::super::events::MessageUpdated {
                session_id: "ses_1".to_owned(),
                info: super::super::client::MessageInfo {
                    id: "msg_1".to_owned(),
                    role: "assistant".to_owned(),
                    ..Default::default()
                },
            },
        }
    }

    #[tokio::test]
    async fn oneshot_child_ends_on_idle_after_assistant_output() {
        let (mut session, _rx, client) = test_session(Some("parent-1".to_owned()));
        assert!(session.on_event(&client, idle()).await, "idle before output must not end");
        assert!(session.on_event(&client, assistant_message()).await);
        assert!(!session.on_event(&client, idle()).await, "idle after output must end");
    }

    fn degraded_rows() -> Signal {
        let looping = format!("the answer\n{}", "</function>\n".repeat(60));
        let part = serde_json::from_value(serde_json::json!({
            "type": "text", "id": "prt_1", "messageID": "msg_1", "text": looping,
        }))
        .unwrap();
        Signal::Rows(normalize::part_payloads(&part, "assistant"))
    }

    fn idle_details(rx: &mut mpsc::Receiver<AdapterEvent>) -> Vec<Option<String>> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|event| match event {
                AdapterEvent::Status { tempo, detail, .. } if tempo.as_deref() == Some("idle") => {
                    Some(detail)
                }
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_turn_with_runaway_output_ends_degraded_not_plain_idle() {
        let (mut session, mut rx, client) = test_session(None);
        session.turn_end_supported = false;
        assert!(session.on_signal("ses_1", degraded_rows()).await);
        assert!(session.on_event(&client, idle()).await);
        assert_eq!(idle_details(&mut rx), vec![Some(DEGRADED_DETAIL.to_owned())]);

        assert!(session.on_event(&client, idle()).await);
        assert_eq!(idle_details(&mut rx), vec![None], "the next clean turn is not degraded");
    }

    #[tokio::test]
    async fn a_oneshot_child_with_runaway_output_ends_degraded_not_completed() {
        let (mut session, mut rx, client) = test_session(Some("parent-1".to_owned()));
        session.turn_end_supported = false;
        assert!(session.on_signal("ses_1", degraded_rows()).await);
        assert!(session.on_event(&client, assistant_message()).await);
        assert!(!session.on_event(&client, idle()).await);
        let ended = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|event| match event {
                AdapterEvent::SessionEnded { local_id, reason } => Some((local_id, reason)),
                _ => None,
            })
            .expect("a degraded child ends explicitly");
        assert_eq!(ended.0, "ses_1");
        assert_eq!(ended.1, EndReason::Other { detail: DEGRADED_DETAIL.to_owned() });
        assert!(!session.owned.contains("ses_1"), "not ended a second time as completed");
    }

    #[tokio::test]
    async fn interactive_session_stays_up_across_idles() {
        let (mut session, mut rx, client) = test_session(None);
        assert!(session.on_event(&client, assistant_message()).await);
        assert!(session.on_event(&client, idle()).await);
        match rx.recv().await.unwrap() {
            AdapterEvent::Status { tempo, .. } => assert_eq!(tempo.as_deref(), Some("idle")),
            other => panic!("expected Status, got {other:?}"),
        }
    }

    /// `session.idle` is where opencode already knows the turn is over, so it
    /// is where the client-visible signal comes from — ahead of the Status the
    /// same arm sends, which is persisted but never broadcast.
    #[tokio::test]
    async fn idle_reports_a_turn_end_to_a_capable_server() {
        let (mut session, mut rx, client) = test_session(None);
        session.turn_end_supported = true;
        assert!(session.on_event(&client, idle()).await);
        match rx.recv().await.unwrap() {
            AdapterEvent::TurnEnd { local_id, ts } => {
                assert_eq!(local_id, "ses_1");
                assert!(ts.is_some_and(|ts| ts > 0));
            }
            other => panic!("expected a TurnEnd, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn idle_reports_nothing_new_to_a_server_without_the_capability() {
        let (mut session, mut rx, client) = test_session(None);
        session.turn_end_supported = false;
        assert!(session.on_event(&client, idle()).await);
        match rx.recv().await.unwrap() {
            AdapterEvent::Status { tempo, .. } => assert_eq!(tempo.as_deref(), Some("idle")),
            other => panic!("an older server must only see the Status, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn idle_ends_a_followed_childs_turn_even_against_an_older_server() {
        let (mut session, _rx, client) = test_session(None);
        session.turn_end_supported = false;
        let watch = crate::childwatch::global();
        let h = watch.register_bound("ses_1");
        watch.observe(&AdapterEvent::Message {
            local_id: "ses_1".to_owned(),
            payload: serde_json::json!({ "role": "assistant", "text": "the answer" }),
            turn_id: None,
        });
        assert!(session.on_event(&client, idle()).await);
        let snap = h.snapshot().unwrap();
        let crate::childwatch::Assessment::Finished(out) = snap.assess(std::time::Instant::now())
        else {
            panic!("session.idle must end the follow regardless of the wire gate")
        };
        assert_eq!(out.final_text.as_deref(), Some("the answer"));
    }

    #[tokio::test]
    async fn oneshot_child_crashes_on_session_error() {
        let (mut session, mut rx, client) = test_session(Some("parent-1".to_owned()));
        let evt = OcEvent::SessionError {
            properties: super::super::events::SessionErrorProps {
                session_id: Some("ses_1".to_owned()),
                error: Some(serde_json::json!({
                    "name": "ProviderAuthError",
                    "data": { "message": "401 unauthorized" },
                })),
            },
        };
        assert!(!session.on_event(&client, evt).await);
        assert!(!session.owned.contains("ses_1"));
        let mut ended = None;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::SessionEnded { local_id, reason } = evt {
                ended = Some((local_id, reason));
            }
        }
        let (local_id, reason) = ended.expect("no SessionEnded");
        assert_eq!(local_id, "ses_1");
        match reason {
            EndReason::Crashed { detail } => assert!(detail.contains("401")),
            other => panic!("expected Crashed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn interactive_session_survives_a_session_error() {
        let (mut session, _rx, client) = test_session(None);
        let evt = OcEvent::SessionError {
            properties: super::super::events::SessionErrorProps {
                session_id: Some("ses_1".to_owned()),
                error: None,
            },
        };
        assert!(session.on_event(&client, evt).await);
        assert!(session.owned.contains("ses_1"));
    }

    fn ended_events(rx: &mut mpsc::Receiver<AdapterEvent>) -> Vec<(String, EndReason)> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::SessionEnded { local_id, reason } = evt {
                out.push((local_id, reason));
            }
        }
        out
    }

    #[tokio::test]
    async fn kill_aborts_the_turn_and_ends_the_session_as_killed() {
        let (mut session, mut rx, client) = test_session(None);
        session.in_flight = true;
        let stop = session
            .on_command(&client, SessionCommand::Kill { session_id: "ses_1".to_owned() }, None)
            .await;
        assert!(!stop, "killing the last session must stop the driver so serve is reaped");
        assert!(!session.in_flight);
        assert!(session.owned.is_empty());
        let ended = ended_events(&mut rx);
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0].0, "ses_1");
        assert_eq!(ended[0].1, EndReason::Killed);
    }

    #[tokio::test]
    async fn killing_one_of_several_sessions_keeps_the_driver_running() {
        let (mut session, mut rx, client) = test_session(None);
        session.owned.insert("ses_2".to_owned());
        let stop = session
            .on_command(&client, SessionCommand::Kill { session_id: "ses_1".to_owned() }, None)
            .await;
        assert!(stop, "other sessions still live on this serve");
        assert!(!session.owned.contains("ses_1"));
        assert!(session.owned.contains("ses_2"));
        assert_eq!(ended_events(&mut rx), vec![("ses_1".to_owned(), EndReason::Killed)]);
    }

    #[tokio::test]
    async fn a_rejected_prompt_crashes_a_oneshot_child() {
        let (mut session, mut rx, client) = test_session(Some("parent-1".to_owned()));
        let stop = session
            .on_command(
                &client,
                SessionCommand::Prompt {
                    session_id: "ses_1".to_owned(),
                    text: "go".to_owned(),
                    command_id: None,
                },
                None,
            )
            .await;
        assert!(!stop, "an unreachable serve must end the child, not hang it");
        assert!(!session.in_flight);
        let ended = ended_events(&mut rx);
        assert_eq!(ended.len(), 1, "{ended:?}");
        match &ended[0].1 {
            EndReason::Crashed { detail } => {
                assert!(detail.contains("prompt rejected"), "{detail}");
            }
            other => panic!("expected Crashed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_rejected_prompt_reports_an_error_without_killing_an_interactive_session() {
        let (mut session, mut rx, client) = test_session(None);
        let stop = session
            .on_command(
                &client,
                SessionCommand::Prompt {
                    session_id: "ses_1".to_owned(),
                    text: "go".to_owned(),
                    command_id: None,
                },
                None,
            )
            .await;
        assert!(stop);
        assert!(session.owned.contains("ses_1"));
        assert!(ended_events(&mut rx).is_empty(), "an interactive session must survive");
    }

    #[tokio::test]
    async fn a_command_still_buffered_when_the_session_ends_is_acked_as_failed() {
        let (mut session, mut rx, _client) = test_session(None);
        let command_id = Uuid::new_v4();
        session
            .commands_tx
            .send(SessionCommand::Prompt {
                session_id: "ses_1".to_owned(),
                text: "go".to_owned(),
                command_id: Some(command_id),
            })
            .await
            .unwrap();
        session
            .commands_tx
            .send(SessionCommand::Kill { session_id: "ses_1".to_owned() })
            .await
            .unwrap();
        session.fail_buffered_commands().await;
        let mut acks = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::CommandResult { command_id: cid, ok, .. } = evt {
                acks.push((cid, ok));
            }
        }
        assert_eq!(acks, vec![(command_id, false)], "only correlated commands are answered");
    }

    #[test]
    fn command_id_is_read_from_every_correlated_variant() {
        let cid = Uuid::new_v4();
        assert_eq!(
            SessionCommand::Prompt {
                session_id: String::new(),
                text: String::new(),
                command_id: Some(cid),
            }
            .command_id(),
            Some(cid)
        );
        assert_eq!(
            SessionCommand::Fork {
                parent: String::new(),
                prompt: None,
                name: None,
                command_id: Some(cid),
            }
            .command_id(),
            Some(cid)
        );
        assert_eq!(SessionCommand::Kill { session_id: String::new() }.command_id(), None);
    }

    #[tokio::test]
    async fn a_rejected_prompt_acks_its_command_id_as_failed() {
        let (mut session, mut rx, client) = test_session(None);
        let command_id = Uuid::new_v4();
        session
            .on_command(
                &client,
                SessionCommand::Prompt {
                    session_id: "ses_1".to_owned(),
                    text: "go".to_owned(),
                    command_id: Some(command_id),
                },
                None,
            )
            .await;
        let mut ack = None;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::CommandResult { command_id: cid, ok, error } = evt {
                assert_eq!(cid, command_id);
                ack = Some((ok, error));
            }
        }
        let (ok, error) = ack.expect("a send must report an outcome, not stay unconfirmed");
        assert!(!ok);
        assert!(error.is_some_and(|e| e.contains("rejected")), "expected the rejection detail");
    }

    #[tokio::test]
    async fn a_rejected_prompt_surfaces_an_error_message_and_status() {
        let (mut session, mut rx, client) = test_session(None);
        assert!(session.prompt(&client, "ses_1", "go", None).await.is_some());
        let mut saw_message = false;
        let mut saw_status = false;
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::Message { payload, .. } => {
                    saw_message |=
                        payload["text"].as_str().unwrap_or_default().contains("rejected");
                }
                AdapterEvent::Status { tempo, .. } => {
                    saw_status |= tempo.as_deref() == Some("error");
                }
                _ => {}
            }
        }
        assert!(saw_message, "the failure must reach the transcript");
        assert!(saw_status, "the failure must flip the session status to error");
    }

    fn gap_snapshot(_method: &str, path: &str) -> crate::adapters::opencode::fake_serve::Reply {
        use crate::adapters::opencode::fake_serve::Reply;
        if path != "/session/ses_1/message" {
            return Reply::status(404);
        }
        Reply::json(
            r#"[{"info":{"id":"msg_u","role":"user","time":{"created":1}},
                 "parts":[{"type":"text","id":"prt_u","messageID":"msg_u","text":"go"}]},
                {"info":{"id":"msg_a","role":"assistant","time":{"created":1,"completed":2},"finish":"stop"},
                 "parts":[{"type":"text","id":"prt_a","messageID":"msg_a","text":"answered in the gap","time":{"start":1,"end":2}}]}]"#,
        )
    }

    #[tokio::test]
    async fn a_reconnect_replays_the_gap_and_settles_a_turn_that_ended_in_it() {
        let (base, _log) = crate::adapters::opencode::fake_serve::serve(gap_snapshot).await;
        let (mut session, mut rx, _) = test_session(None);
        let client = OpenCodeClient::new(base, "pw".to_owned());
        session.in_flight = true;
        assert!(session.on_resync(&client).await);
        assert!(!session.in_flight, "the turn that ended during the gap is closed");
        let mut texts = Vec::new();
        let mut idle = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                AdapterEvent::Message { payload, .. } => {
                    texts.push(payload["text"].as_str().unwrap_or_default().to_owned());
                }
                AdapterEvent::Status { tempo, .. } => idle |= tempo.as_deref() == Some("idle"),
                _ => {}
            }
        }
        assert_eq!(texts, vec!["go", "answered in the gap"]);
        assert!(idle);
    }

    #[tokio::test]
    async fn a_oneshot_child_whose_turn_ended_during_the_gap_ends_on_reconnect() {
        let (base, _log) = crate::adapters::opencode::fake_serve::serve(gap_snapshot).await;
        let (mut session, _rx, _) = test_session(Some("parent-1".to_owned()));
        let client = OpenCodeClient::new(base, "pw".to_owned());
        session.in_flight = true;
        assert!(!session.on_resync(&client).await);
    }

    /// A command that prints nothing for minutes leaves only heartbeats on the
    /// stream, and they must hold off the stall watchdog.
    #[tokio::test]
    async fn a_heartbeat_comment_counts_as_a_live_stream() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = sock.read(&mut request).await.unwrap();
            sock.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n: heartbeat\n\n",
            )
            .await
            .unwrap();
            sock
        });
        let (tx, mut rx) = mpsc::channel(4);
        let pump = tokio::spawn(pump_sse(
            Arc::new(OpenCodeClient::new(base, "pw".to_owned())),
            tx,
            CancellationToken::new(),
            Arc::new(SseStatus::default()),
            false,
        ));
        let first = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
            .await
            .expect("the heartbeat reaches the driver");
        assert!(matches!(first, Some(Pumped::Alive)));
        pump.abort();
        drop(server.await);
    }

    #[tokio::test]
    async fn a_stalled_stream_reattaches_once_then_crashes_every_session() {
        let (mut session, mut rx, client) = test_session(None);
        session.owned.insert("ses_2".to_owned());
        session.in_flight = true;

        assert_eq!(session.on_stall(&client, false).await, Stall::Reattach);
        assert!(ended_events(&mut rx).is_empty(), "the first stall only reattaches");

        assert_eq!(session.on_stall(&client, true).await, Stall::Crashed);
        assert!(!session.in_flight);
        assert!(session.owned.is_empty());
        let mut ended = ended_events(&mut rx);
        ended.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(ended.len(), 2, "{ended:?}");
        for (local_id, reason) in ended {
            match reason {
                EndReason::Crashed { detail } => {
                    assert!(detail.contains("went silent"), "{local_id}: {detail}");
                }
                other => panic!("{local_id}: expected Crashed, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_turn_is_only_in_flight_between_the_prompt_and_idle() {
        let (mut session, _rx, client) = test_session(None);
        assert!(!session.in_flight);
        session.in_flight = true;
        assert!(session.on_event(&client, assistant_message()).await);
        assert!(session.in_flight, "assistant output does not end the turn");
        assert!(session.on_event(&client, idle()).await);
        assert!(!session.in_flight, "idle ends the turn — the watchdog must stand down");
    }

    #[tokio::test]
    async fn a_turn_in_flight_holds_the_daemon_update() {
        let (mut session, _rx, client) = test_session(None);
        session.hold_update();
        assert!(session.busy.is_none());
        session.in_flight = true;
        session.hold_update();
        assert!(session.busy.is_some());
        assert!(session.on_event(&client, idle()).await);
        session.hold_update();
        assert!(session.busy.is_none());
    }

    #[tokio::test]
    async fn a_driver_that_fails_after_registering_reports_crashed_not_completed() {
        let (tx, mut rx) = mpsc::channel(64);
        let mut params = SpawnParams {
            cfg: OpenCodeConfig::default(),
            key: "key-1".to_owned(),
            cwd: "/definitely/not/a/directory".to_owned(),
            env: std::collections::BTreeMap::new(),
            prompt: None,
            name: None,
            model: None,
            agent: None,
            attachments: Vec::new(),
            command_id: None,
            parent_local_id: Some("parent-1".to_owned()),
            agent_mcp: None,
            preflight: None,
            skill_roots: Vec::new(),
            context: Vec::new(),
            permission_mode: None,
            resume: Vec::new(),
        };
        params.cfg.bin = "/definitely/not/a/binary".to_owned();
        let mut session =
            OpenCodeSession::new(params, tx, LiveRegistry::default(), CancellationToken::new());
        session.owned.insert("ses_1".to_owned());
        session.run().await;
        let ended = ended_events(&mut rx);
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert!(matches!(ended[0].1, EndReason::Crashed { .. }), "{:?}", ended[0].1);
    }

    #[test]
    fn a_serve_older_than_the_installed_cli_is_reported_once_per_pair() {
        let mut gate = crate::adapters::version_gate::VersionGate::default();
        let now = std::time::Instant::now();
        assert_eq!(version_drift(&mut gate, "1.18.7", Some("1.18.7\n"), false, now), None);
        assert_eq!(version_drift(&mut gate, "1.18.7", None, false, now), None);
        assert_eq!(
            version_drift(&mut gate, "1.18.7", Some("1.19.0\n"), false, now),
            Some(("1.18.7".to_owned(), "1.19.0".to_owned()))
        );
        assert_eq!(version_drift(&mut gate, "1.18.7", Some("1.19.0\n"), true, now), None);
        assert_eq!(
            version_drift(&mut gate, "1.18.7", Some("1.19.1\n"), true, now),
            Some(("1.18.7".to_owned(), "1.19.1".to_owned()))
        );
    }

    #[tokio::test]
    async fn a_session_that_never_reported_a_server_version_is_not_probed() {
        let (mut session, _rx, _client) = test_session(None);
        session.check_version().await;
        assert!(session.version_gate.due(std::time::Instant::now()), "no probe consumed the slot");
    }

    #[test]
    fn the_stall_detail_names_the_inactivity_window() {
        let detail = stalled_detail();
        assert!(detail.contains(&STREAM_INACTIVITY.as_secs().to_string()), "{detail}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_daemon_reexec_leaves_no_opencode_serve_behind() {
        let (mut session, _rx, _client) = test_session(None);
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 300 & echo $$; wait")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn().unwrap();
        let pgid = i32::try_from(child.id().unwrap()).unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let _ = lines.next_line().await.unwrap();
        assert!(group_alive(pgid));

        let stream = tokio::spawn(std::future::pending::<()>());
        session.on_reexec(&stream, &mut child).await;

        assert!(!group_alive(pgid), "the re-exec must not orphan a live serve tree");
        assert!(
            stream.await.unwrap_err().is_cancelled(),
            "the SSE pump must not outlive the re-exec"
        );
    }

    fn recorded(key: &str, started_at_ms: u64) -> persist::Record {
        persist::Record {
            key: key.to_owned(),
            cwd: "/repo".to_owned(),
            agent: None,
            model: None,
            permission_mode: None,
            parent_local_id: None,
            account_bound: false,
            started_at_ms,
        }
    }

    fn temp_store() -> (tempfile::TempDir, std::path::PathBuf, Arc<SessionStore>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode-sessions.json");
        let store = Arc::new(SessionStore::at(path.clone()));
        (dir, path, store)
    }

    /// Serves `GET /session/{known}/message` with an empty transcript and
    /// answers everything else 404, like a serve that lost the session.
    async fn serve_knowing(known: &'static str) -> String {
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut lines = BufReader::new(read).lines();
                    let request_line = lines.next_line().await.unwrap().unwrap_or_default();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if line.is_empty() {
                            break;
                        }
                    }
                    let hit = request_line.starts_with(&format!("GET /session/{known}/message "));
                    let response = if hit {
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                         content-length: 2\r\nconnection: close\r\n\r\n[]"
                    } else {
                        "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    };
                    let _ = write.write_all(response.as_bytes()).await;
                });
            }
        });
        base
    }

    #[tokio::test]
    async fn a_registered_session_is_recorded_and_a_kill_forgets_it() {
        let (_dir, path, store) = temp_store();
        let (session, _rx, client) = test_session(None);
        let mut session = session.with_store(Arc::clone(&store));
        session.params.permission_mode = Some(cctui_proto::adapter::PermissionMode::Yolo);
        session.register("ses_1", None, Some("/repo".to_owned())).await;

        let on_disk = persist::load_from(&path);
        let record = on_disk.get("ses_1").expect("a live session must be recorded");
        assert_eq!(record.key, "key-1");
        assert_eq!(record.cwd, "/repo");
        assert_eq!(record.permission_mode, Some(cctui_proto::adapter::PermissionMode::Yolo));

        session
            .on_command(&client, SessionCommand::Kill { session_id: "ses_1".to_owned() }, None)
            .await;
        assert!(persist::load_from(&path).is_empty(), "a killed session must not be restored");
    }

    #[tokio::test]
    async fn a_oneshot_child_is_never_recorded() {
        let (_dir, path, store) = temp_store();
        let (session, _rx, _client) = test_session(Some("parent-1".to_owned()));
        let mut session = session.with_store(store);
        session.register("ses_child", Some("parent-1".to_owned()), Some("/repo".to_owned())).await;
        assert!(persist::load_from(&path).is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_reexec_keeps_the_session_recorded_for_the_next_process() {
        let (_dir, path, store) = temp_store();
        let (session, _rx, _client) = test_session(None);
        let mut session = session.with_store(store);
        session.register("ses_1", None, Some("/repo".to_owned())).await;

        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 300")
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let stream = tokio::spawn(std::future::pending::<()>());
        session.on_reexec(&stream, &mut child).await;

        assert!(session.reexeced, "run() must not report the session ended");
        assert!(persist::load_from(&path).contains_key("ses_1"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_update_tells_only_the_sessions_at_work() {
        let (mut session, mut rx, _client) = test_session(None);
        session.owned = HashSet::from(["ses_1".to_owned(), "ses_child".to_owned()]);
        session.on_signal("ses_1", Signal::AssistantActive).await;
        session.on_signal("ses_child", Signal::AssistantActive).await;
        session.on_signal("ses_child", Signal::TurnEnded).await;
        session.in_flight = true;
        while rx.try_recv().is_ok() {}
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 300")
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let stream = tokio::spawn(std::future::pending::<()>());
        session.on_reexec(&stream, &mut child).await;
        let mut failed = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let AdapterEvent::Status { local_id, .. } = event {
                failed.push(local_id);
            }
        }
        assert_eq!(failed, ["ses_1"]);
    }

    #[tokio::test]
    async fn reattach_restores_live_sessions_and_ends_lost_ones() {
        let (_dir, path, store) = temp_store();
        store.upsert("ses_live", recorded("key-1", 1_784_143_530_428));
        store.upsert("ses_gone", recorded("key-1", 1_784_143_530_429));
        let (session, mut rx, _client) = test_session(None);
        let mut session = session.with_store(store);
        session.owned.clear();
        session.params.resume = vec![
            ("ses_live".to_owned(), recorded("key-1", 1_784_143_530_428)),
            ("ses_gone".to_owned(), recorded("key-1", 1_784_143_530_429)),
        ];
        let client = OpenCodeClient::new(serve_knowing("ses_live").await, "pw".to_owned());

        session.reattach(&client, None).await;

        assert!(session.owned.contains("ses_live"));
        assert!(!session.owned.contains("ses_gone"));
        assert!(session.live.lock().await.contains_key("ses_live"));
        let mut started = None;
        let mut ended = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::SessionStarted { local_id, meta } => started = Some((local_id, meta)),
                AdapterEvent::SessionEnded { local_id, reason } => ended.push((local_id, reason)),
                _ => {}
            }
        }
        let (local_id, meta) = started.expect("the surviving session must be announced");
        assert_eq!(local_id, "ses_live");
        assert_eq!(
            meta.extra["started_at_ms"], 1_784_143_530_428_u64,
            "a restored session keeps its original start time"
        );
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0].0, "ses_gone");
        assert!(matches!(ended[0].1, EndReason::Crashed { .. }));
        let on_disk = persist::load_from(&path);
        assert!(on_disk.contains_key("ses_live"));
        assert!(!on_disk.contains_key("ses_gone"), "a lost session must not be retried forever");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_serve_leaves_no_live_process_group() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 300 & sleep 300 & echo $$; wait")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn().unwrap();
        let pgid = i32::try_from(child.id().unwrap()).unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let _ = lines.next_line().await.unwrap();
        assert!(group_alive(pgid));

        shutdown_serve(&mut child).await;
        assert!(!group_alive(pgid), "process group {pgid} outlived shutdown_serve");
    }

    #[test]
    fn status_mirrors_tempo_into_state() {
        match status("ses_1", Some("idle".to_owned()), None, None) {
            AdapterEvent::Status { local_id, tempo, state, name, .. } => {
                assert_eq!(local_id, "ses_1");
                assert_eq!(tempo.as_deref(), Some("idle"));
                assert_eq!(state.as_deref(), Some("idle"));
                assert!(name.is_none());
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }

    fn v2_event(raw: &str) -> v2::events::Event {
        v2::events::Event::decode(raw).unwrap()
    }

    fn v2_bare(kind: &str) -> v2::events::Event {
        v2_event(&format!(r#"{{"type":"{kind}","data":{{"sessionID":"ses_1"}}}}"#))
    }

    const V2_STEP: &str = r#"{"type":"session.step.started",
        "data":{"sessionID":"ses_1","assistantMessageID":"msg_1"}}"#;

    #[tokio::test]
    async fn a_v2_execution_end_closes_the_turn() {
        let (mut session, mut rx, _client) = test_session(None);
        session.in_flight = true;
        assert!(session.on_v2_event(v2_bare("session.execution.succeeded")).await);
        assert!(!session.in_flight, "the watchdog must stand down");
        let mut saw_idle = false;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::Status { tempo, .. } = evt {
                saw_idle |= tempo.as_deref() == Some("idle");
            }
        }
        assert!(saw_idle);
    }

    #[tokio::test]
    async fn a_v2_oneshot_child_ends_when_its_execution_ends_after_output() {
        let (mut session, _rx, _client) = test_session(Some("parent-1".to_owned()));
        assert!(session.on_v2_event(v2_bare("session.execution.succeeded")).await, "no output yet");
        assert!(session.on_v2_event(v2_event(V2_STEP)).await);
        assert!(!session.on_v2_event(v2_bare("session.execution.interrupted")).await);
    }

    #[tokio::test]
    async fn a_v2_provider_failure_crashes_a_oneshot_child() {
        let (mut session, mut rx, _client) = test_session(Some("parent-1".to_owned()));
        let failed = r#"{"type":"session.execution.failed","data":{"sessionID":"ses_1",
            "error":{"type":"provider.invalid-request","message":"model not found: mock","status":400}}}"#;
        assert!(!session.on_v2_event(v2_event(failed)).await);
        let ended = ended_events(&mut rx);
        match &ended[..] {
            [(local_id, EndReason::Crashed { detail })] => {
                assert_eq!(local_id, "ses_1");
                assert!(detail.contains("model not found: mock"), "{detail}");
            }
            other => panic!("expected one crash, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_v2_retry_keeps_the_turn_in_flight_and_says_why() {
        let (mut session, mut rx, _client) = test_session(None);
        session.in_flight = true;
        let retry = r#"{"type":"session.retry.scheduled","data":{"sessionID":"ses_1","attempt":3,
            "at":1,"error":{"type":"provider.transport","message":"ConnectionRefused"}}}"#;
        assert!(session.on_v2_event(v2_event(retry)).await);
        assert!(session.in_flight);
        match rx.try_recv().unwrap() {
            AdapterEvent::Status { tempo, detail, .. } => {
                assert_eq!(tempo.as_deref(), Some("working"));
                assert_eq!(
                    detail.as_deref(),
                    Some("provider retry 3: provider.transport: ConnectionRefused")
                );
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_v2_permission_ask_is_pending_until_its_reply() {
        let (mut session, mut rx, _client) = test_session(None);
        let ask = r#"{"type":"permission.asked","data":{"id":"per_1","sessionID":"ses_1",
            "action":"shell","resources":["ls -la"],"save":["ls *"],
            "source":{"type":"tool","messageID":"msg_1","id":"call_1"}}}"#;
        let replied = r#"{"type":"permission.replied",
            "data":{"sessionID":"ses_1","requestID":"per_1","reply":"once"}}"#;
        assert!(session.on_v2_event(v2_event(ask)).await);
        let key = ("ses_1".to_owned(), "per_1".to_owned());
        match rx.try_recv().unwrap() {
            AdapterEvent::PermissionRequest { request_id, tool, input, .. } => {
                assert_eq!(session.pending_permissions.get(&key), Some(&request_id));
                assert_eq!(tool, "shell");
                assert_eq!(input["resources"][0], "ls -la");
            }
            other => panic!("expected PermissionRequest, got {other:?}"),
        }
        assert!(session.on_v2_event(v2_event(replied)).await);
        assert!(session.pending_permissions.is_empty());
    }

    #[tokio::test]
    async fn a_v2_event_for_a_session_this_driver_does_not_own_is_ignored() {
        let (mut session, mut rx, _client) = test_session(Some("parent-1".to_owned()));
        let other = r#"{"type":"session.execution.failed","data":{"sessionID":"ses_other"}}"#;
        assert!(session.on_v2_event(v2_event(other)).await);
        assert!(rx.try_recv().is_err());
    }

    fn v2_history(_method: &str, path: &str) -> crate::adapters::opencode::fake_serve::Reply {
        use crate::adapters::opencode::fake_serve::Reply;
        if path != "/api/session/ses_1/message?order=asc" {
            return Reply::status(404);
        }
        Reply::json(include_str!("fixtures/v2_history.json"))
    }

    async fn v2_client() -> OpenCodeClient {
        let (base, _log) = crate::adapters::opencode::fake_serve::serve(v2_history).await;
        let mut client = OpenCodeClient::new(base, "pw");
        client.set_generation(Generation::V2);
        client
    }

    /// Transcript rows as `text` / `call <id>` / `result <output>`, plus the
    /// count of idle statuses and turn ends.
    fn drain_v2(rx: &mut mpsc::Receiver<AdapterEvent>) -> (Vec<String>, usize, usize) {
        let (mut rows, mut idles, mut turn_ends) = (Vec::new(), 0, 0);
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::Message { payload, .. } => {
                    rows.push(payload["text"].as_str().unwrap_or_default().to_owned());
                }
                AdapterEvent::ToolUse { payload, .. } if payload["type"] == "tool_call" => {
                    rows.push(format!("call {}", payload["tool_use_id"].as_str().unwrap()));
                }
                AdapterEvent::ToolUse { payload, .. } => {
                    rows.push(format!("result {}", payload["content"].as_str().unwrap()));
                }
                AdapterEvent::Status { tempo, .. } if tempo.as_deref() == Some("idle") => {
                    idles += 1;
                }
                AdapterEvent::TurnEnd { .. } => turn_ends += 1,
                _ => {}
            }
        }
        (rows, idles, turn_ends)
    }

    const V2_BEFORE_DROP: [&str; 4] = [
        r#"{"type":"session.execution.started","data":{"sessionID":"ses_1"}}"#,
        r#"{"type":"session.step.started","data":{"sessionID":"ses_1","assistantMessageID":"msg_h1a"}}"#,
        r#"{"type":"session.text.ended","data":{"sessionID":"ses_1","assistantMessageID":"msg_h1a",
            "ordinal":0,"text":"Listing the files."}}"#,
        r#"{"type":"session.tool.called","data":{"sessionID":"ses_1","assistantMessageID":"msg_h1a",
            "id":"call_1","name":"shell","input":{"command":"ls -la"}}}"#,
    ];

    #[tokio::test]
    async fn a_v2_reconnect_recovers_the_gaps_text_and_tool_output_exactly_once() {
        let client = v2_client().await;
        let (mut session, mut rx, _) = test_session(None);
        session.in_flight = true;
        for raw in V2_BEFORE_DROP {
            assert!(session.on_v2_event(v2_event(raw)).await, "{raw}");
        }
        let (before, _, _) = drain_v2(&mut rx);
        assert_eq!(before, vec!["Listing the files."]);

        assert!(session.on_resync(&client).await);
        assert!(session.on_resync(&client).await, "a second reconnect over the same history");
        let late = [
            r#"{"type":"session.tool.success","data":{"sessionID":"ses_1","id":"call_1",
                "content":[{"type":"text","text":"total 8\nREADME.md\n"}]}}"#,
            r#"{"type":"session.text.ended","data":{"sessionID":"ses_1",
                "assistantMessageID":"msg_h1b","ordinal":0,"text":"All done."}}"#,
        ];
        for raw in late {
            assert!(session.on_v2_event(v2_event(raw)).await, "{raw}");
        }
        let (after, idles, _) = drain_v2(&mut rx);
        assert_eq!(
            after,
            vec![
                "call call_1",
                "result total 8\nREADME.md\n",
                "The listing is short.",
                "All done."
            ]
        );
        assert_eq!(idles, 1, "the turn that ended in the gap is closed once");
        assert!(!session.in_flight);
    }

    #[tokio::test]
    async fn a_v2_idle_on_the_new_stream_before_the_history_read_ends_the_turn_once() {
        let client = v2_client().await;
        let (mut session, mut rx, _) = test_session(None);
        session.turn_end_supported = true;
        session.in_flight = true;
        for raw in V2_BEFORE_DROP {
            assert!(session.on_v2_event(v2_event(raw)).await, "{raw}");
        }
        assert!(session.on_resync(&client).await);
        assert!(session.on_v2_event(v2_bare("session.execution.succeeded")).await);
        let (_, idles, turn_ends) = drain_v2(&mut rx);
        assert_eq!((idles, turn_ends), (1, 1));

        session.in_flight = true;
        assert!(session.on_v2_event(v2_bare("session.execution.started")).await);
        assert!(session.on_v2_event(v2_bare("session.execution.succeeded")).await);
        let (_, idles, turn_ends) = drain_v2(&mut rx);
        assert_eq!((idles, turn_ends), (1, 1), "the next turn still ends");
    }

    #[tokio::test]
    async fn the_recorded_v2_stream_drives_an_interactive_session() {
        let (mut session, mut rx, _client) = test_session(None);
        session.owned = HashSet::from(["ses_ecd86c6adffeSeDX15STTLCF8s".to_owned()]);
        session.in_flight = true;
        for raw in SseDecoder::new().push(include_str!("fixtures/v2_events.sse")) {
            assert!(session.on_v2_event(v2_event(&raw)).await, "{raw}");
        }
        assert!(!session.in_flight);
        assert!(session.saw_assistant);
        assert!(session.pending_permissions.is_empty());

        let (mut users, mut tools, mut usage, mut idles, mut errors) = (0, 0, 0, 0, 0);
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::Message { payload, .. } if payload["role"] == "user" => users += 1,
                AdapterEvent::Message { payload, .. } => {
                    errors += usize::from(
                        payload["text"].as_str().unwrap_or_default().contains("model not found"),
                    );
                }
                AdapterEvent::ToolUse { .. } => tools += 1,
                AdapterEvent::TokenUsage { .. } => usage += 1,
                AdapterEvent::Status { tempo, .. } if tempo.as_deref() == Some("idle") => {
                    idles += 1;
                }
                _ => {}
            }
        }
        assert_eq!((users, tools, usage, idles, errors), (3, 2, 2, 3, 1));
    }
}
