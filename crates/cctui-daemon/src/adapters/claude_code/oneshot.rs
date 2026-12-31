//! Oneshot stream-json driver for the claude-code adapter.
//!
//! Every turn is a fresh `claude -p <prompt> --output-format stream-json
//! --verbose` child: Spawn pre-mints `--session-id`, Reply/Resume use
//! `--resume <id>`, Fork adds `--fork-session`. The terminal `result` frame
//! emits an idle `Status`, not `SessionEnded`, so the conversation stays
//! resumable. Kill and Interrupt both terminate the in-flight child.
//! Permissions, Ask and Plan flow through the shared `--settings` hook
//! listener; `SetModel` is unsupported in place.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;

use anyhow::Context as _;
use cctui_proto::adapter::{AdapterCommand, AdapterEvent, EndReason, SessionMeta, SessionSpec};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::hooked::{Hooked, first_turn, idle_status, short_of, spawn_dir};
use super::launch::LaunchArgs;
use super::streamjson;
use crate::adapter_runtime::{
    AdapterCtx, CommandOutcome, Handled, SessionDriver, run_command_loop,
};

/// The two ends of a turn on its own task.
#[derive(Clone)]
struct TurnSlot {
    /// Cancelled to end the turn, or to drop it before it starts.
    stop: CancellationToken,
    /// Cancelled by the turn once it is over.
    done: CancellationToken,
}

impl TurnSlot {
    async fn end(&self) {
        self.stop.cancel();
        self.done.cancelled().await;
    }
}

/// One `claude -p` turn, run by [`Turn::run`] on its own task.
struct Turn {
    local_id: String,
    command: Command,
    /// Names the launch in the error of a `claude` that does not start.
    launched: String,
    /// The end of the turn this one waits for.
    before: Option<CancellationToken>,
    slot: TurnSlot,
    /// Reported once the child runs.
    command_id: Option<uuid::Uuid>,
    prompt: String,
    events: mpsc::Sender<AdapterEvent>,
    shutdown: CancellationToken,
}

impl Turn {
    async fn run(mut self) {
        // Also on a panic, or the turns behind this one would wait forever.
        let _done = self.slot.done.clone().drop_guard();
        let _own = crate::ownchild::OwnChild::hold(&self.local_id);
        let _busy = crate::selfupdate::BusyTurn::hold();
        if let Some(before) = &self.before {
            before.cancelled().await;
        }
        if self.slot.stop.is_cancelled() {
            if self.command_id.is_none() && !self.prompt.is_empty() {
                self.emit(crate::adapters::message(&self.local_id, dropped(&self.prompt))).await;
            }
            self.report(Err(anyhow::anyhow!("stopped before the turn started"))).await;
            return;
        }
        match self.command.spawn().with_context(|| self.launched.clone()) {
            Ok(child) => {
                self.report(Ok(())).await;
                self.stream(child).await;
            }
            Err(err) if self.command_id.is_some() => self.report(Err(err)).await,
            // The message was taken long ago: the session has to say it.
            Err(err) => {
                let reason = EndReason::Crashed { detail: format!("{err:#}") };
                self.emit(AdapterEvent::SessionEnded { local_id: self.local_id.clone(), reason })
                    .await;
            }
        }
    }

    async fn emit(&self, evt: AdapterEvent) {
        let _ = self.events.send(evt).await;
    }

    async fn report(&self, started: anyhow::Result<()>) {
        let Some(command_id) = self.command_id else { return };
        let error = started.err().map(|err| err.to_string());
        self.emit(AdapterEvent::CommandResult { command_id, ok: error.is_none(), error }).await;
    }

    async fn end_child(&self, mut child: Child) {
        let _ = child.start_kill();
        let _ = child.wait().await;
        if !self.shutdown.is_cancelled() {
            self.emit(idle_status(&self.local_id)).await;
        }
    }

    /// Stream the child's stdout through the shared codec, forward the events,
    /// and on the terminal frame emit an idle `Status` so the session stays
    /// resumable.
    #[allow(clippy::cognitive_complexity)]
    async fn stream(&self, mut child: Child) {
        let local_id = self.local_id.as_str();
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr_ring =
            child.stderr.take().map(|stderr| streamjson::spawn_stderr_ring(stderr, "oneshot"));
        let mut reader = BufReader::new(stdout).lines();
        let mut cursor = streamjson::StreamCursor::default();
        let mut crashed: Option<EndReason> = None;
        loop {
            tokio::select! {
                () = self.slot.stop.cancelled() => return self.end_child(child).await,
                line = reader.next_line() => match line {
                    Ok(Some(line)) => {
                        let mut out = Vec::new();
                        let outcome =
                            streamjson::parse_stream_line(local_id, &line, &mut cursor, &mut out);
                        for evt in out {
                            self.emit(evt).await;
                        }
                        if let Some(end) = outcome.end {
                            if let EndReason::Crashed { .. } = end {
                                crashed = Some(end);
                            }
                            break;
                        }
                    }
                    // EOF: child closed stdout — turn done.
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(%err, %local_id, "oneshot stdout read error");
                        break;
                    }
                }
            }
        }

        // A `claude` can linger after its last frame; Stop must reach it still.
        let exited = tokio::select! {
            () = self.slot.stop.cancelled() => return self.end_child(child).await,
            exited = child.wait() => exited,
        };
        match exited {
            Ok(status) if !status.success() && crashed.is_none() => {
                let tail = match &stderr_ring {
                    Some(ring) => streamjson::stderr_tail(ring).await,
                    None => String::new(),
                };
                crashed = Some(EndReason::Crashed {
                    detail: streamjson::exit_detail("claude -p", status, &tail),
                });
            }
            Ok(_) => {}
            Err(err) => tracing::warn!(%err, %local_id, "oneshot child wait failed"),
        }

        if let Some(reason) = crashed {
            // A failed turn ends the session; the transcript still resumes, but
            // surface the failure rather than masking it as idle.
            self.emit(AdapterEvent::SessionEnded { local_id: local_id.to_owned(), reason }).await;
        } else {
            // Successful turn: keep the session resumable (do NOT SessionEnded).
            // Mirror how --bg idles awaiting input.
            self.emit(idle_status(local_id)).await;
        }
    }
}

/// The line the timeline gets for a message that was taken and never ran.
fn dropped(prompt: &str) -> serde_json::Value {
    const SHOWN: usize = 300;
    let mut text: String = prompt.chars().take(SHOWN).collect();
    if text.len() < prompt.len() {
        text.push('\u{2026}');
    }
    serde_json::json!({
        "role": "system_marker",
        "marker": "cctui/message-dropped",
        "text": format!("The session was stopped before it read this message:\n{text}"),
    })
}

/// A single-shot `claude -p` driver.
///
/// Unlike the `bg` driver (which talks to a long-lived `claude daemon` control
/// socket), this driver owns each child process directly: one transient `claude
/// -p` per turn. It keeps no roster poll — session liveness is "is a child
/// currently running for this id".
pub(super) struct OneshotDriver {
    hooked: Hooked,
    /// The turns of each session that are not over, oldest first: one runs, the
    /// others wait for it. `Kill`/`Interrupt` end them through their slots.
    running: HashMap<String, Vec<TurnSlot>>,
    /// Working dir per session, captured at spawn so a later `Resume`/`Reply`
    /// re-invokes in the right place even without an on-disk job state.
    cwds: HashMap<String, String>,
    /// Hook posture captured at spawn: every turn regenerates its
    /// `--settings` file from it.
    hook_postures: HashMap<String, super::control::HookPosture>,
}

impl std::ops::Deref for OneshotDriver {
    type Target = Hooked;

    fn deref(&self) -> &Hooked {
        &self.hooked
    }
}

impl OneshotDriver {
    pub(super) fn new(ctx: AdapterCtx) -> (Self, mpsc::Receiver<AdapterCommand>) {
        let driver = Self {
            hooked: Hooked::new("oneshot", &ctx),
            running: HashMap::new(),
            cwds: HashMap::new(),
            hook_postures: HashMap::new(),
        };
        (driver, ctx.commands)
    }

    pub(super) async fn run(
        mut self,
        mut commands: mpsc::Receiver<AdapterCommand>,
    ) -> anyhow::Result<()> {
        tracing::info!("claude-code adapter starting in oneshot mode");
        self.spawn_hook_listener()?;

        let (events, shutdown) = (self.events.clone(), self.shutdown.clone());
        run_command_loop(&mut self, &mut commands, &events, &shutdown).await;
        shutdown.cancelled().await;
        self.kill_all().await;
        Ok(())
    }

    /// Spawn a brand-new (or forked) conversation as a first `-p` turn.
    async fn spawn(
        &mut self,
        spec: &SessionSpec,
        session_id: String,
        fork_parent: Option<String>,
        command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let cwd = spawn_dir(spec)?;

        // Resolve gateway env + per-account settings (539/540) BEFORE
        // writing the hook-settings file, so the account settings can be
        // deep-merged under the managed hooks. Fail-closed inside
        // `resolve_launch_env`.
        let launch_env = self.resolve_launch_env(&session_id, &spec.env).await?;

        let posture = super::control::HookPosture::of(spec);
        let settings = posture.write(
            &self.cfg.hook_socket_path,
            short_of(&session_id),
            &launch_env,
            self.machine_key.as_deref(),
        )?;
        let first = first_turn(&session_id, spec, &launch_env.context, fork_parent.is_some())?;
        self.hook_postures.insert(session_id.clone(), posture);

        let mut launch = LaunchArgs::from_spec(spec, Some(settings));
        launch.session_id = Some(session_id.clone());
        launch.plugin_dirs.clone_from(&launch_env.plugin_dirs);
        if let Some(parent) = &fork_parent {
            launch.resume_from = Some(parent.clone());
            launch.fork = true;
        }

        // Register the session id in the hook map (identity) so a hook reporting
        // this live session id resolves to the same local_id we key on, and pin
        // the cwd for later resume/reply turns.
        self.register(&session_id, &cwd);

        // Announce the session before its first events so the server has a row.
        self.emit(AdapterEvent::SessionStarted {
            local_id: session_id.clone(),
            meta: started_meta(spec, &session_id, &cwd, fork_parent),
        })
        .await;

        let env = launch_env.env;
        let prompt = first.unwrap_or_default();
        Ok(self.start_turn(&session_id, &cwd, &launch.to_argv(), &prompt, &env, command_id))
    }

    /// Continue a conversation with another `-p` turn (`--resume <id>`).
    async fn reply(
        &mut self,
        local_id: &str,
        text: &str,
        env_hint: BTreeMap<String, String>,
        command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let cwd = self
            .cwds
            .get(local_id)
            .cloned()
            .or_else(|| super::transcript::launch_cwd(&self.cfg.projects_root, local_id))
            .ok_or_else(|| anyhow::anyhow!("reply: unknown session {local_id}"))?;
        self.register(local_id, &cwd);
        let launch_env = self.resolve_launch_env(local_id, &env_hint).await?;
        let launch = self.turn_launch(local_id, &launch_env)?;
        Ok(self.start_turn(local_id, &cwd, &launch.to_argv(), text, &launch_env.env, command_id))
    }

    /// Revive an exited-but-resumable conversation without a reply: a no-op
    /// `--resume` turn with an empty prompt.
    async fn resume(
        &mut self,
        local_id: &str,
        working_dir: Option<String>,
        command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let cwd = working_dir
            .or_else(|| self.cwds.get(local_id).cloned())
            .ok_or_else(|| anyhow::anyhow!("resume: no working_dir for {local_id}"))?;
        self.register(local_id, &cwd);
        let launch_env = self.resolve_launch_env(local_id, &BTreeMap::new()).await?;
        let launch = self.turn_launch(local_id, &launch_env)?;
        Ok(self.start_turn(local_id, &cwd, &launch.to_argv(), "", &launch_env.env, command_id))
    }

    /// The launch of `local_id`'s next turn: its `--settings` file written
    /// afresh, and the mode, model and effort it was started with. A session
    /// launched before a daemon restart gets its posture back from the kept,
    /// sealed copies; a tampered one refuses the turn.
    fn turn_launch(
        &mut self,
        local_id: &str,
        launch_env: &super::control::LaunchEnv,
    ) -> anyhow::Result<LaunchArgs> {
        let short = short_of(local_id);
        let seal_key = self.hooked.machine_key.as_deref();
        let posture = match self.hook_postures.entry(local_id.to_owned()) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(slot) => {
                let recovered = super::control::HookPosture::recover(short, seal_key, launch_env)
                    .with_context(|| {
                    format!("refusing a turn for {local_id} without its hook policy")
                })?;
                slot.insert(recovered)
            }
        };
        let sock = &self.hooked.cfg.hook_socket_path;
        let settings_path = posture.write(sock, short, launch_env, seal_key)?;
        let flags = posture.flags.clone();
        Ok(LaunchArgs {
            resume_from: Some(local_id.to_owned()),
            settings_path: Some(settings_path),
            plugin_dirs: launch_env.plugin_dirs.clone(),
            permission_flag: flags.permission_flag,
            model: flags.model,
            effort: flags.effort,
            ..LaunchArgs::default()
        })
    }

    /// Start one `claude -p` turn on a task of its own, behind the turns of the
    /// session that are not over yet. The command loop must stay free: the
    /// answer to a permission prompt and a Stop arrive on it while the turn runs.
    fn start_turn(
        &mut self,
        local_id: &str,
        cwd: &str,
        shared_args: &[String],
        prompt: &str,
        env: &BTreeMap<String, String>,
        command_id: Option<uuid::Uuid>,
    ) -> Handled {
        let mut command = Command::new(&self.cfg.claude_bin);
        command
            .current_dir(cwd)
            .arg("--print")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--verbose")
            .arg("--include-partial-messages")
            .args(shared_args)
            .arg("--")
            .arg(prompt)
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        crate::childenv::ScrubChildEnv::scrub_child_env(&mut command);

        let slot = TurnSlot { stop: self.shutdown.child_token(), done: CancellationToken::new() };
        let turns = self.running.entry(local_id.to_owned()).or_default();
        turns.retain(|t| !t.done.is_cancelled());
        let before = turns.last().map(|t| t.done.clone());
        turns.push(slot.clone());
        // A message that has to wait counts as taken now: its sender does not
        // wait for the turns before it.
        let (handled, command_id) =
            if before.is_some() { (Handled::Done, None) } else { (Handled::Deferred, command_id) };
        let turn = Turn {
            local_id: local_id.to_owned(),
            command,
            launched: format!("spawning `{} -p` in {cwd}", self.cfg.claude_bin),
            before,
            slot,
            command_id,
            prompt: prompt.to_owned(),
            events: self.events.clone(),
            shutdown: self.shutdown.clone(),
        };
        tokio::spawn(turn.run());
        handled
    }

    /// End the turn in flight for `local_id`, if any; the ones waiting behind
    /// it still run.
    async fn end_current(&self, local_id: &str) {
        let current = self
            .running
            .get(local_id)
            .and_then(|turns| turns.iter().find(|t| !t.done.is_cancelled()))
            .cloned();
        if let Some(turn) = current {
            turn.end().await;
            tracing::info!(%local_id, "oneshot stopped the in-flight turn");
        }
    }

    /// End the turn in flight for `local_id` and drop the ones behind it.
    async fn kill(&mut self, local_id: &str) {
        let turns = self.running.remove(local_id).unwrap_or_default();
        for turn in &turns {
            turn.stop.cancel();
        }
        for turn in &turns {
            turn.done.cancelled().await;
        }
        if !turns.is_empty() {
            tracing::info!(%local_id, "oneshot killed the session's turns");
        }
    }

    async fn kill_all(&mut self) {
        let ids: Vec<String> = self.running.keys().cloned().collect();
        for id in ids {
            self.kill(&id).await;
        }
    }

    /// Register a session id in the hook map (identity mapping) and pin its cwd.
    fn register(&mut self, session_id: &str, cwd: &str) {
        self.cwds.insert(session_id.to_owned(), cwd.to_owned());
        self.hooked.register(session_id);
    }
}

#[async_trait::async_trait]
impl SessionDriver for OneshotDriver {
    fn adapter_id(&self) -> &'static str {
        "claude-code"
    }

    async fn spawn(
        &mut self,
        spec: SessionSpec,
        command_id: Option<uuid::Uuid>,
        session_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        let session_id =
            session_id.map_or_else(|| uuid::Uuid::new_v4().to_string(), |id| id.to_string());
        self.spawn(&spec, session_id, None, command_id).await
    }

    async fn fork(
        &mut self,
        parent_local_id: String,
        spec: SessionSpec,
        command_id: Option<uuid::Uuid>,
        session_id: Option<String>,
        _extract: Option<cctui_proto::adapter::ForkExtract>,
    ) -> CommandOutcome {
        let child_id = session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.spawn(&spec, child_id, Some(parent_local_id), command_id).await
    }

    async fn reply(
        &mut self,
        local_id: String,
        text: String,
        _ask_picks: Option<Vec<Vec<usize>>>,
        env: BTreeMap<String, String>,
        command_id: Option<uuid::Uuid>,
        _turn_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.reply(&local_id, &text, env, command_id).await
    }

    async fn send_message(&mut self, local_id: String, text: String) -> CommandOutcome {
        self.reply(&local_id, &text, BTreeMap::new(), None).await
    }

    async fn resume(
        &mut self,
        local_id: String,
        working_dir: Option<String>,
        _env: BTreeMap<String, String>,
        command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.resume(&local_id, working_dir, command_id).await
    }

    async fn kill(&mut self, local_id: String, _signal: Option<i32>) -> CommandOutcome {
        self.kill(&local_id).await;
        Ok(Handled::Done)
    }

    async fn interrupt(
        &mut self,
        local_id: String,
        _command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        self.end_current(&local_id).await;
        Ok(Handled::Done)
    }

    async fn remove(
        &mut self,
        local_id: String,
        _command_id: Option<uuid::Uuid>,
        _initiator: cctui_proto::adapter::RemoveInitiator,
    ) -> CommandOutcome {
        self.kill(&local_id).await;
        self.cwds.remove(&local_id);
        self.hook_postures.remove(&local_id);
        self.forget(&local_id);
        self.emit(AdapterEvent::SessionEnded { local_id, reason: EndReason::Killed }).await;
        Ok(Handled::Done)
    }

    async fn purge(
        &mut self,
        order: crate::adapter_runtime::PurgeOrder,
    ) -> Option<cctui_proto::adapter::PurgeOutcome> {
        let roots = super::purge::Roots::of(&self.cfg);
        let outcome = match super::purge::look(&roots, &order, std::time::SystemTime::now()) {
            Err(why) => cctui_proto::adapter::PurgeOutcome::Kept { why },
            Ok(super::purge::Look::Gone(outcome)) => outcome,
            Ok(super::purge::Look::There) => {
                let local_id = order.local_id.clone();
                self.kill(&local_id).await;
                self.cwds.remove(&local_id);
                self.hook_postures.remove(&local_id);
                self.forget(&local_id);
                super::purge::delete(&roots, &order)
            }
        };
        Some(outcome)
    }

    async fn permission_response(
        &mut self,
        local_id: String,
        request_id: String,
        allow: bool,
    ) -> CommandOutcome {
        self.answer_permission(local_id, request_id, allow).await;
        Ok(Handled::Done)
    }

    async fn rename(&mut self, _local_id: String, _name: String) -> CommandOutcome {
        Ok(Handled::Done)
    }

    async fn set_model(
        &mut self,
        local_id: String,
        _model: Option<String>,
        _effort: Option<String>,
        _command_id: Option<uuid::Uuid>,
    ) -> CommandOutcome {
        tracing::warn!(%local_id, "claude oneshot: in-place model/effort switch not supported; fork to change model");
        anyhow::bail!(
            "in-place model/effort switch is not supported for claude sessions — fork to change model"
        );
    }
}

fn started_meta(
    spec: &SessionSpec,
    session_id: &str,
    cwd: &str,
    fork_parent: Option<String>,
) -> SessionMeta {
    let (parent, relation) = fork_parent.map_or_else(
        || (spec.parent_local_id.clone(), spec.parent_local_id.as_ref().map(|_| "subagent")),
        |parent| (Some(parent), Some("fork")),
    );
    SessionMeta {
        working_dir: Some(cwd.to_owned()),
        parent_local_id: parent,
        extra: relation.map_or(
            serde_json::Value::Null,
            |relation| serde_json::json!({"relation":relation, "spawn_key":session_id}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::control::{ConfigRootOverride, HookPosture, HookSettingsError};
    use super::*;

    fn refusing_driver(tmp: &std::path::Path) -> (OneshotDriver, mpsc::Receiver<AdapterEvent>) {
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
            config: serde_json::json!({ "claude_bin": bin }),
            server: None,
            machine_key: None,
            connected,
        };
        (OneshotDriver::new(ctx).0, rx)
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

    fn refused_for_hook_settings(launched: CommandOutcome) {
        let Err(err) = launched else { panic!("the launch was not refused") };
        assert!(err.downcast_ref::<HookSettingsError>().is_some(), "{err:#}");
    }

    #[tokio::test]
    async fn a_spawn_is_refused_without_starting_claude_when_its_settings_cannot_be_written() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::unwritable(tmp.path());
        let (mut d, mut events) = refusing_driver(tmp.path());
        let id = "5e550001-0000-4000-8000-000000000000".to_owned();
        refused_for_hook_settings(d.spawn(&policy_spec(tmp.path()), id, None, None).await);
        assert!(d.running.is_empty(), "no `claude -p` child was started");
        assert!(d.cwds.is_empty() && d.hook_postures.is_empty());
        assert!(events.try_recv().is_err(), "no SessionStarted for a refused spawn");
    }

    #[tokio::test]
    async fn a_turn_is_refused_without_starting_claude_when_its_settings_cannot_be_written() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::unwritable(tmp.path());
        let (mut d, mut events) = refusing_driver(tmp.path());
        let id = "5e550002-0000-4000-8000-000000000000";
        d.cwds.insert(id.to_owned(), tmp.path().to_string_lossy().into_owned());
        d.hook_postures.insert(id.to_owned(), HookPosture::default());
        refused_for_hook_settings(d.reply(id, "next", BTreeMap::new(), None).await);
        assert!(d.running.is_empty(), "no `claude -p` child was started");
        assert!(events.try_recv().is_err());
    }

    async fn next(events: &mut mpsc::Receiver<AdapterEvent>) -> AdapterEvent {
        tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
            .await
            .expect("the event arrives within the bound")
            .expect("event stream open")
    }

    /// A `claude` that logs its prompt and then works until `finish` exists. A
    /// child process writes it: a write handle of this one, copied into the
    /// fork of another test, would make the run fail with ETXTBSY.
    fn working_driver(tmp: &std::path::Path) -> (OneshotDriver, mpsc::Receiver<AdapterEvent>) {
        let (d, events) = refusing_driver(tmp);
        let script = format!(
            "#!/bin/sh\ncd '{}'\nfor prompt; do :; done\necho \"$prompt\" >> prompts\n\
             while [ ! -e finish ]; do sleep 0.05; done\n",
            tmp.display()
        );
        let written = std::process::Command::new("/bin/sh")
            .args(["-c", "printf %s \"$1\" > \"$2\" && chmod +x \"$2\"", "sh"])
            .args([&script, &d.cfg.claude_bin])
            .status()
            .unwrap();
        assert!(written.success());
        (d, events)
    }

    #[tokio::test]
    async fn a_running_turn_leaves_the_driver_free_to_stop_it() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        let (mut d, mut events) = working_driver(tmp.path());
        let id = "5e550005-0000-4000-8000-000000000000";
        d.register(id, &tmp.path().to_string_lossy());

        let command = uuid::Uuid::new_v4();
        let sent = d.reply(id, "first", BTreeMap::new(), Some(command));
        let bound = std::time::Duration::from_secs(10);
        let sent = tokio::time::timeout(bound, sent).await.expect("not until the turn is over");
        assert!(matches!(sent, Ok(Handled::Deferred)));
        let started = next(&mut events).await;
        assert!(
            matches!(started, AdapterEvent::CommandResult { command_id, ok: true, .. } if command_id == command),
            "{started:?}"
        );

        // A second message is taken at once and runs after the first.
        let sent = d.reply(id, "second", BTreeMap::new(), Some(uuid::Uuid::new_v4())).await;
        assert!(matches!(sent, Ok(Handled::Done)));

        let stop = d.interrupt(id.to_owned(), None);
        let stopped = tokio::time::timeout(bound, stop).await.expect("Stop ends the turn");
        assert!(matches!(stopped, Ok(Handled::Done)));
        let stopped = next(&mut events).await;
        assert!(matches!(stopped, AdapterEvent::Status { .. }), "{stopped:?}");
        std::fs::write(tmp.path().join("finish"), b"").unwrap();
        let finished = next(&mut events).await;
        assert!(matches!(finished, AdapterEvent::Status { .. }), "{finished:?}");
        let prompts = std::fs::read_to_string(tmp.path().join("prompts")).unwrap();
        assert!(prompts.ends_with("second\n"), "{prompts}");
    }

    #[tokio::test]
    async fn a_message_dropped_behind_a_running_turn_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        let (mut d, mut events) = working_driver(tmp.path());
        let id = "5e550006-0000-4000-8000-000000000000";
        d.register(id, &tmp.path().to_string_lossy());
        for text in ["first", "second"] {
            let sent = d.reply(id, text, BTreeMap::new(), Some(uuid::Uuid::new_v4())).await;
            assert!(sent.is_ok());
        }
        d.kill(id).await;
        let said = loop {
            if let AdapterEvent::Message { payload, .. } = next(&mut events).await {
                break payload;
            }
        };
        assert_eq!(said["role"], "system_marker");
        assert!(said["text"].as_str().unwrap().ends_with("\nsecond"), "{said}");
    }

    #[test]
    fn a_later_turn_runs_in_the_mode_and_model_of_the_first() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        let (mut d, _events) = refusing_driver(tmp.path());
        let spec: SessionSpec = serde_json::from_value(serde_json::json!({
            "adapter_id": "claude-code",
            "working_dir": tmp.path(),
            "permission_mode": "ask",
            "model": "opus",
            "effort": "high",
        }))
        .unwrap();
        let id = "5e550003-0000-4000-8000-000000000000";
        d.hook_postures.insert(id.to_owned(), HookPosture::of(&spec));
        let launch = d.turn_launch(id, &super::super::control::LaunchEnv::default()).unwrap();
        let args = launch.to_argv();
        for want in [["--permission-mode", "default"], ["--model", "opus"], ["--effort", "high"]] {
            assert!(args.windows(2).any(|pair| pair == want), "{want:?} missing in {args:?}");
        }
    }

    #[test]
    fn child_registration_keeps_the_parent_and_launch_key_for_policy_enforcement() {
        let spec: SessionSpec = serde_json::from_value(serde_json::json!({
            "adapter_id":"claude-code", "working_dir":"/work/acme", "parent_local_id":"parent"
        }))
        .unwrap();
        let meta = started_meta(&spec, "child-key", "/work/acme", None);
        assert_eq!(meta.parent_local_id.as_deref(), Some("parent"));
        assert_eq!(meta.extra["relation"], "subagent");
        assert_eq!(meta.extra["spawn_key"], "child-key");
        let fork = started_meta(&spec, "fork-key", "/work/acme", Some("fork-source".into()));
        assert_eq!(fork.parent_local_id.as_deref(), Some("fork-source"));
        assert_eq!(fork.extra["relation"], "fork");
    }

    #[test]
    fn idle_status_is_resumable_not_ended() {
        // A successful oneshot turn must keep the session resumable: an idle
        // Status, never a SessionEnded.
        match idle_status("sid-1") {
            AdapterEvent::Status { local_id, tempo, state, .. } => {
                assert_eq!(local_id, "sid-1");
                assert_eq!(tempo.as_deref(), Some("idle"));
                assert_eq!(state.as_deref(), Some("done"));
            }
            other => panic!("expected idle Status, got {other:?}"),
        }
    }
}
