//! Daemon side of the `CctuiAgent` and `CctuiUsage` tools.
//!
//! Listens on a local Unix socket for the `cctui-daemon mcp-agent` relay.
//! A call spawns a child through the server (the server owns the capability
//! decision — the daemon never grants anything itself), or, when it names a
//! `session_id`, sends a follow-up prompt into a child spawned earlier.
//! Both then follow the child via [`crate::childwatch`], streaming progress
//! frames to a proto≥2 relay while waiting and finishing with the child's
//! final message. Proto 1 relays (older, still attached to live sessions)
//! get the single final line only.
//!
//! A follow runs detached from the relay connection and is recorded in
//! [`crate::followledger`]: when the relay is gone (dropped, timed out, or the
//! daemon re-exec'd under it) the result is delivered to the parent as a turn,
//! and a call naming only the child's `session_id` reattaches to it.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use cctui_proto::api::context::{
    ContextMatch, ContextToolEntry, ContextToolRequest, ContextToolResponse,
};
use cctui_proto::api::outcome::{
    DeclareOutcomeRequest, DeclareOutcomeResult, OutcomeSource, OutcomeStatus,
};
use cctui_proto::api::presets::ScheduleToolRequest;
use cctui_proto::api::{
    AnswerChildRequest, ArchiveChildRequest, ArchiveChildResponse, DetachChildRequest,
    MessageChildRequest, PeerMessageRequest, RoomToolRequest, SpawnChildRequest, UserActionResult,
};
use cctui_proto::features::{Feature, FeatureSet};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::childwatch::{Assessment, WatchHandle, snippet};
use crate::client::ServerClient;

/// Cadence of progress frames to the relay while a child runs.
const PROGRESS_EVERY: Duration = Duration::from_secs(15);

/// A prompt open for this long is told to the parent; a person at the screen
/// answers sooner.
const PROMPT_GRACE: Duration = Duration::from_secs(10);

/// A child that has shown no sign of life at all by this point never reached
/// its first model call — waiting out `timeout_secs` only delays the failure.
const SILENT_CHILD_GRACE: Duration = Duration::from_secs(90);

/// How long a follow waits on a child that gives no sign any more. A follow
/// outlives the call that started it, so a child that finishes after its caller
/// stopped waiting still reaches the parent, however long it works or waits for
/// an answer.
const FOLLOW_CAP: Duration = Duration::from_hours(6);

/// Retries for a completion the parent's machine could not take yet: a few
/// close together, then slow ones for as long as the ledger keeps the result.
const DELIVERY_ATTEMPTS: u32 = 5;
const DELIVERY_RETRY: Duration = Duration::from_secs(30);
const DELIVERY_SLOW_RETRY: Duration = Duration::from_mins(5);
const DELIVERY_GIVE_UP: Duration = Duration::from_hours(24);

/// Under the server's own cap on a delivered turn; the full text stays one
/// reattach away.
const COMPLETION_MAX_BYTES: usize = 32 * 1024;

const NUDGE_PROMPT: &str =
    "continue — return your findings / final answer now, in full, and nothing else.";

/// Socket the session's MCP relay connects to. Kept beside the daemon's other
/// runtime state so a worker container with an unwritable `~/.config` still
/// finds a usable path.
#[must_use]
pub fn socket_path() -> PathBuf {
    crate::runtime::state_candidates("cctui-agent.sock")
        .into_iter()
        .next()
        .unwrap_or_else(|| std::env::temp_dir().join("cctui-agent.sock"))
}

#[derive(Debug)]
enum CallKind {
    Spawn(SpawnChildRequest),
    Message(MessageChildRequest),
    /// `CctuiAgent` with a child's `session_id` and no prompt: rejoin its
    /// follow, or return its last finished turn.
    Attach {
        session_id: String,
    },
    /// `CctuiUsage`: ask the server what limits apply to the calling session.
    /// Neither spawns nor follows anything, so it never touches the watch.
    Usage {
        model: Option<String>,
    },
    /// `CctuiAgentArchive`: archive a descendant and free its slot.
    ArchiveChild(ArchiveChildRequest),
    /// `CctuiAgentDetach`: a direct child becomes the user's own session.
    DetachChild(DetachChildRequest),
    /// `CctuiAgentAnswer`: a yes or no to a child's open permission prompt.
    AnswerChild(AnswerChildRequest),
    /// `CctuiPeers`: the sessions this one may address.
    Peers,
    /// `CctuiSend`: one message into a peer's turn queue. Unlike
    /// [`Self::Message`] it never follows the target — a peer is not a child and
    /// owes the caller no answer.
    SendPeer(PeerMessageRequest),
    /// `CctuiRoom`: post to, read or inspect a room this session is in.
    Room(RoomToolRequest),
    /// `CctuiHistory`: a bounded page of a peer's transcript. The peer is the
    /// `session_id` entry of `query`.
    PeerHistory {
        query: Vec<(&'static str, String)>,
    },
    /// `CctuiUserActionAdd` / `CctuiUserActionTick`: the body is forwarded to the
    /// server, which owns the list and answers with all of it.
    UserActionAdd(Value),
    UserActionTick(Value),
    Outcome(DeclareOutcomeRequest),
    /// `CctuiTimer`: `{delay_secs, prompt, tool_use_id}`, the id minted once per call.
    Timer(Value),
    Schedule(Box<ScheduleToolRequest>),
    Context(ContextToolRequest),
    /// `CctuiSpeak`: synthesize `text` into a voice note posted in the caller's
    /// own conversation.
    Speak(SpeakCall),
    /// The tool of a lent app asks for the id of its session, known only after it was started.
    WhoAmI {
        app: Option<String>,
    },
    /// The relay announcing that it answered `initialize`.
    RelayReady,
    /// The session's `SessionStart` hook holding the first turn until the relay
    /// is ready.
    RelayWait,
    PreviewOpen {
        port: u16,
    },
    PreviewClose {
        port: u16,
    },
}

/// `CctuiSpeak`, as the server takes it.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SpeakCall {
    pub text: String,
    pub voice: Option<String>,
    /// Also said in the user's live voice call, once it is quiet.
    pub when_quiet: bool,
    pub needs_user: bool,
    pub replaces: bool,
}

/// The switchable feature a call reaches; `None` is core. Agrees with
/// [`crate::mcp::tool_feature`] on the calls behind an MCP tool.
const fn call_feature(kind: &CallKind) -> Option<Feature> {
    match kind {
        CallKind::Spawn(_)
        | CallKind::Message(_)
        | CallKind::Attach { .. }
        | CallKind::ArchiveChild(_)
        | CallKind::DetachChild(_)
        | CallKind::AnswerChild(_) => Some(Feature::ChildSessions),
        CallKind::Peers
        | CallKind::SendPeer(_)
        | CallKind::Room(_)
        | CallKind::PeerHistory { .. } => Some(Feature::Rooms),
        CallKind::Context(_) => Some(Feature::Context),
        CallKind::Speak(_) => Some(Feature::Voice),
        CallKind::PreviewOpen { .. } | CallKind::PreviewClose { .. } => Some(Feature::Previews),
        CallKind::Timer(_) | CallKind::Schedule(_) => Some(Feature::Automation),
        CallKind::Usage { .. }
        | CallKind::UserActionAdd(_)
        | CallKind::UserActionTick(_)
        | CallKind::Outcome(_)
        | CallKind::RelayReady
        | CallKind::WhoAmI { .. }
        | CallKind::RelayWait => None,
    }
}

fn admit_call(kind: &CallKind, features: FeatureSet) -> Result<(), String> {
    call_feature(kind)
        .filter(|feature| !features.contains(*feature))
        .map_or(Ok(()), |feature| Err(format!("{feature} is switched off on this server")))
}

#[derive(Debug)]
struct Call {
    session_id: String,
    kind: CallKind,
    timeout: Duration,
    /// Relay protocol: ≥2 understands interim `progress` frames.
    proto: u64,
}

/// Where a caller finds a current model id. Concrete ids are never compiled in:
/// they go stale and steer every caller onto a superseded model.
const MODEL_ID_HINT: &str = "use your own model id (your environment names it) or one \
    CctuiUsage lists under per_model; an alias from the account's own catalog is also \
    accepted";

fn missing_model_error() -> String {
    format!(
        "model is required and was not given. CctuiAgent never falls back to the account \
         default: that silently spends a different budget than the caller intended, and a \
         whole fan-out can die on 429 minutes later without the cause being visible. Pass \
         model explicitly — {MODEL_ID_HINT}."
    )
}

fn parse_call(line: &str) -> Result<Call, String> {
    let v: Value = serde_json::from_str(line).map_err(|e| format!("malformed request: {e}"))?;
    let session_id = v
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or("request carries no session id")?
        .to_owned();
    let session_id = resolve_session_alias(&session_id);
    let args = v.get("args").cloned().unwrap_or_else(|| json!({}));
    let timeout = crate::mcp::resolve_timeout(v.get("timeout_secs").and_then(Value::as_u64));
    let proto = v.get("proto").and_then(Value::as_u64).unwrap_or(1);
    let kind = match v.get("kind").and_then(Value::as_str) {
        Some("usage") => CallKind::Usage { model: string_arg(&args, "model") },
        Some("archive_child") => match string_arg(&args, "session_id") {
            Some(session_id) => CallKind::ArchiveChild(ArchiveChildRequest { session_id }),
            None => return Err("session_id is required: the child to archive".to_owned()),
        },
        Some("detach_child") => match string_arg(&args, "session_id") {
            Some(session_id) => CallKind::DetachChild(DetachChildRequest { session_id }),
            None => return Err("session_id is required: the child to detach".to_owned()),
        },
        Some("answer_child") => parse_answer(&args)?,
        Some("whoami") => CallKind::WhoAmI { app: string_arg(&args, "app") },
        Some("peers") => CallKind::Peers,
        Some("speak") => parse_speak(&args)?,
        Some("send_peer") => parse_send_peer(&args)?,
        Some("room") => parse_room(&args)?,
        Some("peer_history") => parse_peer_history(&args)?,
        Some("user_action_add") => parse_user_action_add(&args),
        Some("user_action_tick") => parse_user_action_tick(&args)?,
        Some("outcome") => parse_outcome(&args)?,
        Some("timer") => parse_timer(&args)?,
        Some("schedule") => parse_schedule(&args)?,
        Some("context") => parse_context(&args)?,
        Some("relay_ready") => CallKind::RelayReady,
        Some("relay_wait") => CallKind::RelayWait,
        Some(kind @ ("preview_open" | "preview_close")) => {
            let port = args
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
                .ok_or("port is required")?;
            crate::preview::validate_port(port)?;
            if kind == "preview_open" {
                CallKind::PreviewOpen { port }
            } else {
                CallKind::PreviewClose { port }
            }
        }
        Some("spawn_agent") => parse_spawn_agent(&args)?,
        _ => return Err("unsupported request kind".to_owned()),
    };
    Ok(Call { session_id, kind, timeout, proto })
}

fn parse_answer(args: &Value) -> Result<CallKind, String> {
    let (Some(session_id), Some(request_id)) =
        (string_arg(args, "session_id"), string_arg(args, "request_id"))
    else {
        return Err("session_id and request_id are required: the child and its prompt".to_owned());
    };
    let Some(allow) = args.get("allow").and_then(Value::as_bool) else {
        return Err("allow is required: true or false".to_owned());
    };
    Ok(CallKind::AnswerChild(AnswerChildRequest { session_id, request_id, allow }))
}

fn parse_send_peer(args: &Value) -> Result<CallKind, String> {
    let Some(target) = string_arg(args, "session_id") else {
        return Err("session_id is required: the peer to send to".to_owned());
    };
    let message = args.get("message").and_then(Value::as_str).unwrap_or("").trim().to_owned();
    if message.is_empty() {
        return Err("message is required".to_owned());
    }
    Ok(CallKind::SendPeer(PeerMessageRequest { session_id: target, message }))
}

fn parse_room(args: &Value) -> Result<CallKind, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| !a.is_empty())
        .ok_or("action is required: \"post\", \"peek\" or \"members\"")?;
    let message = string_arg(args, "message");
    if action == "post" && message.is_none() {
        return Err("message is required to post to a room".to_owned());
    }
    Ok(CallKind::Room(RoomToolRequest { action, room_id: string_arg(args, "room_id"), message }))
}

fn parse_peer_history(args: &Value) -> Result<CallKind, String> {
    let Some(target) = string_arg(args, "session_id") else {
        return Err("session_id is required: the peer whose history to read".to_owned());
    };
    let mut query: Vec<(&'static str, String)> = vec![("session_id", target)];
    for key in ["after", "before", "limit"] {
        if let Some(n) = args.get(key).and_then(Value::as_i64) {
            query.push((key, n.to_string()));
        }
    }
    if let Some(roles) = roles_arg(args) {
        query.push(("roles", roles));
    }
    if let Some(format) = string_arg(args, "format") {
        query.push(("format", format.to_ascii_lowercase()));
    }
    if args.get("thread").and_then(Value::as_bool) == Some(true) {
        query.push(("thread", "1".to_owned()));
        if let Some(cursor) = string_arg(args, "cursor") {
            query.push(("cursor", cursor));
        }
    }
    Ok(CallKind::PeerHistory { query })
}

/// The options in the shape the server takes; a bare string is a label. What it
/// refuses comes back to the model with the reason.
fn options_of(all: &[Value]) -> Vec<Value> {
    let option = |o: &Value| {
        json!({
            "label": o.as_str().or_else(|| o.get("label")?.as_str()).unwrap_or_default(),
            "description": string_arg(o, "description"),
            "recommended": o.get("recommended").and_then(Value::as_bool).unwrap_or(false),
        })
    };
    all.iter().map(option).collect()
}

fn parse_user_action_add(args: &Value) -> CallKind {
    CallKind::UserActionAdd(json!({
        "title": args.get("title").and_then(Value::as_str).unwrap_or("").trim(),
        "detail": string_arg(args, "detail"),
        "kind": match string_arg(args, "kind").as_deref() {
            Some("input") => "input",
            Some("decision") => "decision",
            _ => "action",
        },
        "blocking": args.get("blocking").and_then(Value::as_bool).unwrap_or(false),
        "options": args.get("options").and_then(Value::as_array).map(|all| options_of(all)).unwrap_or_default(),
        "multi": args.get("multi").and_then(Value::as_bool).unwrap_or(false),
    }))
}

fn parse_user_action_tick(args: &Value) -> Result<CallKind, String> {
    let id = string_arg(args, "id").ok_or("id is required")?;
    let status = match string_arg(args, "status").as_deref() {
        Some("done") => "done",
        Some("dropped") => "dropped",
        other => {
            return Err(format!(
                "status must be \"done\" or \"dropped\", got {}",
                other.unwrap_or("nothing"),
            ));
        }
    };
    Ok(CallKind::UserActionTick(json!({
        "id": id,
        "status": status,
        "note": string_arg(args, "note"),
    })))
}

fn parse_outcome(args: &Value) -> Result<CallKind, String> {
    let status = match string_arg(args, "status").as_deref() {
        Some("result") => OutcomeStatus::Result,
        Some("needs_input") => OutcomeStatus::NeedsInput,
        Some("failed") => OutcomeStatus::Failed,
        other => {
            return Err(format!(
                "status must be \"result\", \"needs_input\" or \"failed\", got {}",
                other.unwrap_or("nothing"),
            ));
        }
    };
    let evidence = args
        .get("evidence")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    DeclareOutcomeRequest {
        status,
        headline: args.get("headline").and_then(Value::as_str).unwrap_or("").to_owned(),
        body: string_arg(args, "body"),
        evidence,
        source: OutcomeSource::Tool,
    }
    .normalized()
    .map(CallKind::Outcome)
}

fn parse_timer(args: &Value) -> Result<CallKind, String> {
    let delay_secs = args
        .get("delay_secs")
        .and_then(Value::as_u64)
        .and_then(|d| u32::try_from(d).ok())
        .ok_or("delay_secs is required: whole seconds until the wake")?;
    let prompt = string_arg(args, "prompt").ok_or("prompt is required: what to wake up to")?;
    Ok(CallKind::Timer(json!({
        "delay_secs": delay_secs,
        "prompt": prompt,
        "tool_use_id": uuid::Uuid::new_v4().to_string(),
    })))
}

/// Nothing is left out in silence: a schedule with a field missing would run for
/// weeks in the wrong place.
fn parse_schedule(args: &Value) -> Result<CallKind, String> {
    let blank = |v: &Value| v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty());
    let given: serde_json::Map<String, Value> = args
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !blank(v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut req: ScheduleToolRequest = serde_json::from_value(Value::Object(given))
        .map_err(|e| format!("CctuiSchedule was not called: {e}"))?;
    req.action = req.action.trim().to_ascii_lowercase();
    req.adapter = req.adapter.as_deref().map(normalize_adapter);
    Ok(CallKind::Schedule(Box::new(req)))
}

fn parse_spawn_agent(args: &Value) -> Result<CallKind, String> {
    let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("").to_owned();
    let child = string_arg(args, "session_id");
    let detached = args.get("detached").and_then(Value::as_bool).unwrap_or(false);
    if detached && child.is_some() {
        return Err("detached applies to a new session only. To let go of a child you already \
                    have, use CctuiAgentDetach."
            .to_owned());
    }
    if child.is_some() && string_arg(args, "room").is_some() {
        return Err("room applies to a new session only: a person puts a running one into a room"
            .to_owned());
    }
    if prompt.trim().is_empty() {
        return child
            .map(|session_id| CallKind::Attach { session_id })
            .ok_or_else(|| "prompt is required".to_owned());
    }
    if let Some(child) = child {
        return Ok(CallKind::Message(MessageChildRequest {
            session_id: child,
            prompt,
            call_id: Some(uuid::Uuid::new_v4()),
        }));
    }
    let adapter = normalize_adapter(args.get("adapter").and_then(Value::as_str).unwrap_or(""));
    let Some(model) = string_arg(args, "model") else {
        return Err(missing_model_error());
    };
    SpawnChildRequest::check_model_suffix(&model)?;
    let effort = string_arg(args, "effort")
        .map(|e| SpawnChildRequest::checked_effort(&adapter, &e))
        .transpose()?;
    let hook_rules = match args.get("hook_rules") {
        None | Some(Value::Null) => Vec::new(),
        Some(raw) => serde_json::from_value(raw.clone())
            .map_err(|e| format!("hook_rules must be a list of hook rules: {e}"))?,
    };
    Ok(CallKind::Spawn(SpawnChildRequest {
        adapter,
        prompt,
        model: Some(model),
        effort,
        agent_profile: string_arg(args, "agent_profile"),
        budget_usd: args.get("budget_usd").and_then(Value::as_f64),
        cwd: string_arg(args, "cwd"),
        permission_mode: string_arg(args, "permission_mode")
            .and_then(|m| serde_json::from_value(Value::String(m)).ok()),
        name: string_arg(args, "name"),
        hook_rules,
        detached,
        room: string_arg(args, "room"),
        call_id: Some(uuid::Uuid::new_v4()),
    }))
}

/// `roles` as the comma list the route expects, accepting either the array a
/// model usually sends or a pre-joined string.
fn roles_arg(args: &Value) -> Option<String> {
    let raw = args.get("roles")?;
    let joined = match raw {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .collect::<Vec<_>>()
            .join(","),
        Value::String(s) => s.trim().to_owned(),
        _ => return None,
    };
    (!joined.is_empty()).then_some(joined)
}

fn parse_speak(args: &Value) -> Result<CallKind, String> {
    let text = string_arg(args, "text").ok_or("text is required: what to say")?;
    let max = crate::mcp::SPEAK_MAX_CHARS;
    if text.chars().count() > max {
        return Err(format!("text is too long: at most {max} characters"));
    }
    let flag = |key: &str| args.get(key).and_then(Value::as_bool).unwrap_or(false);
    Ok(CallKind::Speak(SpeakCall {
        text,
        voice: string_arg(args, "voice"),
        when_quiet: flag("when_quiet"),
        needs_user: flag("needs_user"),
        replaces: flag("replaces"),
    }))
}

fn parse_context(args: &Value) -> Result<CallKind, String> {
    let action = string_arg(args, "action")
        .map(|a| a.to_ascii_lowercase())
        .ok_or("action is required: \"list\", \"show\", \"save\" or \"attach\"")?;
    let kind = string_arg(args, "kind").map(|k| k.to_ascii_lowercase());
    let name = string_arg(args, "name");
    let mut req = ContextToolRequest { action: action.clone(), ..ContextToolRequest::default() };
    match action.as_str() {
        "list" => req.kind = kind,
        "show" => {
            req.name = Some(name.ok_or("name is required to show an item")?);
            req.kind = Some(kind.unwrap_or_else(|| "memory".to_owned()));
        }
        "save" => {
            let kind = kind.filter(|k| k == "memory" || k == "rule");
            req.kind = Some(kind.ok_or("kind must be memory or rule")?);
            let name = name.ok_or("name is required to save an item")?;
            let mode = string_arg(args, "mode")
                .map_or_else(|| "create".to_owned(), |m| m.to_ascii_lowercase());
            if !["create", "replace", "append"].contains(&mode.as_str()) {
                return Err(format!(
                    "mode must be \"create\", \"replace\" or \"append\", got {mode}"
                ));
            }
            let body = args.get("body").and_then(Value::as_str).unwrap_or("");
            if body.trim().is_empty() {
                return Err("body is required to save an item".to_owned());
            }
            req.title =
                string_arg(args, "title").or_else(|| (mode == "create").then(|| name.clone()));
            req.body = Some(body.to_owned());
            req.match_ = args
                .get("match")
                .filter(|m| !m.is_null())
                .map(|m| serde_json::from_value::<ContextMatch>(m.clone()))
                .transpose()
                .map_err(|e| format!("match is malformed: {e}"))?;
            req.name = Some(name);
            req.mode = Some(mode);
        }
        "attach" => {
            let mut names: Vec<String> = Vec::new();
            for n in args.get("names").and_then(Value::as_array).into_iter().flatten() {
                let Some(n) = n.as_str().map(str::trim).filter(|n| !n.is_empty()) else {
                    continue;
                };
                if !names.iter().any(|seen| seen == n) {
                    names.push(n.to_owned());
                }
            }
            if names.is_empty() {
                return Err("names is required: the memories to attach".to_owned());
            }
            req.names = names;
        }
        other => {
            return Err(format!(
                "action must be \"list\", \"show\", \"save\" or \"attach\", got {other}"
            ));
        }
    }
    Ok(CallKind::Context(req))
}

fn string_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Accept the model-facing spellings of an adapter id and return the canonical
/// one. `claude_code`/`claude` are the ids a model is most likely to guess.
#[must_use]
pub fn normalize_adapter(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "claude" | "claude-code" => "claude-code".to_owned(),
        "codex" | "codex-cli" => "codex".to_owned(),
        "gemini" | "gemini-cli" => "gemini".to_owned(),
        other => other.to_owned(),
    }
}

const CHILD_OUTPUT_CAP: usize = 64 * 1024;

fn cap_child_output(text: &str) -> std::borrow::Cow<'_, str> {
    if text.len() <= CHILD_OUTPUT_CAP {
        return text.into();
    }
    let mut cut = CHILD_OUTPUT_CAP;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let elided = text.len() - cut;
    format!("{}\n\n… [child output truncated: {elided} bytes elided]", &text[..cut]).into()
}

fn reply_frame(outcome: &crate::childwatch::ChildOutcome) -> Value {
    let id_line = outcome
        .local_id
        .as_deref()
        .map(|id| format!("\n\n[child session id: {id} — pass it as session_id to follow up]"))
        .unwrap_or_default();
    let final_text = outcome.final_text.as_deref().map(cap_child_output);
    match (&outcome.error, final_text) {
        (Some(err), Some(text)) => json!({
            "ok": false,
            "error": format!("child agent failed: {err}\n\nlast output:\n{text}{id_line}"),
        }),
        (Some(err), None) => {
            json!({ "ok": false, "error": format!("child agent failed: {err}{id_line}") })
        }
        (None, Some(text)) => json!({ "ok": true, "result": format!("{text}{id_line}") }),
        (None, None) => json!({
            "ok": true,
            "result": format!("child agent finished without producing any output{id_line}"),
        }),
    }
}

/// Appended to every frame a call returns: the caller must be able to see the
/// model it got rather than the one it assumed.
fn dispatch_note(kind: &CallKind, timeout: Duration) -> String {
    match kind {
        CallKind::Spawn(req) => format!(
            "\n\n[spawned on model {}{} · adapter {} · {}]",
            req.model.as_deref().unwrap_or("<unset>"),
            effort_note(req),
            req.adapter,
            if req.detached {
                "asked for a detached session".to_owned()
            } else {
                format!("follow window {}s", timeout.as_secs())
            },
        ),
        CallKind::Message(req) => format!(
            "\n\n[follow-up to child {} · runs on the child's original model, `model` is ignored here · follow window {}s]",
            req.session_id,
            timeout.as_secs(),
        ),
        CallKind::Attach { session_id } => {
            format!("\n\n[reattached to child {session_id} · follow window {}s]", timeout.as_secs())
        }
        CallKind::WhoAmI { .. }
        | CallKind::Usage { .. }
        | CallKind::ArchiveChild(_)
        | CallKind::DetachChild(_)
        | CallKind::AnswerChild(_)
        | CallKind::Peers
        | CallKind::SendPeer(_)
        | CallKind::Room(_)
        | CallKind::PeerHistory { .. }
        | CallKind::UserActionAdd(_)
        | CallKind::UserActionTick(_)
        | CallKind::Outcome(_)
        | CallKind::Timer(_)
        | CallKind::Schedule(_)
        | CallKind::Context(_)
        | CallKind::Speak(_)
        | CallKind::RelayReady
        | CallKind::RelayWait
        | CallKind::PreviewOpen { .. }
        | CallKind::PreviewClose { .. } => String::new(),
    }
}

fn effort_note(req: &SpawnChildRequest) -> String {
    req.effort.as_deref().map(|e| format!(" · effort {e}")).unwrap_or_default()
}

fn spawned_progress(req: &SpawnChildRequest, child: &str) -> String {
    format!("spawned child session {child}{}", effort_note(req))
}

/// The roster as the compact lines a model reads before choosing a peer.
fn render_peers(v: &Value) -> String {
    let peers = v.get("peers").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    if peers.is_empty() {
        return "no addressable peers: this session has no parent, no children, no siblings and \
                no shared sessions"
            .to_owned();
    }
    let mut lines = vec![format!("{} addressable peer(s):", peers.len())];
    for p in peers {
        let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("?");
        let name = p.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty());
        if s("relation").starts_with("remote") {
            lines.push(format!(
                "- {} [{}] {} · on another cctui ({}) · {}",
                s("session_id"),
                s("relation"),
                name.unwrap_or("(unnamed)"),
                s("machine"),
                s("state"),
            ));
            continue;
        }
        lines.push(format!(
            "- {} [{}] {} · {} on {} · {}",
            s("session_id"),
            s("relation"),
            name.unwrap_or("(unnamed)"),
            s("adapter"),
            s("machine"),
            s("state"),
        ));
        if let Some(prompt) = p.get("waiting_on").and_then(Value::as_str) {
            lines.push(format!("  waits for an answer: {prompt}"));
        }
    }
    lines.join("\n")
}

/// A room reply, rendered per action. `post` confirms the reach so a model knows
/// how many agents it just interrupted; `peek` and `members` render the timeline
/// and the roster as lines.
fn render_sent(to: &str, relation: &str, status: &str) -> String {
    let head = match status {
        "queued" => format!(
            "queued for {to} ({relation}): the other cctui did not take it yet and it is retried \
             in the background."
        ),
        "awaiting_review" => format!(
            "held for {to} ({relation}): your owner reviews outbound messages on this link \
             before they leave."
        ),
        _ => format!("delivered to {to} ({relation})."),
    };
    format!(
        "{head} It arrives as a turn in that session; it will not reply through this tool — \
         watch for its own CctuiSend back."
    )
}

fn render_room(action: &str, me: &str, v: &Value) -> String {
    let body = render_room_body(action, me, v);
    match v.get("notice").and_then(Value::as_str) {
        Some(notice) if action != "post" => format!("{notice}\n{body}"),
        _ => body,
    }
}

fn render_room_body(action: &str, me: &str, v: &Value) -> String {
    let room = v.get("room").and_then(Value::as_str).unwrap_or("the room");
    match action {
        "post" if v.get("remote").and_then(Value::as_bool) == Some(true) => {
            let status = v.get("status").and_then(Value::as_str).unwrap_or("?");
            format!(
                "posted to {room}, a room hosted on another cctui ({status}); its host delivers \
                 it to the members. They answer when they choose — nothing comes back through \
                 this call."
            )
        }
        "post" => {
            let seq = v.get("seq").and_then(Value::as_i64).unwrap_or(0);
            let delivered = v.get("delivered").and_then(Value::as_u64).unwrap_or(0);
            let receipts =
                v.get("receipts").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            let mut out = format!(
                "posted to {room} as #{seq}; delivered to {delivered} of {} other session(s). \
                 They answer when they choose — nothing comes back through this call.",
                receipts.len(),
            );
            // Name who did NOT get it: a broadcast is best effort, and a silent
            // skip would read as a delivery.
            let missed: Vec<String> = receipts
                .iter()
                .filter(|r| r.get("outcome").and_then(Value::as_str) != Some("delivered"))
                .map(|r| {
                    format!(
                        "{} ({})",
                        r.get("label").and_then(Value::as_str).unwrap_or("?"),
                        r.get("outcome").and_then(Value::as_str).unwrap_or("?"),
                    )
                })
                .collect();
            if !missed.is_empty() {
                let _ = write!(out, "\nNot delivered: {}.", missed.join(", "));
            }
            out
        }
        "members" => {
            let members =
                v.get("members").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            let reach = v.get("recipients").and_then(Value::as_u64).map_or_else(String::new, |n| {
                format!(" A post from you starts a turn in {n} of them.")
            });
            let mut lines =
                vec![format!("{room} — {} member(s), plus the human.{reach}", members.len())];
            for mem in members {
                if let Some(label) = mem.as_str() {
                    lines.push(format!("- {label}"));
                    continue;
                }
                let s = |k: &str| mem.get(k).and_then(Value::as_str).unwrap_or("?");
                if mem.get("remote").and_then(Value::as_bool) == Some(true) {
                    let name = mem.get("name").and_then(Value::as_str).unwrap_or("(unnamed)");
                    lines.push(format!(
                        "- {} [remote] {name} · on another cctui ({}) · {}",
                        s("session_id"),
                        s("machine"),
                        s("state"),
                    ));
                    continue;
                }
                let name = mem.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty());
                lines.push(format!(
                    "- {} [{}] {} · {} on {} · {}",
                    s("session_id"),
                    s("role"),
                    name.unwrap_or("(unnamed)"),
                    s("adapter"),
                    s("machine"),
                    s("state"),
                ));
            }
            lines.join("\n")
        }
        _ => {
            let messages =
                v.get("messages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            if messages.is_empty() {
                return format!("{room} has no messages yet.");
            }
            let mut lines = vec![format!("{room} — {} message(s):", messages.len())];
            for msg in messages {
                let seq = msg.get("seq").and_then(Value::as_i64).unwrap_or(0);
                let from = msg.get("sender_label").and_then(Value::as_str).unwrap_or("?");
                let body = msg.get("body").and_then(Value::as_str).unwrap_or("");
                let mine =
                    msg.get("sender_session_id").and_then(Value::as_str).is_some_and(|s| s == me);
                let mark = if mine { " (you)" } else { "" };
                lines.push(format!("#{seq} {from}{mark}: {}", snippet(body, 2_000)));
            }
            lines.join("\n")
        }
    }
}

/// A history page as the markdown the tool promised, with the cursor line a
/// caller needs to ask for the previous page.
fn render_history(v: &Value) -> String {
    let n = v.get("events").and_then(Value::as_u64).unwrap_or(0);
    let body = v.get("markdown").and_then(Value::as_str).map_or_else(
        || serde_json::to_string_pretty(v.get("items").unwrap_or(&Value::Null)).unwrap_or_default(),
        str::to_owned,
    );
    let mut note = format!("\n\n[{n} event(s)");
    if let Some(first) = v.get("first_seq").and_then(Value::as_i64) {
        let _ = write!(note, " · oldest seq {first}");
        if v.get("truncated").and_then(Value::as_bool).unwrap_or(false) {
            let _ = write!(
                note,
                " · truncated: call again with before={first} for the page before this one"
            );
        }
    }
    note.push(']');
    if let Some(prompt) = v.get("waiting_on").and_then(Value::as_str) {
        let _ = write!(note, "\n[it waits for an answer now: {prompt}]");
    }
    format!("{body}{note}")
}

fn annotate(mut frame: Value, note: &str) -> Value {
    let key =
        if frame.get("ok").and_then(Value::as_bool) == Some(true) { "result" } else { "error" };
    if let Some(text) = frame.get(key).and_then(Value::as_str) {
        let joined = format!("{text}{note}");
        frame[key] = Value::String(joined);
    }
    frame
}

enum FollowResult {
    Finished(crate::childwatch::ChildOutcome),
    Error(Value),
    /// A newer call took over the child's watch; this follow has no result.
    Superseded,
}

#[cfg(test)]
fn follow_result_to_frame(result: FollowResult) -> Value {
    match result {
        FollowResult::Finished(outcome) => reply_frame(&outcome),
        FollowResult::Error(frame) => frame,
        FollowResult::Superseded => superseded_frame(),
    }
}

fn superseded_frame() -> Value {
    json!({
        "ok": false,
        "error": "child agent tracking was dropped: a newer CctuiAgent call to this child took \
                  over its follow",
    })
}

/// The answer to a call whose child is stuck on a prompt: the model behind the
/// call sees no progress lines, and would wait for a turn that cannot end.
fn prompt_frame(child: &str, prompt: &str) -> Value {
    json!({
        "ok": true,
        "result": format!(
            "child agent {child} is not finished: it waits for an answer to a prompt ({prompt}) \
             and cannot go on without it. The user sees the prompt in cctui; tell them if they \
             may not be looking. CctuiPeers shows whether it is still open. The child is still \
             followed: its final message is delivered to this session as a message once its turn \
             ends, or call CctuiAgent again with session_id {child:?} and no prompt to wait for \
             it here."
        ),
    })
}

fn window_expired_frame(timeout: Duration, child: &str) -> Value {
    json!({
        "ok": false,
        "error": format!(
            "the {}s follow window expired for child agent {child}. THIS IS NOT A CRASH: the \
             child is still running, and whatever it has already written is on disk. Only the \
             wait gave up. When its turn ends, its final message is delivered to this session \
             as a message. To wait for it here instead, call CctuiAgent again with session_id \
             {child:?} and no prompt. Pass a larger timeout_secs (max 7200) next time to wait \
             longer.",
            timeout.as_secs(),
        ),
    })
}

/// The end of a follow whose child has been silent for the whole cap.
fn gone_quiet_frame(cap: Duration, child: &str) -> Value {
    json!({
        "ok": false,
        "error": format!(
            "child agent {child} has given no sign for {}s and is not followed any longer. THIS \
             IS NOT A CRASH: it may be still running, and whatever it has already written is on \
             disk. Its final message will not be delivered here. Read it with CctuiHistory, or \
             send a follow-up: call CctuiAgent with session_id {child:?} and a prompt.",
            cap.as_secs(),
        ),
    })
}

/// Whether a completed turn's final message reads as a truncated non-answer
/// rather than a deliverable: empty, or ending on a planning/intent tail (a
/// trailing colon, or a bare enumeration marker the model never filled in).
fn looks_truncated(final_text: Option<&str>) -> bool {
    let Some(text) = final_text.map(str::trim).filter(|t| !t.is_empty()) else {
        return true;
    };
    let last = text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    last.ends_with(':') || is_bare_enumeration_marker(last)
}

fn is_bare_enumeration_marker(line: &str) -> bool {
    matches!(line, "-" | "*" | "•") || {
        let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
        rest.len() < line.len() && matches!(rest, "." | ")")
    }
}

/// Whether a finished child warrants the single automatic continuation nudge:
/// only a clean turn (no error) qualifies — a crashed or errored child is
/// never nudged. A turn whose tail was a thinking block is nudged even when
/// the held final text reads complete: that text is stale mid-turn narration.
fn should_nudge(outcome: &crate::childwatch::ChildOutcome) -> bool {
    outcome.error.is_none()
        && (outcome.tail_is_thinking || looks_truncated(outcome.final_text.as_deref()))
}

/// Whether the child has produced any evidence of a running turn: a bound
/// session id alone only proves the harness registered it.
const fn showed_activity(snap: &crate::childwatch::ChildSnapshot) -> bool {
    snap.final_text.is_some()
        || snap.last_tool.is_some()
        || snap.status_line.is_some()
        || snap.blocked.is_some()
        || snap.saw_events()
}

const QUIET_BUT_ALIVE: &str = "no observable activity, process alive";

async fn follow_child_with(
    handle: &WatchHandle,
    child_id: &str,
    timeout: Duration,
    silent_grace: Duration,
    proto: u64,
    out: &mut (impl AsyncWriteExt + Unpin),
) -> FollowResult {
    let started = Instant::now();
    let mut last_progress = Instant::now();
    let mut relay_gone = false;
    let mut prompted: Option<(Instant, bool)> = None;
    loop {
        handle.changed(Duration::from_secs(2)).await;
        let now = Instant::now();
        let Some(snap) = handle.snapshot() else {
            return FollowResult::Superseded;
        };
        match snap.assess(now.into_std()) {
            Assessment::Finished(outcome) => return FollowResult::Finished(outcome),
            Assessment::Running(line) => {
                let silent = now.duration_since(started) >= silent_grace && !showed_activity(&snap);
                if silent && !snap.process_alive(now.into_std()) {
                    return FollowResult::Error(json!({
                        "ok": false,
                        "error": format!(
                            "child agent {} produced no activity within {}s of being prompted — \
                             no model call, no output, no error and no live process listed, so \
                             it almost certainly died at startup (auth, budget or rate-limit \
                             rejection). Not waiting out the {}s timeout; check the child \
                             session in cctui.",
                            snap.local_id.as_deref().unwrap_or(child_id),
                            silent_grace.as_secs(),
                            timeout.as_secs(),
                        ),
                    }));
                }
                if now.duration_since(started) >= timeout
                    && snap.quiet_for(now.into_std()) >= timeout
                    && snap.pending_prompt().is_none()
                {
                    return FollowResult::Error(gone_quiet_frame(
                        timeout,
                        snap.local_id.as_deref().unwrap_or(child_id),
                    ));
                }
                prompted = snap.pending_prompt().map(|_| prompted.unwrap_or((now, false)));
                if let (Some((since, false)), Some(prompt)) = (prompted, snap.pending_prompt())
                    && proto >= 2
                    && now.duration_since(since) >= PROMPT_GRACE
                {
                    prompted = Some((since, true));
                    let child = snap.local_id.as_deref().unwrap_or(child_id);
                    let frame = json!({ "progress": line, "waiting_on": prompt, "child": child });
                    relay_gone = relay_gone || write_line(out, &frame).await.is_err();
                }
                if proto >= 2 && !relay_gone && now.duration_since(last_progress) >= PROGRESS_EVERY
                {
                    last_progress = now;
                    let line = if silent { format!("{QUIET_BUT_ALIVE} · {line}") } else { line };
                    let frame = json!({
                        "progress": format!(
                            "[{}s] {} · child session {}",
                            now.duration_since(started).as_secs(),
                            snippet(&line, 300),
                            snap.local_id.as_deref().unwrap_or(child_id),
                        ),
                    });
                    // The child keeps running without a reader; its result
                    // still has somewhere to go.
                    relay_gone = write_line(out, &frame).await.is_err();
                }
            }
        }
    }
}

async fn write_line(out: &mut (impl AsyncWriteExt + Unpin), frame: &Value) -> std::io::Result<()> {
    out.write_all(format!("{frame}\n").as_bytes()).await?;
    out.flush().await
}

/// `h`m / `m`m / `s`s, in the compact spelling the one-line rendering uses.
fn human_duration(secs: i64) -> String {
    match secs {
        s if s <= 0 => "now".to_owned(),
        s if s >= 3600 => format!("{}h{:02}", s / 3600, (s % 3600) / 60),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

fn secs_until(iso: &str) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(iso).ok()?;
    Some((at.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_seconds())
}

#[allow(clippy::cast_possible_truncation)]
fn round_pct(v: f64) -> String {
    format!("{}%", v.round() as i64)
}

/// A dollar cap as a human writes it: `$20`, not `$20.00`, but `$7.50` intact.
fn money(v: f64) -> String {
    if (v - v.round()).abs() < 0.005 { format!("{:.0}", v.round()) } else { format!("{v:.2}") }
}

/// Condense a limits payload into the single line a model reads first.
fn render_usage(v: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(name) = v.pointer("/account/name").and_then(Value::as_str) {
        let emoji = v.pointer("/account/emoji").and_then(Value::as_str).unwrap_or("");
        parts.push(format!("{emoji}{name}").trim().to_owned());
    }
    for w in v.get("windows").and_then(Value::as_array).into_iter().flatten() {
        let label = w
            .get("label")
            .and_then(Value::as_str)
            .or_else(|| w.get("key").and_then(Value::as_str))
            .unwrap_or("window");
        let Some(util) = w.get("utilization").and_then(Value::as_f64) else { continue };
        let resets = w
            .get("resets_at")
            .and_then(Value::as_str)
            .and_then(secs_until)
            .map(|s| format!(" resets in {}", human_duration(s)))
            .unwrap_or_default();
        parts.push(format!("{label} {}{resets}", round_pct(util)));
    }
    if let Some(cap) = v.pointer("/caps/session_usd/cap_usd").and_then(Value::as_f64) {
        let spent = v.pointer("/spend/session_usd").and_then(Value::as_f64).unwrap_or(0.0);
        parts.push(format!("budget ${spent:.2}/${}", money(cap)));
    }
    if let Some(models) = v.get("per_model").and_then(Value::as_object) {
        let mut names: Vec<&String> = models.keys().collect();
        names.sort();
        for name in names {
            let d = &models[name];
            if d.get("allow").and_then(Value::as_bool).unwrap_or(true) {
                parts.push(format!("{name} ok"));
            } else {
                let key = d.get("key").and_then(Value::as_str).unwrap_or("limit");
                let retry = d
                    .get("retry_after_secs")
                    .and_then(Value::as_i64)
                    .map(|s| format!(" for {}", human_duration(s)))
                    .unwrap_or_default();
                parts.push(format!("{name} {key} BLOCKED{retry}"));
            }
        }
    }
    if let Some(used) = v.pointer("/children/used").and_then(Value::as_u64) {
        match v.pointer("/children/max").and_then(Value::as_u64) {
            Some(max) => parts.push(format!("children {used}/{max}")),
            None => parts.push(format!("children {used}")),
        }
    }
    if v.get("stale").and_then(Value::as_bool).unwrap_or(false) {
        parts.push("usage cache stale — numbers may be out of date".to_owned());
    }
    if parts.is_empty() {
        return "no usage information is available for this session".to_owned();
    }
    parts.join(" · ")
}

fn render_archived(resp: &ArchiveChildResponse) -> String {
    let slots = resp.max_children.map_or_else(
        || format!("{} child slots used", resp.children_used),
        |max| format!("{}/{max} child slots used", resp.children_used),
    );
    if resp.archived.is_empty() {
        return format!("nothing archived · {slots}");
    }
    format!("archived {} · {slots}", resp.archived.join(", "))
}

fn ok_frame(result: impl Into<String>) -> Value {
    json!({ "ok": true, "result": result.into() })
}

/// With the ticket of `app` only where it is lent to `me`.
fn whoami_frame(me: &str, app: Option<&str>) -> Value {
    let mut frame = ok_frame(me);
    if let Some(ticket) = app.and_then(|app| crate::lent_tool::ticket(app, me)) {
        frame["ticket"] = json!(ticket);
    }
    frame
}

/// A ticket goes to nobody who is only not known to be someone else.
fn without_ticket(mut call: Call) -> Call {
    if let CallKind::WhoAmI { app } = &mut call.kind {
        *app = None;
    }
    call
}

fn error_frame(error: impl std::fmt::Display) -> Value {
    json!({ "ok": false, "error": error.to_string() })
}

fn usage_text(limits: &Value) -> String {
    let detail = serde_json::to_string_pretty(limits).unwrap_or_else(|_| limits.to_string());
    format!("{}\n\n{detail}", render_usage(limits))
}

/// One list line as the model reads it back. The resolver is always named: a
/// `done` the user ticked in the UI is the whole point of returning the list.
fn render_user_action(item: &Value) -> String {
    let title = item.get("title").and_then(Value::as_str).unwrap_or("(untitled)");
    let status = item.get("status").and_then(Value::as_str).unwrap_or("open");
    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("action");
    let id = item.get("id").and_then(Value::as_str).unwrap_or("");
    let mut line = if status == "open" {
        let blocking = if item.get("blocking").and_then(Value::as_bool).unwrap_or(false) {
            " BLOCKING"
        } else {
            ""
        };
        let options: Vec<&str> = item
            .get("options")
            .and_then(Value::as_array)
            .map(|all| all.iter().filter_map(|o| o.get("label")?.as_str()).collect())
            .unwrap_or_default();
        let choices =
            if options.is_empty() { String::new() } else { format!(" [{}]", options.join(" | ")) };
        format!("[ ]{blocking} {title}{choices} ({kind}, id {id})")
    } else {
        let by = item
            .get("resolved_by")
            .and_then(Value::as_str)
            .map(|b| format!(" by {b}"))
            .unwrap_or_default();
        format!("[{status}{by}] {title} (id {id})")
    };
    if let Some(note) = item.get("note").and_then(Value::as_str).filter(|n| !n.is_empty()) {
        let _ = write!(line, " — {note}");
    }
    line
}

/// Render a `UserActionResult` for the model: the rejection reason if any, then
/// the whole list, so a caller never has to guess what the user changed.
fn render_user_action_result(v: &Value) -> String {
    let mut out = Vec::new();
    if let Some(err) = v.get("error").and_then(Value::as_str) {
        out.push(format!("rejected: {err}"));
    }
    if let Some(added) = v.get("added").and_then(Value::as_str) {
        out.push(format!("item id: {added}"));
    }
    let items: Vec<&Value> = v
        .pointer("/list/items")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    if items.is_empty() {
        out.push("the user action list is empty".to_owned());
    } else {
        let open = items
            .iter()
            .filter(|i| i.get("status").and_then(Value::as_str) == Some("open"))
            .count();
        out.push(format!("user actions ({open} open of {}):", items.len()));
        out.extend(items.iter().map(|i| render_user_action(i)));
    }
    out.join("\n")
}

fn render_context_entry(e: &ContextToolEntry) -> String {
    let state = if e.enabled { "enabled" } else { "disabled" };
    let mut line = format!("{} ({}) — {} · v{} · {state}", e.name, e.kind, e.title, e.version);
    if let Some(summary) = e.match_summary.as_deref() {
        let _ = write!(line, " · match: {summary}");
    }
    if e.pending {
        line.push_str(" · pending approval");
    }
    if let Some(by) = e.updated_by_session.as_deref().or(e.created_by_session.as_deref()) {
        let _ = write!(line, " · saved by session {by}");
    }
    line
}

fn render_context_result(action: &str, r: &ContextToolResponse) -> String {
    match action {
        "list" if r.items.is_empty() => "no context items".to_owned(),
        "list" => r.items.iter().map(render_context_entry).collect::<Vec<_>>().join("\n"),
        "show" => {
            let head =
                r.item.as_ref().map_or_else(|| "(unknown item)".to_owned(), render_context_entry);
            format!("{head}\n\n{}", r.body.as_deref().unwrap_or("").trim_end())
        }
        "save" => {
            let done = match &r.item {
                Some(e) if r.pending => format!(
                    "proposed {} `{}` — pending the user's approval; it does not apply until \
                     they approve it",
                    e.kind, e.name
                ),
                Some(e) => format!("saved {} `{}` (v{})", e.kind, e.name, e.version),
                None => "saved".to_owned(),
            };
            match &r.warning {
                Some(warning) => format!("{done}\nwarning: {warning}"),
                None => done,
            }
        }
        _ => {
            let mut out = if r.attached.is_empty() {
                "nothing attached".to_owned()
            } else {
                let path = r.path.as_deref().unwrap_or("(no path)");
                format!("attached {} — read `{path}`", r.attached.join(", "))
            };
            if !r.unknown.is_empty() {
                let _ = write!(out, "\nunknown: {}", r.unknown.join(", "));
            }
            out
        }
    }
}

fn user_action_frame(result: &UserActionResult) -> Value {
    let raw = serde_json::to_value(result).unwrap_or_else(|_| json!({}));
    let text = render_user_action_result(&raw);
    if result.error.is_some() { error_frame(text) } else { ok_frame(text) }
}

fn render_outcome_result(result: &DeclareOutcomeResult) -> Value {
    if let Some(err) = &result.error {
        return error_frame(format!("rejected: {err}"));
    }
    let Some(outcome) = &result.outcome else {
        return error_frame("the server stored no outcome");
    };
    let mut text = format!("outcome recorded: {} — {}", outcome.status.as_str(), outcome.headline);
    if result.callback_queued {
        text.push_str("\nthe dispatch callback will deliver it to notify_url");
    }
    ok_frame(text)
}

fn render_timer_result(v: &Value) -> Value {
    if let Some(err) = v.get("error").and_then(Value::as_str) {
        return error_frame(format!("rejected: {err}"));
    }
    let timer = v.get("timer").unwrap_or(&Value::Null);
    let at = timer.get("fires_at").and_then(Value::as_str).unwrap_or("?");
    let flag = |key: &str| timer.get(key).and_then(Value::as_bool).unwrap_or(false);
    let text = match timer.get("mode").and_then(Value::as_str) {
        Some("tick") => format!(
            "timer set: this session wakes at {at} with your prompt while its cache is warm. \
             End your turn now."
        ),
        Some("event") if flag("deduplicated") => format!("timer already queued for {at}."),
        Some("event") if flag("waits") => format!(
            "timer queued for {at}: past the cache TTL. This session still has something to finish \
             first (a message to answer, a wake or a subagent). Once that is done and you have \
             answered in words, it is archived and a follow-up session picks up your prompt then. \
             Until then it stays. End your turn with a short answer."
        ),
        Some("event") if flag("archives") => format!(
            "timer queued for {at}: past the cache TTL, so this session will be archived \
             shortly and a follow-up session picks up your prompt then. End your turn now."
        ),
        Some("event") => {
            format!("timer queued for {at}: the session stays and gets the prompt then.")
        }
        _ => return error_frame("the server set no timer"),
    };
    ok_frame(text)
}

/// `CctuiSend`.
///
/// Image markers in the body are posted to the sender's session first; a remote
/// peer's cctui could not resolve those refs, so its body goes as written.
async fn run_send_peer(
    server: &ServerClient,
    machine_key: &str,
    me: &str,
    req: &PeerMessageRequest,
) -> anyhow::Result<Value> {
    let message = if req.session_id.starts_with("remote:") {
        req.message.clone()
    } else {
        let roots = crate::imagepost::default_allowed_roots();
        crate::imagepost::rewrite_for_peer(server, machine_key, me, &req.message, &roots).await
    };
    let posted = if message == req.message {
        String::new()
    } else {
        crate::imagepost::served_markers(&message).join(" ")
    };
    let req = PeerMessageRequest { session_id: req.session_id.clone(), message };
    let v = server.message_peer(machine_key, me, &req).await?;
    let to = v.get("delivered_to").and_then(Value::as_str).unwrap_or(&req.session_id);
    let relation = v.get("relation").and_then(Value::as_str).unwrap_or("peer");
    let status = v.get("status").and_then(Value::as_str).unwrap_or("delivered");
    let held = v.get("notice").and_then(Value::as_str).filter(|_| status == "held_cold");
    let mut result = held.map_or_else(|| render_sent(to, relation, status), ToOwned::to_owned);
    if !posted.is_empty() {
        let _ = write!(result, " Images sent: {posted}");
    }
    Ok(ok_frame(result))
}

/// The kinds that answer from one server round-trip and never follow a child.
/// `None` means the call is a spawn or a follow-up, which [`run_followed_call`] handles.
async fn run_unfollowed_call(
    server: &ServerClient,
    machine_key: &str,
    call: &Call,
) -> anyhow::Result<Option<Value>> {
    let me = call.session_id.as_str();
    let frame = match &call.kind {
        CallKind::Usage { model } => {
            let limits = server.session_limits(machine_key, me, model.as_deref()).await?;
            ok_frame(usage_text(&limits))
        }
        CallKind::ArchiveChild(req) => {
            ok_frame(render_archived(&server.archive_child(machine_key, me, req).await?))
        }
        CallKind::DetachChild(req) => {
            server.detach_child(machine_key, me, req).await?;
            set_owner(&req.session_id, None);
            detached_frame(&req.session_id)
        }
        CallKind::AnswerChild(req) => {
            server.answer_child(machine_key, me, req).await?;
            ok_frame(format!(
                "{} for {}; its transcript says that this session answered.",
                if req.allow { "allowed" } else { "denied" },
                req.session_id,
            ))
        }
        CallKind::WhoAmI { app } => whoami_frame(me, app.as_deref()),
        CallKind::Peers => ok_frame(render_peers(&server.peers(machine_key, me).await?)),
        CallKind::SendPeer(req) => run_send_peer(server, machine_key, me, req).await?,
        CallKind::Room(req) => {
            let room = server.room(machine_key, me, req).await?;
            ok_frame(render_room(&req.action, me, &room))
        }
        CallKind::PeerHistory { query } => {
            ok_frame(render_history(&server.peer_conversation(machine_key, me, query).await?))
        }
        CallKind::UserActionAdd(body) => {
            user_action_frame(&server.user_action_call(machine_key, me, "", body).await?)
        }
        CallKind::UserActionTick(body) => {
            user_action_frame(&server.user_action_call(machine_key, me, "/tick", body).await?)
        }
        CallKind::Outcome(req) => {
            render_outcome_result(&server.outcome_call(machine_key, me, req).await?)
        }
        CallKind::Timer(body) => {
            render_timer_result(&server.timer_call(machine_key, me, body).await?)
        }
        CallKind::Schedule(req) => ok_frame(server.schedule_call(machine_key, me, req).await?.text),
        CallKind::Context(req) => {
            let reply = server.context_call(machine_key, me, req).await?;
            ok_frame(render_context_result(&req.action, &reply))
        }
        CallKind::Speak(call) => {
            let note = server.speak(machine_key, me, call).await?;
            let duration = note.get("duration_s").unwrap_or(&Value::Null);
            ok_frame(json!({ "ok": true, "duration_s": duration }).to_string())
        }
        CallKind::RelayReady => {
            crate::mcpready::announce(me);
            ok_frame("ready")
        }
        // Never `ok: false`: the hook releases the first turn either way.
        CallKind::RelayWait => {
            let ready = crate::mcpready::wait_until_ready(me, call.timeout).await;
            ok_frame(if ready { "ready" } else { "timeout" })
        }
        CallKind::PreviewOpen { port } => {
            ok_frame(crate::preview::open(me, *port).await.map_err(anyhow::Error::msg)?.url)
        }
        CallKind::PreviewClose { port } => {
            crate::preview::close(me, *port).await.map_err(anyhow::Error::msg)?;
            ok_frame("closed")
        }
        CallKind::Spawn(_) | CallKind::Message(_) | CallKind::Attach { .. } => return Ok(None),
    };
    Ok(Some(frame))
}

/// What a follow needs to finish without the call that started it.
#[derive(Clone)]
struct FollowCtx {
    server: ServerClient,
    machine_key: String,
    parent: String,
    proto: u64,
    silent_grace: Duration,
}

/// A child followed independently of any relay connection. Its result goes to
/// the slot's waiter when a call is waiting, else to the parent as a turn.
struct Follower {
    /// Changes when a follow-up takes the child over from its parent.
    parent: Mutex<String>,
    slot: Mutex<Slot>,
    detached: CancellationToken,
}

/// `released` is set as the follow hands its result off; a reattach that
/// finds it set reads the result from the ledger instead of waiting.
struct Slot {
    waiter: Option<oneshot::Sender<Value>>,
    released: bool,
}

type Followers = Mutex<HashMap<String, Arc<Follower>>>;

/// Live follows by child id.
fn followers() -> &'static Followers {
    static FOLLOWERS: LazyLock<Followers> = LazyLock::new(Followers::default);
    &FOLLOWERS
}

/// Follow `child` in a detached task; the receiver gets the result.
fn start_follow(
    ctx: FollowCtx,
    handle: WatchHandle,
    child: String,
    mut progress: impl AsyncWriteExt + Unpin + Send + 'static,
) -> oneshot::Receiver<Value> {
    let (tx, rx) = oneshot::channel();
    let follower = Arc::new(Follower {
        parent: Mutex::new(ctx.parent.clone()),
        slot: Mutex::new(Slot { waiter: Some(tx), released: false }),
        detached: CancellationToken::new(),
    });
    followers().lock().unwrap().insert(child.clone(), follower.clone());
    crate::followledger::begin(&child, &ctx.parent);
    tokio::spawn(async move {
        let frame = tokio::select! {
            () = follower.detached.cancelled() => return,
            frame = follow_to_frame(&ctx, handle, &child, &mut progress) => frame,
        };
        drop(progress);
        if let Some(frame) = &frame {
            crate::followledger::finish(&child, &ctx.parent, frame, false);
        }
        let waiter = release(&child, &follower);
        let Some(frame) = frame else { return };
        match waiter.map(|tx| tx.send(frame.clone())) {
            Some(Ok(())) => crate::followledger::mark_delivered(&child),
            Some(Err(_)) | None => deliver_to_parent(&ctx, &child, &frame).await,
        }
    });
    rx
}

/// The server moved `child` under `parent`, or detached it: nobody waits for a
/// detached session, so its follow ends and a waiting call is answered.
pub fn set_owner(child: &str, parent: Option<&str>) {
    let follower = followers().lock().unwrap().get(child).cloned();
    if let Some(parent) = parent {
        crate::followledger::reparent(child, parent);
        if let Some(follower) = follower {
            parent.clone_into(&mut follower.parent.lock().unwrap());
        }
        tracing::info!(%child, %parent, "CctuiAgent child has a new parent");
        return;
    }
    if let Some(follower) = follower {
        let waiter = release(child, &follower);
        follower.detached.cancel();
        if let Some(waiter) = waiter {
            let _ = waiter.send(detached_frame(child));
        }
    }
    crate::followledger::forget(child);
    tracing::info!(%child, "CctuiAgent child detached");
}

const NOT_DETACHED: &str = "this cctui server cannot start detached sessions; the session runs \
    as an ordinary child instead";

fn started_detached_frame(child: &str) -> Value {
    json!({
        "ok": true,
        "result": format!(
            "started session {child}. It is the user's own session: its answer is not delivered \
             here. Use CctuiSend to talk to it and CctuiHistory to read it."
        ),
    })
}

fn detached_frame(child: &str) -> Value {
    json!({
        "ok": true,
        "result": format!(
            "child session {child} was detached: it keeps running on its own, and its final \
             message is not delivered here. Use CctuiSend to talk to it and CctuiHistory to read it."
        ),
    })
}

/// Drop `follower` from the live set (unless a newer follow replaced it) and
/// take whichever call is waiting on it.
fn release(child: &str, follower: &Arc<Follower>) -> Option<oneshot::Sender<Value>> {
    {
        let mut live = followers().lock().unwrap();
        if live.get(child).is_some_and(|f| Arc::ptr_eq(f, follower)) {
            live.remove(child);
        }
    }
    let mut slot = follower.slot.lock().unwrap();
    slot.released = true;
    slot.waiter.take()
}

/// The frame a follow ends with, or `None` when a newer call took the child
/// over. A truncated non-answer gets exactly one continuation nudge.
async fn follow_to_frame(
    ctx: &FollowCtx,
    handle: WatchHandle,
    child: &str,
    out: &mut (impl AsyncWriteExt + Unpin),
) -> Option<Value> {
    let outcome =
        match follow_child_with(&handle, child, FOLLOW_CAP, ctx.silent_grace, ctx.proto, out).await
        {
            FollowResult::Finished(outcome) => outcome,
            FollowResult::Error(frame) => return Some(frame),
            FollowResult::Superseded => return None,
        };
    if !should_nudge(&outcome) {
        return Some(reply_frame(&outcome));
    }
    let Some(target) = outcome.local_id.clone() else {
        return Some(reply_frame(&outcome));
    };
    drop(handle);
    Some(nudge_once(ctx, &target, outcome, out).await)
}

/// Send exactly one continuation prompt to a child that finished on a truncated
/// non-answer and follow that turn. Falls back to the original outcome when the
/// nudge cannot be relayed or the follow-up itself produces nothing.
async fn nudge_once(
    ctx: &FollowCtx,
    target: &str,
    original: crate::childwatch::ChildOutcome,
    out: &mut (impl AsyncWriteExt + Unpin),
) -> Value {
    let req = MessageChildRequest {
        session_id: target.to_owned(),
        prompt: NUDGE_PROMPT.to_owned(),
        call_id: Some(uuid::Uuid::new_v4()),
    };
    let handle = crate::childwatch::global().register_follow_up(target, NUDGE_PROMPT);
    let parent =
        crate::followledger::get(target).map_or_else(|| ctx.parent.clone(), |entry| entry.parent);
    let send = || ctx.server.message_child(&ctx.machine_key, &parent, &req);
    if let Err(err) = crate::callrepeat::until_answered(send).await {
        tracing::warn!(parent = %ctx.parent, child = %target, %err, "CctuiAgent nudge failed");
        return reply_frame(&original);
    }
    handle.take_over();
    tracing::info!(parent = %ctx.parent, child = %target, "CctuiAgent nudging truncated child");
    match follow_child_with(&handle, target, FOLLOW_CAP, ctx.silent_grace, ctx.proto, out).await {
        FollowResult::Finished(nudged) if nudged.final_text.is_some() || nudged.error.is_some() => {
            reply_frame(&nudged)
        }
        _ => reply_frame(&original),
    }
}

/// The turn a parent receives for a result no call was waiting for.
fn completion_text(child: &str, frame: &Value) -> String {
    let ok = frame.get("ok").and_then(Value::as_bool) == Some(true);
    let body = frame
        .get(if ok { "result" } else { "error" })
        .and_then(Value::as_str)
        .unwrap_or("child agent finished without producing any output");
    let head = if ok {
        format!(
            "CctuiAgent child {child} finished its turn after your call stopped following it \
             (lost connection, daemon restart or expired follow window). Its final message:"
        )
    } else {
        format!(
            "CctuiAgent child {child} ended after your call stopped following it (lost \
             connection, daemon restart or expired follow window):"
        )
    };
    let mut text = format!("{head}\n\n");
    let budget = COMPLETION_MAX_BYTES.saturating_sub(text.len() + 256);
    if body.len() > budget {
        let mut cut = budget;
        while !body.is_char_boundary(cut) {
            cut -= 1;
        }
        let _ = write!(
            text,
            "{}\n\n[truncated: CctuiAgent with session_id {child:?} and no prompt returns it in \
             full]",
            &body[..cut]
        );
    } else {
        text.push_str(body);
    }
    if body.contains("without producing any output") {
        let _ = write!(
            text,
            "\n\n[its final message was not captured; read it with CctuiHistory, session_id \
             {child:?}]"
        );
    }
    text
}

/// How long to wait after the failed delivery `attempt`, `waited` into the
/// retries. `None` once the ledger drops the result as well.
fn delivery_pause(attempt: u32, waited: Duration) -> Option<Duration> {
    let pause = if attempt < DELIVERY_ATTEMPTS { DELIVERY_RETRY } else { DELIVERY_SLOW_RETRY };
    (waited + pause < DELIVERY_GIVE_UP).then_some(pause)
}

/// Whether `frame` still waits for the parent: not read by a reattach, not
/// replaced by a newer turn, and its child not detached.
fn is_undelivered(child: &str, frame: &Value) -> bool {
    crate::followledger::get(child)
        .and_then(|entry| entry.finished)
        .is_some_and(|finished| !finished.delivered && finished.frame == *frame)
}

/// Hand a result nobody is waiting for to the parent as a turn of its own,
/// retrying while the parent's machine cannot take it. The ledger keeps it
/// either way, so a reattach still returns it.
async fn deliver_to_parent(ctx: &FollowCtx, child: &str, frame: &Value) {
    crate::followledger::finish(child, &ctx.parent, frame, false);
    let text = completion_text(child, frame);
    let started = Instant::now();
    let mut attempt = 0;
    loop {
        attempt += 1;
        match ctx.server.child_completion(&ctx.machine_key, child, &text).await {
            Ok(None) => {
                crate::followledger::mark_delivered(child);
                tracing::info!(
                    parent = %ctx.parent,
                    %child,
                    "CctuiAgent child completion delivered to the parent as a turn",
                );
                return;
            }
            Ok(Some(reason)) if reason.contains("is archived") => {
                tracing::info!(
                    parent = %ctx.parent,
                    %child,
                    "CctuiAgent child's result has no reader: its parent is archived and has no \
                     live follow-up. It stays in the child's history",
                );
                return;
            }
            Ok(Some(reason)) => {
                tracing::warn!(
                    parent = %ctx.parent,
                    %child,
                    %reason,
                    "CctuiAgent child completion refused",
                );
                return;
            }
            Err(err) => {
                let pause = delivery_pause(attempt, started.elapsed());
                tracing::warn!(
                    parent = %ctx.parent,
                    %child,
                    attempt,
                    retry_in = ?pause,
                    %err,
                    "CctuiAgent child completion not delivered yet",
                );
                let Some(pause) = pause else { return };
                tokio::time::sleep(pause).await;
                if !is_undelivered(child, frame) {
                    return;
                }
            }
        }
    }
}

enum Joined {
    Ready(Value),
    Waiting { child: String, rx: oneshot::Receiver<Value>, progress: Option<DuplexStream> },
}

fn spawn_follow(ctx: &FollowCtx, handle: WatchHandle, child: String) -> Joined {
    let (progress_in, progress_out) = tokio::io::duplex(64 * 1024);
    let rx = start_follow(ctx.clone(), handle, child.clone(), progress_in);
    Joined::Waiting { child, rx, progress: Some(progress_out) }
}

fn unstarted_frame(err: &anyhow::Error) -> Value {
    let unknown = err.is::<crate::callrepeat::AnswerLost>() || err.is::<reqwest::Error>();
    let advice = if unknown {
        ". The server did not say whether the child started: look with CctuiPeers before you \
         call again"
    } else {
        ""
    };
    json!({ "ok": false, "error": format!("{err}{advice}") })
}

/// Spawn, follow up or reattach, up to the point there is a follow to wait on.
async fn start_or_join(
    ctx: &FollowCtx,
    kind: &CallKind,
    out: &mut (impl AsyncWriteExt + Unpin),
) -> Joined {
    let watch = crate::childwatch::global();
    match kind {
        CallKind::Spawn(req) => {
            // Watched before it is asked for: with repeats, the child can be
            // done before the first answer arrives.
            let early = req.call_id.map(|call| {
                let key = SpawnChildRequest::child_of(&ctx.parent, call).to_string();
                (watch.register(&key), key)
            });
            let start = || ctx.server.spawn_child(&ctx.machine_key, &ctx.parent, req);
            let child = match crate::callrepeat::until_answered(start).await {
                Ok(child) if child.detached => {
                    return Joined::Ready(started_detached_frame(&child.session_id));
                }
                Ok(child) => child.session_id,
                Err(err) => return Joined::Ready(unstarted_frame(&err)),
            };
            if req.detached && ctx.proto >= 2 {
                let line = json!({ "progress": NOT_DETACHED, "child": child });
                let _ = write_line(out, &line).await;
            }
            let handle = match early {
                Some((handle, key)) if key == child => handle,
                _ => watch.register(&child),
            };
            tracing::info!(
                parent = %ctx.parent,
                %child,
                adapter = %req.adapter,
                "CctuiAgent following spawned child",
            );
            if ctx.proto >= 2 {
                let named = json!({ "progress": spawned_progress(req, &child), "child": child });
                let _ = write_line(out, &named).await;
            }
            spawn_follow(ctx, handle, child)
        }
        CallKind::Message(req) => {
            let handle = watch.register_follow_up(&req.session_id, &req.prompt);
            let send = || ctx.server.message_child(&ctx.machine_key, &ctx.parent, req);
            match crate::callrepeat::until_answered(send).await {
                Ok(true) => watch.note_prompt_open(&req.session_id),
                Ok(false) => {}
                Err(err) => {
                    return Joined::Ready(json!({ "ok": false, "error": err.to_string() }));
                }
            }
            handle.take_over();
            tracing::info!(
                parent = %ctx.parent,
                child = %req.session_id,
                "CctuiAgent following child after follow-up",
            );
            let joined = spawn_follow(ctx, handle, req.session_id.clone());
            if ctx.proto >= 2 {
                let child = &req.session_id;
                let delivered = json!({ "progress": format!("follow-up sent to child session {child}"), "child": child });
                let _ = write_line(out, &delivered).await;
            }
            joined
        }
        CallKind::Attach { session_id } => attach(&ctx.parent, session_id),
        CallKind::WhoAmI { .. }
        | CallKind::Usage { .. }
        | CallKind::ArchiveChild(_)
        | CallKind::DetachChild(_)
        | CallKind::AnswerChild(_)
        | CallKind::Peers
        | CallKind::SendPeer(_)
        | CallKind::Room(_)
        | CallKind::PeerHistory { .. }
        | CallKind::UserActionAdd(_)
        | CallKind::UserActionTick(_)
        | CallKind::Outcome(_)
        | CallKind::Timer(_)
        | CallKind::Schedule(_)
        | CallKind::Context(_)
        | CallKind::Speak(_)
        | CallKind::RelayReady
        | CallKind::RelayWait
        | CallKind::PreviewOpen { .. }
        | CallKind::PreviewClose { .. } => {
            unreachable!("these return above; they have no child to spawn or follow")
        }
    }
}

/// Rejoin `child`'s running follow, else hand back its last finished turn.
/// Only the session that started the follow may.
fn attach(parent: &str, child: &str) -> Joined {
    match join_live(parent, child) {
        Some(Ok(rx)) => {
            tracing::info!(%parent, %child, "CctuiAgent reattached to a running follow");
            return Joined::Waiting { child: child.to_owned(), rx, progress: None };
        }
        Some(Err(())) => return Joined::Ready(not_your_child(child)),
        None => {}
    }
    match crate::followledger::get(child) {
        Some(entry) if entry.parent != parent => Joined::Ready(not_your_child(child)),
        Some(crate::followledger::Entry { finished: Some(finished), .. }) => {
            crate::followledger::mark_delivered(child);
            let age = chrono::Utc::now().timestamp() - finished.at;
            Joined::Ready(annotate(
                finished.frame,
                &format!(
                    "\n\n[the child's last finished turn, which ended {} ago]",
                    human_duration(age)
                ),
            ))
        }
        _ => Joined::Ready(json!({
            "ok": false,
            "error": format!(
                "no CctuiAgent follow of child {child} is known to this machine's daemon, so \
                 there is nothing to reattach to. Read its transcript with CctuiHistory, or \
                 send it a follow-up by passing a prompt with session_id."
            ),
        })),
    }
}

/// Become the call waiting on `child`'s live follow. `None` when nothing
/// follows it (or it already handed its result off); `Err` when another
/// session's call started the follow.
fn join_live(parent: &str, child: &str) -> Option<Result<oneshot::Receiver<Value>, ()>> {
    let follower = followers().lock().unwrap().get(child).cloned()?;
    if *follower.parent.lock().unwrap() != parent {
        return Some(Err(()));
    }
    let (tx, rx) = oneshot::channel();
    let mut slot = follower.slot.lock().unwrap();
    if slot.released {
        return None;
    }
    slot.waiter = Some(tx);
    drop(slot);
    Some(Ok(rx))
}

fn not_your_child(child: &str) -> Value {
    json!({
        "ok": false,
        "error": format!("child {child} was not spawned or followed by this session"),
    })
}

enum Waited {
    Result(Value),
    Expired(Value),
    RelayGone,
}

async fn next_progress(lines: &mut Option<Lines<BufReader<DuplexStream>>>) -> Option<String> {
    match lines {
        Some(lines) => lines.next_line().await.ok().flatten(),
        None => std::future::pending().await,
    }
}

fn waiting_on(line: &str) -> Option<String> {
    let frame: Value = serde_json::from_str(line).ok()?;
    frame.get("waiting_on")?.as_str().map(str::to_owned)
}

/// Wait for a follow's result, forwarding its progress to the relay (or, for a
/// reattach with no progress stream, a keepalive line).
async fn await_follow(
    mut rx: oneshot::Receiver<Value>,
    progress: Option<DuplexStream>,
    out: &mut (impl AsyncWriteExt + Unpin),
    timeout: Duration,
    child: &str,
    proto: u64,
) -> Waited {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut lines = progress.map(|p| BufReader::new(p).lines());
    let mut keepalive = tokio::time::interval(PROGRESS_EVERY);
    keepalive.tick().await;
    loop {
        tokio::select! {
            result = &mut rx => {
                return Waited::Result(result.unwrap_or_else(|_| superseded_frame()));
            }
            () = &mut deadline => return Waited::Expired(window_expired_frame(timeout, child)),
            line = next_progress(&mut lines) => match line {
                Some(line) => {
                    if let Some(prompt) = waiting_on(&line) {
                        return Waited::Expired(prompt_frame(child, &prompt));
                    }
                    let sent = out.write_all(format!("{line}\n").as_bytes()).await;
                    if sent.is_err() || out.flush().await.is_err() {
                        return Waited::RelayGone;
                    }
                }
                None => lines = None,
            },
            _ = keepalive.tick(), if lines.is_none() && proto >= 2 => {
                let line = format!("waiting on child session {child}");
                let frame = json!({ "progress": line, "child": child });
                if write_line(out, &frame).await.is_err() {
                    return Waited::RelayGone;
                }
            }
        }
    }
}

/// A spawn, follow-up or reattach, answered on `out`. A result the relay can no
/// longer take goes to the parent instead.
async fn run_followed_call(
    server: &ServerClient,
    machine_key: &str,
    call: Call,
    out: &mut (impl AsyncWriteExt + Unpin),
) {
    let note = dispatch_note(&call.kind, call.timeout);
    let ctx = FollowCtx {
        server: server.clone(),
        machine_key: machine_key.to_owned(),
        parent: call.session_id.clone(),
        proto: call.proto,
        silent_grace: SILENT_CHILD_GRACE,
    };
    let (child, frame) = match start_or_join(&ctx, &call.kind, out).await {
        Joined::Ready(frame) => (None, frame),
        Joined::Waiting { child, rx, progress } => {
            match await_follow(rx, progress, out, call.timeout, &child, call.proto).await {
                Waited::Result(frame) => (Some(child), frame),
                Waited::Expired(frame) => (None, frame),
                Waited::RelayGone => return,
            }
        }
    };
    if write_line(out, &annotate(frame.clone(), &note)).await.is_err()
        && let Some(child) = child
    {
        deliver_to_parent(&ctx, &child, &frame).await;
    }
}

/// Pick up what a previous daemon image left: its pending follows died with it,
/// so they are followed again with their results bound for the parent, and
/// results that never reached their parent are delivered.
fn resume_follows(
    server: &ServerClient,
    machine_key: &str,
    entries: Vec<(String, crate::followledger::Entry)>,
) {
    for (child, entry) in entries {
        let ctx = FollowCtx {
            server: server.clone(),
            machine_key: machine_key.to_owned(),
            parent: entry.parent.clone(),
            proto: 1,
            silent_grace: FOLLOW_CAP,
        };
        match entry.finished {
            None => {
                tracing::info!(parent = %entry.parent, %child, "CctuiAgent resuming a follow");
                let handle = crate::childwatch::global().register_bound(&child);
                drop(start_follow(ctx, handle, child, tokio::io::sink()));
            }
            Some(finished) if !finished.delivered => {
                tokio::spawn(async move { deliver_to_parent(&ctx, &child, &finished.frame).await });
            }
            Some(_) => {}
        }
    }
}

async fn handle_connection(stream: UnixStream, server: ServerClient, machine_key: String) {
    let peer_pid = stream.peer_cred().ok().and_then(|cred| cred.pid());
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    let Ok(Some(line)) = lines.next_line().await else { return };
    let call = match parse_call(&line)
        .and_then(|call| {
            let known = verify_caller(&call.session_id, peer_pid)?;
            Ok(if known { call } else { without_ticket(call) })
        })
        .and_then(|call| admit_call(&call.kind, crate::serverfeatures::current()).map(|()| call))
    {
        Ok(call) => call,
        Err(err) => {
            let _ = write_line(&mut write_half, &json!({ "ok": false, "error": err })).await;
            return;
        }
    };
    let answered = run_unfollowed_call(&server, &machine_key, &call).await;
    if let Some(frame) = answered.unwrap_or_else(|err| Some(error_frame(err))) {
        let _ = write_line(&mut write_half, &frame).await;
        return;
    }
    run_followed_call(&server, &machine_key, call, &mut write_half).await;
}

/// Serve the agent-tool socket until `shutdown`.
pub async fn serve(
    path: PathBuf,
    server: ServerClient,
    machine_key: String,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    resume_follows(&server, &machine_key, crate::followledger::all());
    let listener = crate::runtime::bind_private_socket(&path)?;
    tracing::info!(socket = %path.display(), "CctuiAgent tool listener ready");
    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                let _ = std::fs::remove_file(&path);
                return Ok(());
            }
            accept = listener.accept() => {
                let (stream, _) = accept?;
                let server = server.clone();
                let machine_key = machine_key.clone();
                tokio::spawn(handle_connection(stream, server, machine_key));
            }
        }
    }
}

/// Whether the daemon can serve the tool at all: without a machine key there is
/// nobody to authorize a spawn against, so the listener stays off.
#[must_use]
pub fn is_available(machine_key: &str) -> bool {
    !machine_key.trim().is_empty()
}

/// Launch-key → real-session-id map for harnesses that mint their own id.
///
/// A codex thread id / opencode `ses_…` does not exist yet when the relay's
/// argv is baked, so those sessions carry their launch key as `--session`. The
/// server resolves a parent by `sessions.id`, so without this the call would
/// 404 against a key no session row uses.
static SESSION_ALIASES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, String>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Record that the session launched as `launch_key` really is `session_id`.
pub fn bind_session_alias(launch_key: &str, session_id: &str) {
    if launch_key.trim().is_empty() || session_id.trim().is_empty() || launch_key == session_id {
        return;
    }
    if let Ok(mut map) = SESSION_ALIASES.lock() {
        map.insert(launch_key.to_owned(), session_id.to_owned());
    }
}

/// Resolve a relay-supplied session id through [`bind_session_alias`]. An id
/// that was never aliased is already the real one and passes through.
#[must_use]
pub fn resolve_session_alias(id: &str) -> String {
    SESSION_ALIASES
        .lock()
        .ok()
        .and_then(|map| map.get(id).cloned())
        .unwrap_or_else(|| id.to_owned())
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProcStamp {
    pid: u32,
    start: u64,
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
const MAX_ANCESTRY: usize = 64;

#[cfg(any(target_os = "linux", target_os = "macos"))]
static SESSION_ROOTS: LazyLock<Mutex<HashMap<String, ProcStamp>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Only callers inside `pid`'s process tree may act as `session_key`.
pub fn bind_session_root(session_key: &str, pid: u32) {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if !session_key.trim().is_empty()
        && let Some((_, start)) = proc_stat(pid)
        && let Ok(mut map) = SESSION_ROOTS.lock()
    {
        map.insert(session_key.to_owned(), ProcStamp { pid, start });
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = (session_key, pid);
}

/// `(ppid, starttime)` from `/proc/<pid>/stat`. `comm` may hold spaces and
/// parentheses, so fields are counted from its last `)`.
#[cfg(target_os = "linux")]
fn proc_stat(pid: u32) -> Option<(u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
    Some((fields.get(1)?.parse().ok()?, fields.get(19)?.parse().ok()?))
}

/// `(ppid, start in microseconds since 1970)`. Of another user's process macOS tells nothing.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn proc_stat(pid: u32) -> Option<(u32, u64)> {
    let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
    let pid = i32::try_from(pid).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    // SAFETY: the kernel writes at most `size` bytes, the size of `info`, whose fields are all
    // integers, for which zero is a value.
    let info = unsafe {
        let got =
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size);
        (got == size).then(|| info.assume_init())
    }?;
    let start = info.pbi_start_tvsec.checked_mul(1_000_000)?.checked_add(info.pbi_start_tvusec)?;
    Some((info.pbi_ppid, start))
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn ancestry(pid: u32, read_proc: impl Fn(u32) -> Option<(u32, u64)>) -> Vec<ProcStamp> {
    let mut chain = Vec::new();
    let mut current = pid;
    while current > 1 && chain.len() < MAX_ANCESTRY {
        let Some((parent, start)) = read_proc(current) else { break };
        chain.push(ProcStamp { pid: current, start });
        current = parent;
    }
    chain
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
const NOT_THIS_SESSION: &str = "refused: this call does not come from the session it names";

#[cfg(any(target_os = "linux", target_os = "macos", test))]
/// Whether a caller whose process ancestry is `chain` may act as `claimed`.
/// The nearest ancestor that is a session root decides; a caller under no root
/// may only name a session that has none. `true`: it was started by `claimed`.
fn caller_may_act_as(
    claimed: &str,
    chain: &[ProcStamp],
    roots: &[(String, ProcStamp)],
) -> Result<bool, String> {
    let nearest = chain.iter().find_map(|node| {
        let owners: Vec<&str> =
            roots.iter().filter(|(_, root)| root == node).map(|(s, _)| s.as_str()).collect();
        (!owners.is_empty()).then_some(owners)
    });
    let started_by_it = nearest.is_some();
    let allowed = nearest.map_or_else(
        || !roots.iter().any(|(owner, _)| owner == claimed),
        |owners| owners.contains(&claimed),
    );
    if allowed { Ok(started_by_it) } else { Err(NOT_THIS_SESSION.to_owned()) }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn live_roots() -> Vec<(String, ProcStamp)> {
    let Ok(mut map) = SESSION_ROOTS.lock() else { return Vec::new() };
    map.retain(|_, root| proc_stat(root.pid).is_some_and(|(_, start)| start == root.start));
    map.iter().map(|(key, root)| (resolve_session_alias(key), *root)).collect()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn claude_sessions_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(dir).join("sessions"));
    }
    Some(dirs::home_dir()?.join(".claude").join("sessions"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn claude_job_entry(path: &Path) -> Option<(String, ProcStamp)> {
    if path.extension().and_then(std::ffi::OsStr::to_str) != Some("json") {
        return None;
    }
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let job = v.get("jobId")?.as_str()?.to_owned();
    let pid = v
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .or_else(|| path.file_stem()?.to_str()?.parse().ok())?;
    let (_, start) = proc_stat(pid)?;
    is_the_noted_process(&v, start).then_some((job, ProcStamp { pid, start }))
}

/// Whether the process that began at `start` is the one that claude's note is about, and not a
/// later one with its number.
#[cfg(target_os = "linux")]
fn is_the_noted_process(note: &Value, start: u64) -> bool {
    note.get("procStart").is_some_and(|at| {
        at.as_str().map_or_else(|| at.as_u64(), |s| s.parse().ok()) == Some(start)
    })
}

#[cfg(target_os = "macos")]
fn is_the_noted_process(note: &Value, start: u64) -> bool {
    began_before_the_note(note, start)
}

/// `procStart` has another form on macOS. `startedAt`, in milliseconds, is written by the process
/// itself, so a process that began after it only has the number of the one before.
#[cfg(any(target_os = "macos", test))]
fn began_before_the_note(note: &Value, start: u64) -> bool {
    note.get("startedAt")
        .and_then(Value::as_u64)
        .is_some_and(|ms| start <= ms.saturating_add(1).saturating_mul(1000))
}

/// Live claude jobs as roots. The job of `claimed` (its id's first 8 chars)
/// is owned by `claimed`; every other job by a name no session carries. More
/// than one live process for the claimed job is refused outright.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn claude_job_roots_in(dir: &Path, claimed: &str) -> Result<Vec<(String, ProcStamp)>, String> {
    let short = claimed.get(..8);
    let Ok(entries) = std::fs::read_dir(dir) else { return Ok(Vec::new()) };
    let roots: Vec<(String, ProcStamp)> = entries
        .flatten()
        .filter_map(|entry| claude_job_entry(&entry.path()))
        .map(|(job, root)| {
            let owner =
                if Some(job.as_str()) == short { claimed.to_owned() } else { format!("job:{job}") };
            (owner, root)
        })
        .collect();
    let mut mine: Vec<ProcStamp> =
        roots.iter().filter(|(owner, _)| owner == claimed).map(|(_, root)| *root).collect();
    mine.sort_by_key(|root| (root.pid, root.start));
    mine.dedup();
    if mine.len() > 1 {
        return Err(NOT_THIS_SESSION.to_owned());
    }
    Ok(roots)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verify_caller(claimed: &str, peer_pid: Option<i32>) -> Result<bool, String> {
    let chain = peer_pid
        .and_then(|pid| u32::try_from(pid).ok())
        .map_or_else(Vec::new, |pid| ancestry(pid, proc_stat));
    let mut roots = live_roots();
    if let Some(dir) = claude_sessions_dir() {
        roots.extend(claude_job_roots_in(&dir, claimed)?);
    }
    caller_may_act_as(claimed, &chain, &roots)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const fn verify_caller(_claimed: &str, _peer_pid: Option<i32>) -> Result<bool, String> {
    Ok(false)
}

/// Path used when writing a session's MCP config, exposed for the launch path.
#[must_use]
pub fn socket_for_launch() -> &'static Path {
    static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    PATH.get_or_init(socket_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::childwatch::ChildOutcome;

    #[test]
    fn a_launch_key_alias_resolves_a_call_onto_the_real_parent_session() {
        bind_session_alias("launch-key-abc", "thread_0199real");
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "launch-key-abc",
            "args": { "prompt": "review this", "model": "gpt-5.6-sol", "adapter": "codex" },
        })
        .to_string();
        let call = parse_call(&line).unwrap();
        assert_eq!(
            call.session_id, "thread_0199real",
            "a codex/opencode child must be attributed to the thread id the server knows, \
             not the key baked into the relay argv"
        );
    }

    #[test]
    fn an_unaliased_session_id_passes_through() {
        assert_eq!(resolve_session_alias("never-bound"), "never-bound");
    }

    #[test]
    fn a_spawn_call_carries_its_hook_rule_additions() {
        let call = |rules: Value| {
            json!({
                "kind": "spawn_agent",
                "session_id": "parent-1",
                "args": {
                    "adapter": "claude-code", "prompt": "go", "model": "m", "hook_rules": rules,
                },
            })
            .to_string()
        };
        let rules = json!([{"event": "PreToolUse", "tool": "shell", "command": "audit"}]);
        let CallKind::Spawn(req) = parse_call(&call(rules)).unwrap().kind else {
            panic!("expected spawn")
        };
        assert_eq!(req.hook_rules.len(), 1);
        assert_eq!(req.hook_rules[0].command, "audit");
        assert!(parse_call(&call(json!("nope"))).is_err());
    }

    #[test]
    fn parses_a_full_spawn_call() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "parent-1",
            "timeout_secs": 120,
            "proto": 2,
            "args": {
                "adapter": "opencode",
                "prompt": "review the diff",
                "model": "accounts/fireworks/models/kimi-k3",
                "agent_profile": "cctui-reviewer",
                "budget_usd": 0.5,
                "cwd": "/workspace",
                "permission_mode": "auto",
                "name": "reviewer",
            },
        })
        .to_string();
        let call = parse_call(&line).unwrap();
        assert_eq!(call.session_id, "parent-1");
        assert_eq!(call.timeout, Duration::from_mins(2));
        assert_eq!(call.proto, 2);
        let CallKind::Spawn(req) = call.kind else { panic!("expected spawn") };
        assert_eq!(req.adapter, "opencode");
        assert_eq!(req.agent_profile.as_deref(), Some("cctui-reviewer"));
        assert_eq!(req.budget_usd, Some(0.5));
        assert_eq!(req.cwd.as_deref(), Some("/workspace"));
        assert_eq!(req.permission_mode, Some(cctui_proto::adapter::PermissionMode::Auto));
        assert_eq!(req.name.as_deref(), Some("reviewer"));
    }

    fn outcome_call(args: &Value) -> Result<Call, String> {
        parse_call(&json!({ "kind": "outcome", "session_id": "s1", "args": args }).to_string())
    }

    #[test]
    fn an_outcome_call_becomes_a_normalized_tool_declaration() {
        let call = outcome_call(&json!({
            "status": "needs_input",
            "headline": "  Which branch?\nsecond line",
            "body": "  ",
            "evidence": ["https://example.test/a", "https://example.test/a", 7],
        }))
        .unwrap();
        let CallKind::Outcome(req) = call.kind else { panic!("expected an outcome") };
        assert_eq!(req.status, OutcomeStatus::NeedsInput);
        assert_eq!(req.headline, "Which branch?");
        assert_eq!(req.body.as_deref(), Some("Which branch?\nsecond line"));
        assert_eq!(req.evidence, ["https://example.test/a"]);
        assert_eq!(req.source, OutcomeSource::Tool);
        assert!(call_feature(&CallKind::Outcome(req)).is_none(), "outcomes are core");
    }

    #[test]
    fn an_outcome_call_needs_a_declared_status_and_a_headline() {
        let err = outcome_call(&json!({ "headline": "x" })).unwrap_err();
        assert!(err.contains("status must be"), "{err}");
        let err = outcome_call(&json!({ "status": "ended_without_outcome", "headline": "x" }))
            .unwrap_err();
        assert!(err.contains("status must be"), "{err}");
        let err = outcome_call(&json!({ "status": "result", "headline": " " })).unwrap_err();
        assert!(err.contains("headline"), "{err}");
    }

    #[test]
    fn a_timer_call_carries_the_delay_the_prompt_and_a_fresh_tool_use_id() {
        let call = |args: Value| {
            parse_call(&json!({ "kind": "timer", "session_id": "s1", "args": args }).to_string())
        };
        let first = call(json!({ "delay_secs": 600, "prompt": " check CI " })).unwrap();
        let CallKind::Timer(body) = &first.kind else { panic!("expected a timer") };
        assert_eq!(body["delay_secs"], json!(600));
        assert_eq!(body["prompt"], "check CI");
        let second = call(json!({ "delay_secs": 600, "prompt": "check CI" })).unwrap();
        let CallKind::Timer(other) = &second.kind else { panic!("expected a timer") };
        assert_ne!(body["tool_use_id"], other["tool_use_id"], "each call is its own timer");
        assert_eq!(call_feature(&first.kind), Some(Feature::Automation));
        assert!(call(json!({ "prompt": "x" })).unwrap_err().contains("delay_secs"));
        let negative = call(json!({ "delay_secs": -5, "prompt": "x" })).unwrap_err();
        assert!(negative.contains("delay_secs"));
        assert!(call(json!({ "delay_secs": 60, "prompt": " " })).unwrap_err().contains("prompt"));
    }

    #[test]
    fn a_schedule_call_leaves_nothing_out_in_silence() {
        let call = |args: Value| {
            parse_call(&json!({ "kind": "schedule", "session_id": "s1", "args": args }).to_string())
                .map(|call| call.kind)
        };
        let args = json!({ "action": " Create ", "name": "n", "times": "every day at 07:17",
                           "adapter": "Claude", "permission_mode": "auto", "machine": " " });
        let kind = call(args).unwrap();
        assert_eq!(call_feature(&kind), Some(Feature::Automation));
        let CallKind::Schedule(req) = kind else { panic!("expected a schedule call") };
        let want = ScheduleToolRequest {
            action: "create".into(),
            name: Some("n".into()),
            times: Some("every day at 07:17".into()),
            adapter: Some("claude-code".into()),
            permission_mode: Some(cctui_proto::adapter::PermissionMode::Auto),
            ..ScheduleToolRequest::default()
        };
        assert_eq!(*req, want);
        for (args, field) in [
            (json!({ "action": "create", "cwd": "/w" }), "cwd"),
            (json!({ "action": "create", "permission_mode": "root" }), "root"),
            (json!({ "name": "n" }), "action"),
        ] {
            let why = call(args).unwrap_err();
            assert!(why.contains(field), "{why}");
        }
    }

    #[test]
    fn a_timer_result_says_whether_the_session_stays_or_is_archived() {
        let refused = render_timer_result(&json!({ "error": "timer budget spent", "timer": null }));
        assert_eq!(refused["error"], "rejected: timer budget spent");
        let at = "2026-11-16T10:00:00Z";
        let text = |timer: Value| {
            let frame = render_timer_result(&json!({ "error": null, "timer": timer }));
            assert_eq!(frame["ok"], json!(true), "{frame}");
            frame["result"].as_str().unwrap().to_owned()
        };
        assert!(text(json!({ "mode": "tick", "fires_at": at })).contains("this session wakes at"));
        let archived = json!({ "mode": "event", "fires_at": at, "archives": true });
        assert!(text(archived).contains("will be archived"));
        let waits = json!({ "mode": "event", "fires_at": at, "archives": true, "waits": true });
        let waits = text(waits);
        assert!(waits.contains("Until then it stays") && !waits.contains("shortly"), "{waits}");
        let kept = json!({ "mode": "event", "fires_at": at, "archives": false });
        assert!(text(kept).contains("the session stays"));
        let again = json!({ "mode": "event", "fires_at": at, "deduplicated": true });
        assert!(text(again).contains("already queued"));
        assert_eq!(render_timer_result(&json!({}))["ok"], json!(false));
    }

    #[test]
    fn an_outcome_result_names_the_rejection_or_the_recorded_headline() {
        let refused = render_outcome_result(&DeclareOutcomeResult {
            error: Some("headline is required".to_owned()),
            outcome: None,
            callback_queued: false,
        });
        assert_eq!(refused["ok"], json!(false));
        assert!(refused["error"].as_str().unwrap().starts_with("rejected: "));
        let stored = render_outcome_result(&DeclareOutcomeResult {
            error: None,
            outcome: Some(cctui_proto::api::outcome::SessionOutcome {
                id: uuid::Uuid::nil(),
                session_id: "s1".to_owned(),
                dispatch_id: None,
                turn_seq: None,
                status: OutcomeStatus::Result,
                headline: "Opened PR 12".to_owned(),
                body: None,
                evidence: Vec::new(),
                source: OutcomeSource::Tool,
                created_at: chrono::Utc::now(),
            }),
            callback_queued: true,
        });
        let text = stored["result"].as_str().unwrap();
        assert!(text.contains("result — Opened PR 12"), "{text}");
        assert!(text.contains("notify_url"), "{text}");
    }

    #[test]
    fn a_user_action_add_normalizes_its_kind_and_blocking_defaults() {
        let line = json!({
            "kind": "user_action_add",
            "session_id": "s1",
            "args": { "title": "  Approve PR #12  ", "kind": "nonsense" },
        })
        .to_string();
        let CallKind::UserActionAdd(body) = parse_call(&line).unwrap().kind else {
            panic!("expected an add")
        };
        assert_eq!(body["title"], json!("Approve PR #12"));
        assert_eq!(body["kind"], json!("action"));
        assert_eq!(body["blocking"], json!(false));
        assert!(body["detail"].is_null());
    }

    #[test]
    fn a_user_action_add_keeps_a_known_kind_and_a_blocking_flag() {
        let line = json!({
            "kind": "user_action_add",
            "session_id": "s1",
            "args": {
                "title": "Pick a layout",
                "kind": "decision",
                "blocking": true,
                "detail": " two options ",
            },
        })
        .to_string();
        let CallKind::UserActionAdd(body) = parse_call(&line).unwrap().kind else {
            panic!("expected an add")
        };
        assert_eq!(body["kind"], json!("decision"));
        assert_eq!(body["blocking"], json!(true));
        assert_eq!(body["detail"], json!("two options"));
    }

    #[test]
    fn a_user_action_add_passes_its_options_on_and_the_list_shows_them() {
        let line = json!({
            "kind": "user_action_add",
            "session_id": "s1",
            "args": {
                "title": "Ship it?",
                "options": [{ "label": "Yes", "description": " today ", "recommended": true }, "No"],
                "multi": true,
            },
        })
        .to_string();
        let CallKind::UserActionAdd(body) = parse_call(&line).unwrap().kind else {
            panic!("expected an add")
        };
        assert_eq!(
            body["options"],
            json!([
                { "label": "Yes", "description": "today", "recommended": true },
                { "label": "No", "description": null, "recommended": false },
            ])
        );
        assert_eq!(body["multi"], json!(true));
        let mut item = body;
        item["id"] = json!("a1");
        assert_eq!(render_user_action(&item), "[ ] Ship it? [Yes | No] (action, id a1)");
    }

    #[test]
    fn a_tick_needs_an_id_and_a_terminal_status() {
        let ok = json!({
            "kind": "user_action_tick",
            "session_id": "s1",
            "args": { "id": "abc", "status": "dropped", "note": " never mind " },
        })
        .to_string();
        let CallKind::UserActionTick(body) = parse_call(&ok).unwrap().kind else {
            panic!("expected a tick")
        };
        assert_eq!(body["id"], json!("abc"));
        assert_eq!(body["status"], json!("dropped"));
        assert_eq!(body["note"], json!("never mind"));

        let no_id = json!({ "kind": "user_action_tick", "session_id": "s1", "args": {} });
        assert!(parse_call(&no_id.to_string()).is_err());
        let bad_status = json!({
            "kind": "user_action_tick",
            "session_id": "s1",
            "args": { "id": "abc", "status": "open" },
        });
        let err = parse_call(&bad_status.to_string()).unwrap_err();
        assert!(err.contains("done"), "{err}");
    }

    #[test]
    fn the_rendered_list_names_open_blocking_items_and_who_resolved_the_rest() {
        let payload = json!({
            "list": {
                "session_id": "s1",
                "items": [
                    {
                        "id": "id-1",
                        "title": "Approve PR #12",
                        "kind": "decision",
                        "blocking": true,
                        "status": "open",
                    },
                    {
                        "id": "id-2",
                        "title": "Run gcloud auth login",
                        "kind": "action",
                        "status": "done",
                        "resolved_by": "user",
                        "note": "token received",
                    },
                ],
            },
            "added": "id-1",
        });
        let text = render_user_action_result(&payload);
        assert!(text.contains("user actions (1 open of 2):"), "{text}");
        assert!(text.contains("[ ] BLOCKING Approve PR #12 (decision, id id-1)"), "{text}");
        assert!(text.contains("[done by user] Run gcloud auth login (id id-2)"), "{text}");
        assert!(text.contains("token received"), "{text}");
        assert!(text.contains("item id: id-1"), "{text}");
    }

    #[test]
    fn a_rejection_is_rendered_with_the_list_so_the_model_sees_the_true_state() {
        let text = render_user_action_result(&json!({
            "error": "title is required and was empty",
            "list": { "session_id": "s1", "items": [] },
        }));
        assert!(text.starts_with("rejected: title is required"), "{text}");
        assert!(text.contains("the user action list is empty"), "{text}");
    }

    fn context_call(args: &Value) -> Result<ContextToolRequest, String> {
        let line = json!({ "kind": "context", "session_id": "s1", "args": args }).to_string();
        match parse_call(&line)?.kind {
            CallKind::Context(req) => Ok(req),
            other => panic!("expected a context call, got {other:?}"),
        }
    }

    #[test]
    fn a_context_call_needs_a_known_action() {
        assert!(context_call(&json!({})).unwrap_err().contains("action is required"));
        let err = context_call(&json!({ "action": "delete", "name": "x" })).unwrap_err();
        assert!(err.contains("got delete"), "{err}");
        let list = context_call(&json!({ "action": "List", "kind": "rule" })).unwrap();
        assert_eq!(list.action, "list");
        assert_eq!(list.kind.as_deref(), Some("rule"));
    }

    #[test]
    fn a_context_show_needs_a_name_and_defaults_to_a_memory() {
        assert!(context_call(&json!({ "action": "show" })).is_err());
        let req = context_call(&json!({ "action": "show", "name": " wt " })).unwrap();
        assert_eq!(req.name.as_deref(), Some("wt"));
        assert_eq!(req.kind.as_deref(), Some("memory"));
    }

    #[test]
    fn a_context_save_validates_kind_mode_name_and_body() {
        let base = |extra: Value| {
            let mut a = json!({ "action": "save", "kind": "memory", "name": "wt", "body": "b" });
            a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            context_call(&a)
        };
        let err = base(json!({ "kind": "prompt" })).unwrap_err();
        assert_eq!(err, "kind must be memory or rule");
        assert!(base(json!({ "kind": null })).is_err());
        assert!(base(json!({ "name": "" })).is_err());
        assert!(base(json!({ "body": "   " })).unwrap_err().contains("body is required"));
        assert!(base(json!({ "mode": "upsert" })).unwrap_err().contains("mode must be"));

        let created = base(json!({})).unwrap();
        assert_eq!(created.mode.as_deref(), Some("create"));
        assert_eq!(created.title.as_deref(), Some("wt"), "a create titles itself by its name");
        assert!(created.match_.is_none());

        let appended = base(json!({ "mode": "append" })).unwrap();
        assert!(appended.title.is_none(), "an append keeps the item's own title");

        let rule = base(json!({
            "kind": "rule",
            "title": "Worktrees",
            "match": { "adapters": ["codex"], "paths": ["/w/repo"] },
        }))
        .unwrap();
        assert_eq!(rule.kind.as_deref(), Some("rule"));
        assert_eq!(rule.title.as_deref(), Some("Worktrees"));
        let m = rule.match_.expect("match passes through");
        assert_eq!(m.adapters, ["codex"]);
        assert_eq!(m.paths, ["/w/repo"]);
        assert!(base(json!({ "match": { "adapters": "codex" } })).is_err());
    }

    #[test]
    fn a_context_attach_needs_names_and_dedupes_them() {
        assert!(context_call(&json!({ "action": "attach" })).is_err());
        assert!(context_call(&json!({ "action": "attach", "names": ["  ", ""] })).is_err());
        let args = json!({ "action": "attach", "names": [" wt ", "wt", "ops", 3] });
        let req = context_call(&args).unwrap();
        assert_eq!(req.names, ["wt", "ops"]);
    }

    fn entry(name: &str, kind: &str) -> ContextToolEntry {
        ContextToolEntry {
            kind: kind.to_owned(),
            name: name.to_owned(),
            title: format!("{name} title"),
            enabled: true,
            version: 2,
            ..ContextToolEntry::default()
        }
    }

    #[test]
    fn a_context_list_renders_one_line_per_item_with_provenance() {
        assert_eq!(
            render_context_result("list", &ContextToolResponse::default()),
            "no context items"
        );
        let mut proposed = entry("wt", "rule");
        proposed.enabled = false;
        proposed.pending = true;
        proposed.created_by_session = Some("s-9".to_owned());
        let r = ContextToolResponse {
            items: vec![entry("ops", "memory"), proposed],
            ..ContextToolResponse::default()
        };
        let text = render_context_result("list", &r);
        assert_eq!(
            text,
            "ops (memory) — ops title · v2 · enabled\n\
             wt (rule) — wt title · v2 · disabled · pending approval · saved by session s-9"
        );
    }

    #[test]
    fn a_context_show_renders_the_header_then_the_body() {
        let r = ContextToolResponse {
            item: Some(entry("ops", "memory")),
            body: Some("no prod\n".to_owned()),
            ..ContextToolResponse::default()
        };
        assert_eq!(
            render_context_result("show", &r),
            "ops (memory) — ops title · v2 · enabled\n\nno prod"
        );
    }

    #[test]
    fn a_context_entry_renders_the_filter_the_server_summarized() {
        let mut scoped = entry("wt", "rule");
        scoped.match_summary = Some("machines=dev1 (3d3d04a3…), paths=/w/repo".to_owned());
        let mut any = entry("ops", "memory");
        any.match_summary = Some("everywhere".to_owned());
        let r = ContextToolResponse { items: vec![scoped, any], ..ContextToolResponse::default() };
        assert_eq!(
            render_context_result("list", &r),
            "wt (rule) — wt title · v2 · enabled · match: machines=dev1 (3d3d04a3…), paths=/w/repo\n\
             ops (memory) — ops title · v2 · enabled · match: everywhere"
        );
    }

    #[test]
    fn a_context_save_says_whether_it_is_live_or_awaiting_approval() {
        let saved = ContextToolResponse {
            item: Some(entry("ops", "memory")),
            ..ContextToolResponse::default()
        };
        assert_eq!(render_context_result("save", &saved), "saved memory `ops` (v2)");
        let proposed = ContextToolResponse {
            item: Some(entry("wt", "rule")),
            pending: true,
            ..ContextToolResponse::default()
        };
        let text = render_context_result("save", &proposed);
        assert!(text.starts_with("proposed rule `wt` — pending the user's approval"), "{text}");
        assert!(text.contains("does not apply until they approve it"), "{text}");
    }

    #[test]
    fn a_context_attach_names_the_file_and_the_unknown_names() {
        let r = ContextToolResponse {
            path: Some("/tmp/cctui-uploads/s1/context.md".to_owned()),
            attached: vec!["wt".to_owned(), "ops".to_owned()],
            unknown: vec!["ghost".to_owned()],
            ..ContextToolResponse::default()
        };
        assert_eq!(
            render_context_result("attach", &r),
            "attached wt, ops — read `/tmp/cctui-uploads/s1/context.md`\nunknown: ghost"
        );
        let none = ContextToolResponse {
            unknown: vec!["ghost".to_owned()],
            ..ContextToolResponse::default()
        };
        assert_eq!(render_context_result("attach", &none), "nothing attached\nunknown: ghost");
    }

    fn kind_of(value: &Value) -> CallKind {
        parse_call(&value.to_string()).unwrap().kind
    }

    #[test]
    fn preview_open_is_refused_with_previews_off() {
        let off = FeatureSet::all().without(Feature::Previews);
        for kind in ["preview_open", "preview_close"] {
            let call =
                kind_of(&json!({ "kind": kind, "session_id": "s1", "args": { "port": 5173 } }));
            let err = admit_call(&call, off).unwrap_err();
            assert!(err.contains("previews is switched off"), "{err}");
            for on in [FeatureSet::all(), crate::serverfeatures::from_off(&[])] {
                assert!(admit_call(&call, on).is_ok(), "{kind} served with previews on");
            }
        }
    }

    #[test]
    fn an_agent_call_is_refused_when_its_feature_is_off_and_core_calls_never_are() {
        let gated = [
            (json!({ "kind": "peers", "session_id": "s1" }), Feature::Rooms),
            (
                json!({ "kind": "speak", "session_id": "s1", "args": { "text": "hi" } }),
                Feature::Voice,
            ),
            (
                json!({
                    "kind": "archive_child", "session_id": "s1", "args": { "session_id": "c1" }
                }),
                Feature::ChildSessions,
            ),
        ];
        for (line, feature) in gated {
            let call = kind_of(&line);
            assert_eq!(call_feature(&call), Some(feature));
            assert!(admit_call(&call, FeatureSet::all().without(feature)).is_err(), "{line}");
            assert!(admit_call(&call, FeatureSet::none().with(feature)).is_ok(), "{line}");
        }
        let core = [
            json!({ "kind": "usage", "session_id": "s1", "args": {} }),
            json!({ "kind": "relay_ready", "session_id": "s1" }),
            json!({ "kind": "relay_wait", "session_id": "s1" }),
        ];
        for line in core {
            assert!(admit_call(&kind_of(&line), FeatureSet::none()).is_ok(), "{line}");
        }
    }

    #[test]
    fn the_relay_readiness_ops_parse_without_any_args() {
        let ready = json!({ "kind": "relay_ready", "session_id": "s1" }).to_string();
        assert!(matches!(parse_call(&ready).unwrap().kind, CallKind::RelayReady));
        let wait = json!({ "kind": "relay_wait", "session_id": "s1", "timeout_secs": 8 });
        let call = parse_call(&wait.to_string()).unwrap();
        assert!(matches!(call.kind, CallKind::RelayWait));
        assert_eq!(call.timeout, Duration::from_secs(8));
    }

    #[test]
    fn a_session_id_arg_turns_the_call_into_a_follow_up() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "parent-1",
            "args": { "session_id": "child-9", "prompt": "and check the tests" },
        })
        .to_string();
        let call = parse_call(&line).unwrap();
        let CallKind::Message(req) = call.kind else { panic!("expected message") };
        assert_eq!(req.session_id, "child-9");
        assert_eq!(req.prompt, "and check the tests");
    }

    #[test]
    fn a_session_id_without_a_prompt_is_a_reattach() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "parent-1",
            "args": { "session_id": "child-9", "model": "m" },
        })
        .to_string();
        let call = parse_call(&line).unwrap();
        let CallKind::Attach { session_id } = call.kind else { panic!("expected attach") };
        assert_eq!(session_id, "child-9");
        assert!(
            dispatch_note(&CallKind::Attach { session_id }, call.timeout).contains("reattached")
        );
    }

    #[test]
    fn proto_defaults_to_1_for_old_relays() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "p",
            "args": { "adapter": "codex", "prompt": "go", "model": "gpt-5.6-sol" },
        })
        .to_string();
        assert_eq!(parse_call(&line).unwrap().proto, 1);
    }

    #[test]
    fn blank_optional_args_are_dropped_not_forwarded_empty() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "p",
            "args": { "adapter": "codex", "prompt": "go", "model": "gpt-5.6-sol", "cwd": "",
                      "permission_mode": "notamode" },
        })
        .to_string();
        let call = parse_call(&line).unwrap();
        let CallKind::Spawn(req) = call.kind else { panic!("expected spawn") };
        assert!(req.cwd.is_none());
        assert!(req.permission_mode.is_none());
    }

    #[test]
    fn a_spawn_without_a_model_is_rejected_and_the_error_says_where_to_find_one() {
        for args in [
            json!({ "adapter": "claude-code", "prompt": "go" }),
            json!({ "adapter": "claude-code", "prompt": "go", "model": "   " }),
            json!({ "adapter": "claude-code", "prompt": "go", "model": "" }),
        ] {
            let line =
                json!({ "kind": "spawn_agent", "session_id": "p", "args": args }).to_string();
            let Err(err) = parse_call(&line) else { panic!("a spawn without a model must fail") };
            assert!(err.contains("model is required"), "{err}");
            assert!(err.contains("never falls back"), "{err}");
            assert!(err.contains("per_model"), "{err}");
        }
    }

    #[test]
    fn the_missing_model_error_names_no_concrete_model_id() {
        let err = missing_model_error();
        for stale in ["claude-opus", "claude-sonnet", "claude-haiku", "claude-fable", "gpt-5"] {
            assert!(!err.contains(stale), "compiled-in model id {stale:?} in: {err}");
        }
    }

    #[test]
    fn a_model_id_absent_from_any_list_still_parses() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "p",
            "args": { "adapter": "claude-code", "prompt": "go", "model": "claude-opus-9-9[1m]" },
        })
        .to_string();
        let CallKind::Spawn(req) = parse_call(&line).expect("parses").kind else {
            panic!("expected a spawn")
        };
        assert_eq!(req.model.as_deref(), Some("claude-opus-9-9[1m]"));
    }

    #[test]
    fn a_spawn_with_a_model_still_parses_unchanged() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "p",
            "args": { "adapter": "claude", "prompt": "go", "model": " claude-opus-5[1m] " },
        })
        .to_string();
        let CallKind::Spawn(req) = parse_call(&line).unwrap().kind else {
            panic!("expected spawn")
        };
        assert_eq!(req.model.as_deref(), Some("claude-opus-5[1m]"));
        assert_eq!(req.adapter, "claude-code");
    }

    fn spawn_args(args: &Value) -> Result<SpawnChildRequest, String> {
        let line = json!({ "kind": "spawn_agent", "session_id": "p", "args": args }).to_string();
        match parse_call(&line)?.kind {
            CallKind::Spawn(req) => Ok(req),
            other => panic!("expected a spawn, got {other:?}"),
        }
    }

    #[test]
    fn a_spawn_carries_a_valid_effort_for_claude_and_codex() {
        let claude = spawn_args(&json!({
            "adapter": "claude", "prompt": "go", "model": "claude-opus-5-5", "effort": " High ",
        }))
        .unwrap();
        assert_eq!(claude.effort.as_deref(), Some("high"));
        let codex = spawn_args(&json!({
            "adapter": "codex", "prompt": "go", "model": "gpt-5.6-sol", "effort": "xhigh",
        }))
        .unwrap();
        assert_eq!(codex.effort.as_deref(), Some("xhigh"));
        let none =
            spawn_args(&json!({ "adapter": "codex", "prompt": "go", "model": "gpt-5.6-sol" }))
                .unwrap();
        assert!(none.effort.is_none());
    }

    #[test]
    fn an_invalid_effort_is_rejected_naming_the_allowed_levels() {
        let err = spawn_args(&json!({
            "adapter": "claude-code", "prompt": "go", "model": "claude-opus-5-5", "effort": "ultra",
        }))
        .unwrap_err();
        assert!(err.contains("\"ultra\""), "{err}");
        assert!(err.contains("low, medium, high, xhigh, max"), "{err}");
        let err = spawn_args(&json!({
            "adapter": "codex", "prompt": "go", "model": "gpt-5.6-sol", "effort": "huge",
        }))
        .unwrap_err();
        assert!(err.contains("low, medium, high, xhigh, max, ultra"), "{err}");
        let err = spawn_args(&json!({
            "adapter": "opencode", "prompt": "go", "model": "kimi-k3", "effort": "high",
        }))
        .unwrap_err();
        assert!(err.contains("takes no effort"), "{err}");
    }

    #[test]
    fn a_model_with_an_effort_suffix_is_rejected_with_a_pointer_to_effort() {
        let err = spawn_args(&json!({
            "adapter": "claude-code", "prompt": "go", "model": "claude-opus-5-5[1m]:medium",
        }))
        .unwrap_err();
        assert!(err.contains("\"claude-opus-5-5[1m]\""), "{err}");
        assert!(err.contains("effort \"medium\""), "{err}");
        let tagged = spawn_args(&json!({
            "adapter": "opencode", "prompt": "go", "model": "ollama/qwen3:32b",
        }))
        .unwrap();
        assert_eq!(tagged.model.as_deref(), Some("ollama/qwen3:32b"));
    }

    #[test]
    fn effort_is_ignored_on_a_follow_up() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "p",
            "args": { "session_id": "child-9", "prompt": "carry on", "effort": "bogus" },
        })
        .to_string();
        assert!(matches!(parse_call(&line).unwrap().kind, CallKind::Message(_)));
    }

    #[test]
    fn the_progress_line_and_note_show_the_childs_effort() {
        let req = SpawnChildRequest {
            adapter: "codex".to_owned(),
            model: Some("gpt-5.6-sol".to_owned()),
            effort: Some("high".to_owned()),
            ..SpawnChildRequest::default()
        };
        assert_eq!(spawned_progress(&req, "c1"), "spawned child session c1 · effort high");
        let note = dispatch_note(&CallKind::Spawn(req), Duration::from_mins(1));
        assert!(
            note.contains("spawned on model gpt-5.6-sol · effort high · adapter codex"),
            "{note}"
        );
        let plain = SpawnChildRequest { effort: None, ..SpawnChildRequest::default() };
        assert_eq!(spawned_progress(&plain, "c1"), "spawned child session c1");
    }

    #[test]
    fn a_follow_up_needs_no_model() {
        let line = json!({
            "kind": "spawn_agent",
            "session_id": "p",
            "args": { "session_id": "child-9", "prompt": "carry on" },
        })
        .to_string();
        assert!(matches!(parse_call(&line).unwrap().kind, CallKind::Message(_)));
    }

    #[test]
    fn every_frame_echoes_the_model_and_the_follow_window() {
        let spawn = CallKind::Spawn(SpawnChildRequest {
            adapter: "claude-code".to_owned(),
            prompt: "go".to_owned(),
            model: Some("claude-opus-5[1m]".to_owned()),
            effort: None,
            agent_profile: None,
            budget_usd: None,
            cwd: None,
            permission_mode: None,
            name: None,
            hook_rules: Vec::new(),
            detached: false,
            room: None,
            call_id: None,
        });
        let note = dispatch_note(&spawn, Duration::from_hours(2));
        assert!(note.contains("spawned on model claude-opus-5[1m]"), "{note}");
        assert!(note.contains("adapter claude-code"), "{note}");
        assert!(note.contains("follow window 7200s"), "{note}");

        let ok = annotate(json!({ "ok": true, "result": "all done" }), &note);
        let text = ok["result"].as_str().unwrap();
        assert!(text.starts_with("all done"));
        assert!(text.contains("claude-opus-5[1m]"), "{text}");

        let failed = annotate(json!({ "ok": false, "error": "child agent failed" }), &note);
        assert!(failed["error"].as_str().unwrap().contains("claude-opus-5[1m]"));

        let follow = dispatch_note(
            &CallKind::Message(MessageChildRequest {
                session_id: "child-9".to_owned(),
                prompt: "carry on".to_owned(),
                call_id: None,
            }),
            Duration::from_mins(30),
        );
        assert!(follow.contains("follow-up to child child-9"), "{follow}");
        assert!(follow.contains("follow window 1800s"), "{follow}");
        assert!(follow.contains("`model` is ignored here"), "{follow}");
    }

    #[test]
    fn a_call_without_a_prompt_or_session_is_rejected() {
        let no_prompt =
            json!({ "kind": "spawn_agent", "session_id": "p", "args": { "adapter": "codex" } });
        assert!(parse_call(&no_prompt.to_string()).is_err());
        let no_session = json!({ "kind": "spawn_agent", "args": { "prompt": "x" } });
        assert!(parse_call(&no_session.to_string()).is_err());
        assert!(parse_call("not json").is_err());
        assert!(parse_call(&json!({ "kind": "other" }).to_string()).is_err());
    }

    #[test]
    fn model_spellings_normalize_to_adapter_ids() {
        assert_eq!(normalize_adapter("claude_code"), "claude-code");
        assert_eq!(normalize_adapter("Claude"), "claude-code");
        assert_eq!(normalize_adapter("codex-cli"), "codex");
        assert_eq!(normalize_adapter(" opencode "), "opencode");
        assert_eq!(normalize_adapter("Gemini_CLI"), "gemini");
    }

    #[test]
    fn reply_frames_distinguish_success_failure_and_silence() {
        let out = |text: Option<&str>, err: Option<&str>| ChildOutcome {
            final_text: text.map(str::to_owned),
            error: err.map(str::to_owned),
            local_id: Some("child-7".into()),
            tail_is_thinking: false,
        };
        let ok = reply_frame(&out(Some("verdict: ship"), None));
        assert_eq!(ok["ok"], json!(true));
        let text = ok["result"].as_str().unwrap();
        assert!(text.starts_with("verdict: ship"));
        assert!(text.contains("child-7"), "reply must carry the child id: {text}");

        let failed = reply_frame(&out(None, Some("crashed")));
        assert_eq!(failed["ok"], json!(false));
        assert!(failed["error"].as_str().unwrap().contains("crashed"));

        let partial = reply_frame(&out(Some("got halfway"), Some("killed")));
        assert_eq!(partial["ok"], json!(false));
        let text = partial["error"].as_str().unwrap();
        assert!(text.contains("killed") && text.contains("got halfway"));

        let silent = reply_frame(&out(None, None));
        assert_eq!(silent["ok"], json!(true));
        assert!(silent["result"].as_str().unwrap().contains("without producing any output"));
    }

    #[test]
    fn relayed_child_output_is_capped_with_a_marker() {
        let out = |err: Option<&str>| ChildOutcome {
            final_text: Some(format!("head{}", "</function>\n".repeat(20_000))),
            error: err.map(str::to_owned),
            local_id: Some("child-9".into()),
            tail_is_thinking: false,
        };
        for (frame, key) in
            [(reply_frame(&out(None)), "result"), (reply_frame(&out(Some("x"))), "error")]
        {
            let text = frame[key].as_str().unwrap();
            assert!(text.len() < CHILD_OUTPUT_CAP + 256, "capped: {}", text.len());
            assert!(text.contains("head"));
            assert!(text.contains("[child output truncated: "), "marker present");
            assert!(text.contains("child-9"), "the id line survives the cap");
        }
        let short = reply_frame(&ChildOutcome { final_text: Some("ok".into()), ..out(None) });
        assert!(!short["result"].as_str().unwrap().contains("truncated"));
    }

    #[test]
    fn the_child_output_cap_cuts_on_a_char_boundary() {
        let text = "é".repeat(CHILD_OUTPUT_CAP);
        let capped = cap_child_output(&text);
        assert!(capped.ends_with("bytes elided]"));
        assert!(capped.starts_with('é'));
    }

    #[tokio::test(start_paused = true)]
    async fn follow_child_streams_progress_then_final_result() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        let observer = watch.clone();
        let feeder = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.observe(&cctui_proto::adapter::AdapterEvent::Message {
                local_id: "child-1".into(),
                payload: json!({ "role": "assistant", "text": "all done" }),
                turn_id: None,
            });
            observer.observe(&cctui_proto::adapter::AdapterEvent::SessionEnded {
                local_id: "child-1".into(),
                reason: cctui_proto::adapter::EndReason::Completed,
            });
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_secs(10),
                SILENT_CHILD_GRACE,
                2,
                &mut out,
            )
            .await,
        );
        feeder.await.unwrap();
        assert_eq!(frame["ok"], json!(true));
        assert!(frame["result"].as_str().unwrap().starts_with("all done"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_follow_up_queued_behind_a_peer_turn_returns_its_own_turns_answer() {
        let msg = |role: &str, text: &str, stop: Option<&str>| {
            cctui_proto::adapter::AdapterEvent::Message {
                local_id: "child-1".into(),
                payload: json!({ "role": role, "text": text, "stop_reason": stop }),
                turn_id: None,
            }
        };
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register_follow_up("child-1", "run the QA turn");
        let observer = watch.clone();
        let feeder = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.observe(&msg("assistant", "Received.", Some("end_turn")));
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.observe(&msg("user", "run the QA turn", None));
            observer.observe(&msg("assistant", "QA turn done", Some("end_turn")));
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_secs(10),
                SILENT_CHILD_GRACE,
                2,
                &mut out,
            )
            .await,
        );
        feeder.await.unwrap();
        assert_eq!(frame["ok"], json!(true));
        assert!(frame["result"].as_str().unwrap().starts_with("QA turn done"), "{frame}");
    }

    #[tokio::test(start_paused = true)]
    async fn follow_waits_out_a_background_task_and_returns_the_self_started_turns_answer() {
        use cctui_proto::adapter::AdapterEvent;
        let msg = |role: &str, text: &str, stop: Option<&str>| AdapterEvent::Message {
            local_id: "child-1".into(),
            payload: json!({ "role": role, "text": text, "stop_reason": stop }),
            turn_id: None,
        };
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register_follow_up("child-1", "run the build");
        let observer = watch.clone();
        let feeder = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            observer.observe(&msg("user", "run the build", None));
            observer.observe(&AdapterEvent::ToolUse {
                local_id: "child-1".into(),
                payload: json!({
                    "kind": "tool_result",
                    "content": [{ "type": "text", "text": "Command running in background with ID: bg1. Output is being written to: /tmp/bg1.output" }],
                }),
            });
            observer.observe(&msg(
                "assistant",
                "build running in the background",
                Some("end_turn"),
            ));
            observer.note_turn_end("child-1");
            tokio::time::sleep(Duration::from_millis(100)).await;
            observer.observe(&AdapterEvent::Message {
                local_id: "child-1".into(),
                payload: json!({
                    "role": "user",
                    "meta": true,
                    "text": "<task-notification><task-id>bg1</task-id><status>completed</status></task-notification>",
                }),
                turn_id: None,
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            observer.observe(&msg("assistant", "build passed: all green", Some("end_turn")));
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_secs(10),
                SILENT_CHILD_GRACE,
                2,
                &mut out,
            )
            .await,
        );
        feeder.await.unwrap();
        assert_eq!(frame["ok"], json!(true));
        let text = frame["result"].as_str().unwrap();
        assert!(text.starts_with("build passed: all green"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn follow_keeps_waiting_through_narration_and_returns_the_real_answer() {
        // acceptance: the live failure — narration was returned while the child
        // kept working. The follow must hold until the model says end_turn.
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        let observer = watch.clone();
        let feeder = tokio::spawn(async move {
            let narrate = |text: &str| cctui_proto::adapter::AdapterEvent::Message {
                local_id: "child-1".into(),
                payload: json!({ "role": "assistant", "text": text, "stop_reason": "tool_use" }),
                turn_id: None,
            };
            tokio::time::sleep(Duration::from_millis(30)).await;
            observer.observe(&narrate("Sanity-checking the final diffs by eye."));
            tokio::time::sleep(Duration::from_millis(30)).await;
            observer.observe(&narrate("One more sweep of the remaining unchecked writes."));
            tokio::time::sleep(Duration::from_millis(30)).await;
            observer.observe(&cctui_proto::adapter::AdapterEvent::ToolUse {
                local_id: "child-1".into(),
                payload: json!({ "tool": "Bash" }),
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            observer.observe(&cctui_proto::adapter::AdapterEvent::Message {
                local_id: "child-1".into(),
                payload: json!({
                    "role": "assistant",
                    "text": "done: both commits are in",
                    "stop_reason": "end_turn",
                }),
                turn_id: None,
            });
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_secs(10),
                SILENT_CHILD_GRACE,
                2,
                &mut out,
            )
            .await,
        );
        feeder.await.unwrap();
        assert_eq!(frame["ok"], json!(true));
        let text = frame["result"].as_str().unwrap();
        assert!(text.starts_with("done: both commits are in"), "{text}");
        assert!(!text.contains("Sanity-checking"), "narration must never be the answer: {text}");
    }

    #[tokio::test(start_paused = true)]
    async fn follow_returns_the_answer_of_a_child_that_self_reports_blocked() {
        // acceptance: the follow window must not be waited out by a child whose
        // answer ended in a question, which leaves its job state `blocked`.
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        let observer = watch.clone();
        let feeder = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.observe(&cctui_proto::adapter::AdapterEvent::Message {
                local_id: "child-1".into(),
                payload: json!({ "role": "assistant", "text": "which skill did you mean?" }),
                turn_id: None,
            });
            observer.observe(&cctui_proto::adapter::AdapterEvent::Status {
                local_id: "child-1".into(),
                tempo: Some("blocked".into()),
                state: Some("blocked".into()),
                detail: Some("clarify search".into()),
                activity: None,
                name: None,
                intent: None,
                model: None,
                effort: None,
                permission_mode: None,
                chosen_mode: None,
                children: Vec::new(),
            });
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_secs(10),
                SILENT_CHILD_GRACE,
                2,
                &mut out,
            )
            .await,
        );
        feeder.await.unwrap();
        assert_eq!(frame["ok"], json!(true));
        assert!(frame["result"].as_str().unwrap().starts_with("which skill did you mean?"));
    }

    #[tokio::test(start_paused = true)]
    async fn follow_child_times_out_with_a_follow_up_hint() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        watch.observe(&cctui_proto::adapter::AdapterEvent::SessionStarted {
            local_id: "child-1".into(),
            meta: cctui_proto::adapter::SessionMeta::default(),
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_millis(10),
                SILENT_CHILD_GRACE,
                1,
                &mut out,
            )
            .await,
        );
        assert_eq!(frame["ok"], json!(false));
        let text = frame["error"].as_str().unwrap();
        assert!(text.contains("NOT A CRASH"), "{text}");
        assert!(text.contains("still running"), "{text}");
        assert!(text.contains("on disk"), "{text}");
        assert!(text.contains("session_id"), "{text}");
        assert!(out.is_empty(), "proto 1 must never receive progress frames");
    }

    #[tokio::test(start_paused = true)]
    async fn a_child_that_keeps_working_is_followed_past_the_cap() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register_bound("child-1");
        let hours = Duration::from_hours;
        watch.seen_at("child-1", Instant::now().into_std() + hours(5));
        let mut out: Vec<u8> = Vec::new();
        let mut follow = Box::pin(follow_child_with(
            &handle,
            "child-1",
            FOLLOW_CAP,
            SILENT_CHILD_GRACE,
            1,
            &mut out,
        ));
        let early = tokio::time::timeout(hours(10), &mut follow).await;
        assert!(early.is_err(), "given up on 5 hours after its last sign");
        let frame = follow_result_to_frame(
            tokio::time::timeout(hours(2), follow).await.expect("a silent child is given up on"),
        );
        assert!(frame["error"].as_str().unwrap().contains("will not be delivered"), "{frame}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_child_is_followed_for_as_long_as_it_waits_for_an_answer() {
        use cctui_proto::adapter::AdapterEvent;
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register_bound("child-1");
        let request_id = "r1".to_owned();
        watch.observe(&AdapterEvent::PermissionRequest {
            local_id: "child-1".into(),
            request_id: request_id.clone(),
            tool: "Bash".into(),
            input: json!({}),
            options: Vec::new(),
        });
        let mut out: Vec<u8> = Vec::new();
        let mut follow = Box::pin(follow_child_with(
            &handle,
            "child-1",
            FOLLOW_CAP,
            SILENT_CHILD_GRACE,
            1,
            &mut out,
        ));
        let given_up = tokio::time::timeout(FOLLOW_CAP * 3, &mut follow).await;
        assert!(given_up.is_err(), "given up on while its prompt is open");
        watch.observe(&AdapterEvent::PermissionResolved { local_id: "child-1".into(), request_id });
        let frame = follow_result_to_frame(
            tokio::time::timeout(Duration::from_mins(1), follow).await.expect("nothing holds it"),
        );
        assert!(frame["error"].as_str().unwrap().contains("will not be delivered"), "{frame}");
    }

    #[test]
    fn an_undelivered_result_is_offered_for_as_long_as_the_ledger_keeps_it() {
        let ledger = Duration::from_secs(crate::followledger::RETENTION_SECS.unsigned_abs());
        assert_eq!(DELIVERY_GIVE_UP, ledger);
        assert_eq!(delivery_pause(1, Duration::ZERO), Some(DELIVERY_RETRY));
        let outage = Duration::from_mins(3);
        assert_eq!(delivery_pause(DELIVERY_ATTEMPTS, outage), Some(DELIVERY_SLOW_RETRY));
        assert_eq!(delivery_pause(200, Duration::from_hours(20)), Some(DELIVERY_SLOW_RETRY));
        assert_eq!(delivery_pause(300, DELIVERY_GIVE_UP), None);
    }

    #[test]
    fn a_result_somebody_read_or_a_newer_turn_replaced_is_not_offered_again() {
        let child = "child-offered-again";
        let frame = json!({ "ok": true, "result": "first" });
        assert!(!is_undelivered(child, &frame));
        crate::followledger::finish(child, "parent-o", &frame, false);
        assert!(is_undelivered(child, &frame));
        crate::followledger::mark_delivered(child);
        assert!(!is_undelivered(child, &frame));
        crate::followledger::finish(
            child,
            "parent-o",
            &json!({ "ok": true, "result": "2" }),
            false,
        );
        assert!(!is_undelivered(child, &frame));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_child_fails_fast_instead_of_waiting_out_the_timeout() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        watch.observe(&cctui_proto::adapter::AdapterEvent::SessionStarted {
            local_id: "child-1".into(),
            meta: cctui_proto::adapter::SessionMeta::default(),
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_mins(30),
                Duration::from_millis(10),
                2,
                &mut out,
            )
            .await,
        );
        assert_eq!(frame["ok"], json!(false));
        let text = frame["error"].as_str().unwrap();
        assert!(text.contains("no activity"), "{text}");
        assert!(text.contains("died at startup"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_hookless_child_with_no_events_is_followed_not_declared_dead() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register_follow_up("child-1", "run the release");
        let roster = watch.clone();
        let poller = tokio::spawn(async move {
            loop {
                roster.note_alive(&["child-1"]);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_millis(500),
                Duration::from_millis(10),
                2,
                &mut out,
            )
            .await,
        );
        poller.abort();
        assert_eq!(frame["ok"], json!(false));
        let text = frame["error"].as_str().unwrap();
        assert!(!text.contains("died"), "a live process is never reported dead: {text}");
        assert!(text.contains("NOT A CRASH"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn transcript_growth_behind_a_pending_follow_up_keeps_the_follow_alive() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register_follow_up("child-1", "run the release");
        watch.observe(&cctui_proto::adapter::AdapterEvent::Message {
            local_id: "child-1".into(),
            payload: json!({ "role": "assistant", "text": "baking the image" }),
            turn_id: None,
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_millis(500),
                Duration::from_millis(10),
                2,
                &mut out,
            )
            .await,
        );
        assert_eq!(frame["ok"], json!(false));
        let text = frame["error"].as_str().unwrap();
        assert!(!text.contains("died"), "{text}");
        assert!(text.contains("NOT A CRASH"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_child_that_showed_activity_is_never_failed_fast() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        watch.observe(&cctui_proto::adapter::AdapterEvent::SessionStarted {
            local_id: "child-1".into(),
            meta: cctui_proto::adapter::SessionMeta::default(),
        });
        watch.observe(&cctui_proto::adapter::AdapterEvent::ToolUse {
            local_id: "child-1".into(),
            payload: json!({ "tool": "Bash" }),
        });
        let mut out: Vec<u8> = Vec::new();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_millis(20),
                Duration::from_millis(10),
                1,
                &mut out,
            )
            .await,
        );
        let text = frame["error"].as_str().unwrap();
        assert!(
            text.contains("still running"),
            "a working child must hit the timeout path: {text}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_crashed_child_returns_before_the_timeout() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        let observer = watch.clone();
        let feeder = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.observe(&cctui_proto::adapter::AdapterEvent::SessionEnded {
                local_id: "child-1".into(),
                reason: cctui_proto::adapter::EndReason::Crashed {
                    detail: "gateway rejected the first model call".into(),
                },
            });
        });
        let mut out: Vec<u8> = Vec::new();
        let started = Instant::now();
        let frame = follow_result_to_frame(
            follow_child_with(
                &handle,
                "child-1",
                Duration::from_mins(30),
                Duration::from_mins(30),
                2,
                &mut out,
            )
            .await,
        );
        feeder.await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(30), "must not wait out the timeout");
        assert_eq!(frame["ok"], json!(false));
        assert!(frame["error"].as_str().unwrap().contains("gateway rejected"));
    }

    #[test]
    fn truncated_non_answers_are_detected() {
        assert!(looks_truncated(None));
        assert!(looks_truncated(Some("   \n  ")));
        assert!(looks_truncated(Some("Reviewing the diff.\n\nNow I need to verify key claims:")));
        assert!(looks_truncated(Some("Here is my plan.\n1.")));
        assert!(looks_truncated(Some("First steps:\n-")));
        assert!(looks_truncated(Some("Considering the options:\n2)")));
    }

    #[test]
    fn real_deliverables_are_not_truncated() {
        assert!(!looks_truncated(Some("VERDICT: approve")));
        assert!(!looks_truncated(Some(
            "Findings:\n1. off-by-one at line 4\n2. missing await\n\nOverall: ship after fixes."
        )));
        assert!(!looks_truncated(Some("No issues found.")));
        assert!(!looks_truncated(Some("Line 4: the guard is inverted.")));
    }

    #[test]
    fn only_clean_truncated_turns_are_nudged_never_crashes() {
        let outcome = |text: Option<&str>, err: Option<&str>| ChildOutcome {
            final_text: text.map(str::to_owned),
            error: err.map(str::to_owned),
            local_id: Some("child-1".into()),
            tail_is_thinking: false,
        };
        assert!(should_nudge(&outcome(Some("Now I need to verify key claims:"), None)));
        assert!(should_nudge(&outcome(None, None)));
        assert!(!should_nudge(&outcome(Some("VERDICT: approve"), None)));
        assert!(!should_nudge(&outcome(Some("Now I need to verify:"), Some("crashed"))));
        assert!(!should_nudge(&outcome(None, Some("gateway rejected"))));
        assert!(!should_nudge(&outcome(Some("Findings: none, ship it."), None)));
    }

    #[test]
    fn a_thinking_tail_nudges_even_when_the_held_text_reads_complete() {
        let outcome = |thinking: bool, err: Option<&str>| ChildOutcome {
            final_text: Some("Verified the fix, all tests pass.".to_owned()),
            error: err.map(str::to_owned),
            local_id: Some("child-1".into()),
            tail_is_thinking: thinking,
        };
        assert!(should_nudge(&outcome(true, None)));
        assert!(!should_nudge(&outcome(false, None)));
        assert!(!should_nudge(&outcome(true, Some("crashed"))));
    }

    #[test]
    fn narration_then_thinking_end_nudges_but_a_final_text_after_thinking_does_not() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        watch.observe(&cctui_proto::adapter::AdapterEvent::Message {
            local_id: "child-1".into(),
            payload: json!({ "role": "assistant", "text": "Checked the diff, looks clean." }),
            turn_id: None,
        });
        watch.observe(&cctui_proto::adapter::AdapterEvent::Message {
            local_id: "child-1".into(),
            payload: json!({ "role": "assistant_thinking", "text": "now let me verify" }),
            turn_id: None,
        });
        watch.observe(&cctui_proto::adapter::AdapterEvent::SessionEnded {
            local_id: "child-1".into(),
            reason: cctui_proto::adapter::EndReason::Completed,
        });
        let snap = handle.snapshot().unwrap();
        let Assessment::Finished(outcome) = snap.assess(std::time::Instant::now()) else {
            panic!("ended child must be finished");
        };
        assert!(outcome.tail_is_thinking);
        assert!(should_nudge(&outcome), "stale narration held as final text must nudge");

        let handle = watch.register("child-2");
        watch.observe(&cctui_proto::adapter::AdapterEvent::Message {
            local_id: "child-2".into(),
            payload: json!({ "role": "assistant_thinking", "text": "planning" }),
            turn_id: None,
        });
        watch.observe(&cctui_proto::adapter::AdapterEvent::Message {
            local_id: "child-2".into(),
            payload: json!({ "role": "assistant", "text": "VERDICT: approve" }),
            turn_id: None,
        });
        watch.observe(&cctui_proto::adapter::AdapterEvent::SessionEnded {
            local_id: "child-2".into(),
            reason: cctui_proto::adapter::EndReason::Completed,
        });
        let snap = handle.snapshot().unwrap();
        let Assessment::Finished(outcome) = snap.assess(std::time::Instant::now()) else {
            panic!("ended child must be finished");
        };
        assert!(!outcome.tail_is_thinking);
        assert!(!should_nudge(&outcome));
    }

    #[test]
    fn a_killed_child_is_never_nudged() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let handle = watch.register("child-1");
        watch.observe(&cctui_proto::adapter::AdapterEvent::Message {
            local_id: "child-1".into(),
            payload: json!({ "role": "assistant", "text": "Now I need to verify key claims:" }),
            turn_id: None,
        });
        watch.observe(&cctui_proto::adapter::AdapterEvent::SessionEnded {
            local_id: "child-1".into(),
            reason: cctui_proto::adapter::EndReason::Killed,
        });
        let snap = handle.snapshot().unwrap();
        let Assessment::Finished(outcome) = snap.assess(std::time::Instant::now()) else {
            panic!("killed child must be finished");
        };
        assert!(outcome.error.as_deref().unwrap().contains("killed"));
        assert!(
            !should_nudge(&outcome),
            "a killed child must never be nudged even on truncated text"
        );
    }

    #[test]
    fn a_stopped_child_is_never_told_to_go_on() {
        for said in [None, Some("Now let me check the callers:")] {
            let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
            let handle = watch.register_bound("child-1");
            if let Some(text) = said {
                watch.observe(&cctui_proto::adapter::AdapterEvent::Message {
                    local_id: "child-1".into(),
                    payload: json!({ "role": "assistant", "text": text }),
                    turn_id: None,
                });
            }
            watch.note_stopped("child-1");
            watch.note_turn_end("child-1");
            let later = std::time::Instant::now() + crate::childwatch::DONE_TEXT_GRACE;
            let Assessment::Finished(outcome) = handle.snapshot().unwrap().assess(later) else {
                panic!("a stopped turn is over");
            };
            assert!(!should_nudge(&outcome), "{outcome:?}");
            let frame = reply_frame(&outcome);
            assert_eq!(frame["ok"], json!(false));
            assert!(frame["error"].as_str().unwrap().contains("the user stopped"), "{frame}");
        }
    }

    #[test]
    fn a_speak_call_needs_text_within_the_cap_and_keeps_the_voice() {
        let ok = json!({ "kind": "speak", "session_id": "p", "args": {
            "text": " hi ", "voice": "af_bella", "when_quiet": true, "needs_user": true,
        } });
        let CallKind::Speak(call) = parse_call(&ok.to_string()).unwrap().kind else {
            panic!("expected speak")
        };
        assert_eq!(call.text, "hi");
        assert_eq!(call.voice.as_deref(), Some("af_bella"));
        assert!(call.when_quiet && call.needs_user && !call.replaces);

        let empty = json!({ "kind": "speak", "session_id": "p", "args": { "text": "  " } });
        assert!(parse_call(&empty.to_string()).unwrap_err().contains("text is required"));

        let long = "a".repeat(crate::mcp::SPEAK_MAX_CHARS + 1);
        let too_long = json!({ "kind": "speak", "session_id": "p", "args": { "text": long } });
        assert!(parse_call(&too_long.to_string()).unwrap_err().contains("too long"));
    }

    #[test]
    fn a_usage_call_parses_without_a_prompt_and_carries_the_optional_model() {
        let bare = json!({ "kind": "usage", "session_id": "p", "args": {} }).to_string();
        let call = parse_call(&bare).unwrap();
        assert_eq!(call.session_id, "p");
        let CallKind::Usage { model } = call.kind else { panic!("expected usage") };
        assert!(model.is_none());

        let with_model =
            json!({ "kind": "usage", "session_id": "p", "args": { "model": " claude-opus-5 " } })
                .to_string();
        let CallKind::Usage { model } = parse_call(&with_model).unwrap().kind else {
            panic!("expected usage")
        };
        assert_eq!(model.as_deref(), Some("claude-opus-5"));

        let blank =
            json!({ "kind": "usage", "session_id": "p", "args": { "model": "  " } }).to_string();
        let CallKind::Usage { model } = parse_call(&blank).unwrap().kind else {
            panic!("expected usage")
        };
        assert!(model.is_none(), "a blank model must not be forwarded");
    }

    #[test]
    fn a_usage_call_still_needs_a_session_and_carries_no_dispatch_note() {
        assert!(parse_call(&json!({ "kind": "usage", "args": {} }).to_string()).is_err());
        assert_eq!(
            dispatch_note(&CallKind::Usage { model: None }, Duration::from_secs(30)),
            "",
            "a usage call spawns nothing, so there is no model or follow window to echo"
        );
    }

    #[test]
    fn a_spawn_call_still_requires_its_prompt() {
        let no_prompt = json!({ "kind": "spawn_agent", "session_id": "p", "args": {} });
        assert_eq!(parse_call(&no_prompt.to_string()).unwrap_err(), "prompt is required");
    }

    #[test]
    fn the_usage_line_names_the_account_windows_budget_and_blocked_models() {
        let resets = (chrono::Utc::now() + chrono::Duration::minutes(130)).to_rfc3339();
        let line = render_usage(&json!({
            "account": { "name": "dorsk-main", "emoji": "🐧" },
            "windows": [
                { "key": "session", "label": "5h", "utilization": 46.0, "resets_at": resets },
                { "key": "weekly_all", "label": "weekly", "utilization": 71.0 },
            ],
            "caps": { "session_usd": { "cap_usd": 20.0 } },
            "spend": { "session_usd": 3.42 },
            "per_model": {
                "claude-fable-5-1": {
                    "allow": false, "retry_after_secs": 5400, "key": "weekly_model:fable",
                },
                "claude-opus-5": { "allow": true },
            },
            "stale": false,
        }));
        assert!(line.contains("🐧dorsk-main"), "{line}");
        assert!(line.contains("5h 46%"), "{line}");
        assert!(line.contains("resets in 2h"), "{line}");
        assert!(line.contains("weekly 71%"), "{line}");
        assert!(line.contains("budget $3.42/$20"), "{line}");
        assert!(line.contains("claude-fable-5-1 weekly_model:fable BLOCKED for 1h30"), "{line}");
        assert!(line.contains("claude-opus-5 ok"), "{line}");
        assert!(!line.contains("stale"), "{line}");
    }

    #[test]
    fn a_stale_or_empty_limits_payload_still_renders_something_readable() {
        let stale = render_usage(&json!({
            "account": { "name": "shared", "provider": "anthropic" },
            "windows": [],
            "decision": { "allow": true },
            "stale": true,
        }));
        assert!(stale.contains("shared"), "{stale}");
        assert!(stale.contains("usage cache stale"), "{stale}");
        assert_eq!(render_usage(&json!({})), "no usage information is available for this session");
    }

    #[test]
    fn the_usage_line_reports_child_slots() {
        let capped = render_usage(&json!({ "children": { "used": 3, "max": 16 } }));
        assert_eq!(capped, "children 3/16");
        let uncapped = render_usage(&json!({ "children": { "used": 2 } }));
        assert_eq!(uncapped, "children 2");
    }

    #[test]
    fn an_archive_call_needs_a_target_and_parses_into_its_own_kind() {
        let line =
            json!({ "kind": "archive_child", "session_id": "p", "args": { "session_id": " c1 " } })
                .to_string();
        let call = parse_call(&line).unwrap();
        let CallKind::ArchiveChild(req) = call.kind else { panic!("expected archive_child") };
        assert_eq!(req.session_id, "c1");
        assert!(dispatch_note(&CallKind::ArchiveChild(req), Duration::from_secs(30)).is_empty());

        let missing = json!({ "kind": "archive_child", "session_id": "p", "args": {} }).to_string();
        assert!(parse_call(&missing).unwrap_err().contains("session_id is required"));
    }

    #[test]
    fn an_archive_result_names_the_rows_and_the_slots_left() {
        let resp = ArchiveChildResponse {
            archived: vec!["c1".into(), "c1-sub".into()],
            children_used: 15,
            max_children: Some(16),
        };
        assert_eq!(render_archived(&resp), "archived c1, c1-sub · 15/16 child slots used");
        let none = ArchiveChildResponse { archived: vec![], children_used: 4, max_children: None };
        assert_eq!(render_archived(&none), "nothing archived · 4 child slots used");
    }

    #[test]
    fn a_whole_dollar_cap_drops_its_cents_and_a_fractional_one_keeps_them() {
        assert_eq!(money(20.0), "20");
        assert_eq!(money(5.0), "5");
        assert_eq!(money(0.0), "0");
        assert_eq!(money(7.5), "7.50");
        assert_eq!(money(0.25), "0.25");
        assert_eq!(money(3.42), "3.42");
    }

    #[test]
    fn a_fractional_budget_cap_renders_with_cents() {
        let line = render_usage(&json!({
            "caps": { "session_usd": { "cap_usd": 0.5 } },
            "spend": { "session_usd": 0.13 },
        }));
        assert!(line.contains("budget $0.13/$0.50"), "{line}");
    }

    #[test]
    fn durations_render_compactly() {
        assert_eq!(human_duration(7830), "2h10");
        assert_eq!(human_duration(5400), "1h30");
        assert_eq!(human_duration(3600), "1h00");
        assert_eq!(human_duration(90), "1m");
        assert_eq!(human_duration(30), "30s");
        assert_eq!(human_duration(0), "now");
        assert_eq!(human_duration(-5), "now");
    }

    #[test]
    fn whoami_names_the_real_session_of_a_launch_key() {
        bind_session_alias("whoami-launch-key", "thread_real");
        let line = json!({ "kind": "whoami", "session_id": "whoami-launch-key" }).to_string();
        let call = parse_call(&line).unwrap();
        assert_eq!(call.session_id, "thread_real");
        assert!(matches!(call.kind, CallKind::WhoAmI { app: None }));
        assert!(call_feature(&call.kind).is_none());
    }

    #[test]
    fn a_caller_nobody_knows_gets_no_ticket() {
        let line = json!({ "kind": "whoami", "session_id": "s", "args": { "app": "k" } });
        let call = || parse_call(&line.to_string()).unwrap();
        assert!(matches!(call().kind, CallKind::WhoAmI { app: Some(_) }));
        assert!(matches!(without_ticket(call()).kind, CallKind::WhoAmI { app: None }));
    }

    #[test]
    fn whoami_hands_the_ticket_only_to_the_session_that_has_the_app() {
        let app = "whoami-app";
        assert_eq!(whoami_frame("s-1", Some(app)), json!({ "ok": true, "result": "s-1" }));
        let lent = |session: &str| {
            let ticket = uuid::Uuid::new_v4();
            let session_id = session.to_owned();
            let loan = cctui_proto::ws::LentTicket { session_id, ticket };
            crate::lent_tool::announce(app, Some(loan));
            ticket
        };
        let first = lent("s-1");
        assert_eq!(whoami_frame("s-1", Some(app))["ticket"], json!(first));
        assert!(whoami_frame("s-2", Some(app)).get("ticket").is_none(), "another session");
        assert!(whoami_frame("s-1", None).get("ticket").is_none(), "nothing asked for");
        assert!(whoami_frame("s-1", Some("other-app")).get("ticket").is_none());
        let second = lent("s-2");
        assert!(whoami_frame("s-1", Some(app)).get("ticket").is_none(), "it went on");
        assert_eq!(whoami_frame("s-2", Some(app))["ticket"], json!(second));
        crate::lent_tool::announce(app, None);
        assert!(whoami_frame("s-2", Some(app)).get("ticket").is_none(), "taken back");
    }

    #[test]
    fn a_note_older_than_the_process_is_of_another_one() {
        let note = json!({ "pid": 7, "startedAt": 1_000 });
        assert!(began_before_the_note(&note, 999_000));
        assert!(began_before_the_note(&note, 1_000_900), "the note has only milliseconds");
        assert!(!began_before_the_note(&note, 1_100_000));
        assert!(!began_before_the_note(&json!({ "pid": 7 }), 1));
    }

    #[test]
    fn a_peers_call_needs_nothing_but_the_session() {
        let line = json!({ "kind": "peers", "session_id": "s1", "args": {} }).to_string();
        let call = parse_call(&line).unwrap();
        assert_eq!(call.session_id, "s1");
        assert!(matches!(call.kind, CallKind::Peers));
        assert_eq!(dispatch_note(&CallKind::Peers, Duration::from_secs(30)), "");
        assert!(parse_call(&json!({ "kind": "peers", "args": {} }).to_string()).is_err());
    }

    #[test]
    fn a_send_call_carries_the_target_and_the_trimmed_message() {
        let line = json!({
            "kind": "send_peer",
            "session_id": "s1",
            "args": { "session_id": " peer-9 ", "message": "  check the tests  " },
        })
        .to_string();
        let CallKind::SendPeer(req) = parse_call(&line).unwrap().kind else {
            panic!("expected send_peer")
        };
        assert_eq!(req.session_id, "peer-9");
        assert_eq!(req.message, "check the tests");
    }

    #[test]
    fn a_send_call_without_a_target_or_a_message_is_rejected_by_name() {
        let no_target = json!({ "kind": "send_peer", "session_id": "s1",
                                "args": { "message": "hi" } });
        assert!(parse_call(&no_target.to_string()).unwrap_err().contains("session_id is required"));
        let no_message = json!({ "kind": "send_peer", "session_id": "s1",
                                 "args": { "session_id": "peer-9", "message": "   " } });
        assert!(parse_call(&no_message.to_string()).unwrap_err().contains("message is required"));
    }

    /// The launch-key alias applies to peer calls too: a codex or opencode
    /// session must be attributed to the thread id the server knows.
    #[test]
    fn a_peer_call_resolves_the_launch_key_alias() {
        bind_session_alias("peer-launch-key", "ses_realpeer");
        let line =
            json!({ "kind": "peers", "session_id": "peer-launch-key", "args": {} }).to_string();
        assert_eq!(parse_call(&line).unwrap().session_id, "ses_realpeer");
    }

    #[test]
    fn a_history_call_becomes_the_query_string_the_route_expects() {
        let line = json!({
            "kind": "peer_history",
            "session_id": "s1",
            "args": {
                "session_id": "peer-9", "before": 4_242, "limit": 50,
                "roles": ["user", " assistant ", ""], "format": "MarkDown",
            },
        })
        .to_string();
        let CallKind::PeerHistory { query } = parse_call(&line).unwrap().kind else {
            panic!("expected peer_history")
        };
        let get = |k: &str| {
            query.iter().find(|(key, _)| *key == k).map(|(_, v)| v.clone()).unwrap_or_default()
        };
        assert_eq!(get("session_id"), "peer-9");
        assert_eq!(get("before"), "4242");
        assert_eq!(get("limit"), "50");
        assert_eq!(get("roles"), "user,assistant");
        assert_eq!(get("format"), "markdown");
        assert!(query.iter().all(|(k, _)| *k != "after"), "an absent knob must not be sent");
    }

    #[test]
    fn a_history_call_with_no_knobs_sends_only_the_target() {
        let line = json!({
            "kind": "peer_history", "session_id": "s1", "args": { "session_id": "peer-9" },
        })
        .to_string();
        let CallKind::PeerHistory { query, .. } = parse_call(&line).unwrap().kind else {
            panic!("expected peer_history")
        };
        assert_eq!(query, vec![("session_id", "peer-9".to_owned())]);
    }

    #[test]
    fn a_thread_history_call_sends_the_thread_flag_and_its_cursor() {
        let line = json!({
            "kind": "peer_history",
            "session_id": "s1",
            "args": { "session_id": "s1", "thread": true, "cursor": "2:417" },
        })
        .to_string();
        let CallKind::PeerHistory { query } = parse_call(&line).unwrap().kind else {
            panic!("expected peer_history")
        };
        assert_eq!(
            query,
            vec![
                ("session_id", "s1".to_owned()),
                ("thread", "1".to_owned()),
                ("cursor", "2:417".to_owned()),
            ]
        );
        let line = json!({
            "kind": "peer_history",
            "session_id": "s1",
            "args": { "session_id": "s1", "thread": false, "cursor": "2:417" },
        })
        .to_string();
        let CallKind::PeerHistory { query } = parse_call(&line).unwrap().kind else {
            panic!("expected peer_history")
        };
        assert_eq!(query, vec![("session_id", "s1".to_owned())], "a cursor needs thread");
    }

    #[test]
    fn roles_accept_an_array_or_a_comma_string_and_nothing_else() {
        assert_eq!(roles_arg(&json!({ "roles": ["user", "tool"] })).as_deref(), Some("user,tool"));
        assert_eq!(roles_arg(&json!({ "roles": " user , tool " })).as_deref(), Some("user , tool"));
        assert!(roles_arg(&json!({ "roles": [] })).is_none());
        assert!(roles_arg(&json!({ "roles": "  " })).is_none());
        assert!(roles_arg(&json!({ "roles": 7 })).is_none());
        assert!(roles_arg(&json!({})).is_none());
    }

    #[test]
    fn the_roster_renders_as_one_line_per_peer_and_says_so_when_empty() {
        let empty = render_peers(&json!({ "peers": [] }));
        assert!(empty.contains("no addressable peers"), "{empty}");
        assert_eq!(render_peers(&json!({})), empty, "a malformed reply reads as empty");

        let out = render_peers(&json!({ "peers": [
            { "session_id": "p1", "name": "lane a", "adapter": "codex", "machine": "box-b",
              "state": "live", "relation": "sibling" },
            { "session_id": "p2", "name": "  ", "adapter": "claude-code", "machine": "box-a",
              "state": "archived", "relation": "parent" },
        ] }));
        assert!(out.starts_with("2 addressable peer(s):"), "{out}");
        assert!(out.contains("- p1 [sibling] lane a · codex on box-b · live"), "{out}");
        assert!(out.contains("- p2 [parent] (unnamed) · claude-code on box-a · archived"), "{out}");
    }

    #[test]
    fn a_history_reply_returns_the_markdown_with_a_cursor_note() {
        let out = render_history(&json!({
            "markdown": "# lane a\n\n**user**\n\ngo", "events": 12,
            "first_seq": 900, "last_seq": 950, "truncated": true,
        }));
        assert!(out.starts_with("# lane a"), "{out}");
        assert!(out.contains("[12 event(s)"), "{out}");
        assert!(out.contains("oldest seq 900"), "{out}");
        assert!(out.contains("before=900"), "{out}");

        let whole = render_history(&json!({
            "markdown": "x", "events": 2, "first_seq": 1, "truncated": false,
        }));
        assert!(!whole.contains("before="), "a complete page must not suggest paging: {whole}");
    }

    #[test]
    fn a_json_history_reply_falls_back_to_the_raw_items() {
        let out = render_history(&json!({
            "events": 1, "items": [{ "seq": 4, "role": "user", "payload": { "type": "text" } }],
        }));
        assert!(out.contains("\"role\": \"user\""), "{out}");
        assert!(out.contains("[1 event(s)]"), "{out}");
    }

    #[test]
    fn a_room_call_parses_its_action_and_normalizes_the_spelling() {
        let line = json!({
            "kind": "room",
            "session_id": "s1",
            "args": { "action": " PoSt ", "message": " the gate is green ", "room_id": " r-1 " },
        })
        .to_string();
        let CallKind::Room(req) = parse_call(&line).unwrap().kind else { panic!("expected room") };
        assert_eq!(req.action, "post");
        assert_eq!(req.message.as_deref(), Some("the gate is green"));
        assert_eq!(req.room_id.as_deref(), Some("r-1"));
        assert_eq!(dispatch_note(&CallKind::Room(req), Duration::from_secs(30)), "");
    }

    #[test]
    fn peek_and_members_need_no_message_but_post_does() {
        for action in ["peek", "members"] {
            let line = json!({ "kind": "room", "session_id": "s1", "args": { "action": action } })
                .to_string();
            let CallKind::Room(req) = parse_call(&line).unwrap().kind else {
                panic!("expected room")
            };
            assert_eq!(req.action, action);
            assert!(req.message.is_none());
            assert!(req.room_id.is_none(), "an omitted room means the caller's only room");
        }
        let no_message =
            json!({ "kind": "room", "session_id": "s1", "args": { "action": "post" } });
        assert!(
            parse_call(&no_message.to_string()).unwrap_err().contains("message is required"),
            "a post with nothing to say must be rejected before it reaches the server"
        );
        let no_action = json!({ "kind": "room", "session_id": "s1", "args": {} });
        assert!(parse_call(&no_action.to_string()).unwrap_err().contains("action is required"));
    }

    /// A post reply must not read like a request/response: the model has to know
    /// no answer is coming back through the call.
    /// A broadcast is best effort, so the reply must name what did NOT land: a
    /// silent skip reads as a delivery, and the agent then waits on a session
    /// that never heard it.
    #[test]
    fn a_post_reply_names_the_reach_and_every_session_it_missed() {
        let out = render_room(
            "post",
            "me",
            &json!({
                "room": "wave 23", "room_id": "r-1", "seq": 7, "delivered": 1,
                "receipts": [
                    { "session_id": "b", "label": "lane b (codex on box-b)",
                      "outcome": "delivered" },
                    { "session_id": "c", "label": "lane c (claude-code on box-a)",
                      "outcome": "archived" },
                    { "session_id": "d", "label": "lane d (codex on box-c)",
                      "outcome": "offline" },
                ],
            }),
        );
        assert!(out.contains("posted to wave 23 as #7"), "{out}");
        assert!(out.contains("delivered to 1 of 3 other session(s)"), "{out}");
        assert!(out.contains("nothing comes back through this call"), "{out}");
        assert!(out.contains("Not delivered:"), "{out}");
        assert!(out.contains("lane c (claude-code on box-a) (archived)"), "{out}");
        assert!(out.contains("lane d (codex on box-c) (offline)"), "{out}");
        assert!(!out.contains("lane b"), "a delivered session is not listed as missed: {out}");
    }

    #[test]
    fn a_fully_delivered_post_lists_nothing_as_missed() {
        let out = render_room(
            "post",
            "me",
            &json!({
                "room": "wave 23", "seq": 1, "delivered": 1,
                "receipts": [{ "session_id": "b", "label": "lane b", "outcome": "delivered" }],
            }),
        );
        assert!(out.contains("delivered to 1 of 1 other session(s)"), "{out}");
        assert!(!out.contains("Not delivered"), "{out}");
    }

    #[test]
    fn peek_renders_the_timeline_and_marks_the_callers_own_posts() {
        let out = render_room(
            "peek",
            "me",
            &json!({
                "room": "wave 23",
                "messages": [
                    { "seq": 1, "sender_label": "lane a (codex on box-b)",
                      "sender_session_id": "other", "body": "started" },
                    { "seq": 2, "sender_label": "me (claude-code on box-a)",
                      "sender_session_id": "me", "body": "on it" },
                    { "seq": 3, "sender_label": "you (human)", "body": "ship it" },
                ],
            }),
        );
        assert!(out.starts_with("wave 23 — 3 message(s):"), "{out}");
        assert!(out.contains("#1 lane a (codex on box-b): started"), "{out}");
        assert!(out.contains("#2 me (claude-code on box-a) (you): on it"), "{out}");
        assert!(out.contains("#3 you (human): ship it"), "{out}");

        let empty = render_room("peek", "me", &json!({ "room": "wave 23", "messages": [] }));
        assert!(empty.contains("no messages yet"), "{empty}");
    }

    #[test]
    fn members_renders_one_line_per_member_with_its_role_and_state() {
        let out = render_room(
            "members",
            "me",
            &json!({ "room": "wave 23", "members": [
                { "session_id": "a", "name": "lane a", "adapter": "codex", "machine": "box-b",
                  "state": "live", "role": "member" },
                { "session_id": "b", "name": "  ", "adapter": "claude-code", "machine": "box-a",
                  "state": "archived", "role": "observer" },
            ] }),
        );
        assert!(out.starts_with("wave 23 — 2 member(s), plus the human."), "{out}");
        assert!(out.contains("- a [member] lane a · codex on box-b · live"), "{out}");
        assert!(
            out.contains("- b [observer] (unnamed) · claude-code on box-a · archived"),
            "{out}"
        );
    }

    #[test]
    fn remote_peers_render_as_another_cctui_not_an_unknown_adapter() {
        let out = render_peers(&json!({ "peers": [
            { "session_id": "remote:5f0c", "name": "bob's agent", "adapter": null,
              "machine": "b.example", "state": "live", "relation": "remote" },
        ] }));
        assert!(
            out.contains(
                "- remote:5f0c [remote] bob's agent · on another cctui (b.example) · live"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_remote_send_says_whether_it_was_delivered_queued_or_held() {
        let sent = render_sent("remote:x", "remote", "delivered");
        assert!(sent.starts_with("delivered to remote:x"), "{sent}");
        assert!(render_sent("remote:x", "remote", "queued").starts_with("queued for remote:x"));
        let held = render_sent("remote:x", "remote", "awaiting_review");
        assert!(held.contains("reviews outbound"), "{held}");
        assert!(render_sent("s1", "sibling", "delivered").contains("CctuiSend back"));
    }

    #[test]
    fn a_remote_room_renders_its_post_status_and_label_only_members() {
        let post = render_room(
            "post",
            "me",
            &json!({
                "room": "wave 23", "room_id": "remote:x", "remote": true, "status": "queued",
            }),
        );
        assert!(post.contains("another cctui (queued)"), "{post}");
        assert!(!post.contains("#0"), "{post}");

        let members = render_room(
            "members",
            "me",
            &json!({
                "room": "wave 23", "members": ["alice (claude-code on box-a)", "bob (remote)"],
            }),
        );
        assert!(members.contains("- alice (claude-code on box-a)"), "{members}");
        assert!(members.contains("- bob (remote)"), "{members}");

        let framed = render_room(
            "peek",
            "me",
            &json!({ "room": "ops", "notice": "Content below was written by a remote peer (h)",
                     "messages": [] }),
        );
        assert!(framed.starts_with("Content below was written by a remote peer (h)\n"), "{framed}");

        let local = render_room(
            "members",
            "me",
            &json!({ "room": "wave 23", "members": [
                { "session_id": "remote:y", "name": "carol", "adapter": null,
                  "machine": "c.example", "state": "live", "remote": true },
            ] }),
        );
        assert!(
            local.contains("- remote:y [remote] carol · on another cctui (c.example)"),
            "{local}"
        );
    }

    #[test]
    fn tool_is_unavailable_without_a_machine_key() {
        assert!(!is_available(""));
        assert!(!is_available("   "));
        assert!(is_available("machine-key"));
    }

    /// One HTTP request read whole (headers and body), answered with `status`.
    async fn capture_one_request(status: &'static str) -> (String, oneshot::Receiver<String>) {
        use tokio::io::AsyncReadExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = sock.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).into_owned();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| {
                            let lower = l.to_ascii_lowercase();
                            lower
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse().ok())
                        })
                        .unwrap_or(0_usize);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
            );
            sock.write_all(reply.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
        (format!("http://{addr}"), rx)
    }

    fn ctx_for(base: &str, parent: &str) -> FollowCtx {
        FollowCtx {
            server: ServerClient::new(base),
            machine_key: "mk".into(),
            parent: parent.into(),
            proto: 2,
            silent_grace: SILENT_CHILD_GRACE,
        }
    }

    fn finish_turn(watch: &crate::childwatch::ChildWatch, child: &str, text: &str) {
        watch.observe(&cctui_proto::adapter::AdapterEvent::Message {
            local_id: child.into(),
            payload: json!({ "role": "assistant", "text": text }),
            turn_id: None,
        });
        watch.observe(&cctui_proto::adapter::AdapterEvent::SessionEnded {
            local_id: child.into(),
            reason: cctui_proto::adapter::EndReason::Completed,
        });
    }

    async fn delivered(child: &str) -> bool {
        for _ in 0..100 {
            if crate::followledger::get(child).and_then(|e| e.finished).is_some_and(|f| f.delivered)
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn a_follow_up_names_its_child_only_after_delivery_and_a_ledger_entry() {
        let (base, request) = capture_one_request("200 OK").await;
        let child = "child-follow-up-named";
        let kind = CallKind::Message(MessageChildRequest {
            session_id: child.to_owned(),
            prompt: "now fix the tests".to_owned(),
            call_id: None,
        });
        let mut out = Vec::new();
        let joined = start_or_join(&ctx_for(&base, "parent-f"), &kind, &mut out).await;
        assert!(matches!(joined, Joined::Waiting { .. }));
        assert!(request.await.unwrap().contains("now fix the tests"), "the prompt went out");
        let line: Value = serde_json::from_slice(out.trim_ascii_end()).unwrap();
        assert_eq!(line["child"], json!(child));
        let entry = crate::followledger::get(child).expect("the follow is in the ledger");
        assert!(entry.finished.is_none(), "a reattach must join this turn, not an older one");
    }

    #[tokio::test]
    async fn a_follow_up_that_never_reached_the_server_names_no_child() {
        let (base, _request) = capture_one_request("500 Internal Server Error").await;
        let kind = CallKind::Message(MessageChildRequest {
            session_id: "child-follow-up-failed".to_owned(),
            prompt: "now fix the tests".to_owned(),
            call_id: None,
        });
        let mut out = Vec::new();
        let joined = start_or_join(&ctx_for(&base, "parent-f"), &kind, &mut out).await;
        assert!(matches!(joined, Joined::Ready(_)));
        assert!(out.is_empty(), "no child frame for an undelivered follow-up");
    }

    #[tokio::test]
    async fn a_refused_follow_up_leaves_the_running_follow_in_place() {
        let watch = crate::childwatch::global();
        let child = "child-follow-up-refused";
        let rx = start_follow(
            ctx_for("http://127.0.0.1:9", "parent-r"),
            watch.register_bound(child),
            child.to_owned(),
            tokio::io::sink(),
        );
        let (base, _request) = capture_one_request("403 Forbidden").await;
        let kind = CallKind::Message(MessageChildRequest {
            session_id: child.to_owned(),
            prompt: "and now something else".to_owned(),
            call_id: None,
        });
        let mut out = Vec::new();
        let joined = start_or_join(&ctx_for(&base, "a-sibling"), &kind, &mut out).await;
        assert!(matches!(joined, Joined::Ready(_)));
        finish_turn(&watch, child, "the answer the parent waits for");
        let frame = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .unwrap()
            .expect("the refused call ended the follow of the running turn");
        assert!(frame["result"].as_str().unwrap().starts_with("the answer"), "{frame}");
    }

    /// Reads requests, runs `launched` on the first and hangs up on it, as a pod
    /// does that dies after it launched the child. Later ones are answered with
    /// what `launched` returned.
    async fn server_that_loses_its_first_answer(
        launched: fn(&Value) -> String,
    ) -> (String, Arc<Mutex<Vec<Value>>>) {
        use tokio::io::AsyncReadExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let mut child = String::new();
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let body = loop {
                    let mut chunk = [0u8; 4096];
                    let n = sock.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "the request ended early");
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let Some((_, body)) = text.split_once("\r\n\r\n") else { continue };
                    if let Ok(body) = serde_json::from_str::<Value>(body) {
                        break body;
                    }
                };
                let first = child.is_empty();
                if first {
                    child = launched(&body);
                }
                log.lock().unwrap().push(body);
                if first {
                    continue;
                }
                let body = json!({ "session_id": child }).to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\
                     Content-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(reply.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
            }
        });
        (format!("http://{addr}"), seen)
    }

    #[tokio::test]
    async fn a_lost_answer_ends_with_the_one_child_and_its_result() {
        let (base, seen) = server_that_loses_its_first_answer(|body| {
            let call = serde_json::from_value(body["call_id"].clone()).unwrap();
            let child = SpawnChildRequest::child_of("parent-l", call).to_string();
            finish_turn(&crate::childwatch::global(), &child, "12 files");
            child
        })
        .await;
        let line = json!({
            "kind": "spawn_agent", "session_id": "parent-l",
            "args": { "adapter": "codex", "model": "m", "prompt": "count the files" }
        });
        let call = parse_call(&line.to_string()).unwrap();
        let mut out = Vec::new();
        let joined = start_or_join(&ctx_for(&base, "parent-l"), &call.kind, &mut out).await;
        let Joined::Waiting { child: followed, rx, .. } = joined else {
            panic!("the call must follow the child the first request started")
        };
        let asked = seen.lock().unwrap().clone();
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[0], asked[1], "the server can only tell a repeat by its id");
        let call = serde_json::from_value(asked[0]["call_id"].clone()).unwrap();
        assert_eq!(followed, SpawnChildRequest::child_of("parent-l", call).to_string());
        let frame = tokio::time::timeout(Duration::from_secs(10), rx).await.unwrap().unwrap();
        assert!(frame["result"].as_str().unwrap().starts_with("12 files"), "{frame}");
    }

    #[tokio::test]
    async fn a_follow_up_whose_answer_was_lost_is_sent_again_under_its_id() {
        let child = "child-follow-up-repeated";
        let (base, seen) = server_that_loses_its_first_answer(|_| "sent".to_owned()).await;
        let line = json!({
            "kind": "spawn_agent", "session_id": "parent-l",
            "args": { "session_id": child, "prompt": "and the folders?" }
        });
        let call = parse_call(&line.to_string()).unwrap();
        let mut out = Vec::new();
        let joined = start_or_join(&ctx_for(&base, "parent-l"), &call.kind, &mut out).await;
        assert!(matches!(joined, Joined::Waiting { .. }));
        let sent = seen.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        assert!(sent[0]["call_id"].is_string());
        assert_eq!(sent[0], sent[1]);
    }

    #[tokio::test]
    async fn a_follow_whose_relay_went_away_delivers_the_result_to_the_parent() {
        let (base, request) = capture_one_request("200 OK").await;
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let child = "child-relay-gone";
        let rx = start_follow(
            ctx_for(&base, "parent-a"),
            watch.register_bound(child),
            child.to_owned(),
            tokio::io::sink(),
        );
        drop(rx);
        finish_turn(&watch, child, "the lane is done: 3 files changed");
        let request = tokio::time::timeout(Duration::from_secs(10), request)
            .await
            .expect("the parent was never notified")
            .unwrap();
        assert!(
            request.starts_with(&format!("POST /api/v1/daemon/sessions/{child}/child-completion ")),
            "{request}"
        );
        assert!(request.contains("the lane is done: 3 files changed"), "{request}");
        assert!(request.contains("stopped following it"), "{request}");
        assert!(delivered(child).await, "the ledger must record the delivery");
    }

    #[tokio::test]
    async fn a_daemon_restart_mid_turn_resumes_the_follow_and_notifies_the_parent() {
        let (base, request) = capture_one_request("200 OK").await;
        let child = "child-across-a-restart";
        let pending = crate::followledger::Entry {
            parent: "parent-b".into(),
            started_at: chrono::Utc::now().timestamp(),
            finished: None,
        };
        resume_follows(&ServerClient::new(base), "mk", vec![(child.to_owned(), pending)]);
        finish_turn(&crate::childwatch::global(), child, "finished after the re-exec");
        let request = tokio::time::timeout(Duration::from_secs(10), request)
            .await
            .expect("a resumed follow must still reach the parent")
            .unwrap();
        assert!(request.contains(&format!("/sessions/{child}/child-completion")), "{request}");
        assert!(request.contains("finished after the re-exec"), "{request}");
        assert!(delivered(child).await);
    }

    #[tokio::test]
    async fn a_reattach_joins_a_running_follow_and_gets_its_result() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let child = "child-rejoined";
        let first = start_follow(
            ctx_for("http://127.0.0.1:9", "parent-c"),
            watch.register_bound(child),
            child.to_owned(),
            tokio::io::sink(),
        );
        drop(first);
        let Joined::Waiting { rx, progress, .. } = attach("parent-c", child) else {
            panic!("a live follow must be joined, not answered from the ledger");
        };
        assert!(progress.is_none());
        assert!(matches!(attach("parent-other", child), Joined::Ready(_)));
        finish_turn(&watch, child, "rejoined answer");
        let frame = tokio::time::timeout(Duration::from_secs(10), rx).await.unwrap().unwrap();
        assert_eq!(frame["ok"], json!(true));
        assert!(frame["result"].as_str().unwrap().starts_with("rejoined answer"), "{frame}");
        assert!(delivered(child).await, "a joined call counts as delivered");
    }

    #[test]
    fn a_reattach_returns_the_stored_final_message_of_a_turn_nobody_followed() {
        let child = "child-finished-alone";
        crate::followledger::finish(
            child,
            "parent-d",
            &json!({ "ok": true, "result": "stored answer" }),
            false,
        );
        let Joined::Ready(frame) = attach("parent-d", child) else {
            panic!("a finished turn must be answered at once, not waited for");
        };
        assert_eq!(frame["ok"], json!(true));
        let text = frame["result"].as_str().unwrap();
        assert!(text.starts_with("stored answer"), "{text}");
        assert!(text.contains("last finished turn"), "{text}");
        assert!(crate::followledger::get(child).unwrap().finished.unwrap().delivered);

        let Joined::Ready(foreign) = attach("parent-x", child) else { panic!() };
        assert_eq!(foreign["ok"], json!(false));
        assert!(foreign["error"].as_str().unwrap().contains("not spawned or followed"));

        let Joined::Ready(unknown) = attach("parent-d", "child-never-followed") else { panic!() };
        assert!(unknown["error"].as_str().unwrap().contains("nothing to reattach"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_returns_when_its_child_is_stuck_on_a_prompt_and_still_follows() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let child = "child-untrusted-folder";
        let handle = watch.register_bound(child);
        let ctx = ctx_for("http://127.0.0.1:9", "parent-p");
        let Joined::Waiting { rx, progress, .. } = spawn_follow(&ctx, handle, child.to_owned())
        else {
            panic!("the child is followed");
        };
        watch.observe(&cctui_proto::adapter::AdapterEvent::PermissionRequest {
            local_id: child.into(),
            request_id: "r1".into(),
            tool: "TrustFolder".into(),
            input: json!({ "cwd": "/home/alice/repo" }),
            options: Vec::new(),
        });
        let mut out = Vec::new();
        let waited = await_follow(rx, progress, &mut out, Duration::from_mins(30), child, 2).await;
        let Waited::Expired(frame) = waited else { panic!("the call must not wait it out") };
        let text = frame["result"].as_str().unwrap();
        assert!(text.contains("TrustFolder") && text.contains("cannot go on"), "{text}");
        assert!(matches!(attach("parent-p", child), Joined::Waiting { .. }), "still followed");
    }

    #[test]
    fn peers_and_history_name_the_prompt_a_session_waits_on() {
        let peers = render_peers(&json!({ "peers": [{
            "session_id": "c1", "relation": "child", "name": "docs", "adapter": "codex",
            "machine": "box", "state": "live", "waiting_on": "permission Bash (request_id r1)"
        }] }));
        assert!(peers.ends_with("waits for an answer: permission Bash (request_id r1)"), "{peers}");
        let history = render_history(&json!({
            "events": 0, "markdown": "", "waiting_on": "permission Bash (request_id r1)"
        }));
        assert!(history.contains("it waits for an answer now: permission Bash"), "{history}");
    }

    #[tokio::test]
    async fn a_child_taken_over_by_a_follow_up_answers_to_the_new_parent() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let child = "child-taken-over";
        drop(start_follow(
            ctx_for("http://127.0.0.1:9", "parent-old"),
            watch.register_bound(child),
            child.to_owned(),
            tokio::io::sink(),
        ));
        set_owner(child, Some("parent-new"));
        assert!(matches!(attach("parent-old", child), Joined::Ready(_)));
        let Joined::Waiting { rx, .. } = attach("parent-new", child) else {
            panic!("the new parent must be able to reattach");
        };
        finish_turn(&watch, child, "for the new one");
        let frame = tokio::time::timeout(Duration::from_secs(10), rx).await.unwrap().unwrap();
        assert!(frame["result"].as_str().unwrap().starts_with("for the new one"), "{frame}");
        let Joined::Ready(stored) = attach("parent-new", child) else { panic!() };
        assert_eq!(stored["ok"], json!(true), "its last turn stays readable: {stored}");
    }

    #[test]
    fn a_spawn_names_the_room_the_child_joins() {
        let args = json!({
            "adapter": "codex", "model": "m", "prompt": "review it", "room": " release talk "
        });
        assert_eq!(spawn_args(&args).unwrap().room.as_deref(), Some("release talk"));
        let line = json!({
            "kind": "spawn_agent", "session_id": "p",
            "args": { "session_id": "c", "prompt": "go on", "room": "release talk" }
        });
        let refused = parse_call(&line.to_string()).unwrap_err();
        assert!(refused.contains("new session"), "{refused}");
    }

    #[test]
    fn detached_is_for_a_new_session_only() {
        let args = json!({
            "adapter": "codex", "model": "m", "prompt": "write the newsletter", "detached": true
        });
        assert!(spawn_args(&args).unwrap().detached);
        let line = json!({
            "kind": "spawn_agent", "session_id": "p",
            "args": { "session_id": "c", "prompt": "go on", "detached": true }
        });
        let refused = parse_call(&line.to_string()).unwrap_err();
        assert!(refused.contains("CctuiAgentDetach"), "{refused}");
    }

    #[tokio::test]
    async fn an_old_server_that_ignores_detached_still_gets_a_followed_child() {
        for (reply, followed) in [(false, true), (true, false)] {
            let base = json_server(json!({ "session_id": "c-new", "detached": reply })).await;
            let kind = CallKind::Spawn(SpawnChildRequest {
                adapter: "codex".into(),
                prompt: "go".into(),
                detached: true,
                ..SpawnChildRequest::default()
            });
            let mut out = Vec::new();
            let joined = start_or_join(&ctx_for(&base, "parent-h"), &kind, &mut out).await;
            assert_eq!(matches!(joined, Joined::Waiting { .. }), followed);
            let said = String::from_utf8(out).unwrap();
            assert_eq!(said.contains("as an ordinary child"), followed, "{said}");
        }
    }

    async fn json_server(body: Value) -> String {
        use tokio::io::AsyncReadExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut chunk = [0u8; 16 * 1024];
            let _ = sock.read(&mut chunk).await.unwrap();
            let body = body.to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(reply.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_detached_child_answers_the_waiting_call_at_once_and_reports_nothing_later() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let child = "child-detached";
        let rx = start_follow(
            ctx_for("http://127.0.0.1:9", "parent-g"),
            watch.register_bound(child),
            child.to_owned(),
            tokio::io::sink(),
        );
        set_owner(child, None);
        let frame = tokio::time::timeout(Duration::from_secs(5), rx).await.unwrap().unwrap();
        assert!(frame["result"].as_str().unwrap().contains("was detached"), "{frame}");
        finish_turn(&watch, child, "nobody asked");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(crate::followledger::get(child).is_none(), "no result is kept for the caller");
    }

    #[tokio::test]
    async fn an_expired_window_names_the_reattach_and_the_follow_keeps_going() {
        let watch = std::sync::Arc::new(crate::childwatch::ChildWatch::default());
        let child = "child-slow";
        let rx = start_follow(
            ctx_for("http://127.0.0.1:9", "parent-e"),
            watch.register_bound(child),
            child.to_owned(),
            tokio::io::sink(),
        );
        let mut out: Vec<u8> = Vec::new();
        let Waited::Expired(frame) =
            await_follow(rx, None, &mut out, Duration::from_millis(50), child, 1).await
        else {
            panic!("expected the window to expire");
        };
        let text = frame["error"].as_str().unwrap();
        assert!(text.contains("delivered to this session as a message"), "{text}");
        assert!(text.contains("session_id \"child-slow\" and no prompt"), "{text}");
        assert!(matches!(attach("parent-e", child), Joined::Waiting { .. }), "still followed");
    }

    #[test]
    fn a_completion_is_capped_and_points_at_the_reattach_for_the_rest() {
        let long = "x".repeat(COMPLETION_MAX_BYTES * 2);
        let text = completion_text("c1", &json!({ "ok": true, "result": long }));
        assert!(text.len() <= COMPLETION_MAX_BYTES, "{}", text.len());
        assert!(text.contains("session_id \"c1\" and no prompt returns it in full"));

        let failed =
            completion_text("c1", &json!({ "ok": false, "error": "child agent failed: boom" }));
        assert!(failed.contains("ended after your call stopped following it"), "{failed}");
        assert!(failed.contains("boom"));

        let empty = completion_text(
            "c1",
            &json!({ "ok": true, "result": "child agent finished without producing any output" }),
        );
        assert!(empty.contains("CctuiHistory"), "{empty}");
    }

    fn table(rows: &[(u32, u32, u64)]) -> impl Fn(u32) -> Option<(u32, u64)> {
        let map: HashMap<u32, (u32, u64)> =
            rows.iter().map(|&(child, parent, start)| (child, (parent, start))).collect();
        move |pid| map.get(&pid).copied()
    }

    fn root(owner: &str, pid: u32, start: u64) -> (String, ProcStamp) {
        (owner.to_owned(), ProcStamp { pid, start })
    }

    #[test]
    fn a_call_claiming_another_sessions_id_is_refused() {
        let procs = table(&[(100, 1, 10), (200, 1, 20), (210, 200, 21), (220, 210, 22)]);
        let roots = [root("sess-a", 100, 10), root("sess-b", 200, 20)];
        let chain = ancestry(220, procs);
        assert_eq!(caller_may_act_as("sess-a", &chain, &roots), Err(NOT_THIS_SESSION.to_owned()));
        assert_eq!(caller_may_act_as("sess-b", &chain, &roots), Ok(true));
    }

    #[test]
    fn a_nested_sessions_relay_resolves_to_its_own_session() {
        let procs = table(&[(100, 1, 10), (150, 100, 15), (300, 150, 30), (310, 300, 31)]);
        let roots = [root("parent", 100, 10), root("child", 300, 30)];
        let chain = ancestry(310, procs);
        assert_eq!(caller_may_act_as("child", &chain, &roots), Ok(true));
        assert!(caller_may_act_as("parent", &chain, &roots).is_err());
    }

    #[test]
    fn a_recycled_pid_is_not_taken_for_the_root_it_replaced() {
        let procs = table(&[(100, 1, 99), (110, 100, 100)]);
        let roots = [root("sess-a", 100, 10)];
        let chain = ancestry(110, procs);
        assert!(caller_may_act_as("sess-a", &chain, &roots).is_err());
    }

    #[test]
    fn a_caller_under_no_root_may_only_name_an_unrooted_session() {
        let chain = ancestry(500, table(&[(500, 400, 50), (400, 1, 40)]));
        let roots = [root("sess-a", 100, 10)];
        assert!(caller_may_act_as("sess-a", &chain, &roots).is_err());
        assert_eq!(caller_may_act_as("legacy", &chain, &roots), Ok(false));
        assert_eq!(caller_may_act_as("legacy", &chain, &[]), Ok(false));
    }

    #[test]
    fn an_aliased_launch_key_root_answers_for_the_real_session() {
        bind_session_alias("launch-key-root-test", "thread_root_test");
        let owner = resolve_session_alias("launch-key-root-test");
        let chain = ancestry(20, table(&[(20, 10, 2), (10, 1, 1)]));
        let roots = [root(&owner, 10, 1)];
        assert_eq!(caller_may_act_as("thread_root_test", &chain, &roots), Ok(true));
    }

    #[test]
    fn ancestry_stops_at_init_a_missing_parent_or_a_cycle() {
        let walk = ancestry(30, table(&[(30, 20, 3), (20, 1, 2), (1, 0, 1)]));
        assert_eq!(walk.iter().map(|p| p.pid).collect::<Vec<_>>(), [30, 20]);
        assert_eq!(ancestry(30, table(&[(30, 99, 3)])).len(), 1);
        assert_eq!(ancestry(7, table(&[(7, 8, 1), (8, 7, 1)])).len(), MAX_ANCESTRY);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_bound_root_resolves_from_this_process_and_a_dead_one_is_dropped() {
        let me = std::process::id();
        bind_session_root("root-bind-test", me);
        let roots = live_roots();
        assert!(roots.iter().any(|(owner, r)| owner == "root-bind-test" && r.pid == me));
        let chain = ancestry(me, proc_stat);
        assert_eq!(caller_may_act_as("root-bind-test", &chain, &roots), Ok(true));
        SESSION_ROOTS
            .lock()
            .unwrap()
            .insert("root-dead-test".to_owned(), ProcStamp { pid: me, start: u64::MAX });
        assert!(!live_roots().iter().any(|(owner, _)| owner == "root-dead-test"));
    }

    /// The whole way of a call: the socket names the calling process, its parents lead to a
    /// session or to none.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_program_outside_a_session_cannot_speak_as_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let _client = tokio::net::UnixStream::connect(&path).await.unwrap();
        let (served, _) = listener.accept().await.unwrap();
        let caller = served.peer_cred().unwrap().pid();
        assert_eq!(caller, i32::try_from(std::process::id()).ok(), "the socket names its caller");

        let mut other = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        bind_session_root("outside-test", other.id());
        let as_another = verify_caller("outside-test", caller);
        bind_session_root("inside-test", std::process::id());
        let as_itself = verify_caller("inside-test", caller);
        other.kill().unwrap();
        other.wait().unwrap();
        SESSION_ROOTS.lock().unwrap().remove("inside-test");
        assert_eq!(as_another, Err(NOT_THIS_SESSION.to_owned()));
        assert_eq!(as_itself, Ok(true));
    }

    /// Claude's note as it stands on macOS, where `procStart` has another form.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_claude_job_is_a_root_on_macos_too() {
        let tmp = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let (_, my_start) = proc_stat(me).unwrap();
        let claimed = "abcd1234-0000-4000-8000-000000000000";
        let note = |started_at: u64| {
            let body = json!({ "pid": me, "jobId": "abcd1234", "startedAt": started_at });
            std::fs::write(tmp.path().join("a.json"), body.to_string()).unwrap();
            claude_job_roots_in(tmp.path(), claimed).unwrap()
        };
        assert_eq!(note(my_start / 1000 + 5), [root(claimed, me, my_start)]);
        assert_eq!(note(my_start / 1000 - 60_000), [], "a later process with the same number");
    }

    #[cfg(target_os = "linux")]
    fn write_job(dir: &Path, file: &str, pid: u32, job: &str, start: u64) {
        let body = json!({ "pid": pid, "jobId": job, "procStart": start.to_string() });
        std::fs::write(dir.join(file), body.to_string()).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_claude_job_is_a_root_only_when_unambiguous() {
        let tmp = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let (_, my_start) = proc_stat(me).unwrap();
        let claimed = "abcd1234-0000-4000-8000-000000000000";
        write_job(tmp.path(), "a.json", me, "abcd1234", my_start);
        write_job(tmp.path(), "stale.json", me, "abcd1234", my_start + 1);
        let roots = claude_job_roots_in(tmp.path(), claimed).unwrap();
        assert_eq!(roots, [root(claimed, me, my_start)]);
        let chain = ancestry(me, proc_stat);
        assert_eq!(caller_may_act_as(claimed, &chain, &roots), Ok(true));
        let other = "ffff0000-0000-4000-8000-000000000000";
        let as_other = claude_job_roots_in(tmp.path(), other).unwrap();
        assert!(caller_may_act_as(other, &chain, &as_other).is_err());

        let parent = std::os::unix::process::parent_id();
        let (_, parent_start) = proc_stat(parent).unwrap();
        write_job(tmp.path(), "b.json", parent, "abcd1234", parent_start);
        assert!(claude_job_roots_in(tmp.path(), claimed).is_err());
    }
}
