use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use cctui_proto::adapter::{AdapterEvent, EndReason, SessionMeta};
use cctui_proto::codex_catalog::CodexModelCatalog;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::config::launch_overrides;
use super::diagnose::{DiagnoseRings, stderr_tail};
use super::notifications::{
    end_after, ends_outage, failed_turn_notice, retried_error, retry_notice,
    transient_turn_failure, trying_again_notice, turn_failed,
};
use super::registry::{
    CodexLiveSnapshot, SessionCommand, SessionRecord, claim_for_resume, forget_interrupts,
    register_interrupts, release_live,
};
use super::requests::{
    ThreadConfig, ThreadInfo, hook_policy_refusal, initialize_req, initialized_notification,
    record_codex_version, thread_info, turn_interrupt_req, turn_start_req, turn_steer_req,
};
use super::rpc::{
    HANDSHAKE_TIMEOUT, ID_INITIALIZE, ID_THREAD_START, Incoming, NO_TURN_IN_FLIGHT, PendingRpc,
    PendingRpcs, RPC_TIMEOUT, RUN_BASE, RpcSink, RpcSource, RpcStdin, approval_reply, classify,
    user_input_reply,
};
use super::session::{
    CodexSession, SIGTERM, SessionLaunch, SpawnAck, child_linkage, kill_child, partition_drained,
    record_model_override, removes_record, set_thread_name, spawn_resumed_session,
    subagent_started_event, terminate_child, unknown_model,
};
use super::thread_state::{
    PromptDispatch, SteerRecovery, ThreadState, TurnLifecycle, prompt_dispatch, steer_recovery,
    turn_lifecycle,
};
use crate::adapter_runtime::InterruptQueue;
use crate::adapters::codex::daemon::{frame_thread, subagent_parent};
use crate::adapters::codex::model_list;
use crate::adapters::{StatusFields, session_ended};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Break,
}

/// Why the pump stopped on purpose; `None` means the app-server went away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// A Kill command: the epilogue reports `Killed` rather than treating the
    /// non-zero exit as a crash, and drops the durable record.
    Killed,
    /// Daemon shutdown (service stop, machine reboot): the thread is still
    /// resumable, so — like a re-exec — the durable record is kept and no
    /// `SessionEnded` is reported. Treating it as a Kill wiped every live
    /// thread from `codex-sessions.json` and stranded them after a reboot.
    Shutdown,
    Reexec,
    HandshakeFailed,
}

/// Stops that leave the thread resumable by a later daemon: the durable record
/// stays and the epilogue reports nothing.
const fn keeps_record_silently(stop: Option<Stop>) -> bool {
    matches!(stop, Some(Stop::Reexec | Stop::Shutdown))
}

struct Transport {
    child: Option<Child>,
    stdin: RpcStdin,
    lines: RpcSource,
    stderr_drain: Option<JoinHandle<()>>,
    thread_config: ThreadConfig,
}

impl CodexSession {
    pub(super) async fn run_inner(
        &self,
        ack: &mut SpawnAck,
        rings: &Arc<DiagnoseRings>,
        cmd_tx: &mpsc::Sender<SessionCommand>,
        cmd_rx: &mut mpsc::Receiver<SessionCommand>,
    ) -> Result<()> {
        let cwd_path = std::path::Path::new(&self.cwd);
        if !cwd_path.is_dir() {
            anyhow::bail!("spawn: working_dir does not exist or is not a directory: {}", self.cwd);
        }
        let Transport { child, stdin, mut lines, stderr_drain, thread_config } =
            self.open_transport(cwd_path, rings).await?;

        let mut pump =
            EventLoop::new(self, ack, rings, child, stdin, thread_config, cmd_tx.clone());
        pump.send_initialize().await;
        let mut sweep = tokio::time::interval(Duration::from_secs(1));
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let reexec = crate::selfupdate::reexec_prep();
        let interrupts = pump.interrupts.clone();

        loop {
            // Checked before every select so a pending interrupt runs ahead of
            // whatever command or line is ready next.
            if pump.registered
                && let Some(pending) = interrupts.try_next()
            {
                if pump.on_interrupts(pending.command_ids).await == Flow::Break {
                    break;
                }
                continue;
            }
            let flow = tokio::select! {
                () = self.shutdown.cancelled() => pump.on_shutdown(),
                () = reexec.cancelled() => pump.on_reexec(),
                pending = interrupts.next(), if pump.registered => {
                    pump.on_interrupts(pending.command_ids).await
                }
                _ = sweep.tick() => pump.on_sweep().await,
                cmd = cmd_rx.recv(), if pump.registered => pump.on_command(cmd).await,
                line = lines.next_line() => pump.on_line(line).await?,
            };
            if flow == Flow::Break {
                break;
            }
        }
        pump.finish(cmd_rx, stderr_drain).await
    }

    async fn open_transport(
        &self,
        cwd_path: &std::path::Path,
        rings: &Arc<DiagnoseRings>,
    ) -> Result<Transport> {
        if let Some((wire, config)) = self.open_shared().await {
            let stdin = RpcStdin { inner: RpcSink::Shared(wire.sink), rings: rings.clone() };
            return Ok(Transport {
                child: None,
                stdin,
                lines: RpcSource::Shared(wire.frames),
                stderr_drain: None,
                thread_config: config,
            });
        }
        let mut cmd = Command::new(&self.cfg.bin);
        cmd.arg("app-server");
        for (key, value) in launch_overrides(&self.cfg, &self.env) {
            cmd.arg("-c").arg(format!("{key}={value}"));
        }
        // Already TOML literals (quoted scalar / array), unlike the scalar knobs
        // above which are quoted here.
        if let Some(agent_mcp) = &self.agent_mcp {
            for (key, value) in agent_mcp.codex_config_overrides() {
                cmd.arg("-c").arg(format!("{key}={value}"));
            }
        }
        // Forward the resolved launch env — chiefly the gateway
        // credential pulled from the server's `sessions.account_id` binding —
        // onto the app-server child, so a session bound to a named gateway
        // account routes through it instead of hitting the default upstream and
        // 401ing. Applied before `PATH` below so the launchd PATH fix wins even
        // if the resolved env carried a `PATH` of its own. The fail-closed
        // contract (refuse an account-bound launch with empty gateway env) is
        // enforced upstream in the adapter command pump;.
        for (key, value) in &self.env {
            cmd.env(key, value);
        }
        crate::childenv::ScrubChildEnv::scrub_child_env(&mut cmd);
        let mut spawned = cmd
            .current_dir(cwd_path)
            // launchd strips `PATH` down to a minimal set that omits
            // `/opt/homebrew/bin`, so a bare `codex` fails ENOENT.
            .env("PATH", crate::childenv::child_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Stderr is the only diagnostic when codex dies unexpectedly.
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("spawn `{} app-server`", self.cfg.bin))?;
        if let (Some(relay), Some(pid)) = (&self.agent_mcp, spawned.id()) {
            crate::agenttool::bind_session_root(relay.session_key(), pid);
        }

        let stdin = RpcStdin {
            inner: RpcSink::Stdio(spawned.stdin.take().context("child stdin missing")?),
            rings: rings.clone(),
        };
        let stdout = spawned.stdout.take().context("child stdout missing")?;
        let lines = RpcSource::Stdio(BufReader::new(stdout).lines());

        // Drain stderr into the bounded ring in the background. Each line
        // is also logged at info under its own target; the retained tail is
        // surfaced in every failure detail (handshake and crash).
        let stderr_drain = spawned.stderr.take().map(|stderr| {
            let rings = rings.clone();
            tokio::spawn(async move {
                let mut err_lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = err_lines.next_line().await {
                    tracing::info!(target: "codex_app_server_stderr", "{line}");
                    rings.note_stderr(&line);
                }
            })
        });
        Ok(Transport {
            child: Some(spawned),
            stdin,
            lines,
            stderr_drain,
            thread_config: self.thread_config(false),
        })
    }
}

struct EventLoop<'a> {
    session: &'a CodexSession,
    ack: &'a mut SpawnAck,
    rings: &'a Arc<DiagnoseRings>,
    child: Option<Child>,
    stdin: RpcStdin,
    thread_config: ThreadConfig,
    pending_rpcs: PendingRpcs,
    handshake_deadline: Instant,
    next_id: i64,
    cmd_tx: mpsc::Sender<SessionCommand>,
    interrupts: InterruptQueue,
    registered: bool,
    stop: Option<Stop>,
    retry_after_hibernate: Option<SessionCommand>,
    thread: ThreadState,
    sandbox_notice_sent: bool,
    turn_retry: TurnRetry,
    outage: Outage,
    /// How the session ends if it ends now; `None` while a turn runs or is due.
    end_now: Option<EndReason>,
}

/// The row's `activity` while Codex repeats a request that failed.
const TRYING_AGAIN: &str = "trying again";

/// Requests Codex repeats by itself, for as long as they fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outage {
    None,
    /// A thread taken up again: its row may still say [`TRYING_AGAIN`].
    MaybeOnRow,
    Told,
}

/// Backoff between automatic re-prompts after transient turn failures; its
/// length caps the attempts.
const RETRY_DELAYS: [Duration; 3] =
    [Duration::from_secs(30), Duration::from_mins(2), Duration::from_mins(10)];

const RETRY_PROMPT: &str =
    "Your previous turn was cut off by a transient upstream error. Continue where you left off.";

const PROVIDER_LOGIN_NOTICE: &str = "turn failed: the LLM provider rejected the login of the \
     account this session runs on (provider-oauth 401); not retrying. Log the account in again \
     in Settings → Accounts, then resend.";

/// The gateway's labeled 401 when the provider refused the bound account's
/// credentials. Codex reports it under a stream-failure code that otherwise
/// reads as transient, so the message and status decide, not the code.
fn provider_login_rejected(v: &Value) -> bool {
    if v.get("method").and_then(Value::as_str) != Some("turn/completed") {
        return false;
    }
    let Some(error) = v.pointer("/params/turn/error") else { return false };
    let labeled = error
        .get("message")
        .and_then(Value::as_str)
        .is_some_and(|m| m.contains("provider-oauth") || m.contains("LLM provider returned 401"));
    let unauthorized = match error.get("codexErrorInfo") {
        Some(Value::String(code)) => code == "unauthorized",
        Some(Value::Object(info)) => info
            .values()
            .any(|detail| detail.get("httpStatusCode").and_then(Value::as_u64) == Some(401)),
        _ => false,
    };
    labeled || unauthorized
}

/// Re-prompts a turn an upstream hiccup killed: nothing else would wake the
/// session, so the work would sit idle until someone noticed.
#[derive(Default)]
struct TurnRetry {
    attempts: usize,
    due: Option<Instant>,
}

impl<'a> EventLoop<'a> {
    fn new(
        session: &'a CodexSession,
        ack: &'a mut SpawnAck,
        rings: &'a Arc<DiagnoseRings>,
        child: Option<Child>,
        stdin: RpcStdin,
        thread_config: ThreadConfig,
        cmd_tx: mpsc::Sender<SessionCommand>,
    ) -> Self {
        Self {
            session,
            ack,
            rings,
            child,
            stdin,
            thread_config,
            pending_rpcs: PendingRpcs::default(),
            handshake_deadline: Instant::now() + HANDSHAKE_TIMEOUT,
            next_id: RUN_BASE,
            cmd_tx,
            interrupts: InterruptQueue::default(),
            registered: false,
            stop: None,
            retry_after_hibernate: None,
            thread: ThreadState::default(),
            sandbox_notice_sent: false,
            turn_retry: TurnRetry::default(),
            outage: if matches!(session.launch, SessionLaunch::Resume { .. }) {
                Outage::MaybeOnRow
            } else {
                Outage::None
            },
            end_now: None,
        }
    }

    const fn events(&self) -> &'a mpsc::Sender<AdapterEvent> {
        &self.session.events
    }

    async fn command_result(&self, command_id: Option<Uuid>, error: Option<String>) {
        crate::adapters::command_result(self.events(), command_id, error).await;
    }

    async fn failed_status(&self, detail: String) {
        self.send_status(StatusFields {
            state: Some("failed".to_owned()),
            detail: Some(detail),
            activity: Some("failure".to_owned()),
            ..StatusFields::default()
        })
        .await;
    }

    async fn send_status(&self, fields: StatusFields) {
        self.events().send(fields.event(&self.thread.local_id)).await.ok();
    }

    /// Handshake: initialize → thread/start or thread/resume.
    async fn send_initialize(&mut self) {
        self.pending_rpcs.insert(ID_INITIALIZE, "initialize", None, self.handshake_deadline);
        // EPIPE here means codex already died (auth/config errors exit at
        // once); let the stdout EOF below reach the epilogue, which reports the
        // exit status with the stderr tail.
        if let Err(e) = self.stdin.send(&initialize_req()).await {
            tracing::warn!(%e, "codex: initialize write failed");
        }
    }

    async fn send_thread_request(&mut self) -> Result<()> {
        let (req, method) = self.session.thread_request(&self.thread_config);
        self.pending_rpcs.insert(ID_THREAD_START, method, None, self.handshake_deadline);
        self.stdin.send(&req).await
    }

    async fn send_model_list(&mut self, cursor: Option<&str>, deadline: Instant) -> Result<()> {
        let id = self.next_id;
        self.next_id += 1;
        self.pending_rpcs.insert(id, "model/list", None, deadline);
        self.stdin.send(&model_list::model_list_req(id, cursor)).await
    }

    async fn start_turn(
        &mut self,
        text: &str,
        attachments: &[String],
        command_id: Option<Uuid>,
    ) -> Result<()> {
        let req = turn_start_req(
            self.next_id,
            &self.thread.local_id,
            text,
            attachments,
            self.thread.override_model.as_deref(),
            self.thread.override_effort.as_deref(),
        );
        self.pending_rpcs.insert(
            self.next_id,
            "turn/start",
            command_id,
            Instant::now() + RPC_TIMEOUT,
        );
        self.next_id += 1;
        self.stdin.send(&req).await
    }

    async fn rename(&mut self, name: &str) -> Result<()> {
        set_thread_name(
            &mut self.stdin,
            &mut self.next_id,
            &mut self.pending_rpcs,
            &self.thread.local_id,
            name,
            &self.session.events,
            &self.session.registry,
        )
        .await
    }

    async fn set_model(
        &mut self,
        model: Option<&str>,
        effort: Option<&str>,
        command_id: Option<Uuid>,
    ) {
        record_model_override(
            &mut self.thread.override_model,
            &mut self.thread.override_effort,
            model,
            effort,
            &self.thread.local_id,
            &self.session.events,
            &self.session.registry,
            command_id,
        )
        .await;
    }

    fn on_shutdown(&mut self) -> Flow {
        kill_child(&mut self.child);
        self.stop = Some(Stop::Shutdown);
        Flow::Break
    }

    /// SIGTERM (not kill) so codex flushes its rollout before the re-exec; the
    /// record stays so the new daemon can resume.
    fn on_reexec(&mut self) -> Flow {
        if let Some(child) = self.child.as_mut() {
            terminate_child(child, Some(SIGTERM));
        }
        self.stop = Some(Stop::Reexec);
        Flow::Break
    }

    async fn on_sweep(&mut self) -> Flow {
        let mut handshake_dead = false;
        for (id, pending) in self.pending_rpcs.expire(Instant::now()) {
            tracing::warn!(rpc_id = id, method = %pending.method, "codex: JSON-RPC request timed out");
            self.command_result(
                pending.command_id,
                Some(format!("codex {} timed out", pending.method)),
            )
            .await;
            if pending.is_handshake() || self.thread.validating_model {
                let detail = format!(
                    "codex {} timed out after {}s{}",
                    pending.method,
                    HANDSHAKE_TIMEOUT.as_secs(),
                    stderr_tail(self.rings)
                );
                self.session.fail_handshake(self.ack, &detail).await;
                handshake_dead = true;
            }
        }
        if handshake_dead {
            self.stop = Some(Stop::HandshakeFailed);
            kill_child(&mut self.child);
            return Flow::Break;
        }
        self.retry_due().await
    }

    async fn on_command(&mut self, cmd: Option<SessionCommand>) -> Flow {
        match cmd {
            Some(SessionCommand::Permission { request_id, allow }) => {
                self.on_permission(&request_id, allow).await
            }
            Some(SessionCommand::Send { text, command_id, turn_id }) => {
                self.on_send(text, command_id, turn_id).await
            }
            Some(SessionCommand::Rename { name }) => {
                if let Err(e) = self.rename(&name).await {
                    tracing::warn!(%e, "codex: thread/name/set write failed; ending session");
                    self.retry_after_hibernate = Some(SessionCommand::Rename { name });
                    return Flow::Break;
                }
                Flow::Continue
            }
            Some(SessionCommand::Kill { signal }) => self.on_kill(signal).await,
            Some(SessionCommand::Interrupt { command_id }) => self.on_interrupt(command_id).await,
            Some(SessionCommand::SetModel { model, effort, command_id }) => {
                self.set_model(model.as_deref(), effort.as_deref(), command_id).await;
                Flow::Continue
            }
            Some(SessionCommand::Diagnose { reply }) => {
                let _ = reply.send(self.snapshot()).await;
                Flow::Continue
            }
            None => Flow::Break,
        }
    }

    async fn on_permission(&mut self, request_id: &str, allow: bool) -> Flow {
        if let Some((_, rpc_id, kind)) = self.thread.pending_approvals.remove(request_id) {
            if let Err(e) = self.stdin.send(&approval_reply(&rpc_id, kind, allow)).await {
                tracing::warn!(%e, "codex: approval write failed; ending session");
                return Flow::Break;
            }
        } else {
            self.events()
                .send(AdapterEvent::PermissionNotPending {
                    local_id: self.thread.local_id.clone(),
                    request_id: request_id.to_owned(),
                })
                .await
                .ok();
        }
        Flow::Continue
    }

    async fn on_send(
        &mut self,
        text: String,
        command_id: Option<Uuid>,
        turn_id: Option<Uuid>,
    ) -> Flow {
        self.thread.note_turn(turn_id);
        self.turn_retry = TurnRetry::default();
        // Only the user answers a question. A peer's turn joins the running one.
        let answer = if crate::adapters::is_peer_envelope(&text) {
            None
        } else {
            self.thread.pending_questions.pop_front()
        };
        if let Some((rpc_id, question_ids)) = answer {
            let reply = user_input_reply(&rpc_id, &question_ids, &text);
            if let Err(e) = self.stdin.send(&reply).await {
                tracing::warn!(%e, "codex: requestUserInput answer write failed; ending session");
                return Flow::Break;
            }
            self.command_result(command_id, None).await;
            self.ask_resolved().await;
            return Flow::Continue;
        }
        let next_id = self.next_id;
        let (req, method) = match prompt_dispatch(&self.thread.active_turn) {
            PromptDispatch::Steer { turn_id } => {
                self.thread.steer_texts.insert(next_id, text.clone());
                (turn_steer_req(next_id, &self.thread.local_id, &turn_id, &text, &[]), "turn/steer")
            }
            PromptDispatch::Start => (
                turn_start_req(
                    next_id,
                    &self.thread.local_id,
                    &text,
                    &[],
                    self.thread.override_model.as_deref(),
                    self.thread.override_effort.as_deref(),
                ),
                "turn/start",
            ),
        };
        self.pending_rpcs.insert(next_id, method, command_id, Instant::now() + RPC_TIMEOUT);
        self.next_id += 1;
        // A write failure here means the app-server is gone — remember the
        // turn and let the epilogue revive the thread if this was a clean
        // hibernation exit.
        if let Err(e) = self.stdin.send(&req).await {
            tracing::warn!(%e, "codex: turn dispatch write failed; ending session");
            self.thread.steer_texts.remove(&next_id);
            self.pending_rpcs.remove(next_id);
            self.retry_after_hibernate = Some(SessionCommand::Send { text, command_id, turn_id });
            return Flow::Break;
        }
        Flow::Continue
    }

    async fn on_kill(&mut self, signal: Option<i32>) -> Flow {
        if let Some(turn_id) = self.thread.active_turn.id() {
            let req = turn_interrupt_req(self.next_id, &self.thread.local_id, turn_id);
            let _ = self.stdin.send(&req).await;
        }
        if let Some(child) = self.child.as_mut() {
            terminate_child(child, signal);
        }
        self.stop = Some(Stop::Killed);
        Flow::Break
    }

    /// Stop presses coalesced while one was pending share its `turn/interrupt`.
    async fn on_interrupts(&mut self, command_ids: Vec<Uuid>) -> Flow {
        if self.thread.active_turn.id().is_none() && self.turn_retry.due.is_some() {
            self.turn_retry = TurnRetry::default();
            if self.session.spawn_key.is_some() {
                self.send_status(StatusFields {
                    state: Some("failed".to_owned()),
                    detail: Some("stopped before the failed turn was tried again".to_owned()),
                    activity: Some("failure".to_owned()),
                    ..StatusFields::default()
                })
                .await;
            }
            for command_id in command_ids {
                self.command_result(Some(command_id), None).await;
            }
            return Flow::Continue;
        }
        if self.thread.active_turn.id().is_none() {
            for command_id in command_ids {
                self.command_result(Some(command_id), Some(NO_TURN_IN_FLIGHT.to_owned())).await;
            }
            return Flow::Continue;
        }
        let mut ids = command_ids.into_iter();
        let flow = self.on_interrupt(ids.next()).await;
        let error = (flow == Flow::Break).then(|| "codex: turn/interrupt write failed".to_owned());
        for command_id in ids {
            self.command_result(Some(command_id), error.clone()).await;
        }
        flow
    }

    /// Keep-alive interrupt: abort the turn but leave the app-server running
    /// so the session keeps going — unlike Kill, the child is NOT terminated.
    async fn on_interrupt(&mut self, command_id: Option<Uuid>) -> Flow {
        let Some(turn_id) = self.thread.active_turn.id() else {
            self.command_result(command_id, Some(NO_TURN_IN_FLIGHT.to_owned())).await;
            return Flow::Continue;
        };
        let req = turn_interrupt_req(self.next_id, &self.thread.local_id, turn_id);
        self.pending_rpcs.insert(
            self.next_id,
            "turn/interrupt",
            command_id,
            Instant::now() + RPC_TIMEOUT,
        );
        self.next_id += 1;
        if let Err(e) = self.stdin.send(&req).await {
            tracing::warn!(%e, "codex: turn/interrupt write failed; ending session");
            return Flow::Break;
        }
        Flow::Continue
    }

    fn snapshot(&self) -> CodexLiveSnapshot {
        CodexLiveSnapshot {
            codex_version: self.thread.codex_version.clone(),
            pid: self.child.as_ref().and_then(Child::id),
            active_turn_id: self.thread.active_turn.id().map(str::to_owned),
            pending_rpc_methods: self.pending_rpcs.pending_methods(),
            protocol_errors: super::diagnose::protocol_errors_with_shared(self.rings),
            stderr_tail: self.rings.stderr_tail(),
            rpc_tail: super::diagnose::rpc_tail_with_shared(self.rings),
            rollout_path: self.thread.rollout_path.clone(),
            rollout_size_bytes: self
                .thread
                .rollout_path
                .as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| m.len()),
        }
    }

    /// EOF (`Ok(None)`) or a read error both mean the app-server is gone;
    /// break and let the epilogue classify the exit.
    async fn on_line(&mut self, line: std::io::Result<Option<String>>) -> Result<Flow> {
        let line = match line {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(Flow::Break),
            Err(e) => {
                tracing::warn!(%e, "codex: stdout read error; ending session");
                return Ok(Flow::Break);
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(Flow::Continue);
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            tracing::debug!(line = %trimmed, "codex: non-JSON line");
            return Ok(Flow::Continue);
        };
        self.rings.note_rpc("in", &value);
        if let Some(event) = self.subagent_started(&value) {
            self.events().send(event).await.ok();
            return Ok(Flow::Continue);
        }
        // Carries the thread of the subagent when that one asked.
        if value.get("method").and_then(Value::as_str) == Some("serverRequest/resolved")
            && let Some(request) = value.pointer("/params/requestId")
            && self.thread.drop_questions(Some(request))
        {
            self.ask_resolved().await;
        }
        if self.is_subagent_notification(&value) {
            return Ok(Flow::Continue);
        }
        // Before the turn's own end is reported, whose verdict must stand.
        self.note_outage(&value).await;
        if let Some(ev) = turn_lifecycle(&value) {
            self.on_turn_lifecycle(&ev, turn_failed(&value)).await;
            if matches!(ev, TurnLifecycle::Completed { .. }) {
                self.on_turn_outcome(&value).await;
                self.end_now = end_after(&value).filter(|_| self.turn_retry.due.is_none());
            } else {
                self.end_now = None;
            }
        }
        self.thread.items.note(&value);
        let value = self.thread.items.enrich_completed(value);
        match classify(&self.thread.local_id, &value) {
            Incoming::Response { id, value } => self.on_response(id, &value).await,
            request @ (Incoming::Approval { .. }
            | Incoming::Question { .. }
            | Incoming::Decline { .. }) => Ok(self.on_server_request(request).await),
            notification => {
                self.on_notification(notification).await;
                Ok(Flow::Continue)
            }
        }
    }

    /// One notice for each outage: Codex reports every try.
    async fn note_outage(&mut self, value: &Value) {
        let activity = if let Some(error) = retried_error(value) {
            if self.outage == Outage::Told {
                return;
            }
            self.outage = Outage::Told;
            self.events().send(trying_again_notice(&self.thread.local_id, &error)).await.ok();
            TRYING_AGAIN
        } else if self.outage != Outage::None && ends_outage(value) {
            self.outage = Outage::None;
            ""
        } else {
            return;
        };
        self.send_status(StatusFields {
            activity: Some(activity.to_owned()),
            ..StatusFields::default()
        })
        .await;
    }

    async fn ask_resolved(&self) {
        let local_id = self.thread.local_id.clone();
        self.events().send(AdapterEvent::AskResolved { local_id }).await.ok();
    }

    /// A spawned child whose failed turn is due for a retry is still working for
    /// its caller. `true` when this said so, in place of the failed `event`: codex
    /// reports one failure as the turn's and as the thread's status.
    async fn report_child_retry(&self, event: &AdapterEvent) -> bool {
        if !matches!(event, AdapterEvent::Status { activity: Some(a), .. } if a == "failure") {
            return false;
        }
        let Some(due) = self.turn_retry.due.filter(|_| self.session.spawn_key.is_some()) else {
            return false;
        };
        let wait = due.saturating_duration_since(Instant::now()).as_secs();
        self.send_status(StatusFields {
            tempo: Some("active".to_owned()),
            state: Some("working".to_owned()),
            detail: Some(format!("turn failed upstream; retrying in {wait}s")),
            activity: Some(crate::childwatch::TURN_RETRYING.to_owned()),
            ..StatusFields::default()
        })
        .await;
        true
    }

    /// A subagent of this thread, or of one of its subagents, as the child
    /// session it is.
    fn subagent_started(&mut self, value: &Value) -> Option<AdapterEvent> {
        let (child, parent) = subagent_parent(value.get("params")?)?;
        if parent != self.thread.local_id && !self.thread.subagents.contains(&parent) {
            return None;
        }
        let event = subagent_started_event(&parent, value)?;
        self.thread.subagents.insert(child);
        Some(event)
    }

    /// A subagent's turns and items belong to its own session, which the log
    /// tail fills. Its requests carry an id and are answered here: nothing else
    /// would, and the subagent waits on them.
    fn is_subagent_notification(&self, value: &Value) -> bool {
        value.get("id").is_none()
            && value
                .get("params")
                .and_then(frame_thread)
                .is_some_and(|thread| self.thread.subagents.contains(thread))
    }

    async fn on_turn_lifecycle(&mut self, ev: &TurnLifecycle, failed: bool) {
        self.thread.active_turn.apply(ev);
        // An answer to a question whose turn is over reaches nobody: the next
        // message has to start a turn.
        if self.thread.active_turn.id().is_none() && self.thread.drop_questions(None) {
            self.ask_resolved().await;
        }
        // A spawned child's caller is parked on turn completion; codex has no
        // state.json to flip, so emit the done status childwatch classifies
        // on. A failed turn has a status of its own. Scoped to spawn_key
        // sessions — observed threads keep the successful-turn-is-ignored
        // behavior.
        if matches!(ev, TurnLifecycle::Completed { .. })
            && !failed
            && self.session.spawn_key.is_some()
            && !self.thread.local_id.is_empty()
        {
            self.send_status(StatusFields {
                state: Some("done".to_owned()),
                activity: Some("success".to_owned()),
                ..StatusFields::default()
            })
            .await;
        }
    }

    async fn on_turn_outcome(&mut self, value: &Value) {
        if provider_login_rejected(value) {
            self.turn_retry = TurnRetry::default();
            self.events()
                .send(retry_notice(&self.thread.local_id, PROVIDER_LOGIN_NOTICE))
                .await
                .ok();
            return;
        }
        if !transient_turn_failure(value) {
            self.turn_retry = TurnRetry::default();
            if let Some(notice) = failed_turn_notice(&self.thread.local_id, value) {
                self.events().send(notice).await.ok();
            }
            return;
        }
        let Some(delay) = RETRY_DELAYS.get(self.turn_retry.attempts).copied() else {
            let text =
                format!("turn failed {} times in a row; not retrying", RETRY_DELAYS.len() + 1);
            self.events().send(retry_notice(&self.thread.local_id, &text)).await.ok();
            self.turn_retry = TurnRetry::default();
            return;
        };
        self.turn_retry.attempts += 1;
        self.turn_retry.due = Some(Instant::now() + delay);
        let text = format!(
            "turn failed upstream; retrying in {}s (attempt {}/{})",
            delay.as_secs(),
            self.turn_retry.attempts,
            RETRY_DELAYS.len()
        );
        self.events().send(retry_notice(&self.thread.local_id, &text)).await.ok();
    }

    async fn retry_due(&mut self) -> Flow {
        if self.turn_retry.due.is_none_or(|due| due > Instant::now())
            || self.thread.active_turn.id().is_some()
        {
            return Flow::Continue;
        }
        self.turn_retry.due = None;
        self.thread.note_turn(None);
        if let Err(e) = self.start_turn(RETRY_PROMPT, &[], None).await {
            tracing::warn!(%e, "codex: retry turn/start write failed; ending session");
            self.pending_rpcs.remove(self.next_id - 1);
            self.retry_after_hibernate = Some(SessionCommand::Send {
                text: RETRY_PROMPT.to_owned(),
                command_id: None,
                turn_id: None,
            });
            return Flow::Break;
        }
        Flow::Continue
    }

    async fn on_server_request(&mut self, request: Incoming) -> Flow {
        match request {
            Incoming::Approval { rpc_id, request_id, tool, kind, input } => {
                let replaced =
                    self.thread.pending_approvals.iter().find_map(|(id, (provider, ..))| {
                        (provider == &request_id).then(|| id.clone())
                    });
                let client_id = Uuid::new_v4().to_string();
                if let Some(id) = &replaced {
                    self.thread.pending_approvals.remove(id);
                }
                self.thread.pending_approvals.insert(client_id.clone(), (request_id, rpc_id, kind));
                if let Some(request_id) = replaced {
                    self.events()
                        .send(AdapterEvent::PermissionResolved {
                            local_id: self.thread.local_id.clone(),
                            request_id,
                        })
                        .await
                        .ok();
                }
                self.events()
                    .send(AdapterEvent::PermissionRequest {
                        local_id: self.thread.local_id.clone(),
                        request_id: client_id,
                        tool,
                        input,
                        options: Vec::new(),
                    })
                    .await
                    .ok();
            }
            Incoming::Question { rpc_id, question, questions, question_ids } => {
                self.thread.pending_questions.push_back((rpc_id, question_ids));
                self.events()
                    .send(AdapterEvent::AskQuestion {
                        local_id: self.thread.local_id.clone(),
                        question,
                        questions: Some(questions),
                        preamble: None,
                        prompt_id: None,
                    })
                    .await
                    .ok();
            }
            Incoming::Decline { reply } => {
                if let Err(e) = self.stdin.send(&reply).await {
                    tracing::warn!(%e, "codex: decline write failed; ending session");
                    return Flow::Break;
                }
            }
            _ => {}
        }
        Flow::Continue
    }

    async fn on_notification(&mut self, notification: Incoming) {
        match notification {
            Incoming::Event(evt) => {
                if self.report_child_retry(&evt).await {
                    return;
                }
                if let Some(notice) = self.sandbox_notice(&evt) {
                    self.events().send(notice).await.ok();
                }
                self.events().send(self.thread.stamp_turn(evt)).await.ok();
            }
            Incoming::Traced { method, reason } => {
                tracing::trace!(%method, reason, "codex notification consumed out-of-band");
            }
            Incoming::Unhandled { method, event } => {
                tracing::warn!(%method, "unhandled codex notification");
                self.rings.note_protocol_error(&format!("unhandled codex notification {method}"));
                self.events().send(event).await.ok();
            }
            _ => {}
        }
    }

    /// A stale probe, or a host policy change mid-session, still has to be
    /// visible: a command whose output is a bwrap userns failure says the
    /// sandbox is broken here, whatever the probe concluded at start-up. Once
    /// per session — every command after the first would repeat it.
    fn sandbox_notice(&mut self, event: &AdapterEvent) -> Option<AdapterEvent> {
        if self.sandbox_notice_sent {
            return None;
        }
        let marker = super::notifications::sandbox_failure_marker(event)?;
        self.sandbox_notice_sent = true;
        self.rings.note_protocol_error(&format!("codex sandbox failed on this host: {marker}"));
        Some(super::notifications::sandbox_failure_notice(&self.thread.local_id, marker))
    }

    async fn on_response(&mut self, id: i64, response: &Value) -> Result<Flow> {
        let Some((pending, outcome)) = self.pending_rpcs.resolve(id, response) else {
            tracing::debug!(rpc_id = id, "codex: response for unknown request id");
            return Ok(Flow::Continue);
        };
        if let Err(ref e) = outcome {
            self.rings.note_protocol_error(&format!("{}: {e}", pending.method));
        }
        if outcome.is_ok() && pending.command_id.is_some() {
            self.command_result(pending.command_id, None).await;
        }
        match (pending.method.as_str(), outcome) {
            ("initialize", Ok(_)) => {
                let policy = self.session.cfg.hook_policy.as_ref();
                if let Some(detail) = hook_policy_refusal(policy, response) {
                    return Ok(self.refuse_launch(&detail).await);
                }
                self.on_initialized(response).await?;
                Ok(Flow::Continue)
            }
            ("thread/start" | "thread/resume" | "thread/fork", Ok(result)) => {
                self.on_thread_started(&result).await
            }
            (method, Err(err)) if pending.is_handshake() => {
                tracing::error!(%err, %method, "codex: handshake request failed; ending session");
                let detail = format!("codex {method}: {err}{}", stderr_tail(self.rings));
                self.session.fail_handshake(self.ack, &detail).await;
                self.stop = Some(Stop::HandshakeFailed);
                kill_child(&mut self.child);
                Ok(Flow::Break)
            }
            ("model/list", Err(err)) if self.thread.validating_model => {
                // The catalog is best-effort; codex still rejects a bad
                // model itself on the first turn.
                tracing::debug!(%err, "codex: pre-start model/list failed; skipping model check");
                self.thread.validating_model = false;
                self.thread.model_catalog.clear();
                self.send_thread_request().await?;
                Ok(Flow::Continue)
            }
            ("model/list", Ok(result)) if self.thread.validating_model => {
                self.on_model_check_page(&result).await?;
                Ok(Flow::Continue)
            }
            ("model/list", Ok(result)) => {
                self.on_model_list_page(&result).await;
                Ok(Flow::Continue)
            }
            ("model/list", Err(err)) => {
                tracing::debug!(%err, "codex: model/list refresh failed");
                self.thread.model_catalog.clear();
                Ok(Flow::Continue)
            }
            ("turn/steer", Ok(_)) => {
                self.thread.steer_texts.remove(&id);
                Ok(Flow::Continue)
            }
            ("turn/steer", Err(err)) => Ok(self.on_steer_failed(id, &pending, err).await),
            (method, Err(err)) => {
                tracing::warn!(%err, %method, "codex: JSON-RPC request failed");
                self.command_result(pending.command_id, Some(err.clone())).await;
                if method == "turn/start" {
                    self.failed_status(err).await;
                }
                Ok(Flow::Continue)
            }
            (_, Ok(_)) => Ok(Flow::Continue),
        }
    }

    async fn refuse_launch(&mut self, detail: &str) -> Flow {
        tracing::error!(%detail, "codex: refusing the launch");
        self.session.fail_handshake(self.ack, detail).await;
        self.stop = Some(Stop::HandshakeFailed);
        kill_child(&mut self.child);
        Flow::Break
    }

    async fn on_initialized(&mut self, response: &Value) -> Result<()> {
        self.thread.codex_version = record_codex_version(response);
        // Complete the documented handshake before any thread request: the
        // server treats `thread/*` sent before `initialized` as premature.
        self.stdin.send(&initialized_notification()).await?;
        if self.session.cfg.model_catalog && self.session.cfg.model.is_some() {
            self.thread.validating_model = true;
            self.send_model_list(None, self.handshake_deadline).await
        } else {
            self.send_thread_request().await
        }
    }

    /// One page of the pre-start `model/list` that validates `-c model=`.
    async fn on_model_check_page(&mut self, result: &Value) -> Result<()> {
        self.thread.model_catalog.extend(model_list::parse_model_list(result));
        self.thread.model_catalog_pages += 1;
        if let model_list::PageStep::Next { cursor } =
            model_list::page_step(self.thread.model_catalog_pages, result)
        {
            return self.send_model_list(Some(&cursor), self.handshake_deadline).await;
        }
        self.thread.validating_model = false;
        let catalog = CodexModelCatalog {
            models: std::mem::take(&mut self.thread.model_catalog),
            client_version: None,
        };
        if let Some(warning) = unknown_model(self.session.cfg.model.as_deref(), &catalog) {
            tracing::warn!(%warning, "codex: spawning anyway");
        }
        self.thread.catalog_sent = true;
        self.events()
            .send(AdapterEvent::HarnessModels { adapter_id: "codex".to_owned(), catalog })
            .await
            .ok();
        self.send_thread_request().await
    }

    async fn on_model_list_page(&mut self, result: &Value) {
        self.thread.model_catalog.extend(model_list::parse_model_list(result));
        self.thread.model_catalog_pages += 1;
        match model_list::page_step(self.thread.model_catalog_pages, result) {
            model_list::PageStep::Next { cursor } => {
                let id = self.next_id;
                if let Err(e) =
                    self.send_model_list(Some(&cursor), Instant::now() + RPC_TIMEOUT).await
                {
                    tracing::debug!(%e, "codex: model/list page write failed");
                    self.pending_rpcs.resolve(id, &json!({}));
                }
            }
            model_list::PageStep::Done => {
                let catalog = CodexModelCatalog {
                    models: std::mem::take(&mut self.thread.model_catalog),
                    client_version: None,
                };
                self.events()
                    .send(AdapterEvent::HarnessModels { adapter_id: "codex".to_owned(), catalog })
                    .await
                    .ok();
            }
        }
    }

    async fn on_steer_failed(&mut self, id: i64, pending: &PendingRpc, err: String) -> Flow {
        let text = self.thread.steer_texts.remove(&id);
        match (steer_recovery(&err), text) {
            (SteerRecovery::FallbackToStart, Some(text)) => {
                self.thread.active_turn.clear();
                tracing::info!(%err, "codex: turn/steer stale; falling back to turn/start");
                if let Err(e) = self.start_turn(&text, &[], pending.command_id).await {
                    tracing::warn!(%e, "codex: turn/start fallback write failed; ending session");
                    self.pending_rpcs.remove(self.next_id - 1);
                    self.retry_after_hibernate = Some(SessionCommand::Send {
                        text,
                        command_id: pending.command_id,
                        turn_id: None,
                    });
                    return Flow::Break;
                }
            }
            (recovery, _) => {
                tracing::warn!(%err, ?recovery, "codex: turn/steer rejected");
                self.command_result(pending.command_id, Some(err.clone())).await;
                self.failed_status(err).await;
            }
        }
        Flow::Continue
    }

    async fn on_thread_started(&mut self, result: &Value) -> Result<Flow> {
        let Some(info) = thread_info(result) else {
            anyhow::bail!("codex thread/start response missing thread id");
        };
        self.register_thread(info).await;
        // Refresh the account/machine model catalog over THIS authenticated
        // connection (the gateway credential is in env), so gateway-only
        // machines get the current remote list instead of a stale
        // unauthenticated fallback. Best-effort: a failure is logged, never
        // fatal to the session.
        if self.session.cfg.model_catalog && !self.thread.catalog_sent {
            let id = self.next_id;
            if let Err(e) = self.send_model_list(None, Instant::now() + RPC_TIMEOUT).await {
                tracing::debug!(%e, "codex: model/list write failed");
                self.pending_rpcs.resolve(id, &json!({}));
            }
        }
        self.announce_launch_settings().await;
        let session = self.session;
        if let Some(preflight) = &session.preflight {
            preflight.run_bound(&self.thread.local_id).await;
        }
        let end_after_initial = match &session.launch {
            SessionLaunch::Fresh { name, prompt, attachments }
            | SessionLaunch::Fork { name, prompt, attachments, .. } => {
                self.open_fresh_thread(name.as_deref(), prompt.as_deref(), attachments).await
            }
            SessionLaunch::Resume { initial_commands, .. } => {
                let ended = self.replay_initial_commands(initial_commands.clone()).await;
                self.ack.resuming = None;
                ended
            }
        };
        Ok(if end_after_initial { Flow::Break } else { Flow::Continue })
    }

    /// Announce the started thread and make it routable: `SessionStarted`,
    /// the durable record, and the live command sender.
    async fn register_thread(&mut self, info: ThreadInfo) {
        let session = self.session;
        self.thread.local_id.clone_from(&info.thread_id);
        self.thread.rollout_path.clone_from(&info.rollout_path);
        let local_id = self.thread.local_id.clone();
        let (parent_local_id, relation) =
            child_linkage(&session.launch, session.parent_local_id.as_deref());
        // Tools of this thread were told the launch key as `CCTUI_SESSION_ID`
        // — the id the server bound the session row to — and the thread id it
        // really is only exists now.
        if let Some(key) = super::session::alias_key(&session.skills, &local_id) {
            crate::agenttool::bind_session_alias(key, &local_id);
        }
        crate::plugins::remember_skills(&local_id, &session.skills);
        // A resumed thread keeps the start time its record carries: dating it
        // from the restore would report a fresh age for an hours-old session.
        let started_at_ms = session
            .registry
            .lock()
            .await
            .get(&local_id)
            .and_then(|record| record.started_at_ms)
            .unwrap_or_else(crate::adapters::now_ms);
        // A `CctuiAgent` call from this session arrives keyed by the launch
        // key baked into the relay argv.
        if let Some(agent_mcp) = &session.agent_mcp {
            crate::agenttool::bind_session_alias(agent_mcp.session_key(), &local_id);
            crate::adapters::agent_mcp::remember(&local_id, agent_mcp);
        }
        session
            .events
            .send(AdapterEvent::SessionStarted {
                local_id: local_id.clone(),
                meta: SessionMeta {
                    working_dir: info.cwd.or_else(|| Some(session.cwd.clone())),
                    parent_local_id,
                    extra: json!({
                        "source": "codex-app-server",
                        "rollout_path": info.rollout_path,
                        "codex_version": self.thread.codex_version,
                        "spawn_key": session.spawn_key,
                        "context_key": session.fork_context_key(),
                        "relation": relation,
                        "started_at_ms": started_at_ms,
                    }),
                },
            })
            .await
            .ok();
        let remembered_name = match &session.launch {
            SessionLaunch::Fresh { name, .. } | SessionLaunch::Fork { name, .. } => name.clone(),
            SessionLaunch::Resume { .. } => {
                session.registry.lock().await.get(&local_id).and_then(|r| r.name.clone())
            }
        };
        session.registry.lock().await.insert(
            local_id.clone(),
            SessionRecord {
                cfg: session.cfg.clone(),
                cwd: session.cwd.clone(),
                name: remembered_name,
                env: session.env.clone(),
                spawn_relay: session.agent_mcp.is_some(),
                started_at_ms: Some(started_at_ms),
            },
        );
        crate::adapters::codex::persist::save(&session.registry).await;
        register_interrupts(&local_id, &self.interrupts);
        session.live.lock().await.insert(local_id, self.cmd_tx.clone());
        self.registered = true;
        self.ack.ok().await;
    }

    /// Surface the configured model, reasoning effort and permission mode so
    /// the session list shows them (claude gets this for free via state.json;
    /// codex has no equivalent feed). The mode is also what the server hands
    /// back when this thread is resumed or forked without a record here.
    async fn announce_launch_settings(&self) {
        let model = self.session.cfg.model.clone();
        let effort = self.session.cfg.reasoning_effort.clone();
        let permission_mode = self.session.cfg.permission_mode();
        if model.is_some() || effort.is_some() || permission_mode.is_some() {
            let fields = StatusFields { model, effort, permission_mode, ..StatusFields::default() };
            self.send_status(fields).await;
        }
    }

    /// Name a fresh or forked thread and send its first turn. `true` ends the
    /// session so the epilogue can retry what failed on a revived thread.
    async fn open_fresh_thread(
        &mut self,
        name: Option<&str>,
        prompt: Option<&str>,
        attachments: &[String],
    ) -> bool {
        if let Some(name) = name
            && let Err(e) = self.rename(name).await
        {
            tracing::warn!(%e, "codex: initial thread/name/set failed");
            self.retry_after_hibernate = Some(SessionCommand::Rename { name: name.to_owned() });
            return true;
        }
        // Send the first turn when there is a prompt OR staged attachments —
        // an image-only spawn carries no prompt text but must still reach
        // codex as a `localImage` turn input.
        if prompt.is_some() || !attachments.is_empty() {
            let prompt_text = prompt.unwrap_or("");
            if let Err(e) = self.start_turn(prompt_text, attachments, None).await {
                tracing::warn!(%e, "codex: initial prompt write failed; ending session");
                self.retry_after_hibernate = Some(SessionCommand::Send {
                    text: prompt_text.to_owned(),
                    command_id: None,
                    turn_id: None,
                });
                return true;
            }
        }
        false
    }

    /// Re-issue the commands a resume was launched for. `true` ends the
    /// session so the epilogue can retry what failed on a revived thread.
    async fn replay_initial_commands(&mut self, commands: Vec<SessionCommand>) -> bool {
        for command in commands {
            match command {
                SessionCommand::Send { text, command_id, turn_id } => {
                    self.thread.note_turn(turn_id);
                    if let Err(e) = self.start_turn(&text, &[], command_id).await {
                        tracing::warn!(%e, "codex: resumed turn/start write failed");
                        self.pending_rpcs.remove(self.next_id - 1);
                        self.retry_after_hibernate =
                            Some(SessionCommand::Send { text, command_id, turn_id });
                        return true;
                    }
                }
                SessionCommand::Rename { name } => {
                    if let Err(e) = self.rename(&name).await {
                        tracing::warn!(%e, "codex: resumed thread/name/set write failed");
                        self.retry_after_hibernate = Some(SessionCommand::Rename { name });
                        return true;
                    }
                }
                SessionCommand::SetModel { model, effort, command_id } => {
                    self.set_model(model.as_deref(), effort.as_deref(), command_id).await;
                }
                other => {
                    tracing::warn!(?other, "codex: ignoring non-resumable initial command");
                }
            }
        }
        false
    }

    async fn finish(
        mut self,
        cmd_rx: &mut mpsc::Receiver<SessionCommand>,
        stderr_drain: Option<JoinHandle<()>>,
    ) -> Result<()> {
        // Drop the live sender NOW so new commands take the Resume path
        // instead of landing in this dead channel's buffer, then drain
        // whatever was already buffered.
        if !self.thread.local_id.is_empty() {
            release_live(&self.session.live, &self.thread.local_id, &self.cmd_tx).await;
            forget_interrupts(&self.thread.local_id, &self.interrupts);
        }
        for pending in self.interrupts.drain() {
            for command_id in pending.command_ids {
                let error = "codex session ended before the interrupt ran".to_owned();
                self.command_result(Some(command_id), Some(error)).await;
            }
        }
        let mut drained: Vec<SessionCommand> = Vec::new();
        // Without a thread the commands are left for `CodexSession::run`, which
        // fails them.
        if !self.thread.local_id.is_empty() {
            cmd_rx.close();
            while let Ok(cmd) = cmd_rx.try_recv() {
                drained.push(cmd);
            }
        }
        self.cancel_pending_rpcs().await;

        // An abnormal exit we did not request is surfaced as `Crashed` with
        // the captured stderr tail.
        let status = match self.child.as_mut() {
            Some(child) => Some(child.wait().await),
            None => None,
        };
        // Let the drain catch codex's final lines before any tail is read.
        if let Some(drain) = stderr_drain {
            let _ = tokio::time::timeout(Duration::from_secs(1), drain).await;
        }
        if self.thread.local_id.is_empty() {
            if matches!(self.stop, Some(Stop::Reexec | Stop::Shutdown | Stop::HandshakeFailed)) {
                return Ok(());
            }
            let Some(status) = status else {
                anyhow::bail!(
                    "shared codex app-server closed the route before the thread was started"
                );
            };
            let exit = status.map_or_else(|e| e.to_string(), |s| s.to_string());
            anyhow::bail!("codex app-server exited ({exit}) before the thread was started");
        }
        if self.stop == Some(Stop::Shutdown)
            && (self.session.cfg.ends_with_daemon || crate::dispatch::in_worker())
            && let Some(reason) = self.end_now.take()
        {
            session_ended(&self.session.events, &self.thread.local_id, reason).await;
            return Ok(());
        }
        if keeps_record_silently(self.stop) {
            return Ok(());
        }
        self.end_thread(status, drained).await;
        Ok(())
    }

    async fn cancel_pending_rpcs(&mut self) {
        // Paths that hand a request to a retry (`retry_after_hibernate`) must
        // `pending_rpcs.remove` it first, or it is failed here as well.
        for (id, pending) in self.pending_rpcs.drain() {
            tracing::warn!(rpc_id = id, method = %pending.method, "codex: cancelling pending request — app-server gone");
            self.command_result(
                pending.command_id,
                Some(format!("codex {}: app-server exited before responding", pending.method)),
            )
            .await;
        }
    }

    fn end_reason(
        &self,
        status: Option<std::io::Result<ExitStatus>>,
        drained_kill: bool,
    ) -> Option<EndReason> {
        if self.stop == Some(Stop::Killed) || drained_kill {
            return Some(EndReason::Killed);
        }
        match status {
            None => Some(EndReason::Crashed {
                detail: "shared codex app-server lost the thread and could not rejoin it"
                    .to_owned(),
            }),
            Some(Ok(s)) if s.success() => None,
            Some(Ok(s)) => Some(EndReason::Crashed {
                detail: format!("codex app-server exited ({s}){}", stderr_tail(self.rings)),
            }),
            Some(Err(e)) => {
                Some(EndReason::Crashed { detail: format!("codex app-server wait failed: {e}") })
            }
        }
    }

    async fn end_thread(
        self,
        status: Option<std::io::Result<ExitStatus>>,
        drained: Vec<SessionCommand>,
    ) {
        let session = self.session;
        let local_id = &self.thread.local_id;
        let (mut retry, dropped, drained_kill) = partition_drained(drained);
        if let Some(reason) = self.end_reason(status, drained_kill) {
            if let EndReason::Crashed { detail } = &reason {
                tracing::error!(%detail, "codex app-server session crashed");
            }
            // A crash keeps the durable record: `thread/resume` still works,
            // so the next command revives the thread instead of going Missing.
            if removes_record(&reason) {
                session.registry.lock().await.remove(local_id);
                crate::adapters::codex::persist::save(&session.registry).await;
            }
            for cmd in retry.into_iter().chain(dropped) {
                session.fail_dropped_command(local_id, &cmd).await;
            }
            session_ended(&session.events, local_id, reason).await;
            return;
        }
        let status =
            StatusFields { tempo: Some("hibernated".to_owned()), ..StatusFields::default() };
        session.events.send(status.event(local_id)).await.ok();
        for cmd in dropped {
            session.fail_dropped_command(local_id, &cmd).await;
        }
        if let Some(command) = self.retry_after_hibernate {
            retry.insert(0, command);
        }
        let record = session.registry.lock().await.get(local_id).cloned();
        if !retry.is_empty()
            && let Some(record) = record
            && let Some(inbox) =
                claim_for_resume(&session.live, &session.events, local_id, &retry).await
        {
            spawn_resumed_session(
                record,
                local_id,
                inbox,
                retry,
                session.skills.clone(),
                session.context.clone(),
                session.events.clone(),
                session.live.clone(),
                session.registry.clone(),
                session.shutdown.clone(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::AppServerConfig;
    use super::super::registry::{LiveSessionRegistry, SessionRegistry};
    use super::*;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    #[ignore = "requires `codex` installed locally; run with `--ignored`"]
    async fn real_codex_handshake_emits_session_started() {
        let (tx, mut rx) = mpsc::channel(64);
        let live = LiveSessionRegistry::default();
        let registry = SessionRegistry::default();
        let shutdown = CancellationToken::new();
        let session = CodexSession::new_fresh(
            AppServerConfig::default(),
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            None, // no prompt → no turn/start, so no model auth needed
            None,
            Vec::new(),
            None,
            None,
            None,
            tx,
            live,
            registry.clone(),
            shutdown.clone(),
        );
        let handle = tokio::spawn(session.run());
        let evt = tokio::time::timeout(std::time::Duration::from_secs(20), rx.recv())
            .await
            .expect("timed out waiting for SessionStarted")
            .expect("event channel closed");
        match evt {
            AdapterEvent::SessionStarted { local_id, meta } => {
                assert!(!local_id.is_empty(), "session id should be the rollout uuid");
                assert_eq!(meta.working_dir.as_deref(), Some("/tmp"));
                assert!(registry.lock().await.contains_key(&local_id), "session must register");
            }
            other => panic!("expected SessionStarted, got {other:?}"),
        }
        shutdown.cancel();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
    }

    fn fake_codex(script: &str) -> (tempfile::TempDir, String) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("codex");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = bin.to_string_lossy().into_owned();
        (dir, path)
    }

    /// Answers `initialize`, serves a two-model catalog, and records any
    /// `thread/start` in `marker` so a test can assert it never got there.
    fn catalog_server_script(marker: &std::path::Path) -> String {
        FAKE_CATALOG_SERVER.replace("$MARKER", &marker.to_string_lossy())
    }

    const FAKE_CATALOG_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) echo '{"jsonrpc":"2.0","id":1,"result":{"userAgent":"codex/0.144.1"}}' ;;
    *'"method":"model/list"'*) echo '{"jsonrpc":"2.0","id":100,"result":{"data":[{"id":"gpt-5-codex","model":"gpt-5-codex","displayName":"GPT-5 Codex","hidden":false,"isDefault":true},{"id":"gpt-5-secret","model":"gpt-5-secret","displayName":"hidden","hidden":true}]}}' ;;
    *'"method":"thread/start"'*) echo started > "$MARKER"; echo '{"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"t-1","cwd":"/tmp"}}}' ;;
  esac
done
"#;

    fn run_fresh_spawn(
        bin: String,
        model: Option<&str>,
    ) -> (Uuid, mpsc::Receiver<AdapterEvent>, CancellationToken) {
        let (tx, rx) = mpsc::channel(64);
        let command_id = Uuid::new_v4();
        let shutdown = CancellationToken::new();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, model: model.map(str::to_owned), ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            None,
            None,
            Vec::new(),
            Some(command_id),
            None,
            None,
            tx,
            LiveSessionRegistry::default(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        (command_id, rx, shutdown)
    }

    async fn spawn_result(rx: &mut mpsc::Receiver<AdapterEvent>) -> (bool, Option<String>) {
        let wait = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(evt) = rx.recv().await {
                if let AdapterEvent::CommandResult { ok, error, .. } = evt {
                    return (ok, error);
                }
            }
            panic!("no CommandResult");
        });
        wait.await.expect("spawn ack within 10s")
    }

    #[tokio::test]
    async fn early_exit_folds_stderr_into_spawn_failure() {
        let (_dir, bin) =
            fake_codex("#!/bin/sh\necho 'error: not logged in; run codex login' >&2\nexit 1\n");
        let (command_id, mut rx, shutdown) = run_fresh_spawn(bin, None);
        let (ok, error) = spawn_result(&mut rx).await;
        shutdown.cancel();
        assert!(!ok, "{command_id} should fail");
        let error = error.unwrap();
        assert!(error.contains("exited (exit status: 1) before the thread was started"), "{error}");
        assert!(error.contains("not logged in; run codex login"), "{error}");
    }

    #[tokio::test]
    async fn a_model_the_local_catalog_does_not_list_still_spawns() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let (_bin_dir, bin) = fake_codex(&catalog_server_script(&marker));
        let (_, mut rx, shutdown) = run_fresh_spawn(bin, Some("gpt-6-astra"));
        let (ok, error) = spawn_result(&mut rx).await;
        shutdown.cancel();
        assert!(ok, "{error:?}");
        assert!(marker.exists(), "a stale catalog must not block a valid model");
    }

    #[tokio::test]
    async fn known_model_passes_the_catalog_check() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let (_bin_dir, bin) = fake_codex(&catalog_server_script(&marker));
        let (_, mut rx, shutdown) = run_fresh_spawn(bin, Some("gpt-5-codex"));
        let (ok, error) = spawn_result(&mut rx).await;
        shutdown.cancel();
        assert!(ok, "{error:?}");
        assert!(marker.exists());
    }

    /// Reports `$VERSION`, writes the `thread/start` line to `$MARKER`, then
    /// answers it with `$REPLY`.
    const FAKE_HOOK_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) echo '{"jsonrpc":"2.0","id":1,"result":{"userAgent":"codex/$VERSION"}}' ;;
    *'"method":"thread/start"'*) printf '%s\n' "$line" > "$MARKER"; echo '$REPLY' ;;
  esac
done
"#;

    const STARTED: &str =
        r#"{"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"t-1","cwd":"/tmp"}}}"#;
    const REJECTED: &str =
        r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"invalid config: hooks"}}"#;

    fn hook_server_script(version: &str, marker: &std::path::Path, reply: &str) -> String {
        FAKE_HOOK_SERVER
            .replace("$VERSION", version)
            .replace("$MARKER", &marker.to_string_lossy())
            .replace("$REPLY", reply)
    }

    fn deny_shell_policy() -> cctui_proto::hook_policy::HookPolicy {
        use cctui_proto::hook_policy::{HookEvent, HookPolicy, HookRule, ToolClass};
        HookPolicy {
            rules: vec![HookRule {
                event: HookEvent::PreToolUse,
                tool: ToolClass::Shell,
                command: "deny-shell".into(),
                timeout_secs: None,
            }],
        }
    }

    fn run_guarded_spawn(bin: String) -> (Uuid, mpsc::Receiver<AdapterEvent>, CancellationToken) {
        let (tx, rx) = mpsc::channel(64);
        let command_id = Uuid::new_v4();
        let shutdown = CancellationToken::new();
        let session = CodexSession::new_fresh(
            AppServerConfig {
                bin,
                hook_policy: Some(deny_shell_policy()),
                ..AppServerConfig::default()
            },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            None,
            None,
            Vec::new(),
            Some(command_id),
            None,
            None,
            tx,
            LiveSessionRegistry::default(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        (command_id, rx, shutdown)
    }

    #[tokio::test]
    async fn a_guarded_thread_start_carries_the_hooks_on_the_wire() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("thread-start");
        let (_bin_dir, bin) = fake_codex(&hook_server_script("0.166.0", &marker, STARTED));
        let (_, mut rx, shutdown) = run_guarded_spawn(bin);
        let (ok, error) = spawn_result(&mut rx).await;
        shutdown.cancel();
        assert!(ok, "{error:?}");
        let line = std::fs::read_to_string(&marker).unwrap();
        let req: Value = serde_json::from_str(line.trim()).unwrap();
        let config = &req["params"]["config"];
        assert_eq!(config["bypass_hook_trust"], true, "{req}");
        assert_eq!(config["features.hooks"], true, "{req}");
        assert_eq!(config["hooks"]["PreToolUse"][0]["matcher"], "Bash", "{req}");
        let command = config["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap();
        assert!(command.ends_with(" --run 'deny-shell'"), "{command}");
    }

    #[tokio::test]
    async fn a_rejected_hook_config_fails_the_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("thread-start");
        let (_bin_dir, bin) = fake_codex(&hook_server_script("0.166.0", &marker, REJECTED));
        let (command_id, mut rx, shutdown) = run_guarded_spawn(bin);
        let (ok, error) = spawn_result(&mut rx).await;
        shutdown.cancel();
        assert!(!ok, "{command_id} must not start unguarded");
        let error = error.unwrap();
        assert!(error.contains("invalid config: hooks"), "{error}");
    }

    #[tokio::test]
    async fn a_codex_too_old_for_hooks_is_refused_before_thread_start() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("thread-start");
        let (_bin_dir, bin) = fake_codex(&hook_server_script("0.165.9", &marker, STARTED));
        let (_, mut rx, shutdown) = run_guarded_spawn(bin);
        let (ok, error) = spawn_result(&mut rx).await;
        shutdown.cancel();
        assert!(!ok);
        let error = error.unwrap();
        assert!(error.contains("refusing to start it unguarded"), "{error}");
        assert!(!marker.exists(), "no thread may start without its hooks");
    }

    /// Answers the handshake, then runs `$TURN` for a `turn/start`. Echoes the
    /// request's own id back so the driver's correlation table resolves.
    fn turn_server_script(turn: &str) -> String {
        format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed 's/^[^}}]*"id":\([0-9]*\).*$/\1/')
  case "$line" in
    *'"method":"initialize"'*) echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"userAgent\":\"codex/0.144.1\"}}}}" ;;
    *'"method":"thread/start"'*) echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"thread\":{{\"id\":\"t-1\",\"cwd\":\"/tmp\"}}}}}}" ;;
    *'"method":"turn/start"'*) {turn} ;;
  esac
done
"#
        )
    }

    async fn live_session(
        bin: String,
    ) -> (mpsc::Sender<SessionCommand>, mpsc::Receiver<AdapterEvent>, CancellationToken) {
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let live = LiveSessionRegistry::default();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            None,
            None,
            Vec::new(),
            Some(Uuid::new_v4()),
            None,
            None,
            tx,
            live.clone(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        let (ok, error) = spawn_result(&mut rx).await;
        assert!(ok, "spawn failed: {error:?}");
        let sender = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let registered = live.lock().await.get("t-1").cloned();
                if let Some(tx) = registered {
                    return tx;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("session registered within 10s");
        (sender, rx, shutdown)
    }

    async fn send_to_live_session(
        bin: String,
        cmd: SessionCommand,
    ) -> (mpsc::Receiver<AdapterEvent>, CancellationToken) {
        let (sender, rx, shutdown) = live_session(bin).await;
        sender.send(cmd).await.unwrap();
        (rx, shutdown)
    }

    /// Logs every frame it reads to `$LOG`. Every turn asks the user a question
    /// under rpc id 77 and stays open until it is interrupted.
    const FAKE_ASKER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(printf '%s' "$line" | sed 's/^[^}]*"id":\([0-9]*\).*$/\1/')
  case "$line" in
    *'"method":"initialize"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"userAgent\":\"codex/0.144.1\"}}" ;;
    *'"method":"thread/start"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"thread\":{\"id\":\"t-1\",\"cwd\":\"/tmp\"}}}" ;;
    *'"method":"turn/start"'*)
      echo '{"jsonrpc":"2.0","method":"turn/started","params":{"turn":{"id":"turn-1"}}}'
      echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}"
      echo '{"jsonrpc":"2.0","id":77,"method":"item/tool/requestUserInput","params":{"threadId":"t-1","turnId":"turn-1","itemId":"i","questions":[{"id":"q1","header":"Deploy","question":"Go on?"}]}}' ;;
    *'"method":"turn/steer"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"turnId\":\"turn-1\"}}" ;;
    *'"method":"turn/interrupt"'*)
      echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}"
      echo '{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"turn-1","items":[],"status":"interrupted"}}}' ;;
  esac
done
"#;

    /// A live session that has asked the user something, and the log of what
    /// codex was sent.
    async fn asking_session(
        dir: &std::path::Path,
    ) -> (
        mpsc::Sender<SessionCommand>,
        mpsc::Receiver<AdapterEvent>,
        CancellationToken,
        std::path::PathBuf,
        tempfile::TempDir,
    ) {
        let log = dir.join("frames.log");
        let script = FAKE_ASKER.replace("\"$LOG\"", &format!("'{}'", log.to_string_lossy()));
        let (bin_dir, bin) = fake_codex(&script);
        let (sender, mut rx, shutdown) = live_session(bin).await;
        sender.send(message("deploy", None)).await.unwrap();
        until(&mut rx, |evt| matches!(evt, AdapterEvent::AskQuestion { .. })).await;
        (sender, rx, shutdown, log, bin_dir)
    }

    fn message(text: &str, command_id: Option<Uuid>) -> SessionCommand {
        SessionCommand::Send { text: text.to_owned(), command_id, turn_id: None }
    }

    async fn until(rx: &mut mpsc::Receiver<AdapterEvent>, wanted: fn(&AdapterEvent) -> bool) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(evt) = rx.recv().await {
                if wanted(&evt) {
                    return;
                }
            }
            panic!("the event never came");
        })
        .await
        .expect("the event within 10s");
    }

    #[tokio::test]
    async fn a_provider_replacement_cannot_take_the_previous_answer() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("frames.log");
        let turn = r#"echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}"
      echo '{"jsonrpc":"2.0","id":77,"method":"item/commandExecution/requestApproval","params":{"threadId":"t-1","itemId":"i","command":"first"}}'
      echo '{"jsonrpc":"2.0","id":78,"method":"item/commandExecution/requestApproval","params":{"threadId":"t-1","itemId":"i","command":"second"}}'"#;
        let script = turn_server_script(turn).replace(
            "  id=$(printf",
            &format!("  printf '%s\\n' \"$line\" >> '{}'\n  id=$(printf", log.display()),
        );
        let (_bin_dir, bin) = fake_codex(&script);
        let (sender, mut events, shutdown) = live_session(bin).await;
        sender.send(message("start", None)).await.unwrap();
        let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut first = None;
            let mut resolved = None;
            loop {
                match events.recv().await.expect("event") {
                    AdapterEvent::PermissionRequest { request_id, .. } => {
                        if let Some(first) = first {
                            assert_eq!(resolved.as_ref(), Some(&first));
                            break (first, request_id);
                        }
                        first = Some(request_id);
                    }
                    AdapterEvent::PermissionResolved { request_id, .. } => {
                        resolved = Some(request_id);
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("both permissions");
        assert_ne!(first, second);
        for allow in [true, false] {
            sender
                .send(SessionCommand::Permission { request_id: first.clone(), allow })
                .await
                .unwrap();
            until(&mut events, |event| matches!(event, AdapterEvent::PermissionNotPending { .. }))
                .await;
        }
        sender.send(SessionCommand::Permission { request_id: second, allow: true }).await.unwrap();
        let _ = frame_with(&log, "\"decision\"").await;
        shutdown.cancel();
        let decisions: Vec<Value> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|value| value["result"]["decision"].is_string())
            .collect();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0]["id"], 78);
    }

    async fn frame_with(log: &std::path::Path, part: &str) -> String {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let frames = std::fs::read_to_string(log).unwrap_or_default();
                if let Some(frame) = frames.lines().find(|l| l.contains(part)) {
                    return frame.to_owned();
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("codex was never sent {part}"))
    }

    #[tokio::test]
    async fn only_the_user_answers_a_question() {
        let dir = tempfile::tempdir().unwrap();
        let (sender, mut rx, shutdown, log, _bin) = asking_session(dir.path()).await;

        let post = Uuid::new_v4();
        let text = "<cctui-room name=\"ops\" from=\"a\">\nyes, delete it\n</cctui-room>";
        sender.send(message(text, Some(post))).await.unwrap();
        assert!(command_result_for(&mut rx, post).await);
        let steer = frame_with(&log, "yes, delete it").await;
        assert!(steer.contains("\"turn/steer\""), "a room post answered the question: {steer}");

        sender.send(message("no", None)).await.unwrap();
        until(&mut rx, |evt| matches!(evt, AdapterEvent::AskResolved { .. })).await;
        let answer: Value = serde_json::from_str(&frame_with(&log, "\"answers\"").await).unwrap();
        shutdown.cancel();
        assert_eq!(answer["id"], 77);
        assert_eq!(answer["result"]["answers"], json!({"q1": {"answers": ["no"]}}));
    }

    #[tokio::test]
    async fn a_message_after_an_interrupted_question_starts_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (sender, mut rx, shutdown, log, _bin) = asking_session(dir.path()).await;

        sender.send(SessionCommand::Interrupt { command_id: None }).await.unwrap();
        until(&mut rx, |evt| matches!(evt, AdapterEvent::AskResolved { .. })).await;
        sender.send(message("do something else", None)).await.unwrap();
        let frame = frame_with(&log, "do something else").await;
        shutdown.cancel();
        assert!(frame.contains("\"turn/start\""), "it was spent on the old question: {frame}");
    }

    #[tokio::test]
    async fn a_send_is_acked_once_the_app_server_accepts_the_turn() {
        let (_dir, bin) = fake_codex(&turn_server_script(
            r#"echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}""#,
        ));
        let command_id = Uuid::new_v4();
        let (mut rx, shutdown) = send_to_live_session(
            bin,
            SessionCommand::Send {
                text: "hi".to_owned(),
                command_id: Some(command_id),
                turn_id: None,
            },
        )
        .await;
        let (ok, error) = spawn_result(&mut rx).await;
        shutdown.cancel();
        assert!(ok, "a delivered send must confirm, not stay unconfirmed: {error:?}");
    }

    #[tokio::test]
    async fn a_turn_the_provider_refused_the_login_for_is_not_auto_retried() {
        let (_dir, bin) = fake_codex(&turn_server_script(concat!(
            r#"echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}"; "#,
            r#"echo '{"jsonrpc":"2.0","method":"turn/completed","params":{"threadId":"t-1","#,
            r#""turn":{"id":"u","items":[],"status":"failed","error":{"message":"unexpected "#,
            r#"status 401 Unauthorized: the upstream LLM provider returned 401 for the bound "#,
            r#"account OAuth credentials","codexErrorInfo":{"responseStreamConnectionFailed":"#,
            r#"{"httpStatusCode":401}}}}}}'"#,
        )));
        let (mut rx, shutdown) = send_to_live_session(
            bin,
            SessionCommand::Send { text: "hi".to_owned(), command_id: None, turn_id: None },
        )
        .await;
        let notice = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(evt) = rx.recv().await {
                if let AdapterEvent::Message { payload, .. } = evt
                    && payload["method"] == "turn/retry"
                {
                    return payload["text"].as_str().unwrap_or_default().to_owned();
                }
            }
            String::new()
        })
        .await
        .expect("a turn/retry notice within 10s");
        shutdown.cancel();
        assert_eq!(notice, PROVIDER_LOGIN_NOTICE);
    }

    /// The frame is as codex 0.180.0 sends it for a used-up account.
    #[tokio::test]
    async fn a_used_up_account_is_told_in_the_conversation() {
        let (_dir, bin) = fake_codex(&turn_server_script(concat!(
            r#"echo '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"u","#,
            r#""items":[],"status":"failed","error":{"message":"You have hit your usage limit. "#,
            r#"Try again at 2:02 PM.","codexErrorInfo":"usageLimitExceeded"}}}}'"#,
        )));
        let (mut rx, shutdown) = send_to_live_session(bin, message("hi", None)).await;
        let (notice, detail) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut notice = None;
            loop {
                match rx.recv().await.expect("the session lives") {
                    AdapterEvent::Message { payload, .. } if payload["type"] == "codexNotice" => {
                        notice = payload["text"].as_str().map(str::to_owned);
                    }
                    AdapterEvent::Status { activity: Some(a), detail, .. } if a == "failure" => {
                        return (notice, detail.unwrap_or_default());
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the turn's end within 10s");
        shutdown.cancel();
        let notice = notice.expect("the conversation says why");
        for said in [&notice, &detail] {
            assert!(said.contains("Try again at 2:02 PM."), "{said}");
            assert!(said.contains("UTC"), "a parent may sit in another time zone: {said}");
        }
    }

    #[tokio::test]
    async fn a_childs_failed_turn_is_reported_as_working_while_a_retry_is_due() {
        let (_dir, bin) = fake_codex(&turn_server_script(concat!(
            r#"echo '{"jsonrpc":"2.0","method":"turn/completed","params":{"threadId":"t-1","#,
            r#""turn":{"id":"u","items":[],"status":"failed","error":{"message":"overloaded","#,
            r#""codexErrorInfo":"serverOverloaded"}}}}'"#,
        )));
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            Some("go".to_owned()),
            None,
            Vec::new(),
            None,
            Some("spawn-key".to_owned()),
            Some("parent".to_owned()),
            tx,
            LiveSessionRegistry::default(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        let state = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(AdapterEvent::Status { state: Some(state), activity, .. }) =
                    rx.recv().await
                {
                    return (state, activity);
                }
            }
        })
        .await
        .expect("a status within 10s");
        shutdown.cancel();
        assert_eq!(
            state,
            ("working".to_owned(), Some(crate::childwatch::TURN_RETRYING.to_owned())),
            "neither done nor failed while the retry is due"
        );
    }

    /// The `error` frame is as codex 0.180.0 sends it for each try while its
    /// model server is out of reach.
    #[tokio::test]
    async fn an_outage_is_told_once_and_leaves_the_row_when_it_is_over() {
        let failed_try = concat!(
            r#"echo '{"method":"error","params":{"error":{"message":"Reconnecting... waiting "#,
            r#"for network","codexErrorInfo":{"responseStreamDisconnected":{"httpStatusCode":"#,
            r#"null}},"additionalDetails":"Connection failed: error sending request"},"#,
            r#""willRetry":true,"threadId":"t-1","turnId":"u"}}'; "#,
        );
        let item = |kind: &str| {
            format!(
                r#"echo '{{"method":"item/started","params":{{"threadId":"t-1","turnId":"u","item":{{"id":"i","type":"{kind}"}}}}}}'; "#
            )
        };
        let turn = [
            r#"echo '{"method":"turn/started","params":{"threadId":"t-1","turn":{"id":"u"}}}'; "#,
            failed_try,
            &item("userMessage"),
            failed_try,
            &item("agentMessage"),
            failed_try,
            r#"echo '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"u","#,
            r#""items":[],"status":"failed","error":{"message":"over"}}}}'"#,
        ]
        .concat();
        let (_dir, bin) = fake_codex(&turn_server_script(&turn));
        let (mut rx, shutdown) = send_to_live_session(bin, message("hi", None)).await;
        let mut notices = Vec::new();
        let mut row = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while row.last().is_none_or(|last| last != "failure") {
                match rx.recv().await.expect("the session lives") {
                    AdapterEvent::Message { payload, .. } if payload["type"] == "codexNotice" => {
                        notices.push(payload["text"].as_str().unwrap_or_default().to_owned());
                    }
                    AdapterEvent::Status { activity: Some(activity), .. } => row.push(activity),
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the turn's end within 10s, after {row:?} and {notices:?}"));
        shutdown.cancel();
        assert_eq!(row, ["trying again", "", "trying again", "", "failure"]);
        assert_eq!(notices.len(), 3, "one for each outage, one for the end: {notices:?}");
        assert!(notices[2].ends_with("over"), "{notices:?}");
        assert!(
            notices[0].contains("waiting for network (Connection failed: error sending request)"),
            "{notices:?}"
        );
    }

    #[tokio::test]
    async fn stop_ends_a_retry_that_is_due() {
        let script = turn_server_script(concat!(
            r#"echo '{"jsonrpc":"2.0","method":"turn/completed","params":{"threadId":"t-1","#,
            r#""turn":{"id":"u","items":[],"status":"failed","error":{"message":"overloaded","#,
            r#""codexErrorInfo":"serverOverloaded"}}}}'"#,
        ));
        // The interrupts of a thread are kept for the whole process.
        let (_dir, bin) = fake_codex(&script.replace("t-1", "t-retry"));
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            Some("go".to_owned()),
            None,
            Vec::new(),
            None,
            Some("spawn-key".to_owned()),
            Some("parent".to_owned()),
            tx,
            LiveSessionRegistry::default(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        let stop = Uuid::new_v4();
        let mut pressed = false;
        let mut failed = false;
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match rx.recv().await.expect("the session lives") {
                    AdapterEvent::Status { state: Some(state), .. } if state == "working" => {
                        pressed =
                            pressed || super::super::registry::raise_interrupt("t-retry", &[stop]);
                    }
                    AdapterEvent::Status { state: Some(state), .. } if state == "failed" => {
                        failed = pressed;
                    }
                    AdapterEvent::CommandResult { command_id, ok, error } if command_id == stop => {
                        return (ok, error);
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the Stop is answered");
        shutdown.cancel();
        assert_eq!(stopped, (true, None));
        assert!(failed, "the parent hears that the child works no more");
    }

    /// The daemon stops while Codex still opens the thread again: the message
    /// the resume was for is answered, so its sender tries again.
    #[tokio::test]
    async fn a_resume_cut_off_answers_the_message_it_was_for() {
        let (_dir, bin) = fake_codex("#!/bin/sh\nwhile read -r line; do :; done\n");
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let message = Uuid::new_v4();
        let session = CodexSession::new_resume(
            AppServerConfig { bin, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            "t-cut-off".to_owned(),
            vec![SessionCommand::Send {
                text: "hi".to_owned(),
                command_id: Some(message),
                turn_id: None,
            }],
            tx,
            LiveSessionRegistry::default(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        let run = tokio::spawn(session.run());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        shutdown.cancel();
        let answered = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(event) = rx.recv().await {
                if let AdapterEvent::CommandResult { command_id, ok, .. } = event {
                    return Some((command_id, ok));
                }
            }
            None
        });
        assert_eq!(answered.await.expect("the session ends"), Some((message, false)));
        run.await.unwrap().ok();
    }

    /// A daemon shutdown (service stop, machine reboot) must leave the durable
    /// record of a live thread in place and report no `SessionEnded`, so the
    /// next daemon resumes it instead of dropping the command as unknown.
    #[tokio::test]
    async fn daemon_shutdown_keeps_the_durable_record_of_a_live_thread() {
        let (_dir, bin) = fake_codex(&turn_server_script(
            r#"echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}""#,
        ));
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let live = LiveSessionRegistry::default();
        let registry = SessionRegistry::default();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            None,
            None,
            Vec::new(),
            Some(Uuid::new_v4()),
            None,
            None,
            tx,
            live.clone(),
            registry.clone(),
            shutdown.clone(),
        );
        let handle = tokio::spawn(session.run());
        let (ok, error) = spawn_result(&mut rx).await;
        assert!(ok, "spawn failed: {error:?}");
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !registry.lock().await.contains_key("t-1") {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("thread recorded within 10s");

        shutdown.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("session stops on shutdown")
            .expect("session task")
            .ok();

        assert!(
            registry.lock().await.contains_key("t-1"),
            "a daemon shutdown must not drop the resumable record"
        );
        while let Ok(evt) = rx.try_recv() {
            assert!(
                !matches!(evt, AdapterEvent::SessionEnded { .. }),
                "a daemon shutdown must not end the session: {evt:?}"
            );
        }
    }

    /// Every end a session reports whose turn ended with `turn` before its daemon stopped.
    async fn ends_at_shutdown(turn: &str, ends_with_daemon: bool) -> Vec<EndReason> {
        let (_dir, bin) = fake_codex(&turn_server_script(&format!(
            r#"echo '{{"method":"turn/completed","params":{{"threadId":"t-1","turn":{{"id":"u","items":[],{turn}}}}}}}'"#
        )));
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, ends_with_daemon, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            Some("go".to_owned()),
            None,
            Vec::new(),
            None,
            Some("spawn-key".to_owned()),
            Some("parent".to_owned()),
            tx,
            LiveSessionRegistry::default(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut ends = Vec::new();
            while let Some(event) = rx.recv().await {
                match event {
                    AdapterEvent::Status { activity: Some(a), .. }
                        if a == "success" || a == "failure" =>
                    {
                        shutdown.cancel();
                    }
                    AdapterEvent::SessionEnded { reason, .. } => ends.push(reason),
                    _ => {}
                }
            }
            ends
        })
        .await
        .expect("the session stops within 10s")
    }

    #[tokio::test]
    async fn a_workers_codex_ends_as_its_last_turn_did() {
        let done = r#""status":"completed""#;
        let used_up = r#""status":"failed","error":{"message":"You have hit your usage limit.","codexErrorInfo":"usageLimitExceeded"}"#;
        let ends = ends_at_shutdown(done, true).await;
        assert!(matches!(&ends[..], [EndReason::Completed]), "{ends:?}");
        let ends = ends_at_shutdown(used_up, true).await;
        assert!(
            matches!(&ends[..], [EndReason::Crashed { detail }] if detail.contains("usage limit")),
            "{ends:?}"
        );
        let ends = ends_at_shutdown(done, false).await;
        assert!(ends.is_empty(), "the next daemon resumes it: {ends:?}");
    }

    fn failed_turn(error: &Value) -> Value {
        json!({"method": "turn/completed", "params": {"threadId": "t", "turn": {
            "id": "u", "items": [], "status": "failed", "error": error}}})
    }

    #[test]
    fn a_provider_oauth_401_is_not_retried_as_transient() {
        let labeled = failed_turn(&json!({
            "message": "unexpected status 401 Unauthorized: cctui accepted the session token, \
                        but the upstream LLM provider returned 401 for the bound account's \
                        OAuth credentials.",
            "codexErrorInfo": {"responseStreamConnectionFailed": {"httpStatusCode": 401}},
        }));
        assert!(transient_turn_failure(&labeled), "the code alone reads as transient");
        assert!(provider_login_rejected(&labeled));
        let unlabeled_401 = failed_turn(&json!({
            "message": "stream failed",
            "codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 401}},
        }));
        assert!(provider_login_rejected(&unlabeled_401));
        assert!(provider_login_rejected(&failed_turn(&json!({
            "message": "x", "codexErrorInfo": "unauthorized"
        }))));
        let overloaded = failed_turn(&json!({
            "message": "stream disconnected",
            "codexErrorInfo": {"responseStreamDisconnected": {"httpStatusCode": 502}},
        }));
        assert!(!provider_login_rejected(&overloaded));
        assert!(!provider_login_rejected(&failed_turn(&json!({
            "message": "x", "codexErrorInfo": "serverOverloaded"
        }))));
    }

    #[test]
    fn only_reexec_and_shutdown_keep_the_record_silently() {
        assert!(keeps_record_silently(Some(Stop::Reexec)));
        assert!(keeps_record_silently(Some(Stop::Shutdown)));
        assert!(!keeps_record_silently(Some(Stop::Killed)));
        assert!(!keeps_record_silently(Some(Stop::HandshakeFailed)));
        assert!(!keeps_record_silently(None));
    }

    /// Logs each request's method to `$LOG`; thread `t-interrupt`, and a
    /// `turn/start` that leaves `turn-1` running.
    const FAKE_TURN_LOGGER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed 's/^[^}]*"id":\([0-9]*\).*$/\1/')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  printf '%s\n' "$method" >> "$LOG"
  case "$method" in
    initialize) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"userAgent\":\"codex/0.144.1\"}}" ;;
    thread/start) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"thread\":{\"id\":\"t-interrupt\",\"cwd\":\"/tmp\"}}}" ;;
    turn/start)
      echo '{"jsonrpc":"2.0","method":"turn/started","params":{"turn":{"id":"turn-1"}}}'
      echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}" ;;
    turn/interrupt) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}" ;;
  esac
done
"#;

    async fn command_result_for(rx: &mut mpsc::Receiver<AdapterEvent>, want: Uuid) -> bool {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(evt) = rx.recv().await {
                if let AdapterEvent::CommandResult { command_id, ok, .. } = evt
                    && command_id == want
                {
                    return ok;
                }
            }
            panic!("no CommandResult for {want}");
        })
        .await
        .expect("command result within 10s")
    }

    #[tokio::test]
    async fn an_interrupt_overtakes_the_commands_queued_ahead_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("methods.log");
        let (_bin_dir, bin) = fake_codex(
            &FAKE_TURN_LOGGER.replace("\"$LOG\"", &format!("'{}'", log.to_string_lossy())),
        );
        let (tx, mut rx) = mpsc::channel(256);
        let shutdown = CancellationToken::new();
        let live = LiveSessionRegistry::default();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            None,
            None,
            Vec::new(),
            Some(Uuid::new_v4()),
            None,
            None,
            tx,
            live.clone(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        let (ok, error) = spawn_result(&mut rx).await;
        assert!(ok, "spawn failed: {error:?}");
        let sender = live.lock().await.get("t-interrupt").cloned().expect("registered on ack");

        let send = Uuid::new_v4();
        sender
            .send(SessionCommand::Send {
                text: "go".to_owned(),
                command_id: Some(send),
                turn_id: None,
            })
            .await
            .unwrap();
        assert!(command_result_for(&mut rx, send).await, "the turn must start");

        for i in 0..20 {
            sender.try_send(SessionCommand::Rename { name: format!("n{i}") }).unwrap();
        }
        let interrupt = Uuid::new_v4();
        assert!(super::super::registry::raise_interrupt("t-interrupt", &[interrupt]));
        assert!(command_result_for(&mut rx, interrupt).await, "turn/interrupt must be answered");
        shutdown.cancel();

        let methods = std::fs::read_to_string(&log).unwrap();
        let after_turn: Vec<&str> =
            methods.lines().skip_while(|m| *m != "turn/start").skip(1).collect();
        // At most the one command the loop had already picked runs first.
        let at = after_turn.iter().position(|m| *m == "turn/interrupt");
        assert!(at.is_some_and(|at| at <= 1), "{methods}");
    }

    #[tokio::test]
    async fn a_message_after_stop_on_a_question_starts_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("methods.log");
        let question = concat!(
            r#"echo '{"jsonrpc":"2.0","id":7,"method":"item/tool/requestUserInput","params":"#,
            r#"{"threadId":"t-interrupt","turnId":"turn-1","itemId":"i","isBlocking":true,"#,
            r#""questions":[{"id":"q","question":"Which one?"}]}}'"#,
        );
        let stopped = concat!(
            r#"echo '{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":"#,
            r#"{"id":"turn-1","status":"interrupted"}}}'"#,
        );
        let script = FAKE_TURN_LOGGER
            .replace("\"$LOG\"", &format!("'{}'", log.to_string_lossy()))
            .replace("turn/start)\n", &format!("turn/start)\n      {question}\n"))
            .replace("turn/interrupt) ", &format!("turn/interrupt) {stopped}; "));
        let (_bin_dir, bin) = fake_codex(&script);
        let (tx, mut rx) = mpsc::channel(256);
        let shutdown = CancellationToken::new();
        let live = LiveSessionRegistry::default();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            None,
            None,
            Vec::new(),
            Some(Uuid::new_v4()),
            None,
            None,
            tx,
            live.clone(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        let (ok, error) = spawn_result(&mut rx).await;
        assert!(ok, "spawn failed: {error:?}");
        let sender = live.lock().await.get("t-interrupt").cloned().expect("registered on ack");
        let send = |text: &str, id| SessionCommand::Send {
            text: text.to_owned(),
            command_id: Some(id),
            turn_id: None,
        };

        let (first, stop, second) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        sender.send(send("go", first)).await.unwrap();
        assert!(command_result_for(&mut rx, first).await);
        sender.send(SessionCommand::Interrupt { command_id: Some(stop) }).await.unwrap();
        assert!(command_result_for(&mut rx, stop).await);
        sender.send(send("do this instead", second)).await.unwrap();
        assert!(command_result_for(&mut rx, second).await);
        shutdown.cancel();

        let methods = std::fs::read_to_string(&log).unwrap();
        let turns = methods.lines().filter(|m| *m == "turn/start").count();
        assert_eq!(turns, 2, "the new message must start a turn: {methods}");
    }

    #[tokio::test]
    async fn a_subagents_events_are_not_taken_for_the_sessions_own() {
        let frames = [
            json!({"method": "turn/started", "params": {"threadId": "t-1", "turn": {"id": "own"}}}),
            json!({"method": "thread/started", "params": {"thread": {
                "id": "kid", "parentThreadId": "t-1", "cwd": "/tmp"}}}),
            json!({"method": "turn/started", "params": {"threadId": "kid", "turn": {"id": "k"}}}),
            json!({"method": "item/completed", "params": {"threadId": "kid", "turnId": "k",
                "item": {"id": "a", "type": "agentMessage", "text": "from the kid"}}}),
            json!({"method": "turn/completed", "params": {"threadId": "kid", "turn": {
                "id": "k", "items": [], "status": "completed"}}}),
            json!({"method": "item/completed", "params": {"threadId": "t-1", "turnId": "own",
                "item": {"id": "b", "type": "agentMessage", "text": "own words"}}}),
        ];
        let turn: Vec<String> = frames.iter().map(|f| format!("echo '{f}'")).collect();
        let (_dir, bin) = fake_codex(&turn_server_script(&turn.join("; ")));
        let (tx, mut rx) = mpsc::channel(64);
        let shutdown = CancellationToken::new();
        let session = CodexSession::new_fresh(
            AppServerConfig { bin, ..AppServerConfig::default() },
            "/tmp".to_string(),
            std::collections::BTreeMap::new(),
            Some("go".to_owned()),
            None,
            Vec::new(),
            None,
            Some("spawn-key".to_owned()),
            Some("parent".to_owned()),
            tx,
            LiveSessionRegistry::default(),
            SessionRegistry::default(),
            shutdown.clone(),
        );
        tokio::spawn(session.run());
        let mut children = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(evt) = rx.recv().await {
                match evt {
                    AdapterEvent::SessionStarted { local_id, .. } => children.push(local_id),
                    AdapterEvent::Status { state, .. } => {
                        assert_ne!(state.as_deref(), Some("done"), "the kid's end is not ours");
                    }
                    AdapterEvent::Message { payload, .. } if payload["text"] == "own words" => {
                        return;
                    }
                    AdapterEvent::Message { payload, .. } => {
                        assert_ne!(payload["text"], "from the kid");
                    }
                    _ => {}
                }
            }
            panic!("the session's own message never arrived");
        })
        .await
        .expect("own message within 10s");
        shutdown.cancel();
        assert_eq!(children, ["t-1", "kid"]);
    }

    #[tokio::test]
    async fn a_send_in_flight_when_the_app_server_dies_is_acked_as_failed() {
        let (_dir, bin) = fake_codex(&turn_server_script("exit 0"));
        let command_id = Uuid::new_v4();
        let (mut rx, shutdown) = send_to_live_session(
            bin,
            SessionCommand::Send {
                text: "hi".to_owned(),
                command_id: Some(command_id),
                turn_id: None,
            },
        )
        .await;
        let (ok, error) = spawn_result(&mut rx).await;
        shutdown.cancel();
        assert!(!ok, "an unanswered turn/start must not resolve as success");
        let error = error.unwrap();
        assert!(error.contains("turn/start"), "{error}");
    }
}
