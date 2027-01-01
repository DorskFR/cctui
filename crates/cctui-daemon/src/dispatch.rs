//! One-shot dispatch by adapter.
//!
//! A dispatched worker's payload names the harness in `adapter`. Claude runs
//! through the claude control socket and is observed like any session; every
//! other harness runs one fire-and-report turn here and writes the verdict
//! to `RESULT_FILE`, the envelope the entrypoint's callback trap posts. An
//! adapter the table does not know is an error, never a claude fallback.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context as _;
use cctui_proto::adapter::{AdapterEvent, EndReason};
use cctui_proto::api::SessionContextItem;
use cctui_proto::api::outcome::{DeclareOutcomeRequest, DeclareOutcomeResult};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::adapters::acp::rows::{self, AgentRow};
use crate::adapters::agent_mcp::AgentMcp;
use crate::client::ServerClient;

/// Default result-file path the worker entrypoint's callback trap reads
/// (`RESULT_FILE`, matching `deploy/worker-entrypoint.sh`).
pub const DEFAULT_RESULT_FILE: &str = "/tmp/cctui-result.json";

/// Hard wall-clock bound of one dispatched turn when the env sets none.
const DEFAULT_TIMEOUT_SECS: u64 = 10_800;

/// The harness a dispatch payload selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchAdapter {
    ClaudeCode,
    Codex,
    OpenCode,
    Acp(&'static AgentRow),
}

impl DispatchAdapter {
    /// The adapter an `adapter` payload value names.
    ///
    /// # Errors
    /// A name outside the harness table and the ACP agent rows.
    pub fn select(adapter: &str) -> anyhow::Result<Self> {
        let id = adapter.trim();
        match id {
            "" | "claude" | "claude-code" | "claude_code" => Ok(Self::ClaudeCode),
            "codex" | "codex-cli" => Ok(Self::Codex),
            "opencode" => Ok(Self::OpenCode),
            other => rows::row(other).map(Self::Acp).ok_or_else(|| {
                anyhow::anyhow!(
                    "dispatch payload names unknown adapter `{other}` (known: {})",
                    known_adapters().join(", ")
                )
            }),
        }
    }

    /// The adapter a whole payload selects; no `adapter` key is claude.
    ///
    /// # Errors
    /// See [`Self::select`].
    pub fn from_payload(payload: &Value) -> anyhow::Result<Self> {
        Self::select(&payload_adapter(payload))
    }

    /// The id the server and the result envelope know the adapter by.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Acp(row) => row.id,
        }
    }

    /// Whether the adapter runs as one turn here rather than through the
    /// claude control socket.
    #[must_use]
    pub const fn is_one_shot(self) -> bool {
        !matches!(self, Self::ClaudeCode)
    }
}

fn known_adapters() -> Vec<&'static str> {
    let mut out = vec!["claude-code", "codex", "opencode"];
    out.extend(rows::ROWS.iter().map(|r| r.id));
    out
}

/// The adapter string a dispatch payload selects, defaulting to `claude-code`
/// so a payload with no `adapter` key is backward-compatible.
#[must_use]
pub fn payload_adapter(payload: &Value) -> String {
    payload
        .get("adapter")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("claude-code")
        .to_owned()
}

/// Where the verdict goes: `RESULT_FILE`, else the entrypoint's default.
#[must_use]
pub fn result_file() -> String {
    std::env::var("RESULT_FILE").unwrap_or_else(|_| DEFAULT_RESULT_FILE.to_owned())
}

/// `payload.task_id`, else the `TASK_ID` env, else empty.
#[must_use]
pub fn task_id(payload: &Value) -> String {
    payload
        .get("task_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("TASK_ID").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
}

/// The wall-clock bound of one dispatched turn: `CODEX_TIMEOUT` for codex,
/// `CCTUI_DISPATCH_TIMEOUT` otherwise, default 3h. The job's
/// `activeDeadlineSeconds` is the outer bound.
#[must_use]
pub fn timeout_secs(adapter: DispatchAdapter) -> u64 {
    let var = match adapter {
        DispatchAdapter::Codex => "CODEX_TIMEOUT",
        _ => "CCTUI_DISPATCH_TIMEOUT",
    };
    std::env::var(var)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

/// The distilled result of one dispatched turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// `success` | `failed`, matching the result-callback contract.
    pub status: String,
    /// One-line reason when `status != success`.
    pub error: Option<String>,
    /// The final assistant message text.
    pub message: String,
    /// The ACP `stopReason` or an equivalent, when the harness reports one.
    pub stop_reason: Option<String>,
    /// Token counts, when the harness reports them.
    pub usage: Option<Value>,
}

impl Outcome {
    #[must_use]
    pub fn failed(reason: impl Into<String>) -> Self {
        Self {
            status: "failed".to_owned(),
            error: Some(reason.into()),
            message: String::new(),
            stop_reason: None,
            usage: None,
        }
    }

    #[must_use]
    pub fn success(message: String) -> Self {
        Self { status: "success".to_owned(), error: None, message, stop_reason: None, usage: None }
    }
}

/// The `RESULT_FILE` verdict envelope: `task_id`, `flow`, `status`, `error`,
/// plus the final `message`, the `stop_reason` and token `usage` when known.
#[must_use]
pub fn result_json(task_id: &str, flow: &str, outcome: &Outcome) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("task_id".to_owned(), json!(task_id));
    obj.insert("flow".to_owned(), json!(flow));
    obj.insert("status".to_owned(), json!(outcome.status));
    obj.insert("error".to_owned(), outcome.error.as_ref().map_or(Value::Null, |e| json!(e)));
    if !outcome.message.is_empty() {
        obj.insert("message".to_owned(), json!(outcome.message));
    }
    if let Some(reason) = &outcome.stop_reason {
        obj.insert("stop_reason".to_owned(), json!(reason));
    }
    if let Some(usage) = &outcome.usage {
        obj.insert("usage".to_owned(), usage.clone());
    }
    Value::Object(obj)
}

/// Write the verdict where the entrypoint's callback trap reads it.
///
/// # Errors
/// The file could not be written.
pub fn write_result(
    path: &str,
    task_id: &str,
    flow: &str,
    outcome: &Outcome,
) -> anyhow::Result<()> {
    write_verdict(path, &result_json(task_id, flow, outcome))?;
    tracing::info!(task_id, flow, status = %outcome.status, "dispatch: wrote {path}");
    Ok(())
}

pub(crate) fn write_verdict(path: &str, verdict: &Value) -> anyhow::Result<()> {
    let body = serde_json::to_string(verdict).unwrap_or_else(|_| "{}".to_owned());
    std::fs::write(path, body).with_context(|| format!("writing result file {path}"))
}

/// The `cause` of a verdict whose session never started; the entrypoint exits
/// non-zero on it.
pub const LAUNCH_REFUSED: &str = "launch-refused";

/// The `failed` verdict of a launch refused before any harness ran.
#[must_use]
pub fn launch_refused_json(task_id: &str, flow: &str, reason: &str) -> Value {
    let mut verdict = result_json(task_id, flow, &Outcome::failed(reason));
    if let Some(obj) = verdict.as_object_mut() {
        obj.insert("cause".to_owned(), json!(LAUNCH_REFUSED));
    }
    verdict
}

/// Fail the dispatch before any harness runs, so the pod ends on the verdict
/// instead of waiting out its boot deadline.
pub fn write_failure(payload: &Value, flow: &str, reason: &str) {
    let path = result_file();
    let task = task_id(payload);
    match write_verdict(&path, &launch_refused_json(&task, flow, reason)) {
        Ok(()) => tracing::info!(task_id = %task, flow, "dispatch: launch refused, wrote {path}"),
        Err(err) => tracing::error!(%err, "dispatch: could not write the failure verdict"),
    }
}

/// The supervisor's adapter-tagged event lane, so a one-shot session's
/// transcript reaches the server like any adapter's.
pub type EventSink = mpsc::Sender<(String, AdapterEvent)>;

static EVENT_SINK: OnceLock<Mutex<Option<EventSink>>> = OnceLock::new();

fn sink_slot() -> &'static Mutex<Option<EventSink>> {
    EVENT_SINK.get_or_init(|| Mutex::new(None))
}

/// Register the lane; the last registration wins.
pub fn register_event_sink(sink: EventSink) {
    if let Ok(mut slot) = sink_slot().lock() {
        *slot = Some(sink);
    }
}

#[must_use]
pub fn event_sink() -> Option<EventSink> {
    sink_slot().lock().ok().and_then(|slot| slot.clone())
}

/// Reduce one session's event stream to an [`Outcome`], forwarding every
/// event to `sink` under `adapter_id` on the way.
///
/// The stream ends on `SessionEnded`: `Completed` is a success, any other
/// reason a failure carrying its detail. A status of `error` before the end
/// is the failure reason; the stop reason comes from the idle status detail.
pub async fn collect(
    adapter_id: &str,
    mut events: mpsc::Receiver<AdapterEvent>,
    sink: Option<EventSink>,
    timeout: Duration,
) -> Outcome {
    let mut acc = Reducer::default();
    let reduce = async {
        while let Some(evt) = events.recv().await {
            let ended = acc.observe(&evt);
            if let Some(sink) = &sink
                && sink.send((adapter_id.to_owned(), evt)).await.is_err()
            {
                tracing::warn!(adapter_id, "dispatch: event lane closed, transcript not forwarded");
            }
            if ended {
                return;
            }
        }
        acc.closed();
    };
    if tokio::time::timeout(timeout, reduce).await.is_err() {
        return Outcome::failed(format!(
            "{adapter_id} dispatch exceeded {}s timeout",
            timeout.as_secs()
        ));
    }
    acc.outcome()
}

/// What the event stream has said so far.
#[derive(Debug, Default)]
pub struct Reducer {
    message: String,
    stop_reason: Option<String>,
    /// Input, output, cache read and cache creation tokens by message: opencode
    /// reports each step of a turn as a message of its own.
    usage: HashMap<String, [u64; 4]>,
    error: Option<String>,
    end: Option<EndReason>,
}

impl Reducer {
    /// Feed one event; `true` once the session has ended.
    pub fn observe(&mut self, evt: &AdapterEvent) -> bool {
        match evt {
            AdapterEvent::Message { payload, .. } => {
                if payload.get("role").and_then(Value::as_str) == Some("assistant")
                    && payload.get("meta").and_then(Value::as_bool) != Some(true)
                    && let Some(text) = message_text(payload)
                {
                    text.clone_into(&mut self.message);
                }
            }
            AdapterEvent::Status { tempo: Some(tempo), detail, .. } => match tempo.as_str() {
                "idle" => self.stop_reason = Some(stop_reason_of(detail.as_deref())),
                "error" => {
                    self.error = Some(detail.clone().unwrap_or_else(|| "turn failed".to_owned()));
                }
                _ => {}
            },
            AdapterEvent::TokenUsage {
                message_id,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                ..
            } => {
                let counts =
                    [*input_tokens, *output_tokens, *cache_read_tokens, *cache_creation_tokens];
                self.usage.insert(message_id.clone(), counts);
            }
            AdapterEvent::SessionEnded { reason, .. } => {
                self.end = Some(reason.clone());
                return true;
            }
            _ => {}
        }
        false
    }

    /// The stream closed without a `SessionEnded`.
    pub fn closed(&mut self) {
        if self.end.is_none() {
            self.end = Some(EndReason::Crashed {
                detail: "the session ended without a verdict".to_owned(),
            });
        }
    }

    #[must_use]
    pub fn outcome(self) -> Outcome {
        let Self { message, stop_reason, usage, error, end } = self;
        let failure = match end {
            Some(EndReason::Completed) | None => error,
            Some(EndReason::Killed) => Some("the session was killed".to_owned()),
            Some(
                EndReason::Crashed { detail }
                | EndReason::ResumeFailed { detail }
                | EndReason::SpawnFailed { detail }
                | EndReason::Other { detail },
            ) => Some(error.unwrap_or(detail)),
            Some(_) => Some(error.unwrap_or_else(|| "the session ended abnormally".to_owned())),
        };
        let mut outcome = failure.map_or_else(|| Outcome::success(String::new()), Outcome::failed);
        outcome.message = message;
        outcome.stop_reason = stop_reason;
        outcome.usage = total_usage(&usage);
        outcome
    }
}

fn total_usage(by_message: &HashMap<String, [u64; 4]>) -> Option<Value> {
    if by_message.is_empty() {
        return None;
    }
    let sum = |i: usize| by_message.values().map(|counts| counts[i]).sum::<u64>();
    Some(json!({
        "input_tokens": sum(0),
        "output_tokens": sum(1),
        "cached_input_tokens": sum(2),
        "cache_creation_tokens": sum(3),
    }))
}

fn message_text(payload: &Value) -> Option<&str> {
    ["content", "text"]
        .iter()
        .find_map(|k| payload.get(k).and_then(Value::as_str))
        .filter(|t| !t.trim().is_empty())
}

/// The ACP stop reason behind an idle status: no detail is `end_turn`, a
/// `turn stopped: <reason>` detail is that reason, `turn interrupted` is
/// `cancelled` (the inverse of `normalize::stop_detail`).
fn stop_reason_of(detail: Option<&str>) -> String {
    match detail {
        None => "end_turn".to_owned(),
        Some("turn interrupted") => "cancelled".to_owned(),
        Some("turn stopped: token limit reached") => "max_tokens".to_owned(),
        Some("turn stopped: request limit reached") => "max_turn_requests".to_owned(),
        Some("turn stopped: the model refused") => "refusal".to_owned(),
        Some(other) => other.strip_prefix("turn stopped: ").unwrap_or(other).to_owned(),
    }
}

static SERVER_LINK: OnceLock<(ServerClient, String)> = OnceLock::new();

/// The server and machine key a one-shot resolves its launch grant with.
fn register_server(server: &ServerClient, machine_key: &str) {
    let _ = SERVER_LINK.set((server.clone(), machine_key.to_owned()));
}

/// What the server grants a dispatched session at its start.
#[derive(Debug, Default)]
pub struct LaunchGrant {
    /// The `CctuiAgent` relay, only with a spawn capability.
    pub relay: Option<AgentMcp>,
    /// The rules and notes the worker is to follow.
    pub context: Vec<SessionContextItem>,
}

/// The grant of the dispatched session `session_key`, empty when no server is
/// linked.
pub async fn launch_grant(session_key: &str) -> LaunchGrant {
    let Some((server, machine_key)) = SERVER_LINK.get() else { return LaunchGrant::default() };
    pull_grant(server, machine_key, session_key).await
}

async fn pull_grant(server: &ServerClient, machine_key: &str, session_key: &str) -> LaunchGrant {
    if session_key.trim().is_empty() || !crate::agenttool::is_available(machine_key) {
        return LaunchGrant::default();
    }
    let resp = match server.gateway_env(machine_key, session_key).await {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(%err, session_key, "dispatch: launch grant unavailable");
            return LaunchGrant::default();
        }
    };
    let relay = AgentMcp::for_capability(session_key, resp.spawn_capability.as_ref())
        .map(|m| m.with_lent(crate::lent_tool::find(&resp.plugins)));
    tracing::info!(
        session_key,
        relay = relay.is_some(),
        context = resp.context.len(),
        "dispatch: resolved the launch grant"
    );
    LaunchGrant { relay, context: resp.context }
}

/// Run one dispatched turn on a one-shot adapter and write its verdict.
///
/// # Errors
/// The verdict could not be written; every harness failure is still a
/// written `failed` verdict.
pub async fn run_one_shot(adapter: DispatchAdapter, payload: &Value) -> anyhow::Result<()> {
    const NOT_ONE_SHOT: &str = "claude-code is dispatched through the control socket, not one-shot";
    if !adapter.is_one_shot() {
        anyhow::bail!(NOT_ONE_SHOT);
    }
    let flow = format!("{}-dispatch", adapter.id());
    let session_key = std::env::var("SESSION_ID").unwrap_or_default();
    let LaunchGrant { relay, context } = launch_grant(&session_key).await;
    let outcome = match adapter {
        DispatchAdapter::ClaudeCode => anyhow::bail!(NOT_ONE_SHOT),
        DispatchAdapter::Codex => {
            let dispatch = crate::dispatch_codex::CodexDispatch::from_payload(payload)?
                .with_agent_mcp(relay)
                .with_context(&session_key, &context);
            return dispatch.run().await;
        }
        DispatchAdapter::OpenCode => {
            match crate::adapters::opencode::oneshot::OneShot::from_payload(payload) {
                Ok(one) => one.with_agent_mcp(relay).with_context(context).run(event_sink()).await,
                Err(err) => Outcome::failed(err.to_string()),
            }
        }
        DispatchAdapter::Acp(row) => {
            match crate::adapters::acp::oneshot::OneShot::from_payload(row, payload) {
                Ok(one) => one.with_agent_mcp(relay).with_context(context).run(event_sink()).await,
                Err(err) => Outcome::failed(err.to_string()),
            }
        }
    };
    write_result(&result_file(), &task_id(payload), &flow, &outcome)
}

const RESULT_POLL: Duration = Duration::from_secs(2);

/// A verdict the server keeps refusing is given up after this many posts.
const RESULT_RELAY_ATTEMPTS: u32 = 30;

fn read_verdict(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object)
}

#[derive(Debug, Default)]
struct ResultRelay {
    last: Option<Value>,
    attempts: u32,
}

impl ResultRelay {
    fn due(&self, verdict: &Value) -> bool {
        self.last.as_ref() != Some(verdict) && self.attempts < RESULT_RELAY_ATTEMPTS
    }

    fn settled(&mut self, verdict: Value) {
        self.last = Some(verdict);
        self.attempts = 0;
    }

    const fn failed(&mut self) {
        self.attempts += 1;
    }

    async fn relay(&mut self, server: &ServerClient, key: &str, session_id: &str, path: &Path) {
        let Some(verdict) = read_verdict(path) else { return };
        if !self.due(&verdict) {
            return;
        }
        let req = match DeclareOutcomeRequest::from_result_file(&verdict).normalized() {
            Ok(req) => req,
            Err(err) => {
                tracing::warn!(%err, "dispatch: RESULT_FILE verdict is not an outcome");
                self.settled(verdict);
                return;
            }
        };
        match server.outcome_call(key, session_id, &req).await {
            Ok(DeclareOutcomeResult { error: Some(err), .. }) => {
                tracing::warn!(%err, "dispatch: the server refused the RESULT_FILE");
                self.settled(verdict);
            }
            Ok(_) => {
                let status = req.status.as_str();
                tracing::info!(session_id, status, "dispatch: relayed RESULT_FILE as the outcome");
                self.settled(verdict);
            }
            Err(err) => {
                tracing::debug!(%err, "dispatch: RESULT_FILE outcome not relayed yet");
                self.failed();
            }
        }
    }
}

/// Whether this daemon runs in the pod of a dispatched job, which goes with it.
#[must_use]
pub fn in_worker() -> bool {
    ["SESSION_ID", "TASK_PAYLOAD_JSON"]
        .iter()
        .all(|name| std::env::var(name).is_ok_and(|value| !value.is_empty()))
}

/// No-op off a dispatched worker.
pub fn start_result_relay(server: ServerClient, machine_key: String, shutdown: CancellationToken) {
    let Some(session_id) = std::env::var("SESSION_ID").ok().filter(|s| !s.is_empty()) else {
        return;
    };
    if !std::env::var("TASK_PAYLOAD_JSON").is_ok_and(|p| !p.is_empty()) {
        return;
    }
    register_server(&server, &machine_key);
    let path = PathBuf::from(result_file());
    tokio::spawn(async move {
        let mut relay = ResultRelay::default();
        let mut tick = tokio::time::interval(RESULT_POLL);
        loop {
            let stopping = tokio::select! {
                () = shutdown.cancelled() => true,
                _ = tick.tick() => false,
            };
            relay.relay(&server, &machine_key, &session_id, &path).await;
            if stopping {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_dispatched_worker_is_granted_the_rules_the_server_sends() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = ServerClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let body = json!({
            "account_bound": false,
            "env": {},
            "context": [{
                "kind": "rule", "name": "house", "title": "House", "body": "be terse", "version": 4,
            }],
        })
        .to_string();
        let answer = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(body.as_bytes()).await.unwrap();
            sock.shutdown().await.ok();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });

        let grant = pull_grant(&server, "mk-1", "sess-1").await;

        assert!(grant.relay.is_none(), "no spawn capability, no relay");
        let got: Vec<_> = grant.context.iter().map(|i| (i.body.as_str(), i.version)).collect();
        assert_eq!(got, [("be terse", 4)]);
        let head = answer.await.unwrap();
        assert!(head.starts_with("GET /api/v1/daemon/sessions/sess-1/gateway-env"), "{head}");
    }

    #[test]
    fn only_a_valid_json_object_is_a_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("result.json");
        assert!(read_verdict(&path).is_none(), "no file yet");
        std::fs::write(&path, "{\"status\":").unwrap();
        assert!(read_verdict(&path).is_none(), "a half-written file");
        std::fs::write(&path, "[1]").unwrap();
        assert!(read_verdict(&path).is_none());
        std::fs::write(&path, r#"{"status":"success","message":"done"}"#).unwrap();
        assert_eq!(read_verdict(&path).unwrap()["message"], "done");
    }

    #[test]
    fn the_relay_posts_each_new_verdict_once_and_gives_up_on_a_dead_end() {
        let first = json!({ "status": "success", "message": "done" });
        let rewritten = json!({ "status": "failed", "error": "tests broke" });
        let mut relay = ResultRelay::default();
        assert!(relay.due(&first));
        relay.settled(first.clone());
        assert!(!relay.due(&first), "an unchanged file is not relayed again");
        assert!(relay.due(&rewritten), "a rewritten file is");
        for _ in 0..RESULT_RELAY_ATTEMPTS {
            relay.failed();
        }
        assert!(!relay.due(&rewritten), "retries are bounded");
        relay.settled(rewritten);
        assert_eq!(relay.attempts, 0);
    }

    #[test]
    fn a_written_verdict_converts_to_the_outcome_the_callback_carries() {
        let mut outcome = Outcome::success("Opened PR 12\n\nAll checks pass.".to_owned());
        outcome.stop_reason = Some("end_turn".to_owned());
        let verdict = result_json("T-1", "codex-dispatch", &outcome);
        let req = DeclareOutcomeRequest::from_result_file(&verdict);
        assert_eq!(req.status, cctui_proto::api::outcome::OutcomeStatus::Result);
        assert_eq!(req.headline, "Opened PR 12");
        assert_eq!(req.body.as_deref(), Some("All checks pass."));
        let refused = launch_refused_json("T-1", "d", "no hooks");
        let failed = DeclareOutcomeRequest::from_result_file(&refused);
        assert_eq!(failed.status, cctui_proto::api::outcome::OutcomeStatus::Failed);
        assert_eq!(failed.headline, "no hooks");
    }

    #[test]
    fn adapter_selection_covers_every_harness_and_rejects_the_rest() {
        assert_eq!(DispatchAdapter::select("").unwrap(), DispatchAdapter::ClaudeCode);
        assert_eq!(DispatchAdapter::select("claude").unwrap(), DispatchAdapter::ClaudeCode);
        assert_eq!(DispatchAdapter::select(" claude-code ").unwrap(), DispatchAdapter::ClaudeCode);
        assert_eq!(DispatchAdapter::select("codex").unwrap(), DispatchAdapter::Codex);
        assert_eq!(DispatchAdapter::select("codex-cli").unwrap(), DispatchAdapter::Codex);
        assert_eq!(DispatchAdapter::select("opencode").unwrap(), DispatchAdapter::OpenCode);
        for id in ["gemini", "qwen", "goose", "antigravity"] {
            let DispatchAdapter::Acp(row) = DispatchAdapter::select(id).unwrap() else {
                panic!("{id} is an ACP agent")
            };
            assert_eq!(row.id, id);
        }
        for bad in ["gpt", "claude-cli", "acp", "codex exec"] {
            let err = DispatchAdapter::select(bad).unwrap_err().to_string();
            assert!(err.contains(bad) && err.contains("unknown adapter"), "{err}");
        }
    }

    #[test]
    fn a_payload_without_an_adapter_is_claude_and_an_unknown_one_is_an_error() {
        assert_eq!(DispatchAdapter::from_payload(&json!({})).unwrap(), DispatchAdapter::ClaudeCode);
        assert_eq!(
            DispatchAdapter::from_payload(&json!({ "adapter": "" })).unwrap(),
            DispatchAdapter::ClaudeCode
        );
        assert_eq!(
            DispatchAdapter::from_payload(&json!({ "adapter": " codex " })).unwrap(),
            DispatchAdapter::Codex
        );
        assert!(DispatchAdapter::from_payload(&json!({ "adapter": "nope" })).is_err());
        assert!(!DispatchAdapter::ClaudeCode.is_one_shot());
        assert!(DispatchAdapter::select("goose").unwrap().is_one_shot());
        assert_eq!(DispatchAdapter::select("qwen").unwrap().id(), "qwen");
    }

    #[test]
    fn payload_adapter_defaults_to_claude() {
        assert_eq!(payload_adapter(&json!({})), "claude-code");
        assert_eq!(payload_adapter(&json!({"adapter": ""})), "claude-code");
        assert_eq!(payload_adapter(&json!({"adapter": "codex"})), "codex");
        assert_eq!(payload_adapter(&json!({"adapter": " codex "})), "codex");
    }

    fn status(tempo: &str, detail: Option<&str>) -> AdapterEvent {
        AdapterEvent::Status {
            local_id: "s".to_owned(),
            tempo: Some(tempo.to_owned()),
            state: Some(tempo.to_owned()),
            detail: detail.map(str::to_owned),
            activity: None,
            name: None,
            intent: None,
            model: None,
            effort: None,
            permission_mode: None,
            chosen_mode: None,
            children: Vec::new(),
        }
    }

    fn message(role: &str, text: &str, meta: bool) -> AdapterEvent {
        AdapterEvent::Message {
            local_id: "s".to_owned(),
            payload: json!({ "type": "text", "role": role, "content": text, "meta": meta }),
            turn_id: None,
        }
    }

    fn ended(reason: EndReason) -> AdapterEvent {
        AdapterEvent::SessionEnded { local_id: "s".to_owned(), reason }
    }

    #[test]
    fn the_reducer_keeps_the_last_assistant_text_and_the_stop_reason() {
        let mut r = Reducer::default();
        assert!(!r.observe(&message("user", "hi", false)));
        assert!(!r.observe(&message("assistant", "first", false)));
        assert!(!r.observe(&message("assistant", "prompt failed: x", true)));
        assert!(!r.observe(&message("assistant", "final", false)));
        assert!(!r.observe(&status("active", None)));
        assert!(!r.observe(&status("idle", Some("turn stopped: token limit reached"))));
        assert!(!r.observe(&AdapterEvent::TokenUsage {
            local_id: "s".to_owned(),
            message_id: "m".to_owned(),
            input_tokens: 100,
            output_tokens: 30,
            cache_read_tokens: 10,
            cache_creation_tokens: 0,
        }));
        assert!(r.observe(&ended(EndReason::Completed)));
        let out = r.outcome();
        assert_eq!(out.status, "success");
        assert_eq!(out.message, "final");
        assert_eq!(out.stop_reason.as_deref(), Some("max_tokens"));
        assert_eq!(out.usage.unwrap()["input_tokens"], json!(100));
    }

    #[test]
    fn the_verdict_carries_the_tokens_of_every_step() {
        let step = |message_id: &str, input_tokens, output_tokens| AdapterEvent::TokenUsage {
            local_id: "s".to_owned(),
            message_id: message_id.to_owned(),
            input_tokens,
            output_tokens,
            cache_read_tokens: 1_000,
            cache_creation_tokens: 7,
        };
        let mut r = Reducer::default();
        r.observe(&step("m1", 100, 30));
        r.observe(&step("m2", 20, 5));
        r.observe(&step("m2", 25, 6));
        assert!(r.observe(&ended(EndReason::Completed)));
        assert_eq!(
            r.outcome().usage.unwrap(),
            json!({
                "input_tokens": 125,
                "output_tokens": 36,
                "cached_input_tokens": 2_000,
                "cache_creation_tokens": 14,
            }),
            "the last report of each message counts, once"
        );
        assert_eq!(Reducer::default().outcome().usage, None);
    }

    #[test]
    fn a_crash_or_an_error_status_is_a_failure_that_keeps_the_text() {
        let mut r = Reducer::default();
        r.observe(&message("assistant", "partial", false));
        assert!(r.observe(&ended(EndReason::Crashed { detail: "agent exited".to_owned() })));
        let out = r.outcome();
        assert_eq!(out.status, "failed");
        assert_eq!(out.error.as_deref(), Some("agent exited"));
        assert_eq!(out.message, "partial");

        let mut r = Reducer::default();
        r.observe(&status("error", Some("prompt failed: boom")));
        assert!(r.observe(&ended(EndReason::Completed)));
        assert_eq!(r.outcome().error.as_deref(), Some("prompt failed: boom"));

        let mut r = Reducer::default();
        r.observe(&status("idle", None));
        r.closed();
        let out = r.outcome();
        assert_eq!(out.status, "failed");
        assert_eq!(out.stop_reason.as_deref(), Some("end_turn"));
    }

    #[test]
    fn stop_reasons_round_trip_the_idle_detail() {
        assert_eq!(stop_reason_of(None), "end_turn");
        assert_eq!(stop_reason_of(Some("turn interrupted")), "cancelled");
        assert_eq!(stop_reason_of(Some("turn stopped: the model refused")), "refusal");
        assert_eq!(stop_reason_of(Some("turn stopped: custom")), "custom");
    }

    #[test]
    fn result_json_shape() {
        let mut outcome = Outcome::success("done".to_owned());
        outcome.stop_reason = Some("end_turn".to_owned());
        let r = result_json("T-1", "gemini-dispatch", &outcome);
        assert_eq!(r["task_id"], json!("T-1"));
        assert_eq!(r["flow"], json!("gemini-dispatch"));
        assert_eq!(r["status"], json!("success"));
        assert_eq!(r["error"], Value::Null);
        assert_eq!(r["message"], json!("done"));
        assert_eq!(r["stop_reason"], json!("end_turn"));
        assert!(r.get("usage").is_none());

        let r = result_json("T-1", "qwen-dispatch", &Outcome::failed("boom"));
        assert_eq!(r["status"], json!("failed"));
        assert_eq!(r["error"], json!("boom"));
        assert!(r.get("message").is_none());
    }

    #[test]
    fn a_refused_launch_is_a_failed_verdict_the_entrypoint_exits_non_zero_on() {
        let v = launch_refused_json("t-1", "claude-code-dispatch", "hook policy unavailable");
        assert_eq!(v["status"], "failed");
        assert_eq!(v["cause"], LAUNCH_REFUSED);
        assert_eq!(v["error"], "hook policy unavailable");
        assert_eq!(v["task_id"], "t-1");
        let ran = result_json("t-1", "claude-code-dispatch", &Outcome::failed("turn failed"));
        assert!(ran.get("cause").is_none(), "a session that ran is never a refused launch");
    }

    #[test]
    fn write_failure_tags_the_result_file_as_a_refused_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("result.json");
        write_verdict(path.to_str().unwrap(), &launch_refused_json("t-2", "dispatch", "no hooks"))
            .unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["cause"], LAUNCH_REFUSED);
        assert_eq!(written["error"], "no hooks");
    }

    #[tokio::test]
    async fn collect_forwards_every_event_and_stops_on_the_end() {
        let (tx, rx) = mpsc::channel(8);
        let (sink, mut forwarded) = mpsc::channel(8);
        tx.send(message("assistant", "hello", false)).await.unwrap();
        tx.send(status("idle", None)).await.unwrap();
        tx.send(ended(EndReason::Completed)).await.unwrap();
        let out = collect("gemini", rx, Some(sink), Duration::from_secs(5)).await;
        assert_eq!(out.status, "success");
        assert_eq!(out.message, "hello");
        let mut seen = 0;
        while let Ok((id, _)) = forwarded.try_recv() {
            assert_eq!(id, "gemini");
            seen += 1;
        }
        assert_eq!(seen, 3);
    }

    #[tokio::test]
    async fn collect_times_out_a_silent_session() {
        let (_tx, rx) = mpsc::channel::<AdapterEvent>(1);
        let out = collect("goose", rx, None, Duration::from_millis(20)).await;
        assert_eq!(out.status, "failed");
        assert!(out.error.unwrap().contains("timeout"));
    }
}
