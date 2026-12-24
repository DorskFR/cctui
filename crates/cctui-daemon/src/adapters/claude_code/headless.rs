//! Persistent stream-json SDK driver for the claude-code adapter.
//!
//! Each session owns ONE long-lived `claude --print --input-format stream-json
//! --output-format stream-json --verbose` child driven over stdio. A `result`
//! frame is a turn boundary, not exit: replies are written to stdin, interrupt
//! and in-place `SetModel` go out as `control_request`s. Permissions, Ask and
//! Plan flow through the shared `--settings` hook listener.
//!
//! Kill keeps the session resumable; Remove ends it. A dead child is
//! cold-resumed on the next Reply/Resume with fresh, fail-closed gateway env —
//! never eagerly restarted, which risks a 401 relaunch loop.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::Arc;

use anyhow::Context as _;
use cctui_proto::adapter::{AdapterCommand, AdapterEvent, EndReason, SessionMeta, SessionSpec};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::control::DriverConfig;
use super::launch::LaunchArgs;
use super::{PendingAsks, PendingPermHooks, SessionMap, streamjson};
use crate::adapter_runtime::{
    AdapterCtx, CommandOutcome, Handled, InterruptQueue, Interrupter, SessionDriver,
    run_command_loop, spawn_interrupt_pump,
};

/// Launch posture captured at spawn so a later reply/resume/relaunch reuses the
/// same wiring even after the live child has died.
#[derive(Debug, Clone, Default)]
struct SessionPosture {
    cwd: String,
    /// `None` for a session this daemon process did not launch.
    hooks: Option<super::control::HookPosture>,
    model: Option<String>,
    effort: Option<String>,
    permission_flag: Option<String>,
    name: Option<String>,
}

fn short_of(session_id: &str) -> &str {
    &session_id[..8.min(session_id.len())]
}

/// Shared so an interrupt can write its `control_request` without waiting
/// for the serial command loop.
type SharedStdin = Arc<tokio::sync::Mutex<ChildStdin>>;

#[derive(Clone, Default)]
struct StdinMap(Arc<std::sync::Mutex<HashMap<String, SharedStdin>>>);

impl StdinMap {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, SharedStdin>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn get(&self, local_id: &str) -> Option<SharedStdin> {
        self.lock().get(local_id).cloned()
    }
}

async fn write_line(stdin: &SharedStdin, frame: &serde_json::Value) -> std::io::Result<()> {
    let mut buf = serde_json::to_vec(frame)?;
    buf.push(b'\n');
    let mut stdin = stdin.lock().await;
    stdin.write_all(&buf).await?;
    stdin.flush().await.ok();
    drop(stdin);
    Ok(())
}

/// Who a user turn written to stdin came from.
#[derive(Debug, Clone, Copy)]
enum Delivery {
    /// The spawn prompt or a composer reply: human by construction, so the
    /// body-only meta heuristic is not consulted (a pasted transcript would
    /// otherwise be filed as harness-injected). Carries the composer turn id.
    Human(Option<uuid::Uuid>),
    /// A message injected by cctui (peer send): classified like a transcript
    /// user line.
    Injected,
}

/// The timeline event for a user turn this driver wrote to stdin. A fresh
/// `line_id` keeps the same prose sent twice from being deduped away by the
/// server's payload digest.
fn user_turn_event(local_id: &str, text: &str, delivery: Delivery) -> AdapterEvent {
    let (meta, turn_id) = match delivery {
        Delivery::Human(turn_id) => (false, turn_id),
        Delivery::Injected => (super::transcript::user_text_is_meta(text), None),
    };
    AdapterEvent::Message {
        local_id: local_id.to_owned(),
        payload: json!({
            "role": "user",
            "text": text,
            "meta": meta,
            "line_id": uuid::Uuid::new_v4().to_string(),
        }),
        turn_id,
    }
}

fn interrupt_frame(request_id: &str) -> serde_json::Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "interrupt" },
    })
}

/// Writes the interrupt `control_request` straight to the child's stdin.
pub(super) struct SdkInterrupter {
    stdins: StdinMap,
}

#[async_trait::async_trait]
impl Interrupter for SdkInterrupter {
    async fn interrupt(&self, local_id: &str, _command_ids: &[uuid::Uuid]) -> CommandOutcome {
        let Some(stdin) = self.stdins.get(local_id) else {
            tracing::info!(%local_id, "sdk interrupt: no live child (already idle)");
            return Ok(Handled::Done);
        };
        let request_id = format!("req_int_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        match write_line(&stdin, &interrupt_frame(&request_id)).await {
            Ok(()) => {
                tracing::info!(%local_id, "sdk sent interrupt control_request");
                Ok(Handled::Done)
            }
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                tracing::info!(%local_id, "sdk interrupt: child already exited");
                Ok(Handled::Done)
            }
            Err(err) => Err(anyhow::Error::new(err)
                .context(format!("writing interrupt to sdk child stdin for {local_id}"))),
        }
    }
}

/// A live persistent `claude` child plus the handles needed to talk to it and
/// reap it.
struct LiveChild {
    child: Child,
    stdin: SharedStdin,
    /// The stdout pump task; aborted on kill so a dead child leaves no orphan
    /// reader.
    pump: JoinHandle<()>,
}

impl LiveChild {
    /// Whether the child is still running (`try_wait` returned no exit status).
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Terminate the child and abort its stdout pump.
    async fn terminate(mut self) {
        self.pump.abort();
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

/// Persistent stream-json driver over one long-lived `claude` child per session.
///
/// NOTE on the permission channel: the spike documented the
/// `--permission-prompt-tool stdio` + `can_use_tool` control-request path but
/// could not round-trip it live (the CLI auto-allowed via its own settings).
/// This driver therefore routes permissions/Ask/Plan through the fully-proven
/// `--settings` `PreToolUse` hook path shared with `bg`/`oneshot` (the ticket's
/// documented "else" branch), keeping a single, consistent permission surface
/// and avoiding double-prompting. Wiring the stdio `can_use_tool` channel is
/// left as a follow-up once it can be exercised end-to-end.
pub(super) struct SdkDriver {
    cfg: DriverConfig,
    events: mpsc::Sender<AdapterEvent>,
    shutdown: CancellationToken,
    server: Option<crate::client::ServerClient>,
    machine_key: Option<String>,
    /// Live persistent children keyed by stable `local_id` (== session id).
    children: HashMap<String, LiveChild>,
    /// The stdin of every entry in `children`, readable off the command loop.
    stdins: StdinMap,
    interrupts: Option<InterruptQueue>,
    /// Launch posture per session, kept across child death for cold-resume.
    postures: HashMap<String, SessionPosture>,
    /// Daemon-side names (no PTY/state.json round-trip in this mode).
    names: HashMap<String, String>,
    /// Monotonic control-request id counter (SDK convention `req_{n}_{hex}`).
    req_counter: u64,
    /// Shared maps for the ask/permission hook listener (same path bg uses).
    session_map: SessionMap,
    pending_asks: PendingAsks,
    pending_perm_hooks: PendingPermHooks,
}

impl SdkDriver {
    pub(super) fn new(ctx: AdapterCtx) -> (Self, mpsc::Receiver<AdapterCommand>) {
        let cfg = DriverConfig::from_value(&ctx.config);
        let driver = Self {
            cfg,
            events: ctx.events,
            shutdown: ctx.shutdown,
            server: ctx.server,
            machine_key: ctx.machine_key,
            children: HashMap::new(),
            stdins: StdinMap::default(),
            interrupts: ctx.interrupts,
            postures: HashMap::new(),
            names: HashMap::new(),
            req_counter: 0,
            session_map: Arc::default(),
            pending_asks: Arc::default(),
            pending_perm_hooks: Arc::default(),
        };
        (driver, ctx.commands)
    }

    pub(super) async fn run(
        mut self,
        mut commands: mpsc::Receiver<AdapterCommand>,
    ) -> anyhow::Result<()> {
        tracing::info!("claude-code adapter starting in sdk mode");
        // The same ask/permission hook listener bg/oneshot use: headless runs
        // fire PreToolUse/AskUserQuestion hooks, so bind
        // the local socket the injected `--settings` file targets and route
        // deliveries through the shared maps.
        self.spawn_hook_listener()?;

        let (events, shutdown) = (self.events.clone(), self.shutdown.clone());
        if let Some(queue) = self.interrupts.take() {
            let interrupter = SdkInterrupter { stdins: self.stdins.clone() };
            spawn_interrupt_pump(
                "claude-code",
                queue,
                Arc::new(interrupter),
                events.clone(),
                shutdown.clone(),
            );
        }
        run_command_loop(&mut self, &mut commands, &events, &shutdown).await;
        shutdown.cancelled().await;
        self.kill_all().await;
        Ok(())
    }

    fn spawn_hook_listener(&self) -> anyhow::Result<()> {
        let sock = &self.cfg.hook_socket_path;
        let listener = crate::runtime::bind_private_socket(sock).inspect_err(
            |err| tracing::error!(%err, "claude-code sdk ask-hook socket unavailable"),
        )?;
        let events = self.events.clone();
        let shutdown = self.shutdown.clone();
        let session_map = self.session_map.clone();
        let pending_asks = self.pending_asks.clone();
        let pending_perm_hooks = self.pending_perm_hooks.clone();
        tokio::spawn(async move {
            if let Err(err) = super::run_hook_listener(
                listener,
                events,
                shutdown,
                session_map,
                pending_asks,
                pending_perm_hooks,
                // These drivers don't serve the diagnose aggregation
                // (is bg-only); a fresh log satisfies the listener.
                super::HookLog::default(),
            )
            .await
            {
                tracing::warn!(%err, "claude-code sdk ask-hook listener exited");
            }
        });
        Ok(())
    }

    /// Spawn a brand-new (or forked) persistent conversation and, if the spec
    /// carries one, send its first user turn.
    async fn spawn(
        &mut self,
        spec: &SessionSpec,
        session_id: String,
        fork_parent: Option<String>,
    ) -> anyhow::Result<()> {
        let cwd = spec
            .working_dir
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("spawn: working_dir required"))?
            .to_owned();
        if !std::path::Path::new(&cwd).is_dir() {
            anyhow::bail!("spawn: working_dir does not exist or is not a directory: {cwd}");
        }

        // Resolve gateway env + per-account settings (539/540) before
        // writing the hook-settings file so account settings deep-merge under the
        // managed hooks. Fail-closed inside `resolve_launch_env`.
        let launch_env = self.resolve_launch_env(&session_id, &spec.env).await?;

        let hooks = super::control::HookPosture::of(spec);
        let settings = hooks.write(
            &self.cfg.hook_socket_path,
            short_of(&session_id),
            &launch_env,
            self.machine_key.as_deref(),
        )?;

        let mut base = LaunchArgs::from_spec(spec, Some(settings));
        base.plugin_dirs.clone_from(&launch_env.plugin_dirs);
        let posture = SessionPosture {
            cwd: cwd.clone(),
            hooks: Some(hooks),
            model: base.model.clone(),
            effort: base.effort.clone(),
            permission_flag: base.permission_flag.clone(),
            name: base.name.clone(),
        };
        self.postures.insert(session_id.clone(), posture);
        self.register(&session_id);

        let mut launch = base;
        launch.session_id = Some(session_id.clone());
        if let Some(parent) = &fork_parent {
            launch.resume_from = Some(parent.clone());
            launch.fork = true;
        }

        self.emit(AdapterEvent::SessionStarted {
            local_id: session_id.clone(),
            meta: SessionMeta {
                working_dir: Some(cwd.clone()),
                parent_local_id: fork_parent,
                extra: serde_json::Value::Null,
            },
        })
        .await;

        let env = launch_env.env;
        self.launch_child(&session_id, &cwd, launch.to_argv(), &env).await?;

        // First turn, if any, over the persistent child's stdin.
        if let Some(prompt) = spec.prompt.as_deref().filter(|p| !p.trim().is_empty()) {
            self.send_user_turn(&session_id, prompt, Delivery::Human(None)).await?;
        }
        Ok(())
    }

    /// Continue a conversation: ensure the child is alive (cold-resume with
    /// fresh gateway env if it died), then write the user turn to stdin.
    async fn reply(
        &mut self,
        local_id: &str,
        text: &str,
        env_hint: BTreeMap<String, String>,
        delivery: Delivery,
    ) -> anyhow::Result<()> {
        self.ensure_child(local_id, &env_hint).await?;
        self.send_user_turn(local_id, text, delivery).await
    }

    /// Revive an exited-but-resumable conversation without a user turn.
    async fn resume(
        &mut self,
        local_id: &str,
        working_dir: Option<String>,
        env_hint: BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        if let Some(cwd) = working_dir {
            self.postures.entry(local_id.to_owned()).or_default().cwd = cwd;
        }
        self.register(local_id);
        self.ensure_child(local_id, &env_hint).await
    }

    /// Interrupt the in-flight turn without tearing the child down: a
    /// `control_request{subtype:"interrupt"}` on stdin. No-op-safe if
    /// the child already idled.
    async fn interrupt(&mut self, local_id: &str) -> anyhow::Result<()> {
        if !self.children.get_mut(local_id).is_some_and(LiveChild::alive) {
            tracing::info!(%local_id, "sdk interrupt: no live child (already idle)");
            return Ok(());
        }
        let req_id = self.next_req_id();
        self.write_frame(local_id, &interrupt_frame(&req_id)).await?;
        tracing::info!(%local_id, "sdk sent interrupt control_request");
        Ok(())
    }

    /// In-place model switch via `control_request{subtype:"set_model"}` (the SDK
    /// lever captured in). Effort-only changes have no control lever, so
    /// they fall back to the "fork to change model" contract like bg/oneshot.
    async fn set_model(
        &mut self,
        local_id: &str,
        model: Option<String>,
        effort: Option<String>,
    ) -> anyhow::Result<()> {
        let Some(model) = model.map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()) else {
            anyhow::bail!(
                "in-place effort switch is not supported for claude sessions — fork to change model"
            );
        };
        if effort.is_some() {
            tracing::warn!(%local_id, "sdk set_model: applying model in place; effort change ignored (no control lever)");
        }
        // Record on posture so a later cold-resume carries the new model.
        self.postures.entry(local_id.to_owned()).or_default().model = Some(model.clone());
        if !self.children.get_mut(local_id).is_some_and(LiveChild::alive) {
            tracing::info!(%local_id, %model, "sdk set_model: no live child; recorded for next launch");
            return Ok(());
        }
        let req_id = self.next_req_id();
        let frame = json!({
            "type": "control_request",
            "request_id": req_id,
            "request": { "subtype": "set_model", "model": model },
        });
        self.write_frame(local_id, &frame).await?;
        tracing::info!(%local_id, %model, "sdk sent set_model control_request");
        Ok(())
    }

    /// Ensure a live child exists for `local_id`; cold-resume with fresh
    /// gateway env (fail-closed) if it is dead or absent.
    async fn ensure_child(
        &mut self,
        local_id: &str,
        env_hint: &BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        if self.children.get_mut(local_id).is_some_and(LiveChild::alive) {
            return Ok(());
        }
        // Reap a dead child if present.
        if let Some(dead) = self.take_child(local_id) {
            dead.terminate().await;
        }
        let mut posture = self.postures.get(local_id).cloned().ok_or_else(|| {
            anyhow::anyhow!("cannot (re)launch {local_id}: no known working_dir/posture")
        })?;
        self.register(local_id);
        let launch_env = self.resolve_launch_env(local_id, env_hint).await?;
        let short = short_of(local_id);
        let seal_key = self.machine_key.as_deref();
        let hooks = if let Some(hooks) = posture.hooks.take() {
            hooks
        } else {
            let recorded = launch_env.hook_policy.as_ref();
            super::control::HookPosture::recover(short, seal_key, recorded).with_context(|| {
                format!("refusing to relaunch {local_id} without its hook policy")
            })?
        };
        let settings_path =
            hooks.write(&self.cfg.hook_socket_path, short, &launch_env, seal_key)?;
        if let Some(known) = self.postures.get_mut(local_id) {
            known.hooks = Some(hooks);
        }
        let launch = LaunchArgs {
            resume_from: Some(local_id.to_owned()),
            settings_path: Some(settings_path),
            model: posture.model.clone(),
            effort: posture.effort.clone(),
            permission_flag: posture.permission_flag.clone(),
            name: posture.name.clone(),
            plugin_dirs: launch_env.plugin_dirs,
            ..LaunchArgs::default()
        };
        self.launch_child(local_id, &posture.cwd, launch.to_argv(), &launch_env.env).await
    }

    /// Spawn the persistent `claude` child, wire its stdout pump, and store the
    /// live handles. Does NOT send a user turn.
    async fn launch_child(
        &mut self,
        local_id: &str,
        cwd: &str,
        shared_args: Vec<String>,
        env: &BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let mut command = Command::new(&self.cfg.claude_bin);
        command
            .current_dir(cwd)
            .arg("--print")
            .arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--verbose")
            .arg("--include-partial-messages")
            .args(&shared_args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        crate::childenv::ScrubChildEnv::scrub_child_env(&mut command);

        let mut child = command.spawn().with_context(|| {
            format!("spawning persistent `{}` (sdk) in {cwd}", self.cfg.claude_bin)
        })?;
        let stdin: SharedStdin =
            Arc::new(tokio::sync::Mutex::new(child.stdin.take().expect("piped stdin")));
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr_ring =
            child.stderr.take().map(|stderr| streamjson::spawn_stderr_ring(stderr, "sdk"));

        let pump = tokio::spawn(pump_stdout(
            local_id.to_owned(),
            stdout,
            stderr_ring,
            self.events.clone(),
            self.shutdown.clone(),
        ));

        self.stdins.lock().insert(local_id.to_owned(), Arc::clone(&stdin));
        // Replace any stale slot (a dead child already reaped by ensure_child).
        if let Some(old) =
            self.children.insert(local_id.to_owned(), LiveChild { child, stdin, pump })
        {
            old.terminate().await;
        }
        tracing::info!(%local_id, %cwd, "sdk launched persistent child");
        Ok(())
    }

    /// Write a `{"type":"user",…}` turn envelope to the child's stdin.
    /// Write a user turn to the child's stdin, then post it to the timeline.
    ///
    /// The CLI never echoes stdin user turns on stdout (that needs
    /// `--replay-user-messages`) and this driver reads no transcript, so
    /// without the explicit event the spawn prompt and every reply were
    /// missing from the session, which opened straight on tool calls.
    async fn send_user_turn(
        &self,
        local_id: &str,
        text: &str,
        delivery: Delivery,
    ) -> anyhow::Result<()> {
        let frame = streamjson::user_message_envelope(&json!(text));
        self.write_frame(local_id, &frame).await?;
        self.emit(user_turn_event(local_id, text, delivery)).await;
        Ok(())
    }

    /// Serialize `frame` + newline to the child's stdin. Backpressure is
    /// natural: the write `.await`s until the child drains.
    async fn write_frame(&self, local_id: &str, frame: &serde_json::Value) -> anyhow::Result<()> {
        let stdin = self
            .children
            .get(local_id)
            .map(|live| Arc::clone(&live.stdin))
            .ok_or_else(|| anyhow::anyhow!("no live sdk child for {local_id}"))?;
        write_line(&stdin, frame)
            .await
            .with_context(|| format!("writing to sdk child stdin for {local_id}"))
    }

    /// Pull the session's gateway-routing env from the server,
    /// merging the carried `hint`. Fail-closed when account-bound but
    /// unmintable; best-effort hint when no server is configured. Mirrors
    /// `control::Driver::resolve_launch_env` / `oneshot`'s copy.
    async fn resolve_launch_env(
        &self,
        local_id: &str,
        hint: &BTreeMap<String, String>,
    ) -> anyhow::Result<super::control::LaunchEnv> {
        let mut launch = super::control::resolve_launch_env_for(
            self.server.as_ref(),
            self.machine_key.as_ref(),
            local_id,
            hint,
        )
        .await?;
        super::control::with_daemon_path(
            &mut launch.env,
            &crate::childenv::child_path(),
            launch.settings.as_ref(),
        );
        Ok(launch)
    }

    /// Terminate the persistent child for `local_id` but keep the session
    /// resumable (posture retained; no `SessionEnded`).
    async fn kill(&mut self, local_id: &str) {
        if let Some(live) = self.take_child(local_id) {
            live.terminate().await;
            tracing::info!(%local_id, "sdk killed persistent child (still resumable)");
        }
    }

    async fn kill_all(&mut self) {
        let ids: Vec<String> = self.children.keys().cloned().collect();
        for id in ids {
            if let Some(live) = self.take_child(&id) {
                live.terminate().await;
            }
        }
    }

    fn take_child(&mut self, local_id: &str) -> Option<LiveChild> {
        let live = self.children.remove(local_id)?;
        let mut stdins = self.stdins.lock();
        if stdins.get(local_id).is_some_and(|s| Arc::ptr_eq(s, &live.stdin)) {
            stdins.remove(local_id);
        }
        drop(stdins);
        Some(live)
    }

    /// SDK control-request id, mirroring the SDK's `req_{counter}_{hex}` shape.
    fn next_req_id(&mut self) -> String {
        self.req_counter += 1;
        let rand = &uuid::Uuid::new_v4().simple().to_string()[..8];
        format!("req_{}_{rand}", self.req_counter)
    }

    /// Register the session id in the hook map (identity mapping) so a hook
    /// reporting this live session id resolves to the same `local_id`.
    fn register(&self, session_id: &str) {
        if let Ok(mut m) = self.session_map.lock() {
            m.insert(session_id.to_owned(), session_id.to_owned());
        }
    }

    fn forget(&self, session_id: &str) {
        if let Ok(mut m) = self.session_map.lock() {
            m.remove(session_id);
        }
    }

    async fn emit(&self, evt: AdapterEvent) {
        let _ = self.events.send(evt).await;
    }
}

#[async_trait::async_trait]
impl SessionDriver for SdkDriver {
    fn adapter_id(&self) -> &'static str {
        "claude-code"
    }

    async fn spawn(
        &mut self,
        spec: SessionSpec,
        _command_id: Option<uuid::Uuid>,
        session_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let session_id =
            session_id.map_or_else(|| uuid::Uuid::new_v4().to_string(), |id| id.to_string());
        self.spawn(&spec, session_id, None).await?;
        Ok(Handled::Done)
    }

    async fn fork(
        &mut self,
        parent_local_id: String,
        spec: SessionSpec,
        _command_id: Option<uuid::Uuid>,
        session_id: Option<String>,
        _extract: Option<cctui_proto::adapter::ForkExtract>,
    ) -> CommandOutcome {
        let child_id = session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.spawn(&spec, child_id, Some(parent_local_id)).await?;
        Ok(Handled::Done)
    }

    async fn reply(
        &mut self,
        local_id: String,
        text: String,
        _ask_picks: Option<Vec<Vec<usize>>>,
        env: BTreeMap<String, String>,
        _command_id: Option<uuid::Uuid>,
        turn_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.reply(&local_id, &text, env, Delivery::Human(turn_id)).await?;
        Ok(Handled::Done)
    }

    async fn send_message(&mut self, local_id: String, text: String) -> CommandOutcome {
        self.reply(&local_id, &text, BTreeMap::new(), Delivery::Injected).await?;
        Ok(Handled::Done)
    }

    async fn resume(
        &mut self,
        local_id: String,
        working_dir: Option<String>,
        env: BTreeMap<String, String>,
        _command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.resume(&local_id, working_dir, env).await?;
        Ok(Handled::Done)
    }

    async fn interrupt(
        &mut self,
        local_id: String,
        _command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.interrupt(&local_id).await?;
        Ok(Handled::Done)
    }

    async fn kill(&mut self, local_id: String, _signal: Option<i32>) -> CommandOutcome {
        self.kill(&local_id).await;
        Ok(Handled::Done)
    }

    async fn remove(
        &mut self,
        local_id: String,
        _command_id: Option<uuid::Uuid>,
        _initiator: cctui_proto::adapter::RemoveInitiator,
    ) -> CommandOutcome {
        self.kill(&local_id).await;
        self.postures.remove(&local_id);
        self.names.remove(&local_id);
        self.forget(&local_id);
        self.emit(AdapterEvent::SessionEnded { local_id, reason: EndReason::Killed }).await;
        Ok(Handled::Done)
    }

    async fn permission_response(
        &mut self,
        local_id: String,
        request_id: String,
        allow: bool,
    ) -> CommandOutcome {
        // Headless: the carrier is the bidirectional PreToolUse hook
        // long-polling in the listener (same as oneshot).
        let key = (local_id.clone(), request_id.clone());
        let hook = self.pending_perm_hooks.lock().ok().and_then(|mut m| m.remove(&key));
        if let Some(tx) = hook {
            if tx.send(allow).is_ok() {
                tracing::info!(%local_id, %request_id, allow, "sdk answered permission via hook");
            } else {
                tracing::debug!(%local_id, %request_id, "sdk perm hook receiver gone");
            }
        } else {
            tracing::warn!(%local_id, %request_id, "sdk: no pending permission hook to answer");
        }
        Ok(Handled::Done)
    }

    async fn rename(&mut self, local_id: String, name: String) -> CommandOutcome {
        self.names.insert(local_id, name);
        Ok(Handled::Done)
    }

    async fn set_model(
        &mut self,
        local_id: String,
        model: Option<String>,
        effort: Option<String>,
        _command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.set_model(&local_id, model, effort).await?;
        Ok(Handled::Done)
    }
}

/// Per-child stdout pump: parse each stream-json frame through the shared codec,
/// forward the resulting [`AdapterEvent`]s, and on a `result` (turn boundary) or
/// EOF (child exit) emit an idle [`AdapterEvent::Status`] so the session stays
/// resumable — the persistent child is NOT torn down on `result`. On
/// EOF the child has exited; the next Reply/Resume cold-relaunches it.
#[allow(clippy::cognitive_complexity)]
async fn pump_stdout(
    local_id: String,
    stdout: ChildStdout,
    stderr_ring: Option<streamjson::StderrRing>,
    events: mpsc::Sender<AdapterEvent>,
    shutdown: CancellationToken,
) {
    let mut reader = BufReader::new(stdout).lines();
    let mut cursor = streamjson::StreamCursor::default();
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            line = reader.next_line() => match line {
                Ok(Some(line)) => {
                    let mut out = Vec::new();
                    let outcome =
                        streamjson::parse_stream_line(&local_id, &line, &mut cursor, &mut out);
                    for evt in out {
                        if events.send(evt).await.is_err() {
                            return;
                        }
                    }
                    // A `result`/error frame ends the *turn*, not the process:
                    // idle the session (resumable) and keep reading stdin turns.
                    if let Some(end) = outcome.end {
                        if let EndReason::Crashed { detail } = &end {
                            tracing::warn!(%local_id, %detail, "sdk turn ended with error frame");
                        }
                        let _ = events.send(idle_status(&local_id)).await;
                    }
                }
                Ok(None) => break, // EOF: child exited.
                Err(err) => {
                    tracing::warn!(%err, %local_id, "sdk stdout read error");
                    break;
                }
            }
        }
    }
    // Child stdout closed: the process is gone but the conversation stays
    // resumable (relaunch on the next command). Idle rather than SessionEnded.
    let tail = match &stderr_ring {
        Some(ring) => streamjson::stderr_tail(ring).await,
        None => String::new(),
    };
    if tail.is_empty() {
        tracing::info!(%local_id, "sdk persistent child stdout closed; session idle+resumable");
    } else {
        tracing::warn!(%local_id, %tail, "sdk persistent child stdout closed; session idle+resumable");
    }
    let _ = events.send(idle_status(&local_id)).await;
}

/// The idle [`AdapterEvent::Status`] emitted at a turn boundary / child exit:
/// the session is done with this turn but stays resumable.
fn idle_status(local_id: &str) -> AdapterEvent {
    AdapterEvent::Status {
        local_id: local_id.to_owned(),
        tempo: Some("idle".to_owned()),
        state: Some("done".to_owned()),
        detail: None,
        activity: None,
        name: None,
        intent: None,
        model: None,
        effort: None,
        permission_mode: None,
        children: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::control::{ConfigRootOverride, HookPosture, HookSettingsError};
    use super::*;

    fn refusing_driver(tmp: &std::path::Path) -> (SdkDriver, mpsc::Receiver<AdapterEvent>) {
        let (events, rx) = mpsc::channel(8);
        let (_commands_tx, commands) = mpsc::channel(8);
        let (_connected_tx, connected) = tokio::sync::broadcast::channel(1);
        let bin = tmp.join("claude-must-not-run");
        let ctx = AdapterCtx {
            events,
            commands,
            pty_watch: None,
            interrupts: None,
            shutdown: CancellationToken::new(),
            config: json!({ "claude_bin": bin }),
            server: None,
            machine_key: None,
            connected,
        };
        (SdkDriver::new(ctx).0, rx)
    }

    fn policy_spec(cwd: &std::path::Path) -> SessionSpec {
        serde_json::from_value(serde_json::json!({
            "adapter_id": "claude-code",
            "working_dir": cwd,
            "prompt": "go",
            "hook_policy": { "rules": [{ "event": "Stop", "command": "p-stop" }] },
        }))
        .unwrap()
    }

    fn refused_for_hook_settings(launched: anyhow::Result<()>) {
        let err = launched.expect_err("the launch was not refused");
        assert!(err.downcast_ref::<HookSettingsError>().is_some(), "{err:#}");
    }

    #[tokio::test]
    async fn a_spawn_is_refused_without_starting_claude_when_its_settings_cannot_be_written() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::unwritable(tmp.path());
        let (mut d, mut events) = refusing_driver(tmp.path());
        let id = "5e550003-0000-4000-8000-000000000000".to_owned();
        refused_for_hook_settings(d.spawn(&policy_spec(tmp.path()), id, None).await);
        assert!(d.children.is_empty(), "no persistent claude child was started");
        assert!(d.postures.is_empty());
        assert!(events.try_recv().is_err(), "no SessionStarted for a refused spawn");
    }

    #[tokio::test]
    async fn a_relaunch_is_refused_without_starting_claude_when_its_settings_cannot_be_written() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::unwritable(tmp.path());
        let (mut d, mut events) = refusing_driver(tmp.path());
        let id = "5e550004-0000-4000-8000-000000000000";
        let posture = SessionPosture {
            cwd: tmp.path().to_string_lossy().into_owned(),
            hooks: Some(HookPosture::default()),
            ..SessionPosture::default()
        };
        d.postures.insert(id.to_owned(), posture);
        refused_for_hook_settings(d.ensure_child(id, &BTreeMap::new()).await);
        assert!(d.children.is_empty(), "no persistent claude child was started");
        assert!(d.postures[id].hooks.is_some(), "the posture survives for a later retry");
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn idle_status_is_resumable_not_ended() {
        match idle_status("sid-1") {
            AdapterEvent::Status { local_id, tempo, state, .. } => {
                assert_eq!(local_id, "sid-1");
                assert_eq!(tempo.as_deref(), Some("idle"));
                assert_eq!(state.as_deref(), Some("done"));
            }
            other => panic!("expected idle Status, got {other:?}"),
        }
    }

    #[test]
    fn a_human_turn_is_posted_as_a_user_message_with_its_turn_id() {
        let turn = uuid::Uuid::new_v4();
        let pasted = "<system-reminder>quoted</system-reminder>\nplease fix";
        let AdapterEvent::Message { local_id, payload, turn_id } =
            user_turn_event("sid-1", pasted, Delivery::Human(Some(turn)))
        else {
            panic!("expected a Message");
        };
        assert_eq!(local_id, "sid-1");
        assert_eq!(turn_id, Some(turn));
        assert_eq!(payload["role"], "user");
        assert_eq!(payload["text"], pasted);
        assert_eq!(payload["meta"], false, "a human turn is never meta");
    }

    #[test]
    fn the_same_prose_twice_gets_distinct_line_ids() {
        let id = |evt: AdapterEvent| match evt {
            AdapterEvent::Message { payload, .. } => {
                payload["line_id"].as_str().unwrap().to_owned()
            }
            other => panic!("expected a Message, got {other:?}"),
        };
        let a = id(user_turn_event("sid-1", "go", Delivery::Human(None)));
        let b = id(user_turn_event("sid-1", "go", Delivery::Human(None)));
        assert_ne!(a, b);
    }

    #[test]
    fn an_injected_turn_uses_the_meta_heuristic() {
        let AdapterEvent::Message { payload, turn_id, .. } =
            user_turn_event("sid-1", "<system-reminder>x</system-reminder>", Delivery::Injected)
        else {
            panic!("expected a Message");
        };
        assert_eq!(turn_id, None);
        assert_eq!(payload["meta"], true);
    }

    #[tokio::test]
    async fn a_user_turn_is_written_to_stdin_then_posted() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut d, mut events) = refusing_driver(tmp.path());
        let mut cat = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin: SharedStdin = Arc::new(tokio::sync::Mutex::new(cat.stdin.take().unwrap()));
        let stdout = cat.stdout.take().unwrap();
        let pump = tokio::spawn(async {});
        d.children.insert("sid-1".to_owned(), LiveChild { child: cat, stdin, pump });
        d.send_user_turn("sid-1", "hello", Delivery::Human(None)).await.unwrap();
        let line = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            BufReader::new(stdout).lines().next_line(),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["message"]["content"], "hello");
        match events.try_recv().expect("the user turn was posted") {
            AdapterEvent::Message { payload, .. } => {
                assert_eq!(payload["role"], "user");
                assert_eq!(payload["text"], "hello");
            }
            other => panic!("expected a Message, got {other:?}"),
        }
    }

    #[test]
    fn interrupt_frame_shape() {
        let frame = interrupt_frame("req_1_abcd");
        assert_eq!(frame["type"], "control_request");
        assert_eq!(frame["request_id"], "req_1_abcd");
        assert_eq!(frame["request"]["subtype"], "interrupt");
    }

    #[tokio::test]
    async fn interrupter_writes_to_the_shared_stdin() {
        let mut cat = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin: SharedStdin = Arc::new(tokio::sync::Mutex::new(cat.stdin.take().unwrap()));
        let stdins = StdinMap::default();
        stdins.lock().insert("sid-1".to_owned(), stdin);
        let interrupter = SdkInterrupter { stdins };
        let outcome = interrupter.interrupt("sid-1", &[]).await.unwrap();
        assert!(matches!(outcome, Handled::Done));
        let mut lines = BufReader::new(cat.stdout.take().unwrap()).lines();
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["request"]["subtype"], "interrupt");
    }

    #[tokio::test]
    async fn interrupter_without_a_live_child_is_a_no_op() {
        let interrupter = SdkInterrupter { stdins: StdinMap::default() };
        assert!(matches!(interrupter.interrupt("gone", &[]).await.unwrap(), Handled::Done));
    }

    #[test]
    fn set_model_frame_shape() {
        let frame = json!({
            "type": "control_request",
            "request_id": "req_2_beef",
            "request": { "subtype": "set_model", "model": "claude-opus-4-8" },
        });
        assert_eq!(frame["request"]["subtype"], "set_model");
        assert_eq!(frame["request"]["model"], "claude-opus-4-8");
    }

    #[test]
    fn user_turn_frame_is_stream_json_user_envelope() {
        // The reply/first-turn envelope is the shared codec's user message.
        let frame = streamjson::user_message_envelope(&json!("hello"));
        assert_eq!(frame["type"], "user");
        assert_eq!(frame["message"]["role"], "user");
        assert_eq!(frame["message"]["content"], "hello");
    }
}
