//! Claude Code adapter.
//!
//! Two paths coexist behind a runtime feature flag:
//!
//! - **`claude daemon` client (default)** — connects to the supervisor
//!   socket at `/tmp/cc-daemon-<uid>/<hash>/control.sock`, polls `list`,
//!   merges identity from `~/.claude/jobs/<short>/state.json`, and emits
//!   real `AdapterEvent`s.
//! - **Legacy uds** — a Unix domain socket at `$CCTUI_DAEMON_SOCK` (or
//!   `$XDG_RUNTIME_DIR/cctui-daemon.sock`, else a per-user private dir) accepts line-delimited
//!   [`AdapterEvent`] JSON from clients. Opt in via
//!   `CCTUI_ADAPTER_CLAUDE_DAEMON=0` or `config.mode = "legacy"`. Kept
//!   until the legacy path is retired.

mod ask_dialog;
mod attach;
mod auto_mode;
mod backfill;
mod canary;
pub(crate) mod claude_service;
mod control;
pub(crate) use control::{forget_session_file, stage_mid_chat_files};
mod composer;
mod diagnose;
mod discovery;
mod dispatch_done;
mod envcheck;
mod fork_slice;
mod headless;
mod hooked;
mod kickstart;
mod launch;
mod mode;
mod oneshot;
mod pty_view;
mod purge;
mod roster;
pub(crate) mod session_registry;
mod socket;
mod spawn_watchdog;
pub(crate) mod state;
mod streamjson;
pub(crate) mod stuck_turn;
mod transcript;
mod trust_prompt;
pub(crate) mod version_gate;

use mode::Mode;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cctui_proto::adapter::AdapterEvent;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;

use crate::adapter_runtime::{Adapter, AdapterCtx, AdapterFactory};

/// Shared `session_id → stable local_id` map, populated by the control driver
/// as it pins transcripts and read by the ask-hook listener to translate the
/// live `session_id` a hook reports into the `local_id` the server keys on.
pub(crate) type SessionMap = Arc<Mutex<HashMap<String, String>>>;

/// Shared map of `local_id`s with an `AskUserQuestion` form currently up in
/// the worker's PTY, each carrying the raw `questions` array the
/// hook delivered (`None` for deliveries without it). Maintained by the
/// ask-hook listener (insert on `kind:"ask"`, remove on `kind:"resolved"`)
/// and consulted by the driver's reply path: a `reply` op injected while the
/// form is up just confirms the highlighted option (the swallowed-text /
/// phantom-"Proceed" bug). With the questions in hand the reply path can
/// instead drive the real form via keystrokes — a native answer claude records
/// as a genuine `tool_result` — falling back to dismiss-then-reply.
pub(crate) type PendingAsks = Arc<Mutex<HashMap<String, Option<serde_json::Value>>>>;

/// A tool-permission hook currently parked in `handle_hook_connection`,
/// long-polling for a human's decision. Keyed by `(local_id, request_id)`: a
/// session can block several `PreToolUse` hooks at once (parallel tool calls),
/// and each decision must reach the hook it answers (the listener resolves the
/// hook's live `session_id` to `local_id` through [`SessionMap`]). The
/// `oneshot::Sender<bool>` resolves the hook: `true` → the hook returns an
/// `allow` decision, `false` → `deny`. Dropping the sender (timeout / session
/// gone) lets the hook fall through to the keystroke path. The driver's
/// `PermissionResponse` handler resolves the entry instead of attaching +
/// injecting keystrokes whenever one is registered for the target request.
pub(crate) type PendingPermHooks = Arc<Mutex<HashMap<PermHookKey, ParkedHook>>>;

#[derive(Debug)]
pub(crate) struct ParkedHook {
    decision: tokio::sync::oneshot::Sender<bool>,
    asked: Asked,
    /// A `PermissionRequest` hook: its dialog stands on the screen meanwhile and may be answered
    /// there. A `PreToolUse` hook holds the dialog back.
    dialog: bool,
}

impl ParkedHook {
    fn send(self, allow: bool) -> Result<(), bool> {
        self.decision.send(allow)
    }
}

#[derive(Debug, Clone)]
struct Asked {
    tool: String,
    input: serde_json::Value,
    at: std::time::SystemTime,
}

impl Asked {
    fn new(tool: &str, input: &serde_json::Value) -> Self {
        Self { tool: tool.to_owned(), input: input.clone(), at: std::time::SystemTime::now() }
    }
}

/// `(local_id, request_id)` of a parked permission hook.
pub(crate) type PermHookKey = (String, String);

/// Last hook delivery per stable `local_id`: `(kind, when)`. Maintained by
/// the ask-hook listener and read by the session-diagnose aggregation
/// so "last hook event: type + age" is answerable.
pub(crate) type HookLog = Arc<Mutex<HashMap<String, (String, std::time::SystemTime)>>>;

/// What the ask-hook listener shares with the driver that owns the sessions.
#[derive(Clone)]
struct HookBus {
    events: tokio::sync::mpsc::Sender<AdapterEvent>,
    session_map: SessionMap,
    pending_asks: PendingAsks,
    pending_perm_hooks: PendingPermHooks,
    hook_log: HookLog,
}

impl HookBus {
    fn new(events: tokio::sync::mpsc::Sender<AdapterEvent>) -> Self {
        Self {
            events,
            session_map: Arc::default(),
            pending_asks: Arc::default(),
            pending_perm_hooks: Arc::default(),
            hook_log: Arc::default(),
        }
    }
}

/// Record a hook delivery for diagnose and the hook canary. Best-effort.
fn record_hook(log: &HookLog, local_id: &str, kind: &str) {
    canary::ping(local_id);
    if let Ok(mut m) = log.lock() {
        m.insert(local_id.to_owned(), (kind.to_owned(), std::time::SystemTime::now()));
    }
}

pub struct ClaudeCodeAdapter;

#[async_trait::async_trait]
impl Adapter for ClaudeCodeAdapter {
    fn id(&self) -> &'static str {
        "claude-code"
    }

    async fn start(&self, ctx: AdapterCtx) -> anyhow::Result<()> {
        match Mode::from_config(&ctx.config) {
            Mode::Bg => Box::pin(start_bg(ctx)).await,
            // Oneshot driver: one transient `claude -p` per turn,
            // mapped onto the AdapterCommand/AdapterEvent surface via the shared
            // stream-json codec. It binds the same `--settings` ask/permission
            // hook socket bg uses, so headless `-p` runs deliver hooks through
            // the same path.
            Mode::Oneshot => {
                let (driver, commands) = oneshot::OneshotDriver::new(ctx);
                driver.run(commands).await
            }
            // SDK driver: stream-json over the Claude Agent SDK, mapped onto the
            // AdapterCommand/AdapterEvent surface.
            Mode::Sdk => {
                let (driver, commands) = headless::SdkDriver::new(ctx);
                driver.run(commands).await
            }
            Mode::Legacy => run_legacy_uds(ctx).await,
        }
    }
}

/// The default `claude daemon` control-socket path: build the control driver,
/// spawn the shared ask/permission hook listener, and run. Behavior is
/// byte-for-byte the bg path.
async fn start_bg(mut ctx: AdapterCtx) -> anyhow::Result<()> {
    tracing::info!("claude-code adapter starting in claude-daemon mode");
    let cfg = control::DriverConfig::from_value(&ctx.config);
    let pty_watch = ctx.pty_watch.take();
    let interrupts = ctx.interrupts.take();
    let driver = control::Driver::new(cfg, ctx.events.clone(), ctx.commands, ctx.shutdown.clone())
        // Gateway-env launch chokepoint source.
        .with_server(ctx.server.clone(), ctx.machine_key.clone())
        .with_connected(ctx.connected.resubscribe());
    if let Some(watches) = pty_watch {
        let (views, roster) = driver.pty_watch_pump();
        let pump = pty_view::PtyWatchPump::new(views, roster, ctx.shutdown.clone());
        tokio::spawn(pump.run(watches));
    }
    if let Some(queue) = interrupts {
        crate::adapter_runtime::spawn_interrupt_pump(
            "claude-code",
            queue,
            std::sync::Arc::new(driver.interrupter()),
            ctx.events.clone(),
            ctx.shutdown.clone(),
        );
    }
    // The `AskUserQuestion` PreToolUse hook delivers the pending
    // question here over the daemon's local socket. The hook reports claude's
    // live `session_id`; the driver's shared map translates it to the stable
    // `local_id` the rest of the pipeline (and the server) keys on.
    let hook_sock = resolve_legacy_socket_path(&ctx.config);
    let hook_listener = crate::runtime::bind_private_socket(&hook_sock)
        .inspect_err(|err| tracing::error!(%err, "claude-code ask-hook socket unavailable"))?;
    let bus = HookBus {
        events: ctx.events,
        session_map: driver.session_map(),
        pending_asks: driver.pending_asks(),
        pending_perm_hooks: driver.pending_perm_hooks(),
        hook_log: driver.hook_log(),
    };
    let shutdown = ctx.shutdown;
    tokio::spawn(async move {
        if let Err(err) = run_hook_listener(hook_listener, bus, shutdown).await {
            tracing::warn!(%err, "claude-code ask-hook listener exited");
        }
    });
    driver.run().await
}

async fn run_legacy_uds(ctx: AdapterCtx) -> anyhow::Result<()> {
    let path = resolve_legacy_socket_path(&ctx.config);
    let listener = crate::runtime::bind_private_socket(&path)
        .inspect_err(|err| tracing::error!(%err, "claude-code uds socket unavailable"))?;
    tracing::info!(socket = %path.display(), "claude-code legacy uds adapter listening");
    crate::runtime::serve_event_socket(listener, &path, ctx.events, ctx.shutdown, "claude-code")
        .await
}

/// Listen on the daemon's local socket for `AskUserQuestion` hook deliveries.
/// Each line is a `{kind, session_id, question?}` message from the
/// `cctui-daemon ask-hook` command; we translate `session_id → local_id` via
/// the shared map and emit the existing `AskQuestion` / `AskResolved` events.
async fn run_hook_listener(
    listener: UnixListener,
    bus: HookBus,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let path = listener.local_addr()?.as_pathname().map(Path::to_path_buf).unwrap_or_default();
    let _ = std::fs::remove_file(crate::askhook::stopped_mark(&path));
    tracing::info!(socket = %path.display(), "claude-code ask-hook listener ready");

    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                let _ = std::fs::remove_file(&path);
                return Ok(());
            }
            accept = listener.accept() => {
                let (stream, _) = accept?;
                let bus = bus.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_hook_connection(stream, bus).await {
                        tracing::debug!(%err, "ask-hook connection error");
                    }
                });
            }
        }
    }
}

/// How long the daemon parks a blocking `PreToolUse` permission hook waiting
/// for a human's allow/deny. On expiry the hook returns `defer`, Claude Code shows
/// its own dialog and `screen_ask` raises the next card. A hook that Claude Code
/// ends first (`settings::PERM_HOOK_SECS`, ten minutes in a session started
/// before 0.37.0-beta.30) gave no verdict either: the same dialog.
const PERM_HOOK_WAIT: std::time::Duration = std::time::Duration::from_hours(24);

async fn handle_hook_connection(
    stream: tokio::net::UnixStream,
    bus: HookBus,
) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt as _;

    let HookBus { events, session_map, pending_asks, pending_perm_hooks, hook_log } = bus;
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // A bidirectional tool-permission hook: register a pending
        // decision keyed by the session's stable `local_id`, surface a
        // `PermissionRequest` to clients, then block this connection until the
        // human's decision arrives (resolved by the driver's
        // `PermissionResponse` handler) or the bounded wait expires. The hook
        // long-polls the same connection, so the decision we write back is what
        // it returns to Claude Code — no attach + keystroke in the common case.
        if let Some(req) = parse_perm_request(line, &session_map) {
            record_hook(&hook_log, &req.local_id, "perm-request");
            // The hook writes nothing more, so the next read ends when its process does: Claude ends
            // it with the turn, or with the subagent, that asked.
            let gone = async move { while matches!(lines.next_line().await, Ok(Some(_))) {} };
            let decision =
                wait_for_perm_decision(req, gone, &events, &pending_perm_hooks, &session_map).await;
            let _ = write_half.write_all(decision.as_bytes()).await;
            let _ = write_half.write_all(b"\n").await;
            let _ = write_half.flush().await;
            // One request per connection; the hook closes after reading.
            return Ok(());
        }
        // A `Stop` hook delivery: the harness itself reporting the turn over.
        // It resolves the CctuiAgent follow, which otherwise has to infer the
        // turn end from the transcript tail, and reaches clients so the webui
        // idles now instead of on the next status poll.
        if let Some(local_id) = parse_session_start(line, &session_map) {
            record_hook(&hook_log, &local_id, "session_start");
            continue;
        }
        if let Some(local_id) = parse_turn_end(line, &session_map) {
            record_hook(&hook_log, &local_id, "turn_end");
            crate::adapters::turn_end::emit(&events, &local_id).await;
            continue;
        }
        let Some(evt) = hook_line_to_event(line, &session_map) else {
            continue;
        };
        // Remember the delivery for diagnose ("last hook event: type, age").
        match &evt {
            AdapterEvent::AskQuestion { local_id, .. } => record_hook(&hook_log, local_id, "ask"),
            AdapterEvent::AskResolved { local_id } => record_hook(&hook_log, local_id, "resolved"),
            AdapterEvent::PlanRequest { local_id, .. } => record_hook(&hook_log, local_id, "plan"),
            AdapterEvent::PlanResolved { local_id } => {
                record_hook(&hook_log, local_id, "plan_resolved");
            }
            _ => {}
        }
        // Track which sessions have the ask form up, keeping the
        // questions payload so the driver's reply path can answer the form
        // natively via keystrokes or dismiss it before injecting text.
        if let Ok(mut map) = pending_asks.lock() {
            match &evt {
                AdapterEvent::AskQuestion { local_id, questions, .. } => {
                    map.insert(local_id.clone(), questions.clone());
                }
                // A plan-approval prompt is a single-select form too:
                // store a synthetic single question whose options are the known
                // ExitPlanMode continuations so the reply path answers picks
                // 1 and 2 via `ask_keystrokes`; 3 closes the dialog. Option 4 ("Tell Claude what
                // to change") is free-text and takes the dismiss-then-reply
                // fallback like any free-text ask answer.
                AdapterEvent::PlanRequest { local_id, .. } => {
                    map.insert(local_id.clone(), Some(plan_form_questions()));
                }
                // Either form being resolved clears its pending entry.
                AdapterEvent::AskResolved { local_id }
                | AdapterEvent::PlanResolved { local_id } => {
                    map.remove(local_id);
                }
                _ => {}
            }
        }
        if events.send(evt).await.is_err() {
            break;
        }
    }
    Ok(())
}

/// The row "No, keep planning" of [`plan_form_questions`].
const PLAN_KEEP_PLANNING: usize = 2;

/// The synthetic single-select `questions` payload for an `ExitPlanMode`
/// plan-approval prompt. The option set/order mirrors the CLI's PTY
/// prompt (verified against the claude 2.x plan-mode form); it is hardcoded
/// because the labels are rendered by the CLI, not carried in `tool_input`.
/// Stored in `pending_asks` so the reply path can answer the dialog itself.
fn plan_form_questions() -> serde_json::Value {
    serde_json::json!([{
        "question": "Ready to code?",
        "options": [
            { "label": "Yes, and auto-accept edits" },
            { "label": "Yes, and manually approve edits" },
            { "label": "No, keep planning" },
            { "label": "Tell Claude what to change" }
        ]
    }])
}

/// The stable `local_id` of claude's live `session_id`, or that id itself before
/// the driver has pinned the session.
fn resolve_local_id(session_id: &str, session_map: &SessionMap) -> String {
    session_map
        .lock()
        .ok()
        .and_then(|m| m.get(session_id).cloned())
        .unwrap_or_else(|| session_id.to_owned())
}

/// Parse one hook line and resolve it to an `AdapterEvent`. The hook reports
/// claude's live `session_id`; we map it to the stable `local_id` (falling
/// back to the `session_id` itself before the driver has pinned the session).
fn hook_line_to_event(line: &str, session_map: &SessionMap) -> Option<AdapterEvent> {
    let v: serde_json::Value = serde_json::from_str(line)
        .map_err(|err| tracing::warn!(%err, ?line, "ignoring malformed ask-hook line"))
        .ok()?;
    let session_id = v.get("session_id").and_then(|s| s.as_str())?;
    let local_id = resolve_local_id(session_id, session_map);
    match v.get("kind").and_then(|k| k.as_str()) {
        Some("ask") => {
            let question =
                v.get("question").and_then(|q| q.as_str()).unwrap_or_default().to_owned();
            // Pass the structured `questions` array through so the
            // webui renders interactive option cards live. `null`/absent →
            // `None`, leaving clients to fall back to the text form.
            let questions = v.get("questions").filter(|q| !q.is_null()).cloned();
            // The assistant prose preceding the question in the same turn, read
            // from the transcript by the `ask-hook` subcommand so the live card
            // carries its context. Absent/empty → `None`.
            let preamble = v
                .get("preamble")
                .and_then(|p| p.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            Some(AdapterEvent::AskQuestion {
                local_id,
                question,
                questions,
                preamble,
                prompt_id: None,
            })
        }
        Some("resolved") => Some(AdapterEvent::AskResolved { local_id }),
        Some("plan") => {
            // ExitPlanMode plan-approval prompt. `plan` is the plan
            // markdown; `preamble` the prose before the tool call, same shape
            // as the ask path.
            let plan = v.get("plan").and_then(|p| p.as_str()).unwrap_or_default().to_owned();
            let preamble = v
                .get("preamble")
                .and_then(|p| p.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            Some(AdapterEvent::PlanRequest { local_id, plan, preamble, prompt_id: None })
        }
        Some("plan_resolved") => Some(AdapterEvent::PlanResolved { local_id }),
        other => {
            tracing::warn!(?other, "ignoring ask-hook line with unknown kind");
            None
        }
    }
}

/// The stable `local_id` of a `kind:"turn_end"` hook line, or `None` for any
/// other line shape.
fn parse_turn_end(line: &str, session_map: &SessionMap) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("kind").and_then(|k| k.as_str()) != Some("turn_end") {
        return None;
    }
    let session_id = v.get("session_id").and_then(|s| s.as_str())?;
    Some(resolve_local_id(session_id, session_map))
}

/// The `local_id` a `kind:"session_start"` canary ping belongs to. The worker's
/// `CCTUI_SESSION_ID` wins: the Claude Code session id rotates on `/clear` and
/// may not be pinned yet. The raw session id is pinged as well so a watch keyed
/// on it still matches.
fn parse_session_start(line: &str, session_map: &SessionMap) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("kind").and_then(|k| k.as_str()) != Some("session_start") {
        return None;
    }
    let session_id = v.get("session_id").and_then(|s| s.as_str())?;
    canary::ping(session_id);
    let cctui = v.get("cctui_session").and_then(|s| s.as_str()).filter(|s| !s.is_empty());
    Some(cctui.map_or_else(|| resolve_local_id(session_id, session_map), str::to_owned))
}

/// A tool-permission hook delivery awaiting a decision.
struct PermRequest {
    /// Stable session id the request belongs to (resolved through `SessionMap`).
    local_id: String,
    /// Correlation id of this hook process, or minted for its connection; echoed in the
    /// `PermissionRequest` so a decision from any surface routes back here.
    request_id: String,
    /// The id is not the hook's own, so an older card of its question may be open under another.
    renamed: bool,
    /// The tool Claude Code is about to run (`tool_name`), e.g. `Bash`.
    tool: String,
    /// The tool's input payload, surfaced to clients so they can show what
    /// would run before approving.
    input: serde_json::Value,
    dialog: bool,
}

/// Parse a `kind:"perm-request"` hook line into a [`PermRequest`], resolving the
/// live `session_id` to the stable `local_id` via the shared map. Returns
/// `None` for any other line shape so the caller falls through to the existing
/// ask/resolved event path.
fn parse_perm_request(line: &str, session_map: &SessionMap) -> Option<PermRequest> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("kind").and_then(|k| k.as_str()) != Some("perm-request") {
        return None;
    }
    let session_id = v.get("session_id").and_then(|s| s.as_str())?;
    let local_id = resolve_local_id(session_id, session_map);
    // A hook of an older version names its process number, which another one gets later.
    let own =
        v.get("hook_id").and_then(|s| s.as_str()).filter(|id| uuid::Uuid::parse_str(id).is_ok());
    let renamed = own.is_none();
    let request_id = own.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let tool = v.get("tool").and_then(|s| s.as_str()).unwrap_or_default().to_owned();
    let input = v.get("input").cloned().unwrap_or(serde_json::Value::Null);
    let dialog = v.get("dialog").and_then(serde_json::Value::as_bool) == Some(true);
    Some(PermRequest { local_id, request_id, renamed, tool, input, dialog })
}

/// Surface a `PermissionRequest`, register the pending hook decision, then park
/// until the human answers (driver's `PermissionResponse`) or the bounded wait
/// expires. Returns the JSON line the hook writes to stdout as Claude Code's
/// `PreToolUse` decision: `allow`/`deny` on a human answer, or `defer` on
/// timeout so the normal prompt renders and the keystroke fallback applies.
/// `gone` ends the wait early.
async fn wait_for_perm_decision(
    mut req: PermRequest,
    gone: impl Future<Output = ()> + Send,
    events: &tokio::sync::mpsc::Sender<AdapterEvent>,
    pending_perm_hooks: &PendingPermHooks,
    session_map: &SessionMap,
) -> String {
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    let permit = events.reserve().await;
    // Register before emitting so a fast decision can't race past an empty map.
    if let Ok(mut map) = pending_perm_hooks.lock() {
        if map.keys().any(|(_, id)| *id == req.request_id) {
            req.request_id = uuid::Uuid::new_v4().to_string();
            req.renamed = true;
        }
        let asked = Asked::new(&req.tool, &req.input);
        let key = (req.local_id.clone(), req.request_id.clone());
        map.insert(key, ParkedHook { decision: tx, asked, dialog: req.dialog });
        // The old card closes first. Not for a hook with its own id: another one of its session may
        // still be on its way back, and would lose its card.
        // Sent under the lock: no question may overtake a list it is missing from.
        if req.renamed
            && let Ok(permit) = permit
        {
            let request_ids = map.keys().map(|(_, id)| id.clone()).collect();
            permit.send(AdapterEvent::HookAsks { local_id: req.local_id.clone(), request_ids });
        }
    }
    let _ = events
        .send(AdapterEvent::PermissionRequest {
            local_id: req.local_id.clone(),
            request_id: req.request_id.clone(),
            tool: req.tool.clone(),
            input: req.input,
            options: Vec::new(),
        })
        .await;

    let outcome = tokio::select! {
        biased;
        decided = tokio::time::timeout(PERM_HOOK_WAIT, rx) => decided.ok().and_then(Result::ok),
        () = gone => None,
    };
    // Always clear our slot: on timeout the sender is dropped here; on a
    // delivered decision the driver already removed it.
    let mut local_id = req.local_id.clone();
    if let Ok(mut map) = pending_perm_hooks.lock() {
        map.remove(&(req.local_id.clone(), req.request_id.clone()));
        // The driver may have found out whose conversation it is since, and moved the question there.
        local_id = resolve_local_id(&req.local_id, session_map);
        map.remove(&(local_id.clone(), req.request_id.clone()));
    }
    // Tell clients the inline prompt is no longer pending regardless of outcome.
    let _ = events
        .send(AdapterEvent::PermissionResolved { local_id, request_id: req.request_id.clone() })
        .await;

    if req.dialog {
        tracing::info!(
            local_id = %req.local_id,
            request_id = %req.request_id,
            tool = %req.tool,
            allow = ?outcome,
            "resolved PermissionRequest hook",
        );
        return dialog_decision(outcome).to_string();
    }
    let mut decision = json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse" } });
    let output = &mut decision["hookSpecificOutput"];
    match outcome {
        Some(true) => {
            output["permissionDecision"] = json!("allow");
            output["permissionDecisionReason"] = json!("Approved from cctui.");
        }
        Some(false) => {
            output["permissionDecision"] = json!("deny");
            output["permissionDecisionReason"] = json!("Denied from cctui.");
        }
        // Sender dropped or wait timed out: defer to
        // the normal permission flow so the keystroke fallback can answer.
        None => output["permissionDecision"] = json!("defer"),
    }
    tracing::info!(
        local_id = %req.local_id,
        request_id = %req.request_id,
        tool = %req.tool,
        decision = %decision["hookSpecificOutput"]["permissionDecision"],
        "resolved PreToolUse permission hook",
    );
    decision.to_string()
}

/// The answer of a `PermissionRequest` hook; `null` leaves the dialog to the person before it.
fn dialog_decision(allow: Option<bool>) -> serde_json::Value {
    let decision = match allow {
        Some(true) => json!({ "behavior": "allow" }),
        Some(false) => json!({ "behavior": "deny", "message": "Denied from cctui." }),
        None => return serde_json::Value::Null,
    };
    json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } })
}

pub(crate) fn resolve_legacy_socket_path(config: &serde_json::Value) -> PathBuf {
    if let Some(p) = config.get("socket_path").and_then(|v| v.as_str()) {
        return PathBuf::from(p);
    }
    if let Ok(p) = std::env::var("CCTUI_DAEMON_SOCK") {
        return PathBuf::from(p);
    }
    crate::runtime::socket_path("cctui-daemon.sock")
}

pub struct ClaudeCodeFactory;

impl AdapterFactory for ClaudeCodeFactory {
    fn id(&self) -> &'static str {
        "claude-code"
    }
    fn build(&self, _config: serde_json::Value) -> Box<dyn Adapter> {
        Box::new(ClaudeCodeAdapter)
    }
    /// Only the `claude daemon` path owns a PTY to relay.
    fn pty_watch(&self, config: &serde_json::Value) -> bool {
        Mode::from_config(config) == Mode::Bg
    }

    fn interrupts(&self, config: &serde_json::Value) -> bool {
        matches!(Mode::from_config(config), Mode::Bg | Mode::Sdk)
    }

    fn binary(&self, config: &serde_json::Value) -> Option<crate::adapter_runtime::BinarySpec> {
        Some(crate::adapter_runtime::BinarySpec {
            bin: control::DriverConfig::from_value(config).claude_bin,
            config_key: "claude_bin",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> std::future::Pending<()> {
        std::future::pending()
    }

    #[test]
    fn flag_via_config_mode() {
        let v = serde_json::json!({"mode": "claude-daemon"});
        assert_eq!(Mode::from_config(&v), Mode::Bg);
    }

    #[test]
    fn flag_via_config_mode_other_value() {
        assert_eq!(Mode::from_config(&serde_json::json!({"mode": "legacy"})), Mode::Legacy);
    }

    #[test]
    fn hook_line_plan_maps_to_plan_request() {
        // an ExitPlanMode plan hook line carries the plan markdown +
        // optional preamble and maps to PlanRequest.
        let map: SessionMap = Arc::default();
        let line = r##"{"kind":"plan","session_id":"s1","plan":"# Plan\n- step one","preamble":"Here is my plan."}"##;
        match hook_line_to_event(line, &map) {
            Some(AdapterEvent::PlanRequest { local_id, plan, preamble, .. }) => {
                assert_eq!(local_id, "s1");
                assert_eq!(plan, "# Plan\n- step one");
                assert_eq!(preamble.as_deref(), Some("Here is my plan."));
            }
            other => panic!("expected PlanRequest, got {other:?}"),
        }
    }

    #[test]
    fn hook_line_plan_blank_preamble_is_none() {
        let map: SessionMap = Arc::default();
        let line = r#"{"kind":"plan","session_id":"s1","plan":"do it","preamble":"   "}"#;
        match hook_line_to_event(line, &map) {
            Some(AdapterEvent::PlanRequest { preamble, .. }) => assert_eq!(preamble, None),
            other => panic!("expected PlanRequest, got {other:?}"),
        }
    }

    #[test]
    fn hook_line_plan_resolved_maps_to_plan_resolved() {
        let map: SessionMap = Arc::default();
        let line = r#"{"kind":"plan_resolved","session_id":"s1"}"#;
        match hook_line_to_event(line, &map) {
            Some(AdapterEvent::PlanResolved { local_id }) => assert_eq!(local_id, "s1"),
            other => panic!("expected PlanResolved, got {other:?}"),
        }
    }

    #[test]
    fn plan_form_questions_is_single_select_with_four_options() {
        // The synthetic plan form must be a lone single-select question (no
        // multiSelect) so `ask_keystrokes` answers a digit pick natively
        // without a review screen.
        let qs = plan_form_questions();
        let arr = qs.as_array().expect("array");
        assert_eq!(arr.len(), 1, "exactly one synthetic question");
        assert_eq!(arr[0]["options"].as_array().unwrap().len(), 4);
        assert!(arr[0].get("multiSelect").is_none(), "single-select");
    }

    #[test]
    fn ask_hook_line_carries_structured_questions() {
        // the hook forwards the raw `questions` array so the webui can
        // render the interactive form live, not just the flattened text.
        let map: SessionMap = Arc::default();
        let line = r#"{"kind":"ask","session_id":"s1","question":"Color: pick","questions":[{"question":"Color?","options":[{"label":"Red"}]}]}"#;
        match hook_line_to_event(line, &map) {
            Some(AdapterEvent::AskQuestion { local_id, question, questions, .. }) => {
                assert_eq!(local_id, "s1");
                assert_eq!(question, "Color: pick");
                let qs = questions.expect("structured questions present");
                assert_eq!(qs[0]["question"], "Color?");
                assert_eq!(qs[0]["options"][0]["label"], "Red");
            }
            other => panic!("expected AskQuestion with questions, got {other:?}"),
        }
    }

    #[test]
    fn ask_hook_line_carries_preamble() {
        // the hook forwards the assistant prose preceding the question
        // (read from the transcript) so the live card isn't answered blind.
        let map: SessionMap = Arc::default();
        let line = r#"{"kind":"ask","session_id":"s1","question":"Pick","preamble":"Here is the analysis."}"#;
        match hook_line_to_event(line, &map) {
            Some(AdapterEvent::AskQuestion { preamble, .. }) => {
                assert_eq!(preamble.as_deref(), Some("Here is the analysis."));
            }
            other => panic!("expected AskQuestion with preamble, got {other:?}"),
        }
        // Blank/absent preamble → None so clients render the question alone.
        let blank = r#"{"kind":"ask","session_id":"s1","question":"Pick","preamble":"   "}"#;
        match hook_line_to_event(blank, &map) {
            Some(AdapterEvent::AskQuestion { preamble, .. }) => assert!(preamble.is_none()),
            other => panic!("expected AskQuestion, got {other:?}"),
        }
    }

    #[test]
    fn parse_perm_request_resolves_local_id_and_fields() {
        // a perm-request line is recognised, the live session_id is
        // mapped to the stable local_id, and tool and input flow through.
        let map: SessionMap = Arc::default();
        map.lock().unwrap().insert("sess-live".into(), "local-42".into());
        let line = r#"{"kind":"perm-request","session_id":"sess-live","hook_id":"sess-live-77","tool":"Bash","input":{"command":"ls"}}"#;
        let req = parse_perm_request(line, &map).expect("perm-request parsed");
        assert_eq!(req.local_id, "local-42");
        assert!(uuid::Uuid::parse_str(&req.request_id).is_ok());
        assert_eq!(req.tool, "Bash");
        assert_eq!(req.input["command"], "ls");
    }

    #[test]
    fn parse_turn_end_resolves_the_local_id_and_ignores_other_kinds() {
        let map: SessionMap = Arc::default();
        map.lock().unwrap().insert("sess-live".into(), "local-42".into());
        let line = r#"{"kind":"turn_end","session_id":"sess-live"}"#;
        assert_eq!(parse_turn_end(line, &map).as_deref(), Some("local-42"));
        // Before the driver pinned the session, the live id stands in.
        let unmapped = r#"{"kind":"turn_end","session_id":"sess-new"}"#;
        assert_eq!(parse_turn_end(unmapped, &map).as_deref(), Some("sess-new"));
        assert!(parse_turn_end(r#"{"kind":"ask","session_id":"s"}"#, &map).is_none());
        assert!(parse_turn_end(r#"{"kind":"turn_end"}"#, &map).is_none());
        assert!(parse_turn_end("not json", &map).is_none());
    }

    #[test]
    fn parse_session_start_prefers_the_cctui_session_and_ignores_other_kinds() {
        let map: SessionMap = Arc::default();
        map.lock().unwrap().insert("sess-live".into(), "local-42".into());
        let tagged =
            r#"{"kind":"session_start","session_id":"sess-rotated","cctui_session":"local-7"}"#;
        assert_eq!(parse_session_start(tagged, &map).as_deref(), Some("local-7"));
        let mapped = r#"{"kind":"session_start","session_id":"sess-live"}"#;
        assert_eq!(parse_session_start(mapped, &map).as_deref(), Some("local-42"));
        let blank = r#"{"kind":"session_start","session_id":"sess-new","cctui_session":""}"#;
        assert_eq!(parse_session_start(blank, &map).as_deref(), Some("sess-new"));
        assert!(parse_session_start(r#"{"kind":"turn_end","session_id":"s"}"#, &map).is_none());
        assert!(parse_session_start("not json", &map).is_none());
    }

    #[test]
    fn parse_perm_request_ignores_other_kinds() {
        let map: SessionMap = Arc::default();
        assert!(parse_perm_request(r#"{"kind":"ask","session_id":"s"}"#, &map).is_none());
        assert!(parse_perm_request(r#"{"kind":"resolved","session_id":"s"}"#, &map).is_none());
        assert!(parse_perm_request("not json", &map).is_none());
    }

    #[test]
    fn parse_perm_request_falls_back_to_session_id_when_unmapped() {
        // Before the driver has pinned the session, the live session_id is used
        // as the local_id and this hook gets a fresh request identity.
        let map: SessionMap = Arc::default();
        let line = r#"{"kind":"perm-request","session_id":"sX","tool":"Write"}"#;
        let req = parse_perm_request(line, &map).expect("parsed");
        assert_eq!(req.local_id, "sX");
        assert!(uuid::Uuid::parse_str(&req.request_id).is_ok());
        assert_eq!(req.tool, "Write");
    }

    /// The one card of a question outlives a restart of the daemon, and so does its notice.
    #[test]
    fn a_hook_that_connects_again_keeps_its_own_id() {
        let own = uuid::Uuid::new_v4().to_string();
        let line =
            json!({ "kind": "perm-request", "session_id": "s", "hook_id": own, "tool": "Bash" });
        for _ in 0..2 {
            let req = parse_perm_request(&line.to_string(), &Arc::default()).unwrap();
            assert_eq!(req.request_id, own);
        }
    }

    #[tokio::test]
    async fn an_id_that_still_waits_is_given_to_no_second_question() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let hooks: PendingPermHooks = Arc::default();
        let mut ids = Vec::new();
        for local_id in ["L1", "L2"] {
            let req = PermRequest {
                local_id: local_id.into(),
                request_id: "same".into(),
                renamed: false,
                tool: "Bash".into(),
                input: json!({}),
                dialog: false,
            };
            let (waiting, tx) = (hooks.clone(), tx.clone());
            tokio::spawn(async move {
                wait_for_perm_decision(req, never(), &tx, &waiting, &Arc::default()).await
            });
            let Some(AdapterEvent::PermissionRequest { request_id, .. }) =
                past_the_list(&mut rx).await
            else {
                panic!("no question of {local_id}");
            };
            assert!(hooks.lock().unwrap().contains_key(&(local_id.to_owned(), request_id.clone())));
            ids.push(request_id);
        }
        assert_eq!(ids[0], "same");
        assert_ne!(ids[1], "same");
    }

    /// Two calls that wait at once: the one that connects first must not close the card of the other,
    /// which comes back under its own id a moment later.
    #[tokio::test]
    async fn a_hook_with_its_own_id_sends_no_list_ahead() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let hooks: PendingPermHooks = Arc::default();
        for _ in 0..2 {
            let own = uuid::Uuid::new_v4().to_string();
            let line = json!({ "kind": "perm-request", "session_id": "s", "hook_id": own, "tool": "Read" });
            let req = parse_perm_request(&line.to_string(), &Arc::default()).unwrap();
            let (hooks, tx) = (hooks.clone(), tx.clone());
            tokio::spawn(async move {
                wait_for_perm_decision(req, never(), &tx, &hooks, &Arc::default()).await
            });
            match rx.recv().await {
                Some(AdapterEvent::PermissionRequest { request_id, .. }) => {
                    assert_eq!(request_id, own);
                }
                other => panic!("the question is not the first word: {other:?}"),
            }
        }
    }

    /// The next event but the list of waiting hooks that goes ahead of a question.
    async fn past_the_list(
        rx: &mut tokio::sync::mpsc::Receiver<AdapterEvent>,
    ) -> Option<AdapterEvent> {
        loop {
            match rx.recv().await {
                Some(AdapterEvent::HookAsks { .. }) => {}
                other => return other,
            }
        }
    }

    /// A hook that connects again after a restart asks under a new id: its old card has to go
    /// first, and the card of a call that still waits stays.
    #[tokio::test]
    async fn a_question_comes_after_the_list_of_those_that_still_wait() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let hooks: PendingPermHooks = Arc::default();
        for id in ["r1", "r2"] {
            let req = PermRequest {
                local_id: "L1".into(),
                request_id: id.into(),
                renamed: true,
                tool: "Bash".into(),
                input: json!({}),
                dialog: false,
            };
            let (hooks, tx) = (hooks.clone(), tx.clone());
            tokio::spawn(async move {
                wait_for_perm_decision(req, never(), &tx, &hooks, &Arc::default()).await
            });
            let Some(AdapterEvent::HookAsks { local_id, mut request_ids }) = rx.recv().await else {
                panic!("the question {id} came without the list");
            };
            request_ids.sort();
            assert_eq!(local_id, "L1");
            assert_eq!(request_ids, if id == "r1" { vec!["r1"] } else { vec!["r1", "r2"] });
            let Some(AdapterEvent::PermissionRequest { request_id, .. }) = rx.recv().await else {
                panic!("no question {id}");
            };
            assert_eq!(request_id, id);
        }
    }

    #[tokio::test]
    async fn wait_for_perm_decision_emits_request_then_returns_allow() {
        // A registered decision resolves the parked hook to an `allow` JSON line.
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let hooks: PendingPermHooks = Arc::default();
        let req = PermRequest {
            local_id: "L1".into(),
            request_id: "r1".into(),
            renamed: false,
            tool: "Bash".into(),
            input: json!({"command": "ls"}),
            dialog: false,
        };
        let hooks2 = hooks.clone();
        let join = tokio::spawn(async move {
            wait_for_perm_decision(req, never(), &tx, &hooks, &Arc::default()).await
        });
        // The PermissionRequest must be emitted before we answer.
        match past_the_list(&mut rx).await.expect("request event") {
            AdapterEvent::PermissionRequest { local_id, tool, .. } => {
                assert_eq!(local_id, "L1");
                assert_eq!(tool, "Bash");
            }
            other => panic!("expected PermissionRequest, got {other:?}"),
        }
        // Deliver the human decision the way the driver would.
        let sender =
            hooks2.lock().unwrap().remove(&("L1".to_owned(), "r1".to_owned())).expect("registered");
        sender.send(true).unwrap();
        let decision = join.await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&decision).unwrap();
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "allow");
        // A PermissionResolved follows so clients drop the inline card.
        assert!(matches!(rx.recv().await, Some(AdapterEvent::PermissionResolved { .. })));
    }

    /// Two prompts parked at once in one session (parallel tool calls) must
    /// each get their own decision, not the other one's.
    #[tokio::test]
    async fn concurrent_perm_hooks_in_one_session_resolve_independently() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let hooks: PendingPermHooks = Arc::default();
        let req = |id: &str| PermRequest {
            local_id: "L1".into(),
            request_id: id.into(),
            renamed: false,
            tool: "Bash".into(),
            input: json!({}),
            dialog: false,
        };
        let (h1, tx1) = (hooks.clone(), tx.clone());
        let first = tokio::spawn(async move {
            wait_for_perm_decision(req("r1"), never(), &tx1, &h1, &Arc::default()).await
        });
        let (h2, tx2) = (hooks.clone(), tx);
        let second = tokio::spawn(async move {
            wait_for_perm_decision(req("r2"), never(), &tx2, &h2, &Arc::default()).await
        });
        for _ in 0..2 {
            assert!(matches!(
                past_the_list(&mut rx).await,
                Some(AdapterEvent::PermissionRequest { .. })
            ));
        }
        assert_eq!(hooks.lock().unwrap().len(), 2, "the second prompt must not evict the first");

        let take = |id: &str| {
            hooks.lock().unwrap().remove(&("L1".to_owned(), id.to_owned())).expect("registered")
        };
        take("r2").send(true).unwrap();
        take("r1").send(false).unwrap();

        let decision = |line: String| -> String {
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            v["hookSpecificOutput"]["permissionDecision"].as_str().unwrap().to_owned()
        };
        assert_eq!(decision(first.await.unwrap()), "deny");
        assert_eq!(decision(second.await.unwrap()), "allow");
    }

    #[test]
    fn ask_hook_line_without_questions_is_none() {
        // A legacy/text-only delivery (no `questions`) still yields an event,
        // with `questions: None` so clients fall back to the text form.
        let map: SessionMap = Arc::default();
        let line = r#"{"kind":"ask","session_id":"s1","question":"hi"}"#;
        match hook_line_to_event(line, &map) {
            Some(AdapterEvent::AskQuestion { questions, preamble, .. }) => {
                assert!(questions.is_none());
                assert!(preamble.is_none());
            }
            other => panic!("expected AskQuestion, got {other:?}"),
        }
    }

    const PERM_ASK: &str = r#"{"kind":"perm-request","dialog":true,"session_id":"s1","hook_id":"h1","tool":"mcp__zz__other","input":{"say":"two"}}"#;
    const PERM: &str = r#"{"kind":"perm-request","session_id":"s1","hook_id":"h1","tool":"Bash","input":{"command":"ls"}}"#;

    /// A hook process that sent `line`, its card already up.
    async fn hook(
        line: &str,
    ) -> (
        tokio::net::UnixStream,
        PendingPermHooks,
        tokio::sync::mpsc::Receiver<AdapterEvent>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        use tokio::io::AsyncWriteExt as _;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let bus = HookBus::new(tx);
        let hooks = bus.pending_perm_hooks.clone();
        let (mut process, daemon) = tokio::net::UnixStream::pair().unwrap();
        process.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        let served = tokio::spawn(handle_hook_connection(daemon, bus));
        assert!(matches!(
            past_the_list(&mut rx).await,
            Some(AdapterEvent::PermissionRequest { .. })
        ));
        (process, hooks, rx, served)
    }

    fn parked(hooks: &PendingPermHooks) -> ParkedHook {
        let mut hooks = hooks.lock().unwrap();
        let key = hooks.keys().next().cloned().expect("parked");
        hooks.remove(&key).expect("parked")
    }

    async fn printed(process: &mut tokio::net::UnixStream) -> serde_json::Value {
        use tokio::io::AsyncReadExt as _;
        let mut said = String::new();
        process.read_to_string(&mut said).await.unwrap();
        serde_json::from_str(said.trim()).unwrap()
    }

    #[tokio::test]
    async fn a_dialog_hook_is_answered_in_its_own_format() {
        for (allow, want) in [
            (true, json!({ "behavior": "allow" })),
            (false, json!({ "behavior": "deny", "message": "Denied from cctui." })),
        ] {
            let (mut process, hooks, mut rx, _served) = hook(PERM_ASK).await;
            parked(&hooks).send(allow).unwrap();
            let want = json!({ "hookSpecificOutput": {
                "hookEventName": "PermissionRequest", "decision": want
            } });
            assert_eq!(printed(&mut process).await, want);
            assert!(matches!(rx.recv().await, Some(AdapterEvent::PermissionResolved { .. })));
        }
    }

    #[tokio::test]
    async fn a_dialog_answered_in_the_terminal_closes_the_card_and_answers_nothing() {
        let (mut process, hooks, mut rx, _served) = hook(PERM_ASK).await;
        drop(parked(&hooks));
        assert_eq!(printed(&mut process).await, serde_json::Value::Null);
        assert!(matches!(rx.recv().await, Some(AdapterEvent::PermissionResolved { .. })));
    }

    #[tokio::test]
    async fn the_end_of_a_hooks_process_closes_its_card_at_once() {
        for line in [PERM_ASK, PERM] {
            let (process, hooks, mut rx, served) = hook(line).await;
            drop(process);
            let bound = std::time::Duration::from_secs(2);
            let closed = tokio::time::timeout(bound, rx.recv()).await.expect("at once");
            assert!(matches!(closed, Some(AdapterEvent::PermissionResolved { .. })));
            // Its answer finds nobody.
            let _ = served.await.unwrap();
            assert!(hooks.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_question_asked_before_its_session_was_known_closes_the_sessions_card() {
        use tokio::io::AsyncWriteExt as _;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let bus = HookBus::new(tx);
        let map = bus.session_map.clone();
        let (mut process, daemon) = tokio::net::UnixStream::pair().unwrap();
        process.write_all(format!("{PERM}\n").as_bytes()).await.unwrap();
        let _served = tokio::spawn(handle_hook_connection(daemon, bus));
        assert!(matches!(
            past_the_list(&mut rx).await,
            Some(AdapterEvent::PermissionRequest { .. })
        ));
        map.lock().unwrap().insert("s1".into(), "L1".into());
        drop(process);
        match rx.recv().await {
            Some(AdapterEvent::PermissionResolved { local_id, .. }) => assert_eq!(local_id, "L1"),
            other => panic!("expected PermissionResolved, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_dialog_hook_that_nobody_answers_ends_without_an_answer() {
        let (mut process, hooks, mut rx, _served) = hook(PERM_ASK).await;
        assert_eq!(printed(&mut process).await, serde_json::Value::Null);
        assert!(matches!(rx.recv().await, Some(AdapterEvent::PermissionResolved { .. })));
        assert!(hooks.lock().unwrap().is_empty(), "the net may take over");
    }

    #[tokio::test]
    async fn a_pre_tool_use_hook_is_answered_as_ever() {
        let (mut process, hooks, _rx, _served) = hook(PERM).await;
        let hook = parked(&hooks);
        assert!(!hook.dialog);
        hook.send(true).unwrap();
        let said = printed(&mut process).await;
        assert_eq!(said["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(said["hookSpecificOutput"]["permissionDecision"], "allow");
    }
}
