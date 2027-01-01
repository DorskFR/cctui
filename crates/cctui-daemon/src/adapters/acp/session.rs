//! One task per ACP session: the agent process, its protocol connection and
//! the turn in flight.
//!
//! Commands arrive on a channel the pump owns; agent traffic arrives on the
//! connection's inbox. A `session/prompt` only answers when the turn ends, so
//! it runs on its own task and the loop stays free for interrupts,
//! permission answers and kills.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use cctui_proto::adapter::{AdapterEvent, EndReason, PermissionMode, SessionMeta};
use cctui_proto::diagnose::{TrafficError, TrafficFrame, TrafficStderrLine};
use serde_json::Value;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::connection::{AcpConnection, Incoming, RpcError};
use super::modes::ModeApply;
use super::normalize::{self, Coalescer, Out};
use super::persist::{self, SessionStore};
use super::process::Launch;
use super::protocol::{self, InitInfo, NewSession, PromptOutcome, TurnUsage};
use super::rows::AgentRow;
use crate::adapters::agent_mcp::AgentMcp;
use crate::adapters::degenerate::DEGRADED_DETAIL;
use crate::adapters::traffic_rings::TrafficRings;
use crate::adapters::{StatusFields, command_result};

const RPC_TIMEOUT: Duration = Duration::from_mins(1);
/// `session/new` may trigger an interactive login flow on some agents.
const NEW_SESSION_TIMEOUT: Duration = Duration::from_mins(2);
/// A turn has no upper bound of its own; this only catches a dead agent.
const TURN_TIMEOUT: Duration = Duration::from_hours(6);

pub type LiveRegistry = Arc<Mutex<HashMap<String, LiveSession>>>;

pub struct LiveSession {
    pub commands: mpsc::Sender<SessionCommand>,
    pub meta: SessionMeta,
}

#[derive(Debug)]
pub enum SessionCommand {
    Prompt {
        text: String,
        ask_picks: Option<Vec<Vec<usize>>>,
        command_id: Option<Uuid>,
        turn_id: Option<Uuid>,
    },
    Interrupt {
        command_id: Option<Uuid>,
    },
    Kill,
    Permission {
        request_id: String,
        allow: bool,
        option_id: Option<String>,
    },
    SetModel {
        model: Option<String>,
        effort: Option<String>,
        command_id: Option<Uuid>,
    },
    Diagnose {
        reply: mpsc::Sender<Snapshot>,
    },
}

impl SessionCommand {
    const fn command_id(&self) -> Option<Uuid> {
        match self {
            Self::Prompt { command_id, .. }
            | Self::Interrupt { command_id }
            | Self::SetModel { command_id, .. } => *command_id,
            Self::Kill | Self::Permission { .. } | Self::Diagnose { .. } => None,
        }
    }
}

/// What the diagnose report and the live view read off a session.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub agent_pid: Option<u32>,
    pub init: InitInfo,
    pub init_raw: Value,
    pub acp_session_id: Option<String>,
    pub in_flight: bool,
    pub current_mode: Option<String>,
    pub available_modes: Vec<String>,
    pub model: Option<String>,
    pub pending_permissions: Vec<String>,
    pub last_cost_usd: Option<f64>,
    pub protocol_errors: Vec<TrafficError>,
    pub stderr_tail: Vec<TrafficStderrLine>,
    pub rpc_tail: Vec<TrafficFrame>,
}

pub struct SpawnParams {
    pub row: &'static AgentRow,
    pub bin: String,
    /// The server's pre-minted id; the launch key uploads and aliases hang on.
    pub key: String,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub prompt: Option<String>,
    pub name: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `None` leaves the agent on its own default mode.
    pub permission_mode: Option<PermissionMode>,
    /// Nobody knows the session's mode: an agent that cannot take this one
    /// still starts.
    pub mode_assumed: bool,
    pub attachments: Vec<String>,
    pub command_id: Option<Uuid>,
    pub parent_local_id: Option<String>,
    /// The `CctuiAgent` relay declared in `mcpServers`, when the session may spawn.
    pub agent_mcp: Option<AgentMcp>,
    pub preflight: Option<crate::preflight::Preflight>,
    pub context: Vec<cctui_proto::api::SessionContextItem>,
    pub resume: Option<Resume>,
    /// Held until the session is live or gone, so a second restore of the
    /// same id is refused meanwhile.
    pub claim: Option<RestoreClaim>,
}

pub type Restoring = Arc<std::sync::Mutex<std::collections::HashSet<String>>>;

/// One in-flight restore of a session id; released on drop.
pub struct RestoreClaim {
    restoring: Restoring,
    local_id: String,
}

impl RestoreClaim {
    /// `None` while another restore of `local_id` holds it.
    #[must_use]
    pub fn take(restoring: &Restoring, local_id: &str) -> Option<Self> {
        let fresh = restoring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(local_id.to_owned());
        fresh.then(|| Self { restoring: Arc::clone(restoring), local_id: local_id.to_owned() })
    }
}

impl Drop for RestoreClaim {
    fn drop(&mut self) {
        self.restoring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.local_id);
    }
}

/// An agent session a previous daemon process started, to re-attach instead
/// of creating a new one.
#[derive(Debug, Clone)]
pub struct Resume {
    pub session_id: String,
    pub started_at_ms: u64,
}

struct Turn {
    turn_id: Option<Uuid>,
    /// Runaway output was elided from this turn.
    degraded: bool,
}

struct Pending {
    tool_call_id: Option<String>,
    options: Vec<protocol::PermissionOption>,
    reply: tokio::sync::oneshot::Sender<Value>,
}

struct PendingForm {
    form: super::elicitation::Form,
    reply: tokio::sync::oneshot::Sender<Value>,
}

pub struct AcpSession {
    params: SpawnParams,
    events: mpsc::Sender<AdapterEvent>,
    live: LiveRegistry,
    shutdown: CancellationToken,
    reexec: CancellationToken,
    store: Arc<SessionStore>,
    rings: Arc<TrafficRings>,
    commands_tx: mpsc::Sender<SessionCommand>,
    commands_rx: mpsc::Receiver<SessionCommand>,
    inbox_rx: mpsc::UnboundedReceiver<Incoming>,
    inbox_tx: mpsc::UnboundedSender<Incoming>,
    connection: Option<AcpConnection>,
    init: InitInfo,
    init_raw: Value,
    session: Option<NewSession>,
    local_id: Option<String>,
    coalescer: Coalescer,
    turn: Option<Turn>,
    turn_task: Option<tokio::task::JoinHandle<anyhow::Result<Value>>>,
    turns: u64,
    /// Prompts for the next turns, already answered.
    queued: VecDeque<(String, Option<Uuid>)>,
    pending: HashMap<String, Pending>,
    form: Option<PendingForm>,
    current_mode: Option<String>,
    model: Option<String>,
    /// The effort last reported to the server.
    effort: Option<String>,
    catalog: super::catalog::Catalog,
    quota: Option<(u64, u64)>,
    context_usage: Option<(u64, Option<f64>)>,
    last_cost_usd: Option<f64>,
    turn_end_supported: bool,
    ending: bool,
    /// Ends after its first turn: a dispatched worker's one prompt.
    oneshot: bool,
    guard: Option<super::guard::Guard>,
}

impl AcpSession {
    #[must_use]
    pub fn new(
        params: SpawnParams,
        events: mpsc::Sender<AdapterEvent>,
        live: LiveRegistry,
        shutdown: CancellationToken,
    ) -> Self {
        let (commands_tx, commands_rx) = mpsc::channel(32);
        let (inbox_tx, inbox_rx) = mpsc::unbounded_channel();
        let guard = super::guard::Guard::resolve(&params.env);
        Self {
            params,
            events,
            live,
            shutdown,
            reexec: crate::selfupdate::reexec_prep(),
            store: persist::global(),
            rings: Arc::new(TrafficRings::default()),
            commands_tx,
            commands_rx,
            inbox_rx,
            inbox_tx,
            connection: None,
            init: InitInfo::default(),
            init_raw: Value::Null,
            session: None,
            local_id: None,
            coalescer: Coalescer::default(),
            turn: None,
            turn_task: None,
            turns: 0,
            queued: VecDeque::new(),
            pending: HashMap::new(),
            form: None,
            current_mode: None,
            model: None,
            effort: None,
            catalog: super::catalog::Catalog::default(),
            quota: None,
            context_usage: None,
            last_cost_usd: None,
            turn_end_supported: crate::adapters::turn_end::supported(),
            ending: false,
            oneshot: false,
            guard,
        }
    }

    /// The session ends once its first turn answers, never recorded for
    /// re-attach.
    #[must_use]
    pub const fn with_oneshot(mut self) -> Self {
        self.oneshot = true;
        self
    }

    #[must_use]
    pub fn with_store(mut self, store: Arc<SessionStore>) -> Self {
        self.store = store;
        self
    }

    #[must_use]
    pub fn with_reexec(mut self, reexec: CancellationToken) -> Self {
        self.reexec = reexec;
        self
    }

    pub async fn run(mut self) {
        let command_id = self.params.command_id;
        match self.start().await {
            Ok(()) => {}
            Err(err) => {
                let detail = err.to_string();
                tracing::error!(agent = self.params.row.id, %detail, "acp spawn failed");
                self.teardown().await;
                command_result(&self.events, command_id, Some(detail.clone())).await;
                let resumed = self.params.resume.as_ref().map(|r| r.session_id.clone());
                let reason = if resumed.is_some() {
                    EndReason::ResumeFailed { detail }
                } else {
                    EndReason::SpawnFailed { detail }
                };
                let local_id =
                    self.local_id.clone().or(resumed).unwrap_or_else(|| self.params.key.clone());
                if !local_id.is_empty() {
                    self.end(&local_id, reason).await;
                }
                return;
            }
        }
        self.serve().await;
    }

    async fn send(&self, event: AdapterEvent) {
        let _ = self.events.send(event).await;
    }

    fn agy_api_key(&self) -> bool {
        self.params.row.id == super::rows::ANTIGRAVITY.id
            && self.params.env.contains_key("GEMINI_API_KEY")
    }

    fn launch(&self) -> Result<Launch, super::modes::Inexpressible> {
        let mut args: Vec<String> = self.params.row.args.iter().map(|a| (*a).to_owned()).collect();
        if let Some(ModeApply::LaunchFlag(flag)) = self.agent_mode()? {
            args.push(flag.to_owned());
        }
        // agy persists the selected auth method. Keep the owner's login intact
        // and make the same session store available on resume.
        if self.agy_api_key() {
            args.extend(["--app-data-dir".to_owned(), "cctui-antigravity".to_owned()]);
        }
        let mut env = self.params.env.clone();
        if let (Some(key), Some(model)) = (self.params.row.model_env, self.params.model.as_deref())
        {
            env.entry(key.to_owned()).or_insert_with(|| model.to_owned());
        }
        Ok(Launch {
            bin: self.params.bin.clone(),
            args,
            cwd: std::path::PathBuf::from(&self.params.cwd),
            env,
        })
    }

    async fn start(&mut self) -> anyhow::Result<()> {
        let launch = self.launch()?;
        let connection =
            AcpConnection::open(&launch, Arc::clone(&self.rings), self.inbox_tx.clone()).await?;
        if let (Some(relay), Some(pid)) = (&self.params.agent_mcp, connection.child.id()) {
            crate::agenttool::bind_session_root(relay.session_key(), pid);
        }
        self.connection = Some(connection);

        let init_raw = self
            .request("initialize", protocol::initialize_params(), RPC_TIMEOUT)
            .await
            .map_err(|e| anyhow::anyhow!("initialize: {e}"))?;
        self.init = protocol::parse_initialize(&init_raw);
        self.init_raw = init_raw;
        if self.init.protocol_version != protocol::PROTOCOL_VERSION {
            tracing::warn!(
                agent = self.params.row.id,
                version = self.init.protocol_version,
                "acp agent answered with another protocol version"
            );
        }
        super::report_agent_version(self.params.row.id, self.init.agent_version.as_deref());

        if self.agy_api_key() {
            let method = "gemini-api-key";
            anyhow::ensure!(
                self.init.auth_methods.iter().any(|id| id == method),
                "agy acp does not advertise {method} authentication"
            );
            self.request("authenticate", serde_json::json!({ "methodId": method }), RPC_TIMEOUT)
                .await
                .map_err(|_| anyhow::anyhow!("agy acp could not authenticate with {method}"))?;
        }

        let session = match self.params.resume.clone() {
            Some(resume) => self.reattach(&resume.session_id).await?,
            None => self.create().await?,
        };
        let session_id = session.session_id.clone();
        self.current_mode = session.modes.as_ref().map(|m| m.current.clone());
        self.catalog = super::catalog::Catalog::from_session(&session);
        self.model = self.catalog.current_model();
        self.session = Some(session);

        if let Err(err) = self.apply_mode(&session_id).await {
            // What the agent does without asking, the guard never sees.
            if !self.params.mode_assumed || self.guard.is_some() {
                return Err(err);
            }
            tracing::warn!(%err, "acp: resumed without a permission mode");
            // Else the next restart takes the assumed mode for the session's own.
            self.params.permission_mode = None;
        }
        if (self.params.model.is_some() || self.params.effort.is_some())
            && let Err(err) = self
                .set_model(&session_id, self.params.model.clone(), self.params.effort.clone())
                .await
        {
            tracing::warn!(%err, "acp: launch model not applied");
        }
        self.register(session_id.clone()).await;
        self.params.claim = None;
        if let Some(preflight) = self.params.preflight.take() {
            preflight.run_bound(&session_id).await;
        }
        let first = if self.params.resume.is_some() { None } else { self.first_turn() };
        if let Some(first) = first {
            self.begin_turn(&session_id, &first, self.params.command_id, None).await;
        } else {
            command_result(&self.events, self.params.command_id, None).await;
        }
        Ok(())
    }

    async fn create(&self) -> anyhow::Result<NewSession> {
        let created = match self
            .request(
                "session/new",
                protocol::new_session_params(
                    std::path::Path::new(&self.params.cwd),
                    self.params.agent_mcp.as_ref(),
                ),
                NEW_SESSION_TIMEOUT,
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                let detail = match err.downcast_ref::<RpcError>() {
                    Some(rpc) if rpc.code == protocol::AUTH_REQUIRED => {
                        protocol::auth_required_detail(self.params.row, machine_name().as_deref())
                    }
                    _ => format!("session/new: {err}"),
                };
                anyhow::bail!(detail);
            }
        };
        protocol::parse_new_session(&created)
    }

    /// `session/resume` when advertised, else `session/load`. Every row the
    /// replayed history carries was already emitted by the process that ran
    /// the session, so a load's replay is dropped rather than re-emitted.
    async fn reattach(&mut self, session_id: &str) -> anyhow::Result<NewSession> {
        let method = if self.init.can_resume {
            "session/resume"
        } else if self.init.can_load {
            "session/load"
        } else {
            anyhow::bail!(
                "{} advertises neither session/resume nor session/load: the session is not resumable",
                self.params.row.id
            );
        };
        let params = protocol::reattach_params(
            session_id,
            std::path::Path::new(&self.params.cwd),
            self.params.agent_mcp.as_ref(),
        );
        let resp = self
            .request(method, params, NEW_SESSION_TIMEOUT)
            .await
            .map_err(|e| anyhow::anyhow!("{method}: {e}"))?;
        let mut kept = Vec::new();
        while let Ok(incoming) = self.inbox_rx.try_recv() {
            if !matches!(incoming, Incoming::Notification { .. }) {
                kept.push(incoming);
            }
        }
        for incoming in kept {
            let _ = self.inbox_tx.send(incoming);
        }
        protocol::parse_reattach(session_id, &resp)
    }

    /// The agent-side mode: the cctui posture's, or the asking one under a
    /// guard. A posture the agent cannot express is refused either way.
    fn agent_mode(&self) -> Result<Option<ModeApply>, super::modes::Inexpressible> {
        let (table, agent) = (&self.params.row.modes, self.params.row.id);
        let Some(mode) = self.params.permission_mode else {
            return Ok(self.guard.as_ref().and(table.ask));
        };
        let own = table.resolve(agent, mode)?;
        if self.guard.is_some() {
            table.resolve(agent, PermissionMode::Ask).map(Some)
        } else {
            Ok(Some(own))
        }
    }

    /// The agent can be asking on behalf of a guard or a daemon-side posture.
    fn posture(&self, agent_mode: &str) -> Option<PermissionMode> {
        let posture = normalize::posture(&self.params.row.modes, agent_mode);
        if posture == Some(PermissionMode::Ask)
            && self.agent_mode().ok().flatten() == self.params.row.modes.ask
        {
            self.params.permission_mode.or(posture)
        } else {
            posture
        }
    }

    /// cctui's own posture, applied once the guard allowed.
    fn auto_answers(&self, tool_call: &Value) -> bool {
        match self.params.permission_mode {
            Some(PermissionMode::Yolo | PermissionMode::Whip) => true,
            Some(PermissionMode::Auto) if self.guard.is_some() => super::modes::auto_approves(
                tool_call.get("kind").and_then(Value::as_str).unwrap_or_default(),
            ),
            _ => false,
        }
    }

    async fn apply_mode(&mut self, session_id: &str) -> anyhow::Result<()> {
        let Some(apply) = self.agent_mode()? else { return Ok(()) };
        match apply {
            ModeApply::SessionMode(id) => {
                self.request(
                    "session/set_mode",
                    protocol::set_mode_params(session_id, id),
                    RPC_TIMEOUT,
                )
                .await
                .map_err(|e| anyhow::anyhow!("could not apply permission mode `{id}`: {e}"))?;
                self.current_mode = Some(id.to_owned());
            }
            ModeApply::ConfigOption { id, value } => {
                self.request(
                    "session/set_config_option",
                    protocol::set_config_option_params(session_id, id, value),
                    RPC_TIMEOUT,
                )
                .await
                .map_err(|e| anyhow::anyhow!("could not apply permission mode `{value}`: {e}"))?;
                self.current_mode = Some(value.to_owned());
            }
            ModeApply::LaunchFlag(_) => {}
        }
        Ok(())
    }

    /// The spawn prompt behind the neutral preamble, delivered even when the
    /// spawn carried no prompt, as the opencode adapter does.
    fn first_turn(&self) -> Option<String> {
        // An agent that takes no images is told where they are instead.
        let files: Vec<&str> = self
            .params
            .attachments
            .iter()
            .map(String::as_str)
            .filter(|p| !(self.init.image_prompts && crate::adapters::uploads::goes_as_picture(p)))
            .collect();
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

    fn images(&self) -> Vec<protocol::Image> {
        if !self.init.image_prompts {
            return Vec::new();
        }
        self.params
            .attachments
            .iter()
            .filter(|p| crate::adapters::uploads::goes_as_picture(p))
            .filter_map(|p| image_block(p))
            .collect()
    }

    async fn register(&mut self, local_id: String) {
        if !self.params.key.is_empty() && self.params.key != local_id {
            crate::agenttool::bind_session_alias(&self.params.key, &local_id);
        }
        if let Some(relay) = &self.params.agent_mcp {
            crate::adapters::agent_mcp::remember(&local_id, relay);
        }
        let started_at_ms =
            self.params.resume.as_ref().map_or_else(crate::adapters::now_ms, |r| r.started_at_ms);
        if !self.oneshot {
            self.store.upsert(
                &local_id,
                persist::Record {
                    adapter: self.params.row.id.to_owned(),
                    key: self.params.key.clone(),
                    cwd: self.params.cwd.clone(),
                    model: self.params.model.clone(),
                    effort: self.params.effort.clone(),
                    permission_mode: self.params.permission_mode,
                    parent_local_id: self.params.parent_local_id.clone(),
                    started_at_ms,
                    spawn_relay: self.params.agent_mcp.is_some(),
                },
            );
        }
        let meta = SessionMeta {
            working_dir: Some(self.params.cwd.clone()),
            parent_local_id: self.params.parent_local_id.clone(),
            extra: serde_json::json!({
                "harness": self.params.row.id,
                "spawn_key": self.params.key,
                "started_at_ms": started_at_ms,
                "agent": self.init.agent_name,
                "agent_version": self.init.agent_version,
            }),
        };
        self.live.lock().await.insert(
            local_id.clone(),
            LiveSession { commands: self.commands_tx.clone(), meta: meta.clone() },
        );
        self.local_id = Some(local_id.clone());
        self.send(AdapterEvent::SessionStarted { local_id: local_id.clone(), meta }).await;
        if let Some(name) = self.params.name.clone() {
            self.send(status(&local_id, None, None, Some(name))).await;
        }
        if let Some(model) = self.model.clone() {
            self.send(AdapterEvent::SessionModel { local_id: local_id.clone(), model }).await;
        }
        self.report_effort(&local_id).await;
        if let Some(event) = self.catalog.event(self.params.row.id) {
            self.send(event).await;
        }
        if let Some(mode) = self.current_mode.clone() {
            let posture = self.posture(&mode);
            if let Some(evt) =
                normalize::address(&local_id, Out::Mode { agent_mode: mode, posture })
            {
                self.send(evt).await;
            }
        }
    }

    /// Biased: the inbox drains before a finished turn is handled, so every
    /// update the agent sent ahead of its prompt response is emitted before
    /// the idle status.
    async fn serve(&mut self) {
        loop {
            tokio::select! {
                biased;
                () = self.reexec.cancelled() => {
                    self.on_reexec().await;
                    return;
                }
                () = self.shutdown.cancelled() => {
                    self.kill(EndReason::Killed).await;
                    return;
                }
                cmd = self.commands_rx.recv() => {
                    let Some(cmd) = cmd else {
                        self.kill(EndReason::Killed).await;
                        return;
                    };
                    if !self.on_command(cmd).await {
                        return;
                    }
                }
                incoming = self.inbox_rx.recv() => {
                    let Some(incoming) = incoming else {
                        self.kill(EndReason::Crashed { detail: "agent inbox closed".to_owned() }).await;
                        return;
                    };
                    if !self.on_incoming(incoming).await {
                        return;
                    }
                }
                done = turn_done(&mut self.turn_task) => {
                    self.turn_task = None;
                    if !self.on_turn_done(done).await {
                        return;
                    }
                }
            }
        }
    }

    fn local_id(&self) -> String {
        self.local_id.clone().unwrap_or_default()
    }

    /// Answered at once: the turn at work may take longer than a sender waits.
    async fn queue(&mut self, text: String, command_id: Option<Uuid>, turn_id: Option<Uuid>) {
        self.queued.push_back((text, turn_id));
        command_result(&self.events, command_id, None).await;
    }

    /// `false` when the session ended.
    async fn on_command(&mut self, cmd: SessionCommand) -> bool {
        let local_id = self.local_id();
        match cmd {
            SessionCommand::Prompt { text, ask_picks, command_id, turn_id } => {
                if holds_for_form(self.form.is_some(), &text) {
                    self.queue(text, command_id, turn_id).await;
                    return true;
                }
                if self.answer_form(&text, ask_picks.as_deref(), command_id).await {
                    return true;
                }
                if self.turn.is_some() {
                    self.queue(text, command_id, turn_id).await;
                } else {
                    self.begin_turn(&local_id, &text, command_id, turn_id).await;
                }
            }
            SessionCommand::Interrupt { command_id } => {
                self.close_form(super::elicitation::Action::Cancel).await;
                let outcome = if self.turn.is_some() {
                    let sent = self.notify("session/cancel", protocol::cancel_params(&local_id));
                    self.cancel_permissions().await;
                    sent
                } else {
                    Ok(())
                };
                let error = outcome.err().map(|e| e.to_string());
                command_result(&self.events, command_id, error).await;
            }
            SessionCommand::Kill => {
                self.kill(EndReason::Killed).await;
                return false;
            }
            SessionCommand::Permission { request_id, allow, option_id } => {
                self.answer_permission(&request_id, allow, option_id.as_deref()).await;
            }
            SessionCommand::SetModel { model, effort, command_id } => {
                let outcome = self.set_model(&local_id, model, effort).await;
                let error = outcome.err().map(|e| e.to_string());
                command_result(&self.events, command_id, error).await;
            }
            SessionCommand::Diagnose { reply } => {
                let _ = reply.try_send(self.snapshot());
            }
        }
        true
    }

    async fn on_incoming(&mut self, incoming: Incoming) -> bool {
        let local_id = self.local_id();
        match incoming {
            Incoming::Notification { method, params } => {
                if method == "session/update" {
                    self.on_update(&local_id, &params).await;
                }
            }
            Incoming::Permission { params, reply } => {
                self.on_permission(&local_id, &params, reply).await;
            }
            Incoming::Elicitation { params, reply } => {
                self.on_elicitation(&local_id, &params, reply).await;
            }
            Incoming::Closed { detail } => {
                if self.ending {
                    return true;
                }
                let reason = EndReason::Crashed {
                    detail: detail.unwrap_or_else(|| "the agent exited".to_owned()),
                };
                self.kill(reason).await;
                return false;
            }
        }
        true
    }

    async fn on_update(&mut self, local_id: &str, params: &Value) {
        let Some(update) = params.get("update") else { return };
        for meta in [params.get("_meta"), update.get("_meta")].into_iter().flatten() {
            if let Some(tokens) = protocol::quota_tokens(meta) {
                self.quota = Some(tokens);
            }
        }
        if self.params.row.id == super::rows::ANTIGRAVITY.id
            && update["sessionUpdate"] == "user_message_chunk"
        {
            return;
        }
        // An agent can still be replaying after it answered `session/load`.
        if self.turns == 0 && self.params.resume.is_some() && is_transcript(update) {
            return;
        }
        for out in self.coalescer.update(update) {
            self.emit_out(local_id, out).await;
        }
    }

    async fn emit_out(&mut self, local_id: &str, out: Out) {
        match out {
            Out::Usage { used, cost_usd, .. } => {
                self.context_usage = Some((used, cost_usd));
                if cost_usd.is_some() {
                    self.last_cost_usd = cost_usd;
                }
            }
            Out::ConfigOptions(options) => {
                self.catalog.apply_config_options(&options);
                let model = self.catalog.current_model();
                if model != self.model
                    && let Some(model) = model.clone()
                {
                    self.report_model(local_id, model).await;
                }
                self.model = model;
                self.report_effort(local_id).await;
                if let Some(event) = self.catalog.event(self.params.row.id) {
                    self.send(event).await;
                }
            }
            Out::Mode { agent_mode, .. } => {
                self.current_mode = Some(agent_mode.clone());
                let posture = self.posture(&agent_mode);
                if let Some(evt) = normalize::address(local_id, Out::Mode { agent_mode, posture }) {
                    self.send(evt).await;
                }
            }
            other => {
                if let Out::Message(payload) = &other
                    && payload.get("degraded").and_then(Value::as_bool) == Some(true)
                    && let Some(turn) = self.turn.as_mut()
                {
                    turn.degraded = true;
                }
                if let Some(evt) = normalize::address(local_id, other) {
                    self.send(evt).await;
                }
            }
        }
    }

    async fn on_permission(
        &mut self,
        local_id: &str,
        params: &Value,
        reply: tokio::sync::oneshot::Sender<Value>,
    ) {
        let options = protocol::parse_permission_options(params);
        let tool_call = params.get("toolCall").cloned().unwrap_or(Value::Null);
        let tool_call_id = tool_call.get("toolCallId").and_then(Value::as_str);
        if let Some(tool_call_id) = tool_call_id {
            let replaced = self.pending.iter().find_map(|(id, pending)| {
                (pending.tool_call_id.as_deref() == Some(tool_call_id)).then(|| id.clone())
            });
            if let Some(request_id) = replaced {
                self.pending.remove(&request_id);
                self.send(AdapterEvent::PermissionResolved {
                    local_id: local_id.to_owned(),
                    request_id,
                })
                .await;
            }
        }
        if let Some(guard) = &self.guard
            && let super::guard::Verdict::Reject(reason) =
                guard.check(&tool_call, &self.params.cwd).await
        {
            self.guard_reject(local_id, &tool_call, &options, reply, &reason).await;
            return;
        }
        if self.auto_answers(&tool_call)
            && let Some(answer) = protocol::auto_allow(&options)
        {
            let _ = reply.send(answer);
            return;
        }
        let request_id = Uuid::new_v4().to_string();
        let event = normalize::permission_request(local_id, &request_id, &tool_call, &options);
        self.pending.insert(
            request_id,
            Pending { tool_call_id: tool_call_id.map(str::to_owned), options, reply },
        );
        self.send(event).await;
    }

    async fn guard_reject(
        &self,
        local_id: &str,
        tool_call: &Value,
        options: &[protocol::PermissionOption],
        reply: tokio::sync::oneshot::Sender<Value>,
        reason: &str,
    ) {
        tracing::info!(%local_id, %reason, "acp: the workflow guard rejected a permission request");
        let _ = reply.send(protocol::guard_reject(options, reason));
        let tool = tool_call
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| tool_call.get("kind").and_then(Value::as_str))
            .unwrap_or("tool");
        let text = format!("cctui-guard blocked {tool}: {reason}");
        self.send(AdapterEvent::Message {
            local_id: local_id.to_owned(),
            payload: serde_json::json!({
                "type": "text", "content": text, "role": "assistant", "text": text, "meta": true,
            }),
            turn_id: self.turn.as_ref().and_then(|t| t.turn_id),
        })
        .await;
    }

    async fn answer_permission(&mut self, request_id: &str, allow: bool, option_id: Option<&str>) {
        let local_id = self.local_id();
        let Some(pending) = self.pending.remove(request_id) else {
            self.send(AdapterEvent::PermissionNotPending {
                local_id,
                request_id: request_id.to_owned(),
            })
            .await;
            return;
        };
        let answer = option_id
            .and_then(|id| protocol::permission_selected(&pending.options, id))
            .unwrap_or_else(|| protocol::permission_response(&pending.options, allow));
        let _ = pending.reply.send(answer);
        self.send(AdapterEvent::PermissionResolved { local_id, request_id: request_id.to_owned() })
            .await;
    }

    /// A cancelled turn ends only once every open permission request is
    /// answered; a dropped reply answers `cancelled`.
    async fn cancel_permissions(&mut self) {
        let local_id = self.local_id();
        for (request_id, pending) in std::mem::take(&mut self.pending) {
            drop(pending.reply);
            self.send(AdapterEvent::PermissionResolved { local_id: local_id.clone(), request_id })
                .await;
        }
    }

    async fn on_elicitation(
        &mut self,
        local_id: &str,
        params: &Value,
        reply: tokio::sync::oneshot::Sender<Value>,
    ) {
        use super::elicitation::{Action, Form, response};
        let Some(form) = Form::parse(params) else {
            let _ = reply.send(response(Action::Decline));
            return;
        };
        self.close_form(Action::Cancel).await;
        let event = AdapterEvent::AskQuestion {
            local_id: local_id.to_owned(),
            question: form.message.clone(),
            questions: Some(form.questions(params)),
            preamble: (!form.message.is_empty()).then(|| form.message.clone()),
            prompt_id: None,
        };
        self.form = Some(PendingForm { form, reply });
        self.send(event).await;
    }

    /// `true` when the reply was the pending form's answer. Any other message
    /// declines the form and then goes on as a prompt.
    async fn answer_form(
        &mut self,
        text: &str,
        picks: Option<&[Vec<usize>]>,
        command_id: Option<Uuid>,
    ) -> bool {
        use super::elicitation::{Action, is_answer};
        let Some(pending) = self.form.as_ref() else { return false };
        if !is_answer(text, picks) {
            self.close_form(Action::Decline).await;
            return false;
        }
        let content = pending.form.content(text, picks);
        self.close_form(Action::Accept(content)).await;
        command_result(&self.events, command_id, None).await;
        true
    }

    async fn close_form(&mut self, action: super::elicitation::Action) {
        let Some(pending) = self.form.take() else { return };
        let _ = pending.reply.send(super::elicitation::response(action));
        self.send(AdapterEvent::AskResolved { local_id: self.local_id() }).await;
    }

    async fn begin_turn(
        &mut self,
        local_id: &str,
        text: &str,
        command_id: Option<Uuid>,
        turn_id: Option<Uuid>,
    ) {
        let Some(cx) = self.connection.as_ref().map(AcpConnection::requester) else { return };
        // agy does not echo live prompts. Record just the visible text once,
        // before any response, even for queued turns. Resume sends no prompt.
        if self.params.row.id == super::rows::ANTIGRAVITY.id {
            let (_, visible) = cctui_proto::injected::split_injected(text);
            if !visible.trim().is_empty() {
                self.emit_out(
                    local_id,
                    normalize::user_message(visible, &Uuid::new_v4().to_string()),
                )
                .await;
            }
        }
        self.turns += 1;
        let images = if self.turns == 1 { self.images() } else { Vec::new() };
        let params = protocol::prompt_params(local_id, text, &images);
        self.turn = Some(Turn { turn_id, degraded: false });
        self.quota = None;
        self.context_usage = None;
        let reply = cx.start_request("session/prompt", params, TURN_TIMEOUT);
        let events = self.events.clone();
        let id = local_id.to_owned();
        let busy = crate::selfupdate::BusyTurn::hold();
        self.turn_task = Some(tokio::spawn(async move {
            let _ = events.send(status(&id, Some("active".to_owned()), None, None)).await;
            let answer = reply.await;
            drop(busy);
            answer
        }));
        if let Some(command_id) = command_id {
            let events = self.events.clone();
            tokio::spawn(async move {
                command_result(&events, Some(command_id), None).await;
            });
        }
    }

    /// `false` when the session ended: a one-shot session is done with its
    /// first turn, on whatever stop reason the agent answered.
    async fn on_turn_done(
        &mut self,
        done: Result<anyhow::Result<Value>, tokio::task::JoinError>,
    ) -> bool {
        let local_id = self.local_id();
        if self.turn.is_none() {
            return true;
        }
        let outcome = match done {
            Ok(Ok(resp)) => Ok(protocol::parse_prompt(&resp)),
            Ok(Err(err)) => Err(err.to_string()),
            Err(err) => Err(format!("turn task failed: {err}")),
        };
        for out in self.coalescer.flush() {
            self.emit_out(&local_id, out).await;
        }
        let Some(turn) = self.turn.take() else { return true };
        let failure = outcome.as_ref().err().cloned();
        match outcome {
            Ok(PromptOutcome { stop_reason, usage }) => {
                self.emit_usage(&local_id, usage).await;
                let detail = turn_detail(normalize::stop_detail(&stop_reason), turn.degraded);
                self.send(status(&local_id, Some("idle".to_owned()), detail, None)).await;
            }
            Err(detail) => {
                if !self.ending {
                    let text = format!("prompt failed: {detail}");
                    self.send(AdapterEvent::Message {
                            local_id: local_id.clone(),
                            payload: serde_json::json!({
                                "type": "text", "content": text, "role": "assistant", "text": text, "meta": true,
                            }),
                            turn_id: turn.turn_id,
                        }).await;
                    self.send(status(&local_id, Some("error".to_owned()), Some(text), None)).await;
                }
            }
        }
        crate::adapters::turn_end::emit_gated(&self.events, &local_id, self.turn_end_supported)
            .await;
        if self.oneshot {
            let reason = match failure {
                Some(detail) => EndReason::Crashed { detail },
                None if turn.degraded => EndReason::Other { detail: DEGRADED_DETAIL.to_owned() },
                None => EndReason::Completed,
            };
            self.kill(reason).await;
            return false;
        }
        if let Some((text, turn_id)) = self.queued.pop_front() {
            self.begin_turn(&local_id, &text, None, turn_id).await;
        }
        true
    }

    async fn emit_usage(&mut self, local_id: &str, usage: Option<TurnUsage>) {
        let quota = self.quota.take();
        let context = self.context_usage.take();
        let Some(usage) = usage
            .or_else(|| {
                quota.map(|(input_tokens, output_tokens)| TurnUsage {
                    input_tokens,
                    output_tokens,
                    ..TurnUsage::default()
                })
            })
            .or_else(|| {
                context
                    .filter(|(used, _)| *used > 0)
                    .map(|(used, _)| TurnUsage { input_tokens: used, ..TurnUsage::default() })
            })
        else {
            return;
        };
        // The server counts an id once, and `turns` starts again with the process.
        let message_id = format!("{local_id}-turn-{}", Uuid::new_v4());
        self.send(normalize::token_usage(local_id, message_id, &usage)).await;
    }

    /// A status alone fills in a missing model only; a resume needs the last one.
    async fn report_model(&self, local_id: &str, model: String) {
        self.send(status_model(local_id, model.clone())).await;
        self.send(AdapterEvent::SessionModel { local_id: local_id.to_owned(), model }).await;
    }

    /// The server keeps the effort for a resume, as it does the model.
    async fn report_effort(&mut self, local_id: &str) {
        let effort = self.catalog.current_effort();
        if effort.is_some() && effort != self.effort {
            let fields = StatusFields { effort: effort.clone(), ..StatusFields::default() };
            self.send(fields.event(local_id)).await;
            self.effort = effort;
        }
    }

    /// `set_config_option` when the agent exposes the option, legacy
    /// `set_model` otherwise; the answer's config options refresh the catalog.
    async fn set_model(
        &mut self,
        session_id: &str,
        model: Option<String>,
        effort: Option<String>,
    ) -> anyhow::Result<()> {
        let requests =
            self.catalog.set_model_requests(session_id, model.as_deref(), effort.as_deref())?;
        for (method, params) in requests {
            let resp = self.request(&method, params, RPC_TIMEOUT).await?;
            if let Some(options) = resp.get("configOptions").and_then(Value::as_array) {
                self.catalog.apply_config_options(options);
            }
        }
        if let Some(model) = model.filter(|m| !m.trim().is_empty()) {
            self.catalog.note_legacy_model(&model);
        }
        let model = self.catalog.current_model();
        if self.local_id.is_some() {
            if model != self.model
                && let Some(model) = model.clone()
            {
                self.report_model(session_id, model).await;
            }
            self.report_effort(session_id).await;
            if let Some(event) = self.catalog.event(self.params.row.id) {
                self.send(event).await;
            }
        }
        self.model = model;
        Ok(())
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> anyhow::Result<Value> {
        let connection =
            self.connection.as_ref().ok_or_else(|| anyhow::anyhow!("no connection"))?;
        connection.request(method, params, timeout).await
    }

    fn notify(&self, method: &str, params: Value) -> anyhow::Result<()> {
        let connection =
            self.connection.as_ref().ok_or_else(|| anyhow::anyhow!("no connection"))?;
        connection.notify(method, params)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            agent_pid: self.connection.as_ref().and_then(|c| c.child.id()),
            init: self.init.clone(),
            init_raw: self.init_raw.clone(),
            acp_session_id: self.session.as_ref().map(|s| s.session_id.clone()),
            in_flight: self.turn.is_some(),
            current_mode: self.current_mode.clone(),
            available_modes: self
                .session
                .as_ref()
                .and_then(|s| s.modes.as_ref())
                .map(|m| m.available.iter().map(|c| c.id.clone()).collect())
                .unwrap_or_default(),
            model: self.model.clone(),
            pending_permissions: self.pending.keys().cloned().collect(),
            last_cost_usd: self.last_cost_usd,
            protocol_errors: self.rings.protocol_errors(),
            stderr_tail: self.rings.stderr_tail(),
            rpc_tail: self.rings.rpc_tail(),
        }
    }

    /// Cancel the turn, close the session when the agent can, stop the
    /// protocol and take the process group down.
    async fn teardown(&mut self) {
        self.ending = true;
        if let Some(task) = self.turn_task.take() {
            if let Some(session_id) = self.session.as_ref().map(|s| s.session_id.clone()) {
                let _ = self.notify("session/cancel", protocol::cancel_params(&session_id));
            }
            task.abort();
        }
        for (_, pending) in self.pending.drain() {
            drop(pending.reply);
        }
        self.form = None;
        let Some(mut connection) = self.connection.take() else { return };
        if self.init.can_close
            && let Some(session_id) = self.session.as_ref().map(|s| s.session_id.clone())
        {
            let _ = connection
                .request(
                    "session/close",
                    protocol::close_params(&session_id),
                    Duration::from_secs(5),
                )
                .await;
        }
        connection.close();
        super::process::shutdown(&mut connection.child).await;
    }

    /// The agent dies with this process, so take it down now; the session
    /// stays recorded and is not reported ended, so the next process
    /// re-attaches it. No `session/close`: that would forget it agent-side.
    async fn on_reexec(&mut self) {
        let local_id = self.local_id();
        tracing::info!(%local_id, agent = self.params.row.id, "acp: daemon re-exec, parking session");
        for out in self.coalescer.flush() {
            self.emit_out(&local_id, out).await;
        }
        self.ending = true;
        self.tell_cut_off(&local_id).await;
        if let Some(task) = self.turn_task.take() {
            task.abort();
        }
        self.pending.clear();
        self.form = None;
        self.commands_rx.close();
        while let Ok(cmd) = self.commands_rx.try_recv() {
            command_result(
                &self.events,
                cmd.command_id(),
                Some("the daemon is restarting".to_owned()),
            )
            .await;
        }
        if let Some(mut connection) = self.connection.take() {
            connection.close();
            super::process::shutdown(&mut connection.child).await;
        }
        self.live.lock().await.remove(&local_id);
    }

    /// The next process goes on with neither the turn at work nor the prompts
    /// behind it, whose senders were told that they arrived.
    async fn tell_cut_off(&mut self, local_id: &str) {
        let Some(turn) = self.turn.take() else { return };
        let mut text = "the daemon restarted for an update and ended this turn".to_owned();
        let waiting = std::mem::take(&mut self.queued);
        if !waiting.is_empty() {
            text.push_str("; the agent never got the messages waiting behind it:");
        }
        for (prompt, _) in waiting {
            text.push_str("\n\n");
            text.push_str(&prompt);
        }
        self.send(AdapterEvent::Message {
            local_id: local_id.to_owned(),
            payload: serde_json::json!({
                "type": "text", "content": text, "role": "assistant", "text": text, "meta": true,
            }),
            turn_id: turn.turn_id,
        })
        .await;
        let detail = "turn ended by a daemon update".to_owned();
        self.send(status(local_id, Some("error".to_owned()), Some(detail), None)).await;
    }

    /// Commands outrank the inbox in `serve`, so updates the agent already
    /// sent can still be queued when the session ends.
    async fn flush_streamed(&mut self, local_id: &str) {
        while let Ok(incoming) = self.inbox_rx.try_recv() {
            if let Incoming::Notification { method, params } = incoming
                && method == "session/update"
            {
                self.on_update(local_id, &params).await;
            }
        }
        for out in self.coalescer.flush() {
            self.emit_out(local_id, out).await;
        }
    }

    async fn kill(&mut self, reason: EndReason) {
        let local_id = self.local_id();
        if !local_id.is_empty() {
            self.flush_streamed(&local_id).await;
        }
        self.turn = None;
        self.teardown().await;
        if !local_id.is_empty() {
            self.end(&local_id, reason).await;
        }
    }

    async fn end(&self, local_id: &str, reason: EndReason) {
        self.live.lock().await.remove(local_id);
        self.store.remove(local_id);
        if !self.params.key.is_empty() {
            crate::adapters::uploads::remove_session_dir(&self.params.key);
        }
        self.send(AdapterEvent::SessionEnded { local_id: local_id.to_owned(), reason }).await;
    }
}

/// Resolves with the turn's outcome, or never while no turn runs.
async fn turn_done(
    task: &mut Option<tokio::task::JoinHandle<anyhow::Result<Value>>>,
) -> Result<anyhow::Result<Value>, tokio::task::JoinError> {
    match task {
        Some(task) => task.await,
        None => std::future::pending().await,
    }
}

fn is_transcript(update: &Value) -> bool {
    matches!(
        update.get("sessionUpdate").and_then(Value::as_str),
        Some(
            "user_message_chunk"
                | "agent_message_chunk"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "plan"
        )
    )
}

fn machine_name() -> Option<String> {
    std::env::var("HOSTNAME").ok().filter(|h| !h.is_empty()).or_else(|| {
        std::fs::read_to_string("/etc/hostname")
            .ok()
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty())
    })
}

fn image_block(path: &str) -> Option<protocol::Image> {
    use base64::Engine as _;
    let bytes = std::fs::read(path).ok()?;
    let ext = std::path::Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    let mime_type = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        _ => return None,
    };
    Some(protocol::Image {
        data_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
        mime_type: mime_type.to_owned(),
    })
}

fn turn_detail(stop: Option<String>, degraded: bool) -> Option<String> {
    match (stop, degraded) {
        (Some(stop), true) => Some(format!("{DEGRADED_DETAIL}; {stop}")),
        (None, true) => Some(DEGRADED_DETAIL.to_owned()),
        (stop, false) => stop,
    }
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

fn status_model(local_id: &str, model: String) -> AdapterEvent {
    StatusFields { model: Some(model), ..StatusFields::default() }.event(local_id)
}

/// A peer turn arriving while a form is open waits behind it: it must neither
/// decline the form nor be taken as its answer.
fn holds_for_form(form_open: bool, text: &str) -> bool {
    form_open && crate::adapters::is_peer_envelope(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_turn_waits_behind_an_open_form_and_a_human_answer_does_not() {
        let peer = "<cross-session-message from=\"remote:x\" origin=\"remote\">\nyes\n\
                    </cross-session-message>";
        assert!(holds_for_form(true, peer));
        assert!(holds_for_form(true, "<cctui-room name=\"ops\" from=\"a\">\nhi\n</cctui-room>"));
        assert!(!holds_for_form(false, peer), "no form: delivered as a turn");
        assert!(!holds_for_form(true, "yes"), "the human's answer still answers the form");
    }

    #[test]
    fn status_mirrors_tempo_into_state() {
        let AdapterEvent::Status { tempo, state, name, .. } =
            status("s", Some("idle".to_owned()), None, Some("n".to_owned()))
        else {
            panic!()
        };
        assert_eq!(tempo.as_deref(), Some("idle"));
        assert_eq!(state.as_deref(), Some("idle"));
        assert_eq!(name.as_deref(), Some("n"));
    }

    fn test_session(
        dir: &std::path::Path,
        oneshot: bool,
    ) -> (AcpSession, mpsc::Receiver<AdapterEvent>) {
        let (tx, rx) = mpsc::channel(64);
        let params = SpawnParams {
            row: &super::super::rows::GEMINI,
            bin: "gemini".to_owned(),
            key: String::new(),
            cwd: ".".to_owned(),
            env: BTreeMap::new(),
            prompt: None,
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            mode_assumed: false,
            attachments: Vec::new(),
            command_id: None,
            parent_local_id: None,
            agent_mcp: None,
            preflight: None,
            context: Vec::new(),
            resume: None,
            claim: None,
        };
        let mut session =
            AcpSession::new(params, tx, LiveRegistry::default(), CancellationToken::new())
                .with_store(Arc::new(SessionStore::at(dir.join("acp.json"))));
        session.oneshot = oneshot;
        session.turn_end_supported = false;
        session.local_id = Some("acp-1".to_owned());
        session.turn = Some(Turn { turn_id: None, degraded: false });
        (session, rx)
    }

    #[tokio::test]
    async fn a_replaced_permission_has_its_own_answer() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, mut events) = test_session(dir.path(), false);
        let ask = |title: &str| {
            serde_json::json!({
                "toolCall": { "toolCallId": "call", "title": title },
                "options": [
                    { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                    { "optionId": "no", "name": "Deny", "kind": "reject_once" }
                ]
            })
        };
        let (reply, first_reply) = tokio::sync::oneshot::channel();
        session.on_permission("acp-1", &ask("First"), reply).await;
        let AdapterEvent::PermissionRequest { request_id: first, .. } = events.try_recv().unwrap()
        else {
            panic!("expected first request")
        };
        let (reply, mut second_reply) = tokio::sync::oneshot::channel();
        session.on_permission("acp-1", &ask("Second"), reply).await;
        assert!(first_reply.await.is_err());
        let AdapterEvent::PermissionResolved { request_id: closed, .. } =
            events.try_recv().unwrap()
        else {
            panic!("expected resolution")
        };
        assert_eq!(closed, first);
        let AdapterEvent::PermissionRequest { request_id: second, .. } = events.try_recv().unwrap()
        else {
            panic!("expected replacement")
        };
        assert_ne!(first, second);
        for allow in [true, false] {
            session.answer_permission(&first, allow, None).await;
            assert!(matches!(
                second_reply.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
            assert!(session.pending.contains_key(&second));
        }
        session.answer_permission(&second, true, Some("yes")).await;
        assert_eq!(second_reply.await.unwrap()["outcome"]["optionId"], "yes");
    }

    async fn emit_looping_message(session: &mut AcpSession) {
        let text = format!("Done.\n{}", "</invoke>\n".repeat(60));
        let elided = crate::adapters::degenerate::elide(&text).expect("degenerate");
        let row = serde_json::json!({
            "type": "text", "role": "assistant", "text": elided.text, "degraded": true,
        });
        session.emit_out("acp-1", Out::Message(row)).await;
        session.emit_out("acp-1", Out::Message(elided.notice_payload(None))).await;
    }

    fn end_turn() -> Value {
        serde_json::json!({ "stopReason": "end_turn" })
    }

    fn drain(rx: &mut mpsc::Receiver<AdapterEvent>) -> Vec<AdapterEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn idle_details(events: &[AdapterEvent]) -> Vec<Option<String>> {
        events
            .iter()
            .filter_map(|event| match event {
                AdapterEvent::Status { tempo, detail, .. } if tempo.as_deref() == Some("idle") => {
                    Some(detail.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_turn_with_runaway_output_ends_degraded_not_plain_idle() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, mut rx) = test_session(dir.path(), false);
        emit_looping_message(&mut session).await;
        assert!(session.on_turn_done(Ok(Ok(end_turn()))).await);
        assert_eq!(idle_details(&drain(&mut rx)), vec![Some(DEGRADED_DETAIL.to_owned())]);

        session.turn = Some(Turn { turn_id: None, degraded: false });
        assert!(session.on_turn_done(Ok(Ok(end_turn()))).await);
        assert_eq!(idle_details(&drain(&mut rx)), vec![None], "a clean turn stays plain idle");
    }

    #[tokio::test]
    async fn a_replay_that_goes_on_after_the_load_answer_stores_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, mut rx) = test_session(dir.path(), false);
        session.params.resume = Some(Resume { session_id: "acp-1".to_owned(), started_at_ms: 1 });
        let said = |kind: &str| {
            serde_json::json!({ "update": {
                "sessionUpdate": kind, "content": { "type": "text", "text": "Done." },
            } })
        };
        for kind in ["user_message_chunk", "agent_thought_chunk", "agent_message_chunk"] {
            session.on_update("acp-1", &said(kind)).await;
        }
        session.flush_streamed("acp-1").await;
        assert!(drain(&mut rx).is_empty());

        session.turns = 1;
        session.on_update("acp-1", &said("agent_message_chunk")).await;
        session.flush_streamed("acp-1").await;
        assert_eq!(drain(&mut rx).len(), 1, "the first turn after it is told");
    }

    #[tokio::test]
    async fn a_oneshot_turn_with_runaway_output_ends_degraded_not_completed() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, mut rx) = test_session(dir.path(), true);
        emit_looping_message(&mut session).await;
        assert!(!session.on_turn_done(Ok(Ok(end_turn()))).await);
        let ended = drain(&mut rx).into_iter().find_map(|event| match event {
            AdapterEvent::SessionEnded { reason, .. } => Some(reason),
            _ => None,
        });
        assert_eq!(ended, Some(EndReason::Other { detail: DEGRADED_DETAIL.to_owned() }));
    }

    #[tokio::test]
    async fn a_turn_after_a_daemon_restart_is_not_counted_as_an_earlier_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut ids = Vec::new();
        for _process in 0..2 {
            let (mut session, mut rx) = test_session(dir.path(), false);
            session.turns = 1;
            let usage = TurnUsage { input_tokens: 5, ..TurnUsage::default() };
            session.emit_usage("acp-1", Some(usage)).await;
            ids.extend(drain(&mut rx).into_iter().filter_map(|event| match event {
                AdapterEvent::TokenUsage { message_id, .. } => Some(message_id),
                _ => None,
            }));
        }
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
    }

    #[tokio::test]
    async fn a_prompt_queued_behind_a_turn_is_answered_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, mut rx) = test_session(dir.path(), false);
        let id = Uuid::new_v4();
        let prompt = SessionCommand::Prompt {
            text: "and the tests?".to_owned(),
            ask_picks: None,
            command_id: Some(id),
            turn_id: None,
        };
        assert!(session.on_command(prompt).await);
        assert_eq!(session.queued.len(), 1);
        assert!(drain(&mut rx).iter().any(|event| matches!(
            event,
            AdapterEvent::CommandResult { command_id, ok: true, .. } if *command_id == id
        )));
    }

    #[tokio::test]
    async fn an_update_that_ends_a_turn_says_so_and_names_what_was_never_sent() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, mut rx) = test_session(dir.path(), false);
        session.queue("and the tests?".to_owned(), None, None).await;
        session.on_reexec().await;
        let events = drain(&mut rx);
        assert!(events.iter().any(|event| matches!(
            event,
            AdapterEvent::Message { payload, .. }
                if payload["text"].as_str().is_some_and(|t| t.contains("and the tests?"))
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AdapterEvent::Status { tempo: Some(tempo), .. } if tempo == "error"
        )));

        let (mut session, mut rx) = test_session(dir.path(), false);
        session.turn = None;
        session.on_reexec().await;
        assert!(drain(&mut rx).is_empty(), "an idle session has nothing to tell");
    }

    #[test]
    fn a_degraded_turn_keeps_the_stop_reason_alongside() {
        assert_eq!(turn_detail(None, false), None);
        assert_eq!(
            turn_detail(Some("turn interrupted".to_owned()), false).as_deref(),
            Some("turn interrupted")
        );
        assert_eq!(turn_detail(None, true).as_deref(), Some(DEGRADED_DETAIL));
        assert_eq!(
            turn_detail(Some("turn stopped: token limit reached".to_owned()), true).as_deref(),
            Some("turn degraded: runaway model output trimmed; turn stopped: token limit reached"),
        );
    }

    #[test]
    fn an_image_is_listed_as_a_file_for_an_agent_that_takes_none() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut session, _rx) = test_session(tmp.path(), false);
        session.params.prompt = Some("look".to_owned());
        session.params.attachments = vec!["/up/shot.png".to_owned(), "/up/notes.txt".to_owned()];

        session.init.image_prompts = false;
        assert_eq!(
            session.first_turn().as_deref(),
            Some("look\n\nAttached files:\n- /up/shot.png\n- /up/notes.txt")
        );

        session.init.image_prompts = true;
        assert_eq!(
            session.first_turn().as_deref(),
            Some("look\n\nAttached files:\n- /up/notes.txt"),
            "an agent that takes images gets the picture itself"
        );
    }

    #[test]
    fn image_blocks_carry_the_mime_type_of_the_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let png = tmp.path().join("shot.PNG");
        std::fs::write(&png, b"\x89PNG").unwrap();
        let block = image_block(png.to_str().unwrap()).unwrap();
        assert_eq!(block.mime_type, "image/png");
        assert_eq!(block.data_b64, "iVBORw==");
        let txt = tmp.path().join("notes.txt");
        std::fs::write(&txt, b"hi").unwrap();
        assert!(image_block(txt.to_str().unwrap()).is_none());
        assert!(image_block(tmp.path().join("missing.png").to_str().unwrap()).is_none());
    }
}
