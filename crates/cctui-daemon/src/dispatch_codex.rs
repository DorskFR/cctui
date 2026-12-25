//! Codex-native dispatch runner.
//!
//! A dispatched worker whose payload selects `adapter = "codex"` runs its task
//! headlessly through `codex exec --json` — a one-shot, fire-and-report job,
//! separate from the interactive app-server adapter in `adapters/codex/`. The
//! JSONL event stream is reduced to the same `RESULT_FILE` verdict every
//! dispatch writes (`crate::dispatch`), so the entrypoint's result callback is
//! shared. Rationale for `codex exec` over the Python SDK:
//! `docs/worker-contract.md` (§ "Codex-native dispatch").

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

use anyhow::Context;
use cctui_proto::adapter::{AdapterEvent, EndReason, SessionMeta};
use serde_json::{Value, json};

/// Map `codex-exec rollout thread id → dispatch SESSION_ID`. The codex adapters
/// consult it so a dispatched exec thread's subagents nest under the registered
/// dispatch session rather than surfacing as top-level raw-UUID cards.
static DISPATCH_THREADS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn normalize_thread_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

static EXEC_THREAD_PENDING: AtomicBool = AtomicBool::new(false);

struct PendingExecThread;

impl PendingExecThread {
    fn start() -> Self {
        EXEC_THREAD_PENDING.store(true, Ordering::Release);
        Self
    }
}

impl Drop for PendingExecThread {
    fn drop(&mut self) {
        EXEC_THREAD_PENDING.store(false, Ordering::Release);
    }
}

pub fn register_dispatch_thread(rollout_id: &str, session_id: &str) {
    let key = normalize_thread_id(rollout_id);
    if key.is_empty() || session_id.is_empty() {
        return;
    }
    if let Ok(mut map) = DISPATCH_THREADS.lock() {
        map.insert(key, session_id.to_owned());
    }
    EXEC_THREAD_PENDING.store(false, Ordering::Release);
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExecThread {
    Of(String),
    Pending,
    Unrelated,
}

/// A top-level thread seen while `codex exec` has not printed its id yet may
/// be that dispatch's own thread, so adapters retry it on their next pass.
#[must_use]
pub fn exec_thread(thread_id: &str) -> ExecThread {
    match dispatch_session_for(thread_id) {
        Some(session) => ExecThread::Of(session),
        None if EXEC_THREAD_PENDING.load(Ordering::Acquire) => ExecThread::Pending,
        None => ExecThread::Unrelated,
    }
}

#[must_use]
pub fn dispatch_session_for(rollout_id: &str) -> Option<String> {
    let key = normalize_thread_id(rollout_id);
    DISPATCH_THREADS.lock().ok().and_then(|map| map.get(&key).cloned())
}

fn register_thread_started_line(session_id: Option<&str>, line: &str) {
    let Some(session_id) = session_id else { return };
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let Ok(ev) = serde_json::from_str::<Value>(line) else { return };
    if ev.get("type").and_then(Value::as_str) == Some("thread.started")
        && let Some(tid) = ev.get("thread_id").and_then(Value::as_str).filter(|s| !s.is_empty())
    {
        register_dispatch_thread(tid, session_id);
    }
}

/// A parsed codex dispatch request: everything the runner needs to build and
/// run one `codex exec` invocation and report its verdict.
#[derive(Debug, Clone)]
pub struct CodexDispatch {
    /// Task id echoed into the result envelope (from `payload.task_id`, else
    /// the `TASK_ID` env, else empty).
    pub task_id: String,
    /// Resolved prompt text (inline `prompt` or the contents of `prompt_file`).
    pub prompt: String,
    /// Working root handed to `codex exec -C` (`CCTUI_DISPATCH_WORKDIR`,
    /// default `/workspace`).
    pub workdir: String,
    /// Optional codex model (`payload.model`); `None` → config.toml's pin.
    pub model: Option<String>,
    /// Optional reasoning effort (`payload.effort`); `None` → config.toml's pin.
    pub effort: Option<String>,
    /// Service tier (`payload.service_tier`): `"default"` or `"fast"`. `None`
    /// inherits config.toml, and failing that codex's own `priority` default.
    pub service_tier: Option<String>,
    /// `-c` overrides installing the effective hook policy the server wrote
    /// into the payload.
    pub hook_overrides: Vec<String>,
    /// Absolute path `codex exec -o` writes the final agent message to; also the
    /// runtime fallback when the JSONL stream carried no `agent_message`.
    pub last_message_file: String,
    /// Where the verdict is written for the entrypoint callback trap.
    pub result_file: String,
    /// Hard wall-clock bound, seconds (`CODEX_TIMEOUT`, default 3h). The k8s Job
    /// `activeDeadlineSeconds` is the outer bound; this is the inner guard.
    pub timeout_secs: u64,
    /// The `CctuiAgent` relay, present only when the session holds a spawn grant.
    pub agent_mcp: Option<crate::adapters::agent_mcp::AgentMcp>,
}

impl CodexDispatch {
    /// Build a runner from the dispatch payload. Resolves the prompt eagerly so
    /// a missing prompt fails fast (before any process is spawned).
    ///
    /// `resolve_prompt` is shared with the claude-code path
    /// ([`resolve_dispatch_prompt`]) so both adapters honour the same
    /// `prompt` / `prompt_file` + `CCTUI_DISPATCH_PROMPT_DIRS` contract.
    pub fn from_payload(payload: &Value) -> anyhow::Result<Self> {
        let prompt = resolve_dispatch_prompt(payload)?;
        let workdir =
            std::env::var("CCTUI_DISPATCH_WORKDIR").unwrap_or_else(|_| "/workspace".to_owned());
        let task_id = crate::dispatch::task_id(payload);
        let string = |key: &str| {
            let value = payload.get(key).and_then(Value::as_str).map(str::trim);
            value.filter(|s| !s.is_empty()).map(ToOwned::to_owned)
        };
        let service_tier = crate::adapters::codex::app_server::normalize_service_tier(
            payload.get("service_tier").and_then(Value::as_str),
        );
        let result_file = crate::dispatch::result_file();
        let timeout_secs = crate::dispatch::timeout_secs(crate::dispatch::DispatchAdapter::Codex);
        let hook_overrides = cctui_proto::hook_policy::from_dispatch_payload(payload)
            .map(|policy| hook_overrides(&policy))
            .unwrap_or_default();
        Ok(Self {
            task_id,
            prompt,
            workdir,
            model: string("model"),
            effort: string("effort"),
            service_tier,
            hook_overrides,
            last_message_file: "/tmp/cctui-codex-last-message.txt".to_owned(),
            result_file,
            timeout_secs,
            agent_mcp: None,
        })
    }

    #[must_use]
    pub fn with_agent_mcp(
        mut self,
        agent_mcp: Option<crate::adapters::agent_mcp::AgentMcp>,
    ) -> Self {
        self.agent_mcp = agent_mcp;
        self
    }

    /// Put the worker's rules and notes in front of its prompt. Not
    /// `developer_instructions`: that would replace what the worker's own
    /// config.toml may set there.
    #[must_use]
    pub fn with_context(
        mut self,
        session_key: &str,
        context: &[cctui_proto::api::SessionContextItem],
    ) -> Self {
        if context.is_empty() {
            return self;
        }
        let preamble = crate::preamble::for_launch(
            Some(session_key).filter(|k| !k.is_empty()),
            context,
            self.agent_mcp.is_some(),
        );
        if let Some(preamble) = preamble {
            self.prompt = format!("{preamble}\n\n{}", self.prompt);
        }
        self
    }

    /// The `codex exec` argument vector (everything after the `codex` program).
    ///
    /// `--skip-git-repo-check` with stdin closed at spawn, plus `--json` for a parseable event stream and `-o` for a robust last-
    /// message capture. Model/effort are passed EXPLICITLY (not left to
    /// config.toml) because a codex dispatch selects them per-request in the
    /// payload; approvals/sandbox/provider still come from the hardened
    /// per-pod config.toml.
    #[must_use]
    pub fn build_argv(&self) -> Vec<String> {
        self.argv(false)
    }

    /// The argument vector for the `codex` at `bin`: a codex whose `exec`
    /// rejects `bypass_hook_trust` as a `-c` key takes the dedicated flag.
    async fn exec_argv(&self, bin: &str) -> Vec<String> {
        let trust_flag = self.hook_overrides.iter().any(|c| c == HOOK_TRUST_OVERRIDE)
            && exec_takes_hook_trust_flag(bin).await;
        self.argv(trust_flag)
    }

    fn argv(&self, trust_flag: bool) -> Vec<String> {
        let mut argv = vec![
            "exec".to_owned(),
            "--json".to_owned(),
            "--skip-git-repo-check".to_owned(),
            "-C".to_owned(),
            self.workdir.clone(),
            "-o".to_owned(),
            self.last_message_file.clone(),
        ];
        if let Some(model) = &self.model {
            argv.push("-m".to_owned());
            argv.push(model.clone());
        }
        if let Some(effort) = &self.effort {
            argv.push("-c".to_owned());
            argv.push(format!("model_reasoning_effort=\"{effort}\""));
        }
        if let Some(tier) = &self.service_tier {
            argv.push("-c".to_owned());
            argv.push(format!("service_tier=\"{tier}\""));
        }
        for config in &self.hook_overrides {
            if trust_flag && config == HOOK_TRUST_OVERRIDE {
                argv.push(HOOK_TRUST_FLAG.to_owned());
            } else {
                argv.push("-c".to_owned());
                argv.push(config.clone());
            }
        }
        if let Some(agent_mcp) = &self.agent_mcp {
            for (key, value) in agent_mcp.codex_config_overrides() {
                argv.push("-c".to_owned());
                argv.push(format!("{key}={value}"));
            }
        }
        // Prompt last, as a positional arg (stdin is closed at spawn).
        argv.push(self.prompt.clone());
        argv
    }

    /// Run `codex exec` to completion and write the verdict to `result_file`.
    /// Best-effort: every failure path still writes a `failed` result so the
    /// entrypoint callback trap has a valid envelope to POST.
    pub async fn run(&self) -> anyhow::Result<()> {
        let argv = self.exec_argv("codex").await;
        tracing::info!(
            task_id = %self.task_id,
            model = ?self.model,
            effort = ?self.effort,
            "codex dispatch: launching `codex exec`"
        );
        let mut cmd = tokio::process::Command::new("codex");
        cmd.args(&argv)
            .current_dir(&self.workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::childenv::ScrubChildEnv::scrub_child_env(&mut cmd);
        self.run_command(
            cmd,
            &std::env::var("SESSION_ID").unwrap_or_default(),
            crate::dispatch::event_sink(),
        )
        .await
    }

    async fn run_command(
        &self,
        cmd: tokio::process::Command,
        session_id: &str,
        sink: Option<crate::dispatch::EventSink>,
    ) -> anyhow::Result<()> {
        let sink = sink.filter(|_| !session_id.is_empty());
        publish(
            sink.as_ref(),
            AdapterEvent::SessionStarted {
                local_id: session_id.to_owned(),
                meta: SessionMeta {
                    working_dir: Some(self.workdir.clone()),
                    extra: json!({"source":"codex-exec", "spawn_key":session_id}),
                    ..SessionMeta::default()
                },
            },
        )
        .await;
        let outcome = match self.run_inner(cmd).await {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::error!(%err, "codex dispatch: run failed");
                CodexOutcome::failed(format!("codex exec failed to run: {err}"))
            }
        };
        if !outcome.message.is_empty() {
            publish(
                sink.as_ref(),
                crate::adapters::message(
                    session_id,
                    json!({"type":"agentMessage", "text":outcome.message}),
                ),
            )
            .await;
        }
        if let Some(usage) = &outcome.usage {
            publish(sink.as_ref(), usage_event(session_id, usage)).await;
        }
        publish(
            sink.as_ref(),
            AdapterEvent::SessionEnded {
                local_id: session_id.to_owned(),
                reason: if outcome.status == "success" {
                    EndReason::Completed
                } else {
                    EndReason::Crashed {
                        detail: outcome
                            .error
                            .clone()
                            .unwrap_or_else(|| "codex dispatch failed".to_owned()),
                    }
                },
            },
        )
        .await;
        // Writing the verdict releases the worker entrypoint's shutdown wait.
        // Queue lifecycle and accounting first so graceful teardown flushes them.
        crate::dispatch::write_verdict(&self.result_file, &self.result_json(&outcome))?;
        tracing::info!(
            task_id = %self.task_id,
            status = %outcome.status,
            "codex dispatch: wrote {}",
            self.result_file
        );
        Ok(())
    }

    async fn run_inner(&self, mut cmd: tokio::process::Command) -> anyhow::Result<CodexOutcome> {
        use tokio::io::{AsyncBufReadExt, BufReader};

        let session_id = std::env::var("SESSION_ID").ok().filter(|s| !s.is_empty());
        let _pending = session_id.is_some().then(PendingExecThread::start);
        cmd.kill_on_drop(true);
        let mut child = cmd.spawn().context("spawning codex exec")?;
        if let (Some(relay), Some(pid)) = (&self.agent_mcp, child.id()) {
            crate::agenttool::bind_session_root(relay.session_key(), pid);
        }
        let stdout = child.stdout.take().context("codex exec stdout missing")?;
        let stderr_task = child.stderr.take().map(|pipe| tokio::spawn(drain_stderr_tail(pipe)));

        let work = async {
            let mut lines = BufReader::new(stdout).lines();
            let mut buf = String::new();
            while let Some(line) = lines.next_line().await? {
                register_thread_started_line(session_id.as_deref(), &line);
                if let Some(id) = session_id.as_deref().filter(|_| tells_of_a_call(&line)) {
                    crate::guardwatch::global().saw_call(id);
                }
                buf.push_str(&line);
                buf.push('\n');
            }
            let status = child.wait().await.context("awaiting codex exec")?;
            anyhow::Ok((buf, status))
        };
        let finished =
            tokio::time::timeout(std::time::Duration::from_secs(self.timeout_secs), work).await;
        let Ok(finished) = finished else {
            let _ = child.start_kill();
            let _ = child.wait().await;
            if let Some(task) = stderr_task {
                task.abort();
            }
            return Ok(CodexOutcome::failed(format!(
                "codex exec exceeded {}s timeout",
                self.timeout_secs
            )));
        };
        let (stdout, status) = finished?;
        let stderr = match stderr_task {
            Some(task) => tokio::time::timeout(STDERR_JOIN_GRACE, task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default(),
            None => String::new(),
        };
        let mut outcome = parse_events(&stdout);
        if let (Some(sid), Some(tid)) = (session_id.as_deref(), outcome.thread_id.as_deref()) {
            register_dispatch_thread(tid, sid);
        }
        // Fall back to codex's own last-message file when the stream carried no
        // agent_message (e.g. output buffering): it is the authoritative final
        // answer codex `-o` writes.
        if outcome.message.is_empty()
            && let Ok(text) = std::fs::read_to_string(&self.last_message_file)
            && !text.trim().is_empty()
        {
            text.trim().clone_into(&mut outcome.message);
        }
        if !status.success() && outcome.status == "success" {
            outcome = CodexOutcome::failed(format!(
                "codex exec exited with {}: {}",
                status,
                stderr.trim()
            ));
        }
        Ok(outcome)
    }

    /// The `RESULT_FILE` verdict envelope, matching the tenant-visible result
    /// contract (`docs/worker-contract.md` § "Result callback"): `task_id`,
    /// `status`, `error`, plus the codex final `message` and token `usage`.
    #[must_use]
    pub fn result_json(&self, outcome: &CodexOutcome) -> Value {
        let outcome = crate::dispatch::Outcome {
            status: outcome.status.clone(),
            error: outcome.error.clone(),
            message: outcome.message.clone(),
            stop_reason: None,
            usage: outcome.usage.clone(),
        };
        crate::dispatch::result_json(&self.task_id, "codex-dispatch", &outcome)
    }
}

const HOOK_TRUST_OVERRIDE: &str = "bypass_hook_trust=true";
const HOOK_TRUST_FLAG: &str = "--dangerously-bypass-hook-trust";

async fn exec_takes_hook_trust_flag(bin: &str) -> bool {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["exec", "--help"]).stdin(Stdio::null()).kill_on_drop(true);
    crate::childenv::ScrubChildEnv::scrub_child_env(&mut cmd);
    match tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output()).await {
        Ok(Ok(out)) => String::from_utf8_lossy(&out.stdout).contains(HOOK_TRUST_FLAG),
        _ => false,
    }
}

/// The Codex sink's thread config as `codex exec -c key=value` overrides.
fn hook_overrides(policy: &cctui_proto::hook_policy::HookPolicy) -> Vec<String> {
    use crate::hook_policy::HookPolicySink as _;
    let mut config = json!({});
    let _ = crate::hook_policy::codex::Codex::current().apply(policy, &mut config);
    config
        .as_object()
        .map(|o| o.iter().map(|(key, value)| format!("{key}={}", toml_inline(value))).collect())
        .unwrap_or_default()
}

/// A TOML inline value. JSON string escapes are valid in TOML basic strings.
fn toml_inline(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let fields: Vec<String> = map
                .iter()
                .map(|(key, v)| format!("{} = {}", Value::String(key.clone()), toml_inline(v)))
                .collect();
            format!("{{{}}}", fields.join(", "))
        }
        Value::Array(items) => {
            format!("[{}]", items.iter().map(toml_inline).collect::<Vec<_>>().join(", "))
        }
        Value::Null => "\"\"".to_owned(),
        other => other.to_string(),
    }
}

/// The `turn.completed` usage as an event. Its `input_tokens` includes cached
/// input; subtract it, as the other codex paths do, or it is counted twice.
fn usage_event(session_id: &str, usage: &Value) -> AdapterEvent {
    let count = |key: &str| usage[key].as_u64().unwrap_or_default();
    let cached = count("cached_input_tokens");
    AdapterEvent::TokenUsage {
        local_id: session_id.to_owned(),
        message_id: format!("codex-dispatch:{session_id}"),
        input_tokens: count("input_tokens").saturating_sub(cached),
        output_tokens: count("output_tokens"),
        cache_read_tokens: cached,
        cache_creation_tokens: 0,
    }
}

async fn publish(sink: Option<&crate::dispatch::EventSink>, event: AdapterEvent) {
    if let Some(sink) = sink
        && let Err(err) = sink.send(("codex".to_owned(), event)).await
    {
        tracing::warn!(%err, "codex dispatch: event lane closed");
    }
}

/// The distilled result of one `codex exec` run.
#[derive(Debug, Clone)]
pub struct CodexOutcome {
    /// `success` | `failed`, matching the result-callback contract.
    pub status: String,
    /// One-line reason when `status != success`.
    pub error: Option<String>,
    /// The final agent message text.
    pub message: String,
    /// The `turn.completed` token usage object, if the stream carried one.
    pub usage: Option<Value>,
    /// The rollout thread id from `thread.started`, linked to the dispatch
    /// `SESSION_ID` so subagent threads nest under this run.
    pub thread_id: Option<String>,
}

impl CodexOutcome {
    fn failed(reason: impl Into<String>) -> Self {
        Self {
            status: "failed".to_owned(),
            error: Some(reason.into()),
            message: String::new(),
            usage: None,
            thread_id: None,
        }
    }
}

/// Whether a line of `codex exec --json` tells of a command that ran or a file that changed.
fn tells_of_a_call(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|event| {
        event["type"] == "item.completed"
            && matches!(event["item"]["type"].as_str(), Some("command_execution" | "file_change"))
    })
}

/// Parse a `codex exec --json` JSONL stream into a [`CodexOutcome`].
///
/// The event envelope (codex 0.144.x) is a flat `{"type": "...", ...}` per line:
///
///   * `item.completed` with `item.type == "agent_message"` → final answer text
///     (last one wins).
///   * `turn.completed` → carries the `usage` token counts.
///   * `error` / `turn.failed` → mark the run failed with the message.
///
/// Unparseable / unknown lines are ignored so a codex event-schema addition
/// never breaks the runner.
#[must_use]
pub fn parse_events(stdout: &str) -> CodexOutcome {
    let mut message = String::new();
    let mut usage: Option<Value> = None;
    let mut error: Option<String> = None;
    let mut thread_id: Option<String> = None;
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match ev.get("type").and_then(Value::as_str) {
            Some("thread.started") => {
                if let Some(tid) =
                    ev.get("thread_id").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    thread_id = Some(tid.to_owned());
                }
            }
            Some("item.completed") => {
                let item = ev.get("item");
                let is_msg = item
                    .and_then(|i| i.get("type"))
                    .and_then(Value::as_str)
                    .is_some_and(|t| t == "agent_message" || t == "assistant_message");
                if is_msg
                    && let Some(text) = item.and_then(|i| i.get("text")).and_then(Value::as_str)
                    && !text.is_empty()
                {
                    text.clone_into(&mut message);
                }
            }
            Some("turn.completed") => {
                if let Some(u) = ev.get("usage") {
                    usage = Some(u.clone());
                }
            }
            Some("error") => {
                error = Some(
                    ev.get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("codex reported an error")
                        .to_owned(),
                );
            }
            Some("turn.failed") => {
                error = Some(
                    ev.get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("codex turn failed")
                        .to_owned(),
                );
            }
            _ => {}
        }
    }
    match error {
        Some(reason) => CodexOutcome {
            status: "failed".to_owned(),
            error: Some(reason),
            message,
            usage,
            thread_id,
        },
        None => {
            CodexOutcome { status: "success".to_owned(), error: None, message, usage, thread_id }
        }
    }
}

/// Resolve the dispatched prompt from the payload.
///
/// An inline `prompt` wins; else a `prompt_file` is searched across
/// `CCTUI_DISPATCH_PROMPT_DIRS` (default `/opt/context/prompts:/prompts`), with
/// an absolute `prompt_file` read as-is. Shared with the claude-code dispatch
/// path so both adapters resolve the prompt identically.
pub fn resolve_dispatch_prompt(payload: &Value) -> anyhow::Result<String> {
    if let Some(p) = payload.get("prompt").and_then(Value::as_str)
        && !p.is_empty()
    {
        return Ok(p.to_owned());
    }
    let file =
        payload.get("prompt_file").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(
            || anyhow::anyhow!("dispatch payload has neither prompt nor prompt_file"),
        )?;
    if file.starts_with('/') {
        return std::fs::read_to_string(file)
            .with_context(|| format!("reading prompt file {file}"));
    }
    let dirs = std::env::var("CCTUI_DISPATCH_PROMPT_DIRS")
        .unwrap_or_else(|_| "/opt/context/prompts:/prompts".to_owned());
    for dir in dirs.split(':').filter(|d| !d.is_empty()) {
        let path = std::path::Path::new(dir).join(file);
        if path.is_file() {
            return std::fs::read_to_string(&path)
                .with_context(|| format!("reading prompt file {}", path.display()));
        }
    }
    anyhow::bail!("prompt_file {file} not found under {dirs}")
}

/// Environment-map extraction shared with the claude path (unused fields dropped).
#[must_use]
pub fn payload_env(payload: &Value) -> BTreeMap<String, String> {
    payload
        .get("env")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned()))).collect()
        })
        .unwrap_or_default()
}

const STDERR_TAIL_BYTES: usize = 16 * 1024;
const STDERR_JOIN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Read `pipe` to EOF so the child never blocks on a full stderr pipe, keeping
/// only the last `STDERR_TAIL_BYTES`.
async fn drain_stderr_tail(mut pipe: impl tokio::io::AsyncRead + Unpin) -> String {
    use tokio::io::AsyncReadExt;
    let mut tail: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    while let Ok(n) = pipe.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..n]);
        if tail.len() > STDERR_TAIL_BYTES * 2 {
            tail.drain(..tail.len() - STDERR_TAIL_BYTES);
        }
    }
    if tail.len() > STDERR_TAIL_BYTES {
        tail.drain(..tail.len() - STDERR_TAIL_BYTES);
    }
    String::from_utf8_lossy(&tail).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dispatch(prompt: &str) -> CodexDispatch {
        CodexDispatch {
            task_id: "T-1".to_owned(),
            prompt: prompt.to_owned(),
            workdir: "/workspace".to_owned(),
            model: None,
            effort: None,
            service_tier: None,
            hook_overrides: Vec::new(),
            last_message_file: "/tmp/last.txt".to_owned(),
            result_file: "/tmp/cctui-result.json".to_owned(),
            timeout_secs: 500,
            agent_mcp: None,
        }
    }

    fn relay_overrides(argv: &[String]) -> Vec<&str> {
        let prefix = format!("mcp_servers.{}.", crate::adapters::agent_mcp::SERVER_NAME);
        argv.windows(2)
            .filter(|w| w[0] == "-c" && w[1].starts_with(&prefix))
            .map(|w| w[1].as_str())
            .collect()
    }

    #[test]
    fn a_command_or_a_changed_file_is_a_call() {
        for (line, is) in [
            (
                r#"{"type":"item.completed","item":{"id":"1","type":"command_execution","command":"ls","exit_code":0}}"#,
                true,
            ),
            (
                r#"{"type":"item.completed","item":{"id":"2","type":"file_change","changes":[]}}"#,
                true,
            ),
            (
                r#"{"type":"item.started","item":{"id":"1","type":"command_execution","command":"ls"}}"#,
                false,
            ),
            (
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"command_execution"}}"#,
                false,
            ),
            (r#"{"type":"item.completed","item":{"type":"web_search"}}"#, false),
            ("command_execution", false),
        ] {
            assert_eq!(tells_of_a_call(line), is, "{line}");
        }
    }

    #[test]
    fn the_workers_rules_lead_its_prompt() {
        let rule = cctui_proto::api::SessionContextItem {
            kind: "rule".to_owned(),
            name: "house".to_owned(),
            title: "House".to_owned(),
            body: "be terse".to_owned(),
            version: 1,
        };
        let argv = dispatch("go").with_context("sess-1", &[rule]).build_argv();
        let prompt = argv.last().expect("a prompt");
        assert!(prompt.starts_with("<cctui-session-context>"), "{prompt}");
        assert!(prompt.contains("### House\nbe terse"), "{prompt}");
        assert!(prompt.ends_with("\n\ngo"), "{prompt}");

        let bare = dispatch("go").with_context("sess-1", &[]).build_argv();
        assert_eq!(bare.last().map(String::as_str), Some("go"));
    }

    #[test]
    fn build_argv_includes_agent_relay_when_granted() {
        let relay = crate::adapters::agent_mcp::AgentMcp::new(
            "/usr/bin/cctui-daemon".to_owned(),
            "sess-1".to_owned(),
            "/run/cctui-agent.sock".into(),
        );
        let argv = dispatch("go").with_agent_mcp(Some(relay)).build_argv();
        let server = crate::adapters::agent_mcp::SERVER_NAME;
        let overrides = relay_overrides(&argv);
        assert_eq!(overrides.len(), 2, "{argv:?}");
        let command = overrides
            .iter()
            .find_map(|o| o.strip_prefix(&format!("mcp_servers.{server}.command=")))
            .expect("relay command override");
        assert_eq!(command, "\"/usr/bin/cctui-daemon\"");
        let relay_list = overrides
            .iter()
            .find_map(|o| o.strip_prefix(&format!("mcp_servers.{server}.args=")))
            .expect("relay args override");
        let parsed: toml::Table =
            toml::from_str(&format!("args = {relay_list}")).expect("valid TOML");
        let relay_argv: Vec<&str> =
            parsed["args"].as_array().unwrap().iter().filter_map(toml::Value::as_str).collect();
        assert_eq!(relay_argv[..3], ["mcp-agent", "--session", "sess-1"], "{relay_argv:?}");
        assert_eq!(argv.last().unwrap(), "go", "the prompt stays last");
    }

    #[test]
    fn build_argv_omits_agent_relay_without_grant() {
        let argv = dispatch("go").with_agent_mcp(None).build_argv();
        assert!(relay_overrides(&argv).is_empty(), "{argv:?}");
        assert!(!argv.iter().any(|a| a.contains("mcp_servers")), "{argv:?}");
    }

    fn hooked(prompt: &str) -> CodexDispatch {
        let policy = cctui_proto::hook_policy::HookPolicy {
            rules: vec![cctui_proto::hook_policy::no_direct_harness_rule()],
        };
        let mut d = dispatch(prompt);
        d.hook_overrides = hook_overrides(&policy);
        d
    }

    fn fake_codex(dir: &std::path::Path, help: &str) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = dir.join("codex");
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$2\" = --help ]; then echo '{help}'; exit 0; fi\n\
             for a in \"$@\"; do case \"$a\" in bypass_hook_trust=*) \
             echo 'Error: unknown configuration field `bypass_hook_trust` for -c/--config.' >&2; exit 1;; esac; done\n\
             echo '{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"done\"}}}}'\n"
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin.display().to_string()
    }

    #[tokio::test]
    async fn a_codex_with_the_hook_trust_flag_runs_a_hooked_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let bin = fake_codex(temp.path(), "      --dangerously-bypass-hook-trust");
        let d = hooked("go");
        let argv = d.exec_argv(&bin).await;
        assert!(argv.iter().any(|a| a == HOOK_TRUST_FLAG), "{argv:?}");
        assert!(!argv.iter().any(|a| a.starts_with("bypass_hook_trust")), "{argv:?}");
        assert!(argv.iter().any(|a| a == "features.hooks=true"), "{argv:?}");
        assert_eq!(argv.last().unwrap(), "go", "the prompt stays last");

        let mut cmd = tokio::process::Command::new(&bin);
        cmd.args(&argv).stdout(Stdio::piped()).stderr(Stdio::piped());
        let outcome = d.run_inner(cmd).await.unwrap();
        assert_ne!(outcome.status, "failed", "{:?}", outcome.error);
    }

    #[tokio::test]
    async fn a_codex_without_the_flag_keeps_the_config_override() {
        let temp = tempfile::tempdir().unwrap();
        let bin = fake_codex(temp.path(), "      --json");
        let argv = hooked("go").exec_argv(&bin).await;
        assert!(!argv.iter().any(|a| a == HOOK_TRUST_FLAG), "{argv:?}");
        assert!(argv.windows(2).any(|w| w[0] == "-c" && w[1] == "bypass_hook_trust=true"));
    }

    fn sh(script: &str) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", script]).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd
    }

    #[tokio::test]
    async fn a_stderr_flood_beyond_the_pipe_buffer_reports_the_exit_not_a_timeout() {
        let mut d = dispatch("go");
        d.timeout_secs = 20;
        let cmd = sh("head -c 300000 /dev/zero | tr '\\0' x >&2; echo boom-tail >&2; exit 3");
        let outcome = d.run_inner(cmd).await.unwrap();
        assert_eq!(outcome.status, "failed");
        let error = outcome.error.unwrap();
        assert!(error.contains("exited with"), "{error}");
        assert!(error.contains("boom-tail"), "{error}");
        assert!(error.len() < STDERR_TAIL_BYTES + 200, "{}", error.len());
    }

    #[tokio::test]
    async fn a_timed_out_codex_exec_is_killed_and_reaped() {
        let temp = tempfile::tempdir().unwrap();
        let pid_file = temp.path().join("pid");
        let mut d = dispatch("go");
        d.timeout_secs = 1;
        let cmd = sh(&format!("echo $$ > {}; exec sleep 60", pid_file.display()));
        let outcome = d.run_inner(cmd).await.unwrap();
        assert!(outcome.error.unwrap().contains("timeout"));
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        assert!(
            !std::path::Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "codex exec pid {} still alive after timeout",
            pid.trim()
        );
    }

    #[tokio::test]
    async fn boot_dispatch_publishes_success_and_failure_before_its_result_file() {
        use cctui_proto::adapter::{AdapterEvent, EndReason};
        for (stream, success) in [
            (
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"worker answer"}}
{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5}}"#,
                true,
            ),
            (r#"{"type":"turn.failed","error":{"message":"provider refused"}}"#, false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let mut d = dispatch("go");
            d.workdir = temp.path().to_str().unwrap().to_owned();
            d.result_file = temp.path().join("result.json").to_str().unwrap().to_owned();
            d.last_message_file = temp.path().join("last.txt").to_str().unwrap().to_owned();
            let mut cmd = tokio::process::Command::new("sh");
            cmd.args(["-c", "printf '%s\n' \"$1\"", "fixture", stream])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
            d.run_command(cmd, "dispatch-session", Some(tx)).await.unwrap();
            let mut events = Vec::new();
            while let Ok((adapter, event)) = rx.try_recv() {
                assert_eq!(adapter, "codex");
                events.push(event);
            }
            assert!(
                matches!(events.first(), Some(AdapterEvent::SessionStarted { local_id, .. }) if local_id == "dispatch-session"),
                "{events:?}"
            );
            if success {
                assert!(events.iter().any(|event| matches!(event, AdapterEvent::Message { local_id, payload, .. } if local_id == "dispatch-session" && payload["type"] == "agentMessage" && payload["text"] == "worker answer")));
                assert!(events.iter().any(|event| matches!(
                    event,
                    AdapterEvent::TokenUsage { input_tokens: 10, output_tokens: 5, .. }
                )));
            }
            assert!(
                matches!(events.last(), Some(AdapterEvent::SessionEnded { local_id, reason }) if local_id == "dispatch-session" && match reason { EndReason::Completed => success, EndReason::Crashed { detail } => !success && detail.contains("provider refused"), _ => false }),
                "{events:?}"
            );
            let result: Value =
                serde_json::from_str(&std::fs::read_to_string(&d.result_file).unwrap()).unwrap();
            assert_eq!(result["status"], if success { "success" } else { "failed" });
        }
    }

    #[test]
    fn cached_input_is_not_counted_as_fresh_input_too() {
        let usage = json!({
            "input_tokens": 1_000_000, "cached_input_tokens": 900_000, "output_tokens": 5
        });
        let event = usage_event("s", &usage);
        assert!(
            matches!(
                event,
                AdapterEvent::TokenUsage {
                    input_tokens: 100_000,
                    output_tokens: 5,
                    cache_read_tokens: 900_000,
                    ..
                }
            ),
            "{event:?}"
        );
    }

    #[test]
    fn build_argv_carries_the_service_tier() {
        let mut d = dispatch("go");
        d.service_tier = Some("fast".to_owned());
        let argv = d.build_argv();
        assert!(
            argv.windows(2).any(|w| w[0] == "-c" && w[1] == "service_tier=\"fast\""),
            "{argv:?}"
        );
    }

    #[test]
    fn payload_service_tier_is_normalized() {
        assert_eq!(
            CodexDispatch::from_payload(&json!({"prompt": "p", "service_tier": " FAST "}))
                .expect("payload")
                .service_tier
                .as_deref(),
            Some("fast")
        );
        assert_eq!(
            CodexDispatch::from_payload(&json!({"prompt": "p", "service_tier": "priority"}))
                .expect("payload")
                .service_tier,
            None
        );
        assert_eq!(
            CodexDispatch::from_payload(&json!({"prompt": "p"})).expect("payload").service_tier,
            None
        );
    }

    #[test]
    fn build_argv_minimal() {
        let argv = dispatch("do the thing").build_argv();
        assert_eq!(
            argv,
            vec![
                "exec",
                "--json",
                "--skip-git-repo-check",
                "-C",
                "/workspace",
                "-o",
                "/tmp/last.txt",
                "do the thing",
            ]
        );
    }

    #[test]
    fn a_dispatched_codex_exec_carries_the_payload_hook_policy() {
        let policy = cctui_proto::hook_policy::HookPolicy {
            rules: vec![cctui_proto::hook_policy::no_direct_harness_rule()],
        };
        let payload = json!({ "prompt": "go", "hook_policy": policy });
        let argv = CodexDispatch::from_payload(&payload).expect("payload").build_argv();
        assert_eq!(argv.last().unwrap(), "go");
        let overrides: Vec<&str> =
            argv.windows(2).filter(|w| w[0] == "-c").map(|w| w[1].as_str()).collect();
        assert!(overrides.contains(&"bypass_hook_trust=true"), "{overrides:?}");
        assert!(overrides.contains(&"features.hooks=true"), "{overrides:?}");
        let hooks =
            overrides.iter().find_map(|o| o.strip_prefix("hooks=")).expect("hooks override");
        let parsed: toml::Table = toml::from_str(&format!("hooks = {hooks}")).expect("valid TOML");
        let hook = &parsed["hooks"]["PreToolUse"][0];
        assert_eq!(hook["matcher"].as_str(), Some("Bash"));
        let command = hook["hooks"][0]["command"].as_str().unwrap();
        assert!(command.ends_with("hook-shim no-direct-harness || exit 2"), "{command}");
        assert!(!command.starts_with("cctui-daemon "), "the daemon's own binary runs it");
        assert_eq!(hook["hooks"][0]["timeout"].as_integer(), Some(10));

        let bare = CodexDispatch::from_payload(&json!({ "prompt": "go" })).expect("payload");
        assert!(bare.hook_overrides.is_empty());
    }

    #[test]
    fn toml_inline_values_round_trip_through_a_toml_parser() {
        let value = json!({ "a b": ["x\"y\\z\n", 3, true], "n": { "k": "it's" } });
        let parsed: toml::Table = toml::from_str(&format!("v = {}", toml_inline(&value))).unwrap();
        assert_eq!(parsed["v"]["a b"][0].as_str(), Some("x\"y\\z\n"));
        assert_eq!(parsed["v"]["a b"][1].as_integer(), Some(3));
        assert_eq!(parsed["v"]["n"]["k"].as_str(), Some("it's"));
    }

    #[test]
    fn build_argv_with_model_and_effort() {
        let mut d = dispatch("go");
        d.model = Some("gpt-5.6-sol".to_owned());
        d.effort = Some("high".to_owned());
        let argv = d.build_argv();
        // model + effort injected, prompt stays last.
        let joined = argv.join(" ");
        assert!(joined.contains("-m gpt-5.6-sol"));
        assert!(joined.contains("-c model_reasoning_effort=\"high\""));
        assert_eq!(argv.last().unwrap(), "go");
        // Positional prompt is never confused for a flag value.
        assert_eq!(argv[0], "exec");
    }

    #[test]
    fn from_payload_resolves_inline_prompt() {
        let d = CodexDispatch::from_payload(&json!({
            "adapter": "codex",
            "prompt": "hello",
            "model": "gpt-5.6-terra",
            "effort": "low",
            "task_id": "CCT-1",
        }))
        .unwrap();
        assert_eq!(d.prompt, "hello");
        assert_eq!(d.model.as_deref(), Some("gpt-5.6-terra"));
        assert_eq!(d.effort.as_deref(), Some("low"));
        assert_eq!(d.task_id, "CCT-1");
    }

    #[test]
    fn from_payload_errors_without_prompt() {
        assert!(CodexDispatch::from_payload(&json!({"adapter": "codex"})).is_err());
    }

    #[test]
    fn parse_events_success_extracts_message_and_usage() {
        let stream = r#"
{"type":"thread.started","thread_id":"019f52d5"}
{"type":"turn.started"}
{"type":"item.started","item":{"id":"m1","type":"agent_message","text":""}}
{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"All done."}}
{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5}}
"#;
        let outcome = parse_events(stream);
        assert_eq!(outcome.status, "success");
        assert_eq!(outcome.message, "All done.");
        assert!(outcome.error.is_none());
        assert_eq!(outcome.thread_id.as_deref(), Some("019f52d5"));
        assert_eq!(outcome.usage.unwrap()["output_tokens"], json!(5));
    }

    #[test]
    fn parse_events_thread_started_captures_thread_id() {
        let stream = concat!(
            "{\"type\":\"thread.started\",\"thread_id\":\"019F832C-6301-7053-8000-000000000001\"}\n",
            "{\"type\":\"turn.completed\",\"usage\":{}}\n",
        );
        assert_eq!(
            parse_events(stream).thread_id.as_deref(),
            Some("019F832C-6301-7053-8000-000000000001")
        );
    }

    #[test]
    fn dispatch_registry_maps_rollout_to_session_case_insensitively() {
        register_dispatch_thread("019F832C-6301-7053-8000-000000000ABC", "SESSION-REG-1");
        assert_eq!(
            dispatch_session_for("019f832c-6301-7053-8000-000000000abc").as_deref(),
            Some("SESSION-REG-1")
        );
        assert_eq!(dispatch_session_for("no-such-thread"), None);
    }

    #[test]
    fn a_registered_exec_thread_resolves_to_its_dispatch() {
        register_dispatch_thread("019F832C-6301-7053-8000-0000000000A1", "DISPATCH-X");
        assert_eq!(
            exec_thread("019f832c-6301-7053-8000-0000000000a1"),
            ExecThread::Of("DISPATCH-X".into())
        );
    }

    #[test]
    fn register_thread_started_line_records_live_mapping() {
        register_thread_started_line(
            Some("SESSION-LIVE-1"),
            "{\"type\":\"thread.started\",\"thread_id\":\"019f832c-6301-7053-8000-00000000000f\"}",
        );
        assert_eq!(
            dispatch_session_for("019f832c-6301-7053-8000-00000000000f").as_deref(),
            Some("SESSION-LIVE-1")
        );
        register_thread_started_line(None, "{\"type\":\"thread.started\",\"thread_id\":\"x\"}");
        assert_eq!(dispatch_session_for("x"), None);
    }

    #[test]
    fn parse_events_last_agent_message_wins() {
        let stream = concat!(
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"first\"}}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"final\"}}\n",
        );
        assert_eq!(parse_events(stream).message, "final");
    }

    #[test]
    fn parse_events_turn_failed_is_failure() {
        let stream = concat!(
            "{\"type\":\"turn.started\"}\n",
            "{\"type\":\"error\",\"message\":\"You hit your spend cap.\"}\n",
            "{\"type\":\"turn.failed\",\"error\":{\"message\":\"You hit your spend cap.\"}}\n",
        );
        let outcome = parse_events(stream);
        assert_eq!(outcome.status, "failed");
        assert_eq!(outcome.error.as_deref(), Some("You hit your spend cap."));
    }

    #[test]
    fn parse_events_ignores_garbage_lines() {
        let stream = "not json\n{\"type\":\"turn.completed\",\"usage\":{}}\n\n";
        let outcome = parse_events(stream);
        assert_eq!(outcome.status, "success");
    }

    #[test]
    fn result_json_shape_success() {
        let d = dispatch("x");
        let outcome = CodexOutcome {
            status: "success".to_owned(),
            error: None,
            message: "done".to_owned(),
            usage: Some(json!({"input_tokens": 1})),
            thread_id: None,
        };
        let r = d.result_json(&outcome);
        assert_eq!(r["task_id"], json!("T-1"));
        assert_eq!(r["status"], json!("success"));
        assert_eq!(r["error"], Value::Null);
        assert_eq!(r["message"], json!("done"));
        assert_eq!(r["flow"], json!("codex-dispatch"));
        assert_eq!(r["usage"]["input_tokens"], json!(1));
    }

    #[test]
    fn result_json_shape_failure() {
        let d = dispatch("x");
        let r = d.result_json(&CodexOutcome::failed("boom"));
        assert_eq!(r["status"], json!("failed"));
        assert_eq!(r["error"], json!("boom"));
        assert!(r.get("message").is_none());
    }
}
