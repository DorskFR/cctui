//! Codex adapter, enabled on every machine by default (the harness table in
//! `cctui_proto::adapter`) unless an `adapters_enabled` row disables it.
//!
//! Two modes, picked by config or env:
//!
//! - **Log-tail (default)** — watches `~/.codex/sessions/` and emits session
//!   events from file activity and a quiesce window, tunable via the
//!   `adapters_enabled.config` JSON.
//! - **UDS injection** (`config.mode = "uds"`) — forwards line-delimited
//!   [`AdapterEvent`] JSON from `$CCTUI_CODEX_SOCK`, defaulting to
//!   `$XDG_RUNTIME_DIR/cctui-codex.sock`, else a per-user private dir. Used by
//!   tests and tools that push events directly.

pub(crate) mod app_server;
pub mod codex_version_gate;
mod contract;
pub mod daemon;
mod log_tail;
mod model_list;
mod persist;
mod pty_view;
mod rate_limits;
pub mod sandbox_probe;
mod thread_list;
pub mod thread_read;

use std::path::PathBuf;

use cctui_proto::adapter::{AdapterCommand, AdapterEvent, PermissionMode};
use tokio::sync::mpsc;
use tracing::Instrument as _;

use crate::adapter_runtime::{
    Adapter, AdapterCtx, AdapterFactory, CommandOutcome, Handled, Interrupter, SessionDriver,
    run_command_loop, spawn_interrupt_pump,
};
use crate::adapters::diagnose::HarnessReport;
use crate::adapters::{StatusFields, command_result, session_ended};
use crate::client::ServerClient;
use app_server::{
    AppServerConfig, CodexLiveSnapshot, CodexSession, LiveSessionRegistry, RouteAction,
    SessionCommand, SessionRegistry, claim_for_resume, route_or_prepare_resume,
    spawn_resumed_session,
};
use cctui_proto::diagnose::{CodexDiagnose, SessionDiagnose};
use cctui_proto::hook_policy::{
    HookPolicy, HookPolicyStatus, SessionHookPolicy, no_direct_harness_rule,
};

static LIVE: std::sync::Mutex<Option<LiveSessionRegistry>> = std::sync::Mutex::new(None);

/// Hands the interrupt to the live session's own queue, which its event loop
/// polls ahead of its commands; the `turn/interrupt` outcome answers the ids.
struct CodexInterrupter;

#[async_trait::async_trait]
impl Interrupter for CodexInterrupter {
    async fn interrupt(&self, local_id: &str, command_ids: &[uuid::Uuid]) -> CommandOutcome {
        if app_server::raise_interrupt(local_id, command_ids) {
            Ok(Handled::Deferred)
        } else {
            tracing::warn!(%local_id, "codex: interrupt for non-live session");
            Err(anyhow::anyhow!("no live codex session to interrupt"))
        }
    }
}

/// Whether any live cctui codex session has a turn in flight, for the
/// app-server auto-cycle. `None` when a session does not answer its snapshot.
pub async fn turns_in_flight() -> Option<bool> {
    let live = LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let Some(live) = live else { return Some(false) };
    let ids: Vec<String> = live.lock().await.keys().cloned().collect();
    for id in ids {
        let snapshot = request_live_snapshot(&live, &id).await?;
        if snapshot.active_turn_id.is_some() {
            return Some(true);
        }
    }
    Some(false)
}

/// Served settings are the `service_tier` source when the spawn spec carries
/// none. Fail-closed on a missing/partial gateway env for an account-bound
/// session (see [`crate::adapters::gateway_env`]).
async fn resolve_launch(
    server: Option<&ServerClient>,
    machine_key: Option<&String>,
    local_id: &str,
    hint: &std::collections::BTreeMap<String, String>,
) -> anyhow::Result<crate::adapters::gateway_env::LaunchEnv> {
    crate::adapters::gateway_env::resolve_launch(
        "codex",
        server,
        machine_key,
        local_id,
        hint,
        crate::adapters::gateway_env::OPENAI_GATEWAY_KEYS,
    )
    .await
}

/// The rules and memories a launch carries, pulled without minting a
/// credential. `None` when no server is configured or the pull fails.
async fn resolve_context(
    server: Option<&ServerClient>,
    machine_key: Option<&String>,
    key: &str,
) -> Option<Vec<cctui_proto::api::SessionContextItem>> {
    let (Some(server), Some(mk)) = (server, machine_key) else { return None };
    match server.launch_context(mk, key).await {
        Ok(resp) => Some(resp.context),
        Err(e) => {
            tracing::warn!(%key, "codex: context pull failed: {e}");
            None
        }
    }
}

/// The tier for a codex launch: the spawn spec's resolved value, else the one
/// the gateway-env pull served. `None` on both leaves codex's own default.
fn spec_service_tier(
    spec_tier: Option<&str>,
    settings: Option<&serde_json::Value>,
) -> Option<String> {
    app_server::normalize_service_tier(spec_tier)
        .or_else(|| app_server::service_tier_from_settings(settings))
}

fn uses_uds_mode(config: &serde_json::Value) -> bool {
    config.get("mode").and_then(|v| v.as_str()) == Some("uds")
}

/// Why an `auto` spawn must not start, when the sandbox probe found bubblewrap
/// unusable. `None` lets the spawn proceed.
///
/// Only `auto` is gated. `ask` maps to `untrusted`, where every command is
/// human-approved and codex reruns a bwrap failure unsandboxed after approval,
/// so the session works; `yolo` asks for no sandbox in the first place. `auto`
/// is the one posture that silently relies on the sandbox for every command.
///
/// Only a userns denial refuses: an inconclusive probe says nothing about the
/// sandbox, and refusing on it would block every `auto` spawn with the wrong fix.
fn sandbox_refusal(
    mode: Option<cctui_proto::adapter::PermissionMode>,
    sandbox: Option<&cctui_proto::harness::CodexSandbox>,
    fallback: app_server::SandboxFallback,
) -> Option<String> {
    if mode != Some(cctui_proto::adapter::PermissionMode::Auto) {
        return None;
    }
    if fallback == app_server::SandboxFallback::FullAccess {
        return None;
    }
    match sandbox? {
        cctui_proto::harness::CodexSandbox::UsernsDenied { detail } => {
            Some(format!("{}\n{detail}", cctui_proto::harness::CODEX_SANDBOX_FIX))
        }
        cctui_proto::harness::CodexSandbox::Unknown { detail } => {
            tracing::warn!(%detail, "codex sandbox probe inconclusive; starting the auto spawn");
            None
        }
        cctui_proto::harness::CodexSandbox::Ok => None,
    }
}

pub struct CodexAdapter;

#[async_trait::async_trait]
impl Adapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }

    async fn start(&self, ctx: AdapterCtx) -> anyhow::Result<()> {
        if !uses_uds_mode(&ctx.config) {
            return run_default(ctx).await;
        }
        let path = resolve_socket_path(&ctx.config);
        let listener = crate::runtime::bind_private_socket(&path)
            .inspect_err(|err| tracing::error!(%err, "codex uds socket unavailable"))?;
        tracing::info!(socket = %path.display(), "codex adapter listening");

        crate::runtime::serve_event_socket(listener, &path, ctx.events, ctx.shutdown, "codex").await
    }
}

/// Default mode: the passive log-tail observes sessions
/// started outside cctui, while the app-server command pump drives sessions
/// that cctui spawns. They share a [`SessionRegistry`] so the log-tail skips
/// rollout files an app-server session already owns (no double-ingest).
async fn run_default(mut ctx: AdapterCtx) -> anyhow::Result<()> {
    let app_cfg = AppServerConfig::from_value(&ctx.config);
    sandbox_probe::refresh(&app_cfg.bin).await;
    let registry: SessionRegistry = SessionRegistry::default();
    let live: LiveSessionRegistry = LiveSessionRegistry::default();
    *LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(live.clone());

    let mut log = log_tail::LogTail::new(
        log_tail::LogTailConfig::from_value(&ctx.config),
        ctx.events.clone(),
        ctx.shutdown.clone(),
    );
    log.set_owned(registry.clone());
    let marks: log_tail::ResumeMarks = log_tail::ResumeMarks::default();
    log.set_resume_marks(marks.clone());
    let served = thread_read::ServedIds::default();
    log.set_served(served.clone());

    // The inventory shares `registry` so cctui-driven threads aren't emitted
    // twice, and leaves the log-tail alone when it can't run (codex missing,
    // sandbox/userns, auth). Disable with `inventory = false`.
    //
    // Seed the registry with the threads cctui drove before this daemon
    // (re)started, before any command runs: a restart drops the in-memory
    // registry, which would leave them unrevivable.
    let shared = daemon::SharedDaemon::new(app_cfg.bin.clone(), ctx.shutdown.clone());
    daemon::register_turn_transport(&shared);

    let restored = persist::load(&registry).await;
    if restored > 0 {
        tracing::info!(restored, "codex: session registry restored from state file");
    }
    if thread_list::ThreadListConfig::enabled(&ctx.config) {
        let cfg = thread_list::ThreadListConfig::from_value(&ctx.config);
        thread_list::rediscover_owned(&cfg, Some(&shared), &registry).await;
    }
    persist::save(&registry).await;

    let inventory_handle = if thread_list::ThreadListConfig::enabled(&ctx.config) {
        let seen = thread_list::SeenIds::default();
        let inv = thread_list::ThreadListInventory::new(
            thread_list::ThreadListConfig::from_value(&ctx.config),
            ctx.events.clone(),
            ctx.shutdown.clone(),
            registry.clone(),
            seen,
            served,
            Some(shared.clone()),
        );
        Some(tokio::spawn(inv.run()))
    } else {
        None
    };

    let log_handle = tokio::spawn(log.run());

    let interrupt_handle = ctx.interrupts.take().map(|queue| {
        spawn_interrupt_pump(
            "codex",
            queue,
            std::sync::Arc::new(CodexInterrupter),
            ctx.events.clone(),
            ctx.shutdown.clone(),
        )
    });

    let pty_watch_handle = ctx.pty_watch.take().map(|watches| {
        let pump =
            pty_view::PtyWatchPump::new(live.clone(), ctx.events.clone(), ctx.shutdown.clone());
        tokio::spawn(pump.run(watches))
    });

    let pump = CommandPump {
        events: ctx.events.clone(),
        live,
        registry,
        app_cfg,
        shutdown: ctx.shutdown,
        server: ctx.server,
        machine_key: ctx.machine_key,
        marks,
        shared,
    };
    pump.run(ctx.commands).await;
    log_handle.abort();
    if let Some(h) = pty_watch_handle {
        h.abort();
    }
    if let Some(h) = interrupt_handle {
        h.abort();
    }
    if let Some(h) = inventory_handle {
        h.abort();
    }
    Ok(())
}

/// Routes adapter commands. `Spawn` launches a new `codex app-server`-driven
/// session; the rest are forwarded to the owning session task by `local_id`
/// via the shared registry.
#[derive(Clone)]
struct CommandPump {
    events: mpsc::Sender<AdapterEvent>,
    live: LiveSessionRegistry,
    registry: SessionRegistry,
    app_cfg: AppServerConfig,
    shutdown: tokio_util::sync::CancellationToken,
    server: Option<ServerClient>,
    machine_key: Option<String>,
    marks: log_tail::ResumeMarks,
    shared: daemon::SharedDaemon,
}

#[async_trait::async_trait]
impl SessionDriver for CommandPump {
    fn adapter_id(&self) -> &'static str {
        "codex"
    }

    async fn spawn(
        &mut self,
        spec: cctui_proto::adapter::SessionSpec,
        command_id: Option<uuid::Uuid>,
        session_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        // The launch awaits server pulls; on its own task a stalled server
        // holds back only this spawn, not every later codex command.
        let pump = self.clone();
        tokio::spawn(
            async move { pump.spawn_session(&spec, command_id, session_id).await }
                .in_current_span(),
        );
        Ok(Handled::Deferred)
    }

    async fn fork(
        &mut self,
        parent_local_id: String,
        spec: cctui_proto::adapter::SessionSpec,
        command_id: Option<uuid::Uuid>,
        session_id: Option<String>,
        _extract: Option<cctui_proto::adapter::ForkExtract>,
    ) -> CommandOutcome {
        let pump = self.clone();
        tokio::spawn(
            async move { pump.fork_session(parent_local_id, &spec, command_id, session_id).await }
                .in_current_span(),
        );
        Ok(Handled::Deferred)
    }

    async fn permission_response(
        &mut self,
        local_id: String,
        request_id: String,
        allow: bool,
    ) -> CommandOutcome {
        self.forward(&local_id, SessionCommand::Permission { request_id, allow }).await;
        Ok(Handled::Deferred)
    }

    async fn send_message(&mut self, local_id: String, text: String) -> CommandOutcome {
        self.forward(&local_id, SessionCommand::Send { text, command_id: None, turn_id: None })
            .await;
        Ok(Handled::Deferred)
    }

    async fn reply(
        &mut self,
        local_id: String,
        text: String,
        _ask_picks: Option<Vec<Vec<usize>>>,
        _env: std::collections::BTreeMap<String, String>,
        command_id: Option<uuid::Uuid>,
        turn_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.forward(&local_id, SessionCommand::Send { text, command_id, turn_id }).await;
        Ok(Handled::Deferred)
    }

    async fn kill(&mut self, local_id: String, signal: Option<i32>) -> CommandOutcome {
        self.forward(&local_id, SessionCommand::Kill { signal }).await;
        Ok(Handled::Deferred)
    }

    async fn interrupt(
        &mut self,
        local_id: String,
        command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.interrupt_session(&local_id, command_id).await;
        Ok(Handled::Deferred)
    }

    async fn rename(&mut self, local_id: String, name: String) -> CommandOutcome {
        self.forward(&local_id, SessionCommand::Rename { name }).await;
        Ok(Handled::Deferred)
    }

    async fn remove(
        &mut self,
        local_id: String,
        _command_id: Option<uuid::Uuid>,
        _initiator: cctui_proto::adapter::RemoveInitiator,
    ) -> CommandOutcome {
        self.remove_session(local_id).await;
        Ok(Handled::Done)
    }

    async fn resume(
        &mut self,
        local_id: String,
        _working_dir: Option<String>,
        _env: std::collections::BTreeMap<String, String>,
        command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let pump = self.clone();
        tokio::spawn(
            async move {
                let error = pump.reopen(&local_id).await.err().map(|err| err.to_string());
                if let Some(error) = &error {
                    tracing::warn!(%local_id, %error, "codex: resume failed");
                }
                let Some(command_id) = command_id else { return };
                let result = AdapterEvent::CommandResult { command_id, ok: error.is_none(), error };
                crate::adapters::emit(&pump.events, result).await;
            }
            .in_current_span(),
        );
        Ok(Handled::Deferred)
    }

    async fn set_model(
        &mut self,
        local_id: String,
        model: Option<String>,
        effort: Option<String>,
        command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.forward(&local_id, SessionCommand::SetModel { model, effort, command_id }).await;
        Ok(Handled::Deferred)
    }

    async fn diagnose(&mut self, local_id: String, request_id: uuid::Uuid) -> CommandOutcome {
        let report = build_diagnose(
            &self.live,
            &self.registry,
            self.server.as_ref(),
            self.machine_key.as_ref(),
            &local_id,
        )
        .await;
        let _ = self
            .events
            .send(AdapterEvent::Diagnose { local_id, request_id, report: Box::new(report) })
            .await;
        Ok(Handled::Deferred)
    }

    async fn resume_marks(&mut self, marks: Vec<(String, u64)>) -> CommandOutcome {
        // the tail needs the marks before it adopts a rollout:
        // they are the only evidence of where the server's copy
        // of the transcript actually stops.
        if let Ok(mut store) = self.marks.lock() {
            store.extend(marks.iter().cloned());
        }
        announce_resume_marks(&self.registry, &self.events, &marks).await;
        Ok(Handled::Deferred)
    }
}

impl CommandPump {
    async fn run(mut self, mut commands: mpsc::Receiver<AdapterCommand>) {
        let (events, shutdown) = (self.events.clone(), self.shutdown.clone());
        run_command_loop(&mut self, &mut commands, &events, &shutdown).await;
    }

    async fn forward(&self, local_id: &str, cmd: SessionCommand) {
        forward(
            &self.live,
            &self.registry,
            &self.events,
            &self.shutdown,
            self.server.as_ref(),
            self.machine_key.as_ref(),
            &self.app_cfg,
            Some(&self.shared),
            local_id,
            cmd,
        )
        .await;
    }

    async fn reject(&self, command_id: Option<uuid::Uuid>, error: String) {
        command_result(&self.events, command_id, Some(error)).await;
    }

    /// Per-spawn permission posture: override the host default `sandbox_mode`
    /// and `approval_policy`. None → keep the `daemon.toml` defaults (which a
    /// no-userns host sets to full-access). The mapping lives in
    /// `PermissionMode::codex_sandbox_approval` and is the only one: every
    /// spawn path, dispatched children included, arrives here. Effort (codex:
    /// low/medium/high/xhigh), model family and service tier likewise.
    fn launch_cfg(
        &self,
        spec: &cctui_proto::adapter::SessionSpec,
        served_settings: Option<&serde_json::Value>,
    ) -> AppServerConfig {
        let mut cfg = self.app_cfg.clone();
        if let Some(mode) = spec.permission_mode {
            cfg.set_permission_mode(mode);
        }
        if let Some(effort) = spec.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
            cfg.reasoning_effort = Some(effort.to_owned());
        }
        if let Some(model) = spec.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            cfg.model = Some(model.to_owned());
        }
        cfg.service_tier = spec_service_tier(spec.service_tier.as_deref(), served_settings);
        cfg.hook_policy = spec.hook_policy.clone().filter(|p| !p.rules.is_empty());
        cfg
    }

    /// The launch preflight for a codex thread: the limit hold, plus the
    /// readiness wait when this session declares a `CctuiAgent` relay. Bound
    /// to its card only once codex has minted the thread id.
    fn preflight(
        &self,
        model: Option<String>,
        agent_mcp: Option<&crate::adapters::agent_mcp::AgentMcp>,
    ) -> crate::preflight::Preflight {
        crate::preflight::Preflight::new(self.events.clone(), model)
            .with_limits(self.server.as_ref(), self.machine_key.as_deref())
            .with_relay(agent_mcp.map(|relay| relay.session_key().to_owned()))
    }

    // codex mints its own thread id, so the server-pre-minted `session_id` is
    // not the thread's id: it keys the launch and is echoed as `spawn_key` on
    // `SessionStarted`, which is how the server moves the gateway token onto
    // the thread id.
    async fn spawn_session(
        &self,
        spec: &cctui_proto::adapter::SessionSpec,
        command_id: Option<uuid::Uuid>,
        session_id: Option<uuid::Uuid>,
    ) {
        let Some(working_dir) = spec.working_dir.clone() else {
            tracing::error!("codex spawn: working_dir required");
            self.reject(command_id, "working_dir required".to_owned()).await;
            return;
        };
        if let Some(refusal) = sandbox_refusal(
            spec.permission_mode,
            sandbox_probe::last().as_ref(),
            self.app_cfg.sandbox_fallback,
        ) {
            tracing::error!(%refusal, "codex spawn: refusing an auto spawn with no usable sandbox");
            self.reject(command_id, refusal).await;
            return;
        }
        // pull the launch-time gateway env from the server's durable binding,
        // keyed by the id the server bound the gateway token to — the
        // pre-minted session id when present, else `command_id` (codex mints
        // its own thread id, so the server keys its token on command_id,
        // spawn.rs). Never pull with an empty id (it would hit
        // `/sessions//gateway-env` and never match). Merge over the carried
        // `spec.env`. Fail-closed: an account-bound session with empty gateway
        // env refuses to launch rather than starting env-less and 401ing.
        let launch_key = session_id.or(command_id).map_or_else(String::new, |id| id.to_string());
        let launch = match resolve_launch(
            self.server.as_ref(),
            self.machine_key.as_ref(),
            &launch_key,
            &spec.env,
        )
        .await
        {
            Ok(launch) => launch,
            Err(err) => {
                tracing::error!(%err, "codex spawn: refusing env-less launch");
                self.reject(command_id, err.to_string()).await;
                return;
            }
        };
        // Keyed by the launch key, not the thread id codex has yet to mint:
        // `register_thread` binds it as an alias so the id the tools were told
        // keeps resolving.
        let skills = crate::plugins::resolve_session_skills(
            self.server.as_ref(),
            &launch_key,
            &launch.plugins,
        )
        .await;
        // The CommandResult for `command_id` is deferred to the session
        // driver: it reports ok only after `thread/start` succeeds.
        let cfg = self.launch_cfg(spec, launch.settings.as_ref());
        // Stage spawn attachments. A staging failure is fatal to the spawn —
        // silently dropping a file the user expects the session to read is the
        // P0 bug this fixes. Keyed by the same id the gateway env used so the
        // staging dir is stable across the session lifetime.
        let attachments =
            match crate::adapters::uploads::stage_bootstrap(&launch_key, &spec.bootstrap) {
                Ok(paths) => paths,
                Err(err) => {
                    tracing::error!(%err, "codex spawn: attachment staging failed");
                    self.reject(command_id, format!("attachment staging failed: {err}")).await;
                    return;
                }
            };
        let agent_mcp = crate::adapters::agent_mcp::AgentMcp::for_capability(
            &launch_key,
            launch.spawn_capability.as_ref(),
        )
        .map(|m| m.with_lent(crate::lent_tool::find(&launch.plugins)));
        let preflight = self.preflight(cfg.model.clone(), agent_mcp.as_ref());
        let session = CodexSession::new_fresh(
            cfg,
            working_dir,
            launch.env.clone(),
            spec.prompt.clone(),
            spec.name.clone(),
            attachments,
            command_id,
            session_id.map(|id| id.to_string()),
            spec.parent_local_id.clone(),
            self.events.clone(),
            self.live.clone(),
            self.registry.clone(),
            self.shutdown.clone(),
        )
        .with_agent_mcp(agent_mcp)
        .with_preflight(Some(preflight))
        .with_session_context(launch.context.clone(), Some(launch_key.clone()))
        .with_skills(skills);
        tokio::spawn(async move {
            if let Err(err) = session.run().await {
                tracing::error!(%err, "codex app-server session ended in error");
            }
        });
    }

    /// Fork an existing thread into a new one seeded from its history.
    /// Mirrors Spawn for cfg overrides (permission/effort/model) but launches
    /// via thread/fork.
    async fn fork_session(
        &self,
        parent_local_id: String,
        spec: &cctui_proto::adapter::SessionSpec,
        command_id: Option<uuid::Uuid>,
        session_id: Option<String>,
    ) {
        let working_dir = spec.working_dir.clone().unwrap_or_else(|| parent_local_id.clone());
        // resolve gateway env keyed by the child session id the server
        // pre-minted + bound the gateway token to (falling back to the parent
        // thread id when absent), and fail closed on an account-bound fork
        // with empty env — same contract as Spawn.
        let launch_key = session_id.clone().unwrap_or_else(|| parent_local_id.clone());
        let (env, served_settings, plugins, mut context, recorded_mode) = match resolve_launch(
            self.server.as_ref(),
            self.machine_key.as_ref(),
            &launch_key,
            &spec.env,
        )
        .await
        {
            Ok(launch) => {
                let recorded_mode = launch.mode();
                (launch.env, launch.settings, launch.plugins, launch.context, recorded_mode)
            }
            Err(err) => {
                tracing::error!(%err, "codex fork: refusing env-less launch");
                self.reject(command_id, err.to_string()).await;
                return;
            }
        };
        let context_key = fork_context_key(session_id.as_deref(), command_id);
        if let Some(key) = &context_key
            && let Some(own) =
                resolve_context(self.server.as_ref(), self.machine_key.as_ref(), key).await
        {
            context = own;
        }
        let mut cfg = self.launch_cfg(spec, served_settings.as_ref());
        let parent = self.registry.lock().await.get(&parent_local_id).map(|r| r.cfg.clone());
        if spec.permission_mode.is_none() {
            inherit_permissions(&mut cfg, parent.as_ref(), recorded_mode);
        } else if let Some(parent) = parent.as_ref().filter(|cfg| cfg.hook_policy.is_some()) {
            cfg.keep_network_of(parent);
        }
        let parent_policy = parent.and_then(|cfg| cfg.hook_policy);
        cfg.hook_policy = inherit_hook_policy(parent_policy, cfg.hook_policy.take());
        let preflight = self.preflight(cfg.model.clone(), None);
        let skills =
            crate::plugins::resolve_session_skills(self.server.as_ref(), &launch_key, &plugins)
                .await;
        // Stage fork attachments, fatal on failure — same contract as spawn.
        let stage_id = session_id.unwrap_or_else(|| parent_local_id.clone());
        let attachments =
            match crate::adapters::uploads::stage_bootstrap(&stage_id, &spec.bootstrap) {
                Ok(paths) => paths,
                Err(err) => {
                    tracing::error!(%err, "codex fork: attachment staging failed");
                    self.reject(command_id, format!("attachment staging failed: {err}")).await;
                    return;
                }
            };
        let session = CodexSession::new_fork(
            cfg,
            working_dir,
            env,
            parent_local_id,
            spec.prompt.clone(),
            spec.name.clone(),
            attachments,
            command_id,
            self.events.clone(),
            self.live.clone(),
            self.registry.clone(),
            self.shutdown.clone(),
        )
        .with_preflight(Some(preflight))
        .with_session_context(context, Some(context_key.unwrap_or(launch_key)))
        .with_skills(skills);
        tokio::spawn(async move {
            if let Err(err) = session.run().await {
                tracing::error!(%err, "codex app-server fork ended in error");
            }
        });
    }

    /// `turn/interrupt` only makes sense for a LIVE session (a hibernated
    /// thread has no in-flight turn to abort). When delivered, the session
    /// driver answers `command_id` from the correlated `turn/interrupt`
    /// JSON-RPC outcome; a non-delivery is reported as a failure here so the
    /// webui can say so.
    async fn interrupt_session(&self, local_id: &str, command_id: Option<uuid::Uuid>) {
        let delivered = matches!(
            route_or_prepare_resume(
                &self.live,
                &self.registry,
                local_id,
                SessionCommand::Interrupt { command_id },
            )
            .await,
            RouteAction::Delivered
        );
        if !delivered {
            self.reject(command_id, "no live codex session to interrupt".to_owned()).await;
            tracing::warn!(%local_id, "codex: interrupt for non-live session");
        }
    }

    /// Stop the live worker, drop the durable record, then archive the thread
    /// natively so it disappears from codex's own views too — the analogue of
    /// claude's `claude rm`, keeping the transcript recoverable. Idempotent:
    /// archiving an already-archived / missing thread succeeds. Runs off the
    /// pump so a 30s app-server spawn can't stall other commands.
    async fn remove_session(&self, local_id: String) {
        self.forward(&local_id, SessionCommand::Kill { signal: None }).await;
        self.registry.lock().await.remove(&local_id);
        persist::save(&self.registry).await;
        let cfg = self.app_cfg.clone();
        let shared_for_op = self.shared.clone();
        tokio::spawn(async move {
            if let Err(err) = app_server::run_thread_lifecycle(
                &cfg,
                Some(&shared_for_op),
                &local_id,
                app_server::LifecycleOp::Archive,
            )
            .await
            {
                tracing::warn!(%local_id, %err, "codex: native thread/archive failed");
            }
        });
    }

    /// Un-archive the thread so it reappears in codex's own views. The next
    /// message revives it from its record, so a thread codex cannot name any
    /// more is an error here; one that was never archived is not.
    async fn reopen(&self, local_id: &str) -> anyhow::Result<()> {
        let unarchived = app_server::run_thread_lifecycle(
            &self.app_cfg,
            Some(&self.shared),
            local_id,
            app_server::LifecycleOp::Unarchive,
        )
        .await;
        if self.registry.lock().await.contains_key(local_id) {
            return Ok(());
        }
        let Some(record) =
            thread_list::recover_record(&self.app_cfg, Some(&self.shared), local_id).await
        else {
            unarchived?;
            anyhow::bail!("codex no longer has this thread");
        };
        self.registry.lock().await.entry(local_id.to_owned()).or_insert(record);
        persist::save(&self.registry).await;
        Ok(())
    }
}

/// Re-announce the cctui-owned threads the server still believes are live:
/// only a `SessionStarted` reverts `daemon_lost`, and owned threads have no
/// other event source after a reconnect (the inventory and the log-tail both
/// skip them). The source must stay `codex-app-server` — the server merges
/// metadata, so a different value would downgrade the live driver's.
async fn announce_resume_marks(
    registry: &SessionRegistry,
    events: &mpsc::Sender<AdapterEvent>,
    marks: &[(String, u64)],
) {
    let known: Vec<(String, String)> = {
        let guard = registry.lock().await;
        marks
            .iter()
            .filter_map(|(local_id, _)| {
                guard.get(local_id).map(|r| (local_id.clone(), r.cwd.clone()))
            })
            .collect()
    };
    for (local_id, cwd) in known {
        events
            .send(AdapterEvent::SessionStarted {
                local_id,
                meta: cctui_proto::adapter::SessionMeta {
                    working_dir: Some(cwd),
                    parent_local_id: None,
                    extra: serde_json::json!({ "source": "codex-app-server", "replayed": true }),
                },
            })
            .await
            .ok();
    }
}

/// Assemble the adapter-neutral diagnose report for a codex session:
/// the claude-only facts come back `missing`, and the codex section carries the
/// app-server / thread / rpc / rollout state. Gathered from the live driver
/// (via a `SessionCommand::Diagnose` round-trip) when one is running, else from
/// the durable registry record for a hibernated thread.
async fn build_diagnose(
    live: &LiveSessionRegistry,
    registry: &SessionRegistry,
    server: Option<&ServerClient>,
    machine_key: Option<&String>,
    local_id: &str,
) -> SessionDiagnose {
    let now_ms = crate::adapters::now_unix_ms();
    let live_present = live.lock().await.contains_key(local_id);
    let record = registry.lock().await.get(local_id).cloned();
    let registered = record.is_some();

    let snapshot = if live_present { request_live_snapshot(live, local_id).await } else { None };

    let has_turn = snapshot.as_ref().and_then(|s| s.active_turn_id.as_ref()).is_some();
    let (verdict, state) = if live_present {
        if has_turn { ("active/working", "working") } else { ("idle", "idle") }
    } else if registered {
        ("hibernated", "hibernated")
    } else {
        ("unknown session", "unknown")
    };
    let auth_state = record.as_ref().map(|r| {
        if r.env.keys().any(|k| k == "OPENAI_BASE_URL" || k == "OPENAI_API_KEY") {
            "gateway env present".to_owned()
        } else {
            "no gateway env (default upstream)".to_owned()
        }
    });
    let registry_live_mismatch = (live_present && !registered)
        .then(|| "live command channel exists but no durable registry record".to_owned());

    let codex = CodexDiagnose {
        codex_version: snapshot.as_ref().and_then(|s| s.codex_version.clone()),
        min_version: contract::CODEX_TURNS_LIST_MIN_VERSION.to_owned(),
        version_supported: snapshot
            .as_ref()
            .and_then(|s| s.codex_version.as_deref())
            .map(contract::version_supported),
        transport: "stdio".to_owned(),
        app_server_pid: snapshot.as_ref().and_then(|s| s.pid),
        live: live_present,
        registered,
        thread_id: Some(local_id.to_owned()),
        active_turn_id: snapshot.as_ref().and_then(|s| s.active_turn_id.clone()),
        turn_status: if has_turn { "working".to_owned() } else { "idle".to_owned() },
        pending_rpc_count: snapshot
            .as_ref()
            .map_or(0, |s| u32::try_from(s.pending_rpc_methods.len()).unwrap_or(u32::MAX)),
        pending_rpc_methods: snapshot
            .as_ref()
            .map(|s| s.pending_rpc_methods.clone())
            .unwrap_or_default(),
        protocol_errors: snapshot.as_ref().map(|s| s.protocol_errors.clone()).unwrap_or_default(),
        stderr_tail: snapshot.as_ref().map(|s| s.stderr_tail.clone()).unwrap_or_default(),
        rpc_tail: snapshot.as_ref().map(|s| s.rpc_tail.clone()).unwrap_or_default(),
        rollout_path: snapshot.as_ref().and_then(|s| s.rollout_path.clone()),
        rollout_size_bytes: snapshot.as_ref().and_then(|s| s.rollout_size_bytes),
        auth_state,
        registry_live_mismatch,
    };

    let base = HarnessReport {
        adapter: "codex",
        source: "codex-adapter",
        not_applicable: ("codex", "claude-only fact; see the codex section"),
        verdict,
        state,
        server_configured: server.is_some() && machine_key.is_some(),
    };
    SessionDiagnose { codex: Some(codex), ..base.build(local_id, now_ms) }
}

/// Round-trip a `SessionCommand::Diagnose` to the live session driver, bounded
/// so a wedged session can't stall the report.
async fn request_live_snapshot(
    live: &LiveSessionRegistry,
    local_id: &str,
) -> Option<CodexLiveSnapshot> {
    let sender = live.lock().await.get(local_id).cloned()?;
    if !app_server::reads_commands(&sender) {
        return None;
    }
    let (tx, mut rx) = mpsc::channel(1);
    if sender.send(SessionCommand::Diagnose { reply: tx }).await.is_err() {
        return None;
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.ok().flatten()
}

enum DispatchOutcome {
    Handled(bool),
    Missing,
}

/// A fork keeps every rule its parent thread ran under and adds its own.
fn inherit_hook_policy(parent: Option<HookPolicy>, own: Option<HookPolicy>) -> Option<HookPolicy> {
    let mut rules = parent.map(|p| p.rules).unwrap_or_default();
    for rule in own.into_iter().flat_map(|p| p.rules) {
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    (!rules.is_empty()).then_some(HookPolicy { rules })
}

/// A fork that names no mode runs with its parent's permissions, as this daemon
/// or the server knows them, and asks when neither does.
fn inherit_permissions(
    cfg: &mut AppServerConfig,
    parent: Option<&AppServerConfig>,
    recorded: Option<PermissionMode>,
) {
    if let Some(parent) = parent.filter(|parent| parent.hook_policy.is_some()) {
        cfg.sandbox_mode.clone_from(&parent.sandbox_mode);
        cfg.approval_policy.clone_from(&parent.approval_policy);
        cfg.network_access = parent.network_access;
    } else {
        cfg.set_permission_mode(recorded.unwrap_or(PermissionMode::Ask));
    }
}

/// The key a fork's own context set is recorded under when its env is pulled
/// under another id: codex mints the fork's thread id itself, so the server
/// records the set under the fork's `command_id`.
fn fork_context_key(session_id: Option<&str>, command_id: Option<uuid::Uuid>) -> Option<String> {
    match session_id {
        Some(_) => None,
        None => command_id.map(|id| id.to_string()),
    }
}

/// Whether a resume must re-pull the gateway env. A stored credential means the
/// launch already resolved one, so pulling again would be redundant; a restored
/// record keeps its base URL, so emptiness alone does not answer this.
fn resume_needs_env_pull(env: &std::collections::BTreeMap<String, String>) -> bool {
    !env.contains_key("OPENAI_API_KEY")
}

#[allow(clippy::too_many_arguments)]
async fn dispatch(
    live: &LiveSessionRegistry,
    registry: &SessionRegistry,
    events: &mpsc::Sender<AdapterEvent>,
    shutdown: &tokio_util::sync::CancellationToken,
    server: Option<&ServerClient>,
    machine_key: Option<&String>,
    local_id: &str,
    cmd: SessionCommand,
) -> DispatchOutcome {
    match route_or_prepare_resume(live, registry, local_id, cmd).await {
        RouteAction::Delivered => DispatchOutcome::Handled(true),
        RouteAction::Resume { mut record, command } if command.is_resumable() => {
            tracing::info!(%local_id, ?command, "codex: resuming hibernated app-server session");
            // A thread rediscovered from `thread/list` is seeded env-less, so its
            // first resume would 401 for an account-bound session; re-pull under
            // the same fail-closed contract as spawn/fork.
            // Skills are not persisted: a resume on this daemon recalls what
            // the launch resolved, and a rediscovered thread re-derives them
            // from the same pull that re-mints its credential.
            let mut skills = crate::plugins::recall_skills(local_id).unwrap_or_default();
            let context = if resume_needs_env_pull(&record.env) {
                match resolve_launch(server, machine_key, local_id, &record.env).await {
                    Ok(launch) => {
                        let asked = server.is_some() && machine_key.is_some();
                        let rebuilt = record.cfg.hook_policy.is_none();
                        if let Err(err) =
                            restore_hook_policy(&mut record.cfg, launch.hook_policy.as_ref(), asked)
                        {
                            return refuse_resume(events, local_id, &command, err).await;
                        }
                        if record.cfg.restore_permissions(launch.mode(), rebuilt) {
                            let _ = events.send(app_server::unknown_mode_notice(local_id)).await;
                        }
                        let settings = launch.settings;
                        skills = crate::plugins::resolve_session_skills(
                            server,
                            local_id,
                            &launch.plugins,
                        )
                        .await;
                        record.env = launch.env;
                        record.spawn_relay = record.spawn_relay
                            || launch.spawn_capability.as_ref().is_some_and(|c| !c.is_empty());
                        // A rediscovered thread has no cached tier; adopt the
                        // served one rather than resuming on codex's default.
                        record.cfg.service_tier =
                            record.cfg.service_tier.take().or_else(|| {
                                app_server::service_tier_from_settings(settings.as_ref())
                            });
                        launch.context
                    }
                    Err(err) => {
                        return refuse_resume(events, local_id, &command, &err.to_string()).await;
                    }
                }
            } else {
                resolve_context(server, machine_key, local_id).await.unwrap_or_default()
            };
            let commands = vec![command];
            let Some(inbox) = claim_for_resume(live, events, local_id, &commands).await else {
                return DispatchOutcome::Handled(true);
            };
            spawn_resumed_session(
                record,
                local_id,
                inbox,
                commands,
                skills,
                context,
                events.clone(),
                live.clone(),
                registry.clone(),
                shutdown.clone(),
            );
            DispatchOutcome::Handled(true)
        }
        RouteAction::Resume { command, .. } => {
            tracing::warn!(%local_id, ?command, "codex: command cannot be applied to hibernated session");
            fail_command(events, &command, "codex session is hibernated").await;
            if matches!(command, SessionCommand::Kill { .. }) {
                registry.lock().await.remove(local_id);
                persist::save(registry).await;
                crate::adapters::emit(
                    events,
                    AdapterEvent::SessionEnded {
                        local_id: local_id.to_owned(),
                        reason: cctui_proto::adapter::EndReason::Killed,
                    },
                )
                .await;
            }
            DispatchOutcome::Handled(false)
        }
        RouteAction::Missing => DispatchOutcome::Missing,
    }
}

async fn refuse_resume(
    events: &mpsc::Sender<AdapterEvent>,
    local_id: &str,
    command: &SessionCommand,
    error: &str,
) -> DispatchOutcome {
    tracing::error!(%local_id, %error, "codex resume: refused");
    let _ = events.send(failed_status(local_id, error)).await;
    fail_command(events, command, error).await;
    DispatchOutcome::Handled(false)
}

/// The rules a resumed thread runs under: what the server recorded for its
/// launch, and what this daemon still knows. A thread it knows nothing about
/// does not resume while the server is silent, and without a record it gets the
/// rule every launch carries.
fn restore_hook_policy(
    cfg: &mut AppServerConfig,
    recorded: Option<&SessionHookPolicy>,
    asked: bool,
) -> Result<(), &'static str> {
    if recorded.is_some_and(|r| r.status == Some(HookPolicyStatus::Applied) && r.rules.is_empty()) {
        return Err("the server recorded an applied hook policy but served no rules");
    }
    if recorded.is_none() && asked && cfg.hook_policy.is_none() {
        return Err("the server did not say which hook rules this session runs under, so it was \
                    not resumed without them. Reopen it first if it is archived, else try again.");
    }
    let recorded = recorded.map(|r| HookPolicy { rules: r.rules.clone() });
    let mut policy = inherit_hook_policy(recorded, cfg.hook_policy.take());
    if policy.is_none() && asked {
        policy = Some(HookPolicy { rules: vec![no_direct_harness_rule()] });
    }
    cfg.hook_policy = policy;
    Ok(())
}

async fn fail_command(events: &mpsc::Sender<AdapterEvent>, cmd: &SessionCommand, error: &str) {
    command_result(events, cmd.command_id(), Some(error.to_owned())).await;
}

fn failed_status(local_id: &str, detail: &str) -> AdapterEvent {
    StatusFields {
        state: Some("failed".to_owned()),
        detail: Some(detail.to_owned()),
        activity: Some("failure".to_owned()),
        ..StatusFields::default()
    }
    .event(local_id)
}

/// Surface a command that could not be routed anywhere: a `CommandResult`
/// when it carries an id, `SessionEnded` for a kill of an already-gone
/// session, a failed `Status` otherwise — never a silent drop.
async fn emit_missing_failure(
    events: &mpsc::Sender<AdapterEvent>,
    local_id: &str,
    cmd: &SessionCommand,
) {
    tracing::warn!(%local_id, ?cmd, "codex: no app-server session for command");
    fail_command(events, cmd, "no codex session for command").await;
    if matches!(cmd, SessionCommand::Kill { .. }) {
        session_ended(events, local_id, cctui_proto::adapter::EndReason::Killed).await;
        return;
    }
    let _ = events
        .send(failed_status(
            local_id,
            "codex session lost: no live app-server and no resumable thread record",
        ))
        .await;
}

/// Route a session command. When neither a live sender nor a durable record
/// exists, a resumable command triggers a bounded on-demand `thread/list`
/// probe to reconstruct the record before failing visibly.
#[allow(clippy::too_many_arguments)]
async fn forward(
    live: &LiveSessionRegistry,
    registry: &SessionRegistry,
    events: &mpsc::Sender<AdapterEvent>,
    shutdown: &tokio_util::sync::CancellationToken,
    server: Option<&ServerClient>,
    machine_key: Option<&String>,
    app_cfg: &AppServerConfig,
    daemon: Option<&daemon::SharedDaemon>,
    local_id: &str,
    cmd: SessionCommand,
) -> bool {
    match dispatch(live, registry, events, shutdown, server, machine_key, local_id, cmd.clone())
        .await
    {
        DispatchOutcome::Handled(handled) => handled,
        DispatchOutcome::Missing if cmd.is_resumable() => {
            tracing::warn!(%local_id, "codex: session unknown; attempting on-demand thread recovery");
            let (live, registry, events, shutdown) =
                (live.clone(), registry.clone(), events.clone(), shutdown.clone());
            let (server, machine_key) = (server.cloned(), machine_key.cloned());
            let app = app_cfg.clone();
            let daemon = daemon.cloned();
            let local_id = local_id.to_owned();
            tokio::spawn(async move {
                let Some(record) =
                    thread_list::recover_record(&app, daemon.as_ref(), &local_id).await
                else {
                    emit_missing_failure(&events, &local_id, &cmd).await;
                    return;
                };
                registry.lock().await.entry(local_id.clone()).or_insert(record);
                persist::save(&registry).await;
                let handled = dispatch(
                    &live,
                    &registry,
                    &events,
                    &shutdown,
                    server.as_ref(),
                    machine_key.as_ref(),
                    &local_id,
                    cmd.clone(),
                )
                .await;
                if matches!(handled, DispatchOutcome::Missing) {
                    emit_missing_failure(&events, &local_id, &cmd).await;
                }
            });
            true
        }
        DispatchOutcome::Missing => {
            emit_missing_failure(events, local_id, &cmd).await;
            false
        }
    }
}

fn resolve_socket_path(config: &serde_json::Value) -> PathBuf {
    if let Some(p) = config.get("socket_path").and_then(|v| v.as_str()) {
        return PathBuf::from(p);
    }
    if let Ok(p) = std::env::var("CCTUI_CODEX_SOCK") {
        return PathBuf::from(p);
    }
    crate::runtime::socket_path("cctui-codex.sock")
}

pub struct CodexFactory;

impl AdapterFactory for CodexFactory {
    fn id(&self) -> &'static str {
        "codex"
    }
    fn build(&self, _config: serde_json::Value) -> Box<dyn Adapter> {
        Box::new(CodexAdapter)
    }
    /// The uds mode has no session registry to stream rings from.
    fn pty_watch(&self, config: &serde_json::Value) -> bool {
        !uses_uds_mode(config)
    }

    fn interrupts(&self, config: &serde_json::Value) -> bool {
        !uses_uds_mode(config)
    }

    fn binary(&self, config: &serde_json::Value) -> Option<crate::adapter_runtime::BinarySpec> {
        Some(crate::adapter_runtime::BinarySpec {
            bin: AppServerConfig::from_value(config).bin,
            config_key: "codex_bin",
        })
    }
}

#[cfg(test)]
pub(crate) async fn run_command_pump_for_test(
    bin: &str,
    events: mpsc::Sender<AdapterEvent>,
    commands: mpsc::Receiver<AdapterCommand>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let app_cfg = AppServerConfig::from_value(&serde_json::json!({ "codex_bin": bin }));
    let pump = CommandPump {
        events,
        live: LiveSessionRegistry::default(),
        registry: SessionRegistry::default(),
        shared: daemon::SharedDaemon::new(app_cfg.bin.clone(), shutdown.clone()),
        app_cfg,
        shutdown,
        server: None,
        machine_key: None,
        marks: log_tail::ResumeMarks::default(),
    };
    pump.run(commands).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_proto::adapter::EndReason;
    use std::time::Duration;

    /// A spawn whose gateway-env pull the server never answers holds back
    /// only itself: a later command is served at once, and the spawn is
    /// refused when the pull times out.
    #[tokio::test]
    async fn a_stalled_spawn_pull_does_not_hold_back_the_next_command() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            while let Ok((sock, _)) = listener.accept() {
                std::mem::forget(sock);
            }
        });
        let (events, mut rx) = mpsc::channel(16);
        let (commands_tx, commands) = mpsc::channel(16);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let app_cfg = AppServerConfig::from_value(&serde_json::json!({ "codex_bin": "codex" }));
        let pump = CommandPump {
            events,
            live: LiveSessionRegistry::default(),
            registry: SessionRegistry::default(),
            shared: daemon::SharedDaemon::new(app_cfg.bin.clone(), shutdown.clone()),
            app_cfg,
            shutdown: shutdown.clone(),
            server: Some(ServerClient::with_timeouts(
                format!("http://{addr}"),
                Duration::from_millis(800),
                Duration::from_millis(800),
            )),
            machine_key: Some("machine-key".to_owned()),
            marks: log_tail::ResumeMarks::default(),
        };
        let pump = tokio::spawn(pump.run(commands));
        let spec: cctui_proto::adapter::SessionSpec = serde_json::from_value(serde_json::json!({
            "adapter_id": "codex",
            "working_dir": "/tmp",
            "prompt": "hi",
        }))
        .unwrap();
        let spawn_id = uuid::Uuid::new_v4();
        let request_id = uuid::Uuid::new_v4();
        commands_tx
            .send(AdapterCommand::Spawn { spec, command_id: Some(spawn_id), session_id: None })
            .await
            .unwrap();
        commands_tx
            .send(AdapterCommand::Diagnose { local_id: "nobody".to_owned(), request_id })
            .await
            .unwrap();

        let first = tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .expect("the second command was served while the spawn's pull stalled")
            .unwrap();
        assert!(
            matches!(first, AdapterEvent::Diagnose { request_id: got, .. } if got == request_id),
            "{first:?}"
        );
        let refusal = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(AdapterEvent::CommandResult { command_id, ok, error }) = rx.recv().await
                    && command_id == spawn_id
                {
                    return (ok, error.unwrap_or_default());
                }
            }
        })
        .await
        .expect("the stalled spawn got a verdict");
        assert!(!refusal.0, "a spawn with no answer from the server was accepted");
        assert!(refusal.1.contains("did not answer the gateway-env pull"), "{}", refusal.1);
        shutdown.cancel();
        drop(commands_tx);
        let _ = pump.await;
    }

    #[test]
    fn a_fork_keeps_its_parents_hook_rules_and_adds_its_own() {
        use cctui_proto::hook_policy::{HookEvent, HookRule, ToolClass};
        let rule = |command: &str| HookRule {
            event: HookEvent::PreToolUse,
            tool: ToolClass::Shell,
            command: command.into(),
            timeout_secs: None,
        };
        let parent = HookPolicy { rules: vec![rule("a"), rule("b")] };
        let own = HookPolicy { rules: vec![rule("b"), rule("c")] };
        assert_eq!(
            inherit_hook_policy(Some(parent.clone()), Some(own)),
            Some(HookPolicy { rules: vec![rule("a"), rule("b"), rule("c")] })
        );
        assert_eq!(inherit_hook_policy(Some(parent.clone()), None), Some(parent));
        assert_eq!(inherit_hook_policy(None, Some(HookPolicy::default())), None);
    }

    mod sandbox_gate {
        use cctui_proto::adapter::PermissionMode;
        use cctui_proto::harness::CodexSandbox;

        use super::super::app_server::SandboxFallback;
        use super::super::sandbox_refusal;

        fn denied() -> CodexSandbox {
            CodexSandbox::UsernsDenied {
                detail: "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted".to_owned(),
            }
        }

        #[test]
        fn an_auto_spawn_is_refused_with_the_fix_and_the_detail() {
            let refusal = sandbox_refusal(
                Some(PermissionMode::Auto),
                Some(&denied()),
                SandboxFallback::Error,
            )
            .expect("auto must be refused");
            assert!(refusal.contains("AppArmor"), "{refusal}");
            assert!(refusal.contains("RTM_NEWADDR"), "{refusal}");
        }

        /// `ask` is human-approved per command and codex reruns a bwrap failure
        /// unsandboxed after approval; `yolo` asked for no sandbox at all.
        #[test]
        fn ask_and_yolo_still_spawn() {
            for mode in [PermissionMode::Ask, PermissionMode::Yolo, PermissionMode::Whip] {
                assert!(
                    sandbox_refusal(Some(mode), Some(&denied()), SandboxFallback::Error).is_none(),
                    "{mode:?} must not be gated"
                );
            }
            assert!(sandbox_refusal(None, Some(&denied()), SandboxFallback::Error).is_none());
        }

        #[test]
        fn a_healthy_or_unprobed_sandbox_never_refuses() {
            assert!(
                sandbox_refusal(
                    Some(PermissionMode::Auto),
                    Some(&CodexSandbox::Ok),
                    SandboxFallback::Error
                )
                .is_none()
            );
            assert!(
                sandbox_refusal(Some(PermissionMode::Auto), None, SandboxFallback::Error).is_none()
            );
        }

        #[test]
        fn an_unknown_probe_failure_does_not_refuse_an_auto_spawn() {
            let unknown = CodexSandbox::Unknown {
                detail: "error: the following required arguments were not provided: \
                         --permission-profile <NAME>"
                    .to_owned(),
            };
            assert!(
                sandbox_refusal(Some(PermissionMode::Auto), Some(&unknown), SandboxFallback::Error)
                    .is_none()
            );
        }

        /// Dropping to no sandbox is a security downgrade, so it happens only
        /// when the operator opted in.
        #[test]
        fn the_full_access_fallback_lets_an_auto_spawn_through() {
            assert!(
                sandbox_refusal(
                    Some(PermissionMode::Auto),
                    Some(&denied()),
                    SandboxFallback::FullAccess
                )
                .is_none()
            );
        }
    }

    fn unrecoverable_cfg() -> AppServerConfig {
        AppServerConfig {
            bin: "/nonexistent/cctui-test-codex".to_owned(),
            ..AppServerConfig::default()
        }
    }

    async fn recv(rx: &mut mpsc::Receiver<AdapterEvent>) -> AdapterEvent {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("event before timeout")
            .expect("event channel open")
    }

    #[test]
    fn spawn_tier_prefers_the_spec_then_the_served_settings() {
        let served = serde_json::json!({"service_tier": "fast"});
        assert_eq!(spec_service_tier(Some("default"), Some(&served)).as_deref(), Some("default"));
        assert_eq!(spec_service_tier(None, Some(&served)).as_deref(), Some("fast"));
        assert_eq!(spec_service_tier(Some("bogus"), Some(&served)).as_deref(), Some("fast"));
        assert_eq!(spec_service_tier(None, None), None);
        assert_eq!(spec_service_tier(None, Some(&serde_json::json!({}))), None);
    }

    /// The relay fix must not have widened the resume into an unconditional
    /// capability pull: a record that already carries a credential still makes
    /// no gateway call.
    #[test]
    fn a_resume_with_a_stored_credential_still_does_not_re_pull_the_env() {
        let mut env = std::collections::BTreeMap::new();
        env.insert("OPENAI_API_KEY".to_owned(), "sk-live".to_owned());
        assert!(!resume_needs_env_pull(&env), "the double-pull guard must still hold");
        env.insert("OPENAI_BASE_URL".to_owned(), "https://cctui/gw".to_owned());
        assert!(!resume_needs_env_pull(&env));

        assert!(resume_needs_env_pull(&std::collections::BTreeMap::new()));
        let restored: std::collections::BTreeMap<String, String> =
            std::iter::once(("OPENAI_BASE_URL".to_owned(), "https://cctui/gw".to_owned()))
                .collect();
        assert!(
            resume_needs_env_pull(&restored),
            "a restored record keeps its base URL but has no credential, so it must pull"
        );
    }

    /// Logs each request's method and holds the handshake until `$GO` exists, so
    /// that the second command arrives during it.
    const SLOW_RESUME_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed 's/^[^}]*"id":\([0-9]*\).*$/\1/')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  printf '%s\n' "$method" >> '$LOG'
  case "$method" in
    initialize) until [ -e '$GO' ]; do sleep 0.05; done; echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"userAgent\":\"codex/0.144.1\"}}" ;;
    thread/resume) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"thread\":{\"id\":\"tid\",\"cwd\":\"/tmp\"}}}" ;;
    turn/start) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}" ;;
  esac
done
"#;

    #[tokio::test]
    async fn two_messages_to_a_hibernated_thread_start_one_app_server() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("methods.log");
        let go = dir.path().join("go");
        let bin = dir.path().join("codex");
        let script = SLOW_RESUME_SERVER
            .replace("$LOG", &log.to_string_lossy())
            .replace("$GO", &go.to_string_lossy());
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let live = LiveSessionRegistry::default();
        let registry = SessionRegistry::default();
        registry.lock().await.insert(
            "tid".to_owned(),
            app_server::SessionRecord {
                cfg: AppServerConfig {
                    bin: bin.to_string_lossy().into_owned(),
                    ..AppServerConfig::default()
                },
                cwd: "/tmp".to_owned(),
                name: None,
                env: std::collections::BTreeMap::new(),
                spawn_relay: false,
                started_at_ms: None,
            },
        );
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let mut waiting = std::collections::HashSet::new();
        for text in ["first", "second"] {
            let command_id = uuid::Uuid::new_v4();
            waiting.insert(command_id);
            let command = SessionCommand::Send {
                text: text.to_owned(),
                command_id: Some(command_id),
                turn_id: None,
            };
            let outcome =
                dispatch(&live, &registry, &tx, &shutdown, None, None, "tid", command).await;
            assert!(matches!(outcome, DispatchOutcome::Handled(true)));
        }
        std::fs::write(&go, "").unwrap();
        while !waiting.is_empty() {
            if let AdapterEvent::CommandResult { command_id, ok, error } = recv(&mut rx).await {
                assert!(ok, "{error:?}");
                waiting.remove(&command_id);
            }
        }
        shutdown.cancel();
        let methods = std::fs::read_to_string(&log).unwrap();
        let count = |method: &str| methods.lines().filter(|m| *m == method).count();
        assert_eq!(count("initialize"), 1, "one app-server drives the thread: {methods}");
        assert_eq!(count("turn/start"), 2, "both messages reach it: {methods}");
    }

    #[tokio::test]
    async fn resume_marks_re_announce_owned_threads_only() {
        let registry = SessionRegistry::default();
        registry.lock().await.insert(
            "owned-thread".to_owned(),
            app_server::SessionRecord {
                cfg: AppServerConfig::default(),
                cwd: "/tmp/work".to_owned(),
                name: None,
                env: std::collections::BTreeMap::new(),
                spawn_relay: false,
                started_at_ms: None,
            },
        );
        let (tx, mut rx) = mpsc::channel(8);
        announce_resume_marks(
            &registry,
            &tx,
            &[("owned-thread".to_owned(), 3), ("stranger".to_owned(), 7)],
        )
        .await;
        drop(tx);

        match recv(&mut rx).await {
            AdapterEvent::SessionStarted { local_id, meta } => {
                assert_eq!(local_id, "owned-thread");
                assert_eq!(meta.working_dir.as_deref(), Some("/tmp/work"));
                assert_eq!(meta.extra["source"], "codex-app-server");
            }
            other => panic!("expected SessionStarted, got {other:?}"),
        }
        assert!(rx.recv().await.is_none(), "unknown ids must not be announced");
    }

    #[tokio::test]
    async fn missing_non_resumable_command_emits_failed_status() {
        let (tx, mut rx) = mpsc::channel(8);
        let handled = forward(
            &LiveSessionRegistry::default(),
            &SessionRegistry::default(),
            &tx,
            &tokio_util::sync::CancellationToken::new(),
            None,
            None,
            &unrecoverable_cfg(),
            None,
            "ghost",
            SessionCommand::Permission { request_id: "r".to_owned(), allow: true },
        )
        .await;
        assert!(!handled);
        match recv(&mut rx).await {
            AdapterEvent::Status { local_id, state, detail, activity, .. } => {
                assert_eq!(local_id, "ghost");
                assert_eq!(state.as_deref(), Some("failed"));
                assert_eq!(activity.as_deref(), Some("failure"));
                assert!(detail.unwrap().contains("no live app-server"));
            }
            other => panic!("expected failed Status, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_kill_emits_session_ended() {
        let (tx, mut rx) = mpsc::channel(8);
        forward(
            &LiveSessionRegistry::default(),
            &SessionRegistry::default(),
            &tx,
            &tokio_util::sync::CancellationToken::new(),
            None,
            None,
            &unrecoverable_cfg(),
            None,
            "ghost",
            SessionCommand::Kill { signal: None },
        )
        .await;
        match recv(&mut rx).await {
            AdapterEvent::SessionEnded { local_id, reason } => {
                assert_eq!(local_id, "ghost");
                assert!(matches!(reason, EndReason::Killed));
            }
            other => panic!("expected SessionEnded, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_send_with_failed_recovery_emits_failed_status() {
        let (tx, mut rx) = mpsc::channel(8);
        let handled = forward(
            &LiveSessionRegistry::default(),
            &SessionRegistry::default(),
            &tx,
            &tokio_util::sync::CancellationToken::new(),
            None,
            None,
            &unrecoverable_cfg(),
            None,
            "ghost",
            SessionCommand::Send { text: "hi".to_owned(), command_id: None, turn_id: None },
        )
        .await;
        assert!(handled, "recovery is attempted asynchronously");
        match recv(&mut rx).await {
            AdapterEvent::Status { local_id, state, .. } => {
                assert_eq!(local_id, "ghost");
                assert_eq!(state.as_deref(), Some("failed"));
            }
            other => panic!("expected failed Status, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_set_model_failure_resolves_command_id() {
        let (tx, mut rx) = mpsc::channel(8);
        let command_id = uuid::Uuid::new_v4();
        forward(
            &LiveSessionRegistry::default(),
            &SessionRegistry::default(),
            &tx,
            &tokio_util::sync::CancellationToken::new(),
            None,
            None,
            &unrecoverable_cfg(),
            None,
            "ghost",
            SessionCommand::SetModel {
                model: Some("gpt-5-codex".to_owned()),
                effort: None,
                command_id: Some(command_id),
            },
        )
        .await;
        match recv(&mut rx).await {
            AdapterEvent::CommandResult { command_id: cid, ok, error } => {
                assert_eq!(cid, command_id);
                assert!(!ok);
                assert!(error.is_some());
            }
            other => panic!("expected CommandResult, got {other:?}"),
        }
        assert!(matches!(
            recv(&mut rx).await,
            AdapterEvent::Status { state: Some(s), .. } if s == "failed"
        ));
    }

    #[test]
    fn a_codex_fork_reads_its_own_context_under_its_command_id() {
        let command_id = uuid::Uuid::new_v4();
        assert_eq!(fork_context_key(None, Some(command_id)), Some(command_id.to_string()));
        assert_eq!(
            fork_context_key(Some("pre-minted"), Some(command_id)),
            None,
            "a pre-minted id already keys env and context alike"
        );
        assert_eq!(fork_context_key(None, None), None);
    }

    /// One canned HTTP response; yields the request head it was sent.
    async fn serve_once(response: String) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            sock.write_all(response.as_bytes()).await.unwrap();
            sock.shutdown().await.ok();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (format!("http://{addr}"), handle)
    }

    fn http_json(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn a_context_pull_reads_the_credential_free_route() {
        let body = r#"{"context":[{"kind":"rule","name":"house","title":"House","body":"be terse","version":4}]}"#;
        let (base, request) = serve_once(http_json("200 OK", body)).await;
        let server = ServerClient::new(base);
        let key = "mk-1".to_owned();
        let got = resolve_context(Some(&server), Some(&key), "thread-9").await.expect("pulled");
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].kind.as_str(), got[0].version), ("rule", 4));
        let head = request.await.unwrap();
        assert!(
            head.starts_with("GET /api/v1/daemon/sessions/thread-9/context?rules=true "),
            "never the minting gateway-env route: {head}"
        );
        assert!(head.to_ascii_lowercase().contains("authorization: bearer mk-1"), "{head}");
    }

    const THREAD: &str = "01a19cfc-f34c-7ef3-87f4-0288c6c8ab69";

    /// Writes the line that resumes or forks a thread to `$MARKER` and answers
    /// every request.
    const FAKE_RESUME_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^.*"id":\([0-9][0-9]*\).*$/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"method":"initialize"'*) result='{"userAgent":"codex/0.166.0"}' ;;
    *'"method":"thread/resume"'*|*'"method":"thread/fork"'*)
      printf '%s\n' "$line" > "$MARKER.part"; mv "$MARKER.part" "$MARKER"
      result='{"thread":{"id":"$THREAD","cwd":"/tmp"}}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

    /// How the daemon comes to resume a thread.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Resumed {
        /// Archived, reopened, then messaged.
        Reopened,
        /// Messaged when nothing here knows it any more.
        Forgotten,
        /// Messaged after a restart, its record read back from the state file.
        Restarted,
        /// The same with a record that an older daemon rebuilt without rules.
        RestartedBare,
        /// Forked while nothing here knows it.
        Forked,
        /// Forked after a restart.
        ForkedRestarted,
    }

    #[test]
    fn only_a_thread_nobody_knows_the_mode_of_falls_back_to_ask() {
        let auto = PermissionMode::from_session_label("auto");
        for (recorded, rebuilt, fell_back) in
            [(None, true, true), (auto, true, false), (None, false, false), (auto, false, false)]
        {
            let mut cfg = AppServerConfig::default();
            cfg.set_permission_mode(PermissionMode::Yolo);
            assert_eq!(
                cfg.restore_permissions(recorded, rebuilt),
                fell_back,
                "{recorded:?} {rebuilt}"
            );
            if fell_back {
                assert_eq!(cfg.permission_mode(), Some(PermissionMode::Ask));
            }
        }
    }

    /// A machine may set the network apart from the mode. A thread this daemon knows keeps it when
    /// it comes back or is forked in the same mode, and in a stricter one gets no more.
    #[test]
    fn a_known_thread_keeps_its_network() {
        for (own, network, server, want) in [
            ("on-request", true, "auto", true),
            ("on-request", false, "auto", false),
            ("untrusted", true, "ask", true),
            ("untrusted", false, "ask", false),
            ("untrusted", false, "yolo", false),
            ("on-request", false, "ask", false),
            ("on-request", true, "ask", true),
        ] {
            let mut known = AppServerConfig {
                approval_policy: own.to_owned(),
                network_access: network,
                hook_policy: Some(HookPolicy::default()),
                ..AppServerConfig::default()
            };
            let mode = PermissionMode::from_session_label(server).unwrap();
            let mut fork = AppServerConfig::default();
            fork.set_permission_mode(mode);
            fork.keep_network_of(&known);
            known.restore_permissions(Some(mode), false);
            let case = format!("{own} with network {network}, the server says {server}");
            assert_eq!(known.network_access, want, "{case}");
            if server == "yolo" {
                assert_eq!(known.approval_policy, own, "{case}");
            } else {
                assert_eq!(known.permission_mode(), Some(mode), "{case}");
                assert_eq!(fork.network_access, want, "fork of {case}");
            }
        }
    }

    /// The record of the thread as a restarted daemon reads it back, from one
    /// that saved it with a rule and launched it with `ask` or, `with_rule` off,
    /// rebuilt it from this machine's defaults.
    fn read_back(
        app_cfg: AppServerConfig,
        with_rule: bool,
    ) -> std::collections::HashMap<String, app_server::SessionRecord> {
        use cctui_proto::hook_policy::{HookEvent, HookRule, ToolClass};
        let kept = HookRule {
            event: HookEvent::PreToolUse,
            tool: ToolClass::Shell,
            command: "kept".to_owned(),
            timeout_secs: None,
        };
        let mut launched = app_cfg;
        if with_rule {
            launched.set_permission_mode(PermissionMode::Ask);
        }
        let record = app_server::SessionRecord {
            cfg: AppServerConfig {
                hook_policy: with_rule.then(|| HookPolicy { rules: vec![kept] }),
                ..launched
            },
            cwd: "/tmp".to_owned(),
            name: None,
            env: std::collections::BTreeMap::new(),
            spawn_relay: false,
            started_at_ms: None,
        };
        let saved = persist::to_json(&std::iter::once((THREAD.to_owned(), record)).collect());
        persist::from_json(&saved)
    }

    /// The shell commands of the hooks codex is told to run.
    async fn hooks_after(resumed: Resumed, response: String) -> Result<Vec<String>, String> {
        let params = params_after(resumed, response).await?;
        let groups = params["config"]["hooks"]["PreToolUse"].as_array().cloned();
        let commands = groups.into_iter().flatten();
        Ok(commands
            .filter_map(|group| group["hooks"][0]["command"].as_str().map(str::to_owned))
            .collect())
    }

    /// What codex is told when `resumed` happens on a machine whose default is
    /// full access and the server answers `response`; the error when it is
    /// refused.
    async fn params_after(resumed: Resumed, response: String) -> Result<serde_json::Value, String> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (marker, bin) = (dir.path().join("resume"), dir.path().join("codex"));
        let script = FAKE_RESUME_SERVER
            .replace("$MARKER", &marker.to_string_lossy())
            .replace("$THREAD", THREAD);
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let socket = dir.path().join("app-server.sock");
        let _codex = daemon::testserver::spawn(&socket, |method, _| match method {
            "thread/list" => serde_json::json!({ "data": [], "nextCursor": null }),
            "thread/read" => serde_json::json!({ "thread": {
                "id": THREAD, "cwd": "/tmp", "source": "vscode", "originator": "cctui",
            }}),
            _ => serde_json::json!({}),
        });
        let (base, _request) = serve_once(response).await;
        let shutdown = tokio_util::sync::CancellationToken::new();
        let (events, mut rx) = mpsc::channel(64);
        let app_cfg = AppServerConfig::from_value(&serde_json::json!({
            "codex_bin": bin.to_string_lossy(),
            "sandbox_mode": "danger-full-access",
            "approval_policy": "never",
        }));
        let pump = CommandPump {
            events,
            live: LiveSessionRegistry::default(),
            registry: SessionRegistry::default(),
            shared: daemon::SharedDaemon::from_endpoint(
                daemon::DaemonEndpoint { socket },
                shutdown.clone(),
            ),
            app_cfg: app_cfg.clone(),
            shutdown: shutdown.clone(),
            server: Some(ServerClient::new(base)),
            machine_key: Some("machine-key".to_owned()),
            marks: log_tail::ResumeMarks::default(),
        };
        match resumed {
            Resumed::Reopened => pump.reopen(THREAD).await.expect("reopened"),
            Resumed::Forgotten | Resumed::Forked => {}
            Resumed::Restarted | Resumed::RestartedBare | Resumed::ForkedRestarted => {
                let records = read_back(app_cfg, resumed != Resumed::RestartedBare);
                persist::merge(&pump.registry, records).await;
            }
        }
        let command_id = uuid::Uuid::new_v4();
        let message = SessionCommand::Send {
            text: "go on".to_owned(),
            command_id: Some(command_id),
            turn_id: None,
        };
        if matches!(resumed, Resumed::Forked | Resumed::ForkedRestarted) {
            let spec = serde_json::json!({ "adapter_id": "codex", "working_dir": "/tmp" });
            let spec = serde_json::from_value(spec).unwrap();
            pump.fork_session(THREAD.to_owned(), &spec, Some(command_id), None).await;
        } else {
            pump.forward(THREAD, message).await;
        }
        let outcome = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(line) = std::fs::read_to_string(&marker) {
                    let sent: serde_json::Value = serde_json::from_str(&line).unwrap();
                    return Ok(sent["params"].clone());
                }
                while let Ok(event) = rx.try_recv() {
                    if let AdapterEvent::CommandResult { command_id: id, ok: false, error } = event
                        && id == command_id
                    {
                        return Err(error.unwrap_or_default());
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let outcome = outcome.await.expect("resumed or refused");
        shutdown.cancel();
        outcome
    }

    fn launch_answer(hook_policy: &str) -> String {
        http_json("200 OK", &format!(r#"{{"account_bound":false,"env":{{}}{hook_policy}}}"#))
    }

    /// The account's rule behind the shim that turns an `ask` into a refusal.
    fn rule_of(command: &str) -> &str {
        command.rsplit_once(" --run ").map_or(command, |(_, rule)| rule.trim_matches('\''))
    }

    /// However a thread comes back, it runs under the rules its launch was recorded with, and under
    /// those this daemon still knows; the ban on interactive shells comes with every shell rule.
    #[tokio::test]
    async fn a_resumed_thread_runs_under_the_rules_of_its_launch() {
        let recorded = launch_answer(
            r#","hook_policy":{"status":"applied","rules":[
                {"event":"PreToolUse","tool":"shell","command":"recorded"}]}"#,
        );
        for (resumed, want) in [
            (Resumed::Reopened, &["recorded"][..]),
            (Resumed::Forgotten, &["recorded"][..]),
            (Resumed::Restarted, &["recorded", "kept"][..]),
            (Resumed::RestartedBare, &["recorded"][..]),
        ] {
            let hooks = hooks_after(resumed, recorded.clone()).await.expect("resumed");
            let (last, rest) = hooks.split_last().expect("a resumed thread has hooks");
            let rest: Vec<_> = rest.iter().map(|command| rule_of(command)).collect();
            assert_eq!(rest, want, "{resumed:?}");
            assert!(last.contains("no-interactive-shell"), "{resumed:?}: {last}");
        }
    }

    /// Without the server's word a thread this daemon knows nothing about stays closed, and one it
    /// knows keeps its rules. Where no launch was recorded, the rule of every launch still applies.
    #[tokio::test]
    async fn a_thread_never_resumes_unguarded_for_want_of_an_answer() {
        let silent = [http_json("500 Internal Server Error", "{}"), launch_answer("")];
        let unusable = launch_answer(r#","hook_policy":{"status":"applied","rules":[]}"#);
        for resumed in [Resumed::Reopened, Resumed::Forgotten, Resumed::RestartedBare] {
            for answer in silent.iter().chain([&unusable]) {
                let refused = hooks_after(resumed, answer.clone()).await;
                assert!(refused.is_err_and(|e| e.contains("rules")), "{resumed:?}: {answer}");
            }
            let bare = launch_answer(r#","hook_policy":{"rules":[],"status":null}"#);
            let hooks = hooks_after(resumed, bare).await.expect("resumed");
            assert!(hooks[0].contains("no-direct-harness"), "{resumed:?}: {hooks:?}");
        }
        for answer in silent {
            let hooks = hooks_after(Resumed::Restarted, answer).await.expect("resumed");
            assert_eq!(rule_of(&hooks[0]), "kept");
        }
    }

    /// A thread never comes back, nor is it forked, with more than it was launched with, on a
    /// machine whose own default is full access. The server's word counts, then this daemon's
    /// record, the stricter of the two; where nobody knows, the thread asks.
    #[tokio::test]
    async fn a_thread_keeps_the_permissions_of_its_launch() {
        const ASK: [&str; 2] = ["workspace-write", "untrusted"];
        const AUTO: [&str; 2] = ["workspace-write", "on-request"];
        const YOLO: [&str; 2] = ["danger-full-access", "never"];
        let known = r#","hook_policy":{"rules":[],"status":null}"#;
        for resumed in [
            Resumed::Reopened,
            Resumed::Forgotten,
            Resumed::Restarted,
            Resumed::RestartedBare,
            Resumed::Forked,
            Resumed::ForkedRestarted,
        ] {
            for (mode, recorded) in [
                ("", ASK),
                (r#","permission_mode":"ask""#, ASK),
                (r#","permission_mode":"auto""#, AUTO),
                (r#","permission_mode":"yolo""#, YOLO),
            ] {
                let answer = launch_answer(&format!("{known}{mode}"));
                let params = params_after(resumed, answer).await.expect("started");
                let here = matches!(resumed, Resumed::Restarted | Resumed::ForkedRestarted);
                let want = if here { ASK } else { recorded };
                let got = ["sandbox", "approvalPolicy"].map(|key| params[key].as_str());
                assert_eq!(got, want.map(Some), "{resumed:?} with {mode:?}: {params}");
            }
        }
    }

    #[tokio::test]
    async fn a_failed_context_pull_is_none_not_an_error() {
        let (base, request) = serve_once(http_json("500 Internal Server Error", "{}")).await;
        let server = ServerClient::new(base);
        let key = "mk-1".to_owned();
        assert!(resolve_context(Some(&server), Some(&key), "thread-9").await.is_none());
        request.await.unwrap();
        assert!(resolve_context(None, Some(&key), "thread-9").await.is_none());
    }
}
