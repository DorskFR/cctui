//! `cctui-daemon mcp-agent` — the stdio MCP server a session is launched with.
//!
//! It exposes the `CctuiAgent`, `CctuiAgentArchive`, `CctuiAgentDetach`, `CctuiUsage`, peer, room,
//! user-action, `CctuiOutcome`, `CctuiTimer`, `CctuiSchedule`, `CctuiSpeak` and `CctuiContext` tools.
//!
//! The subcommand is a thin relay, mirroring `ask-hook`: it speaks MCP on
//! stdio and forwards each `tools/call` to the long-lived daemon over its local
//! Unix socket, which owns the machine key and the spawn path. The session id is
//! fixed by the `--session` argv the daemon wrote into the session's MCP config,
//! so a session can never ask on another session's behalf.
//!
//! Calls run concurrently — one thread per `tools/call`, replies keyed by
//! JSON-RPC id — so parallel child spawns actually run in parallel. While a
//! call waits, the daemon's interim progress frames are forwarded as MCP
//! `notifications/progress` (when the client sent a `progressToken`), which
//! resets the client's tool idle timeout: a long-running child no longer
//! looks like a dead call.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cctui_proto::features::{Feature, FeatureSet};
use serde_json::{Value, json};

pub const TOOL_NAME: &str = "CctuiAgent";
pub const USAGE_TOOL_NAME: &str = "CctuiUsage";
pub const ARCHIVE_TOOL_NAME: &str = "CctuiAgentArchive";
pub const DETACH_TOOL_NAME: &str = "CctuiAgentDetach";
pub const ANSWER_TOOL_NAME: &str = "CctuiAgentAnswer";
pub const PEERS_TOOL_NAME: &str = "CctuiPeers";
pub const SEND_TOOL_NAME: &str = "CctuiSend";
pub const HISTORY_TOOL_NAME: &str = "CctuiHistory";
pub const ROOM_TOOL_NAME: &str = "CctuiRoom";
pub const USER_ACTION_ADD_TOOL_NAME: &str = "CctuiUserActionAdd";
pub const USER_ACTION_TICK_TOOL_NAME: &str = "CctuiUserActionTick";
pub const OUTCOME_TOOL_NAME: &str = "CctuiOutcome";
pub const TIMER_TOOL_NAME: &str = "CctuiTimer";
pub const SCHEDULE_TOOL_NAME: &str = "CctuiSchedule";
pub const SPEAK_TOOL_NAME: &str = "CctuiSpeak";
pub const CONTEXT_TOOL_NAME: &str = "CctuiContext";

/// A limits lookup is one cached server read; it must never hold a turn open
/// the way a followed child does. The peer tools are the same shape: one
/// server round-trip, no child to wait for.
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);

/// Synthesizing up to 4096 characters can take far longer than a lookup.
const SPEAK_TIMEOUT: Duration = Duration::from_mins(2);

pub const SPEAK_MAX_CHARS: usize = 4096;

/// Socket `kind` of every tool that is a single server round-trip.
const ROUND_TRIP_KINDS: &[(&str, &str)] = &[
    (USAGE_TOOL_NAME, "usage"),
    (ARCHIVE_TOOL_NAME, "archive_child"),
    (DETACH_TOOL_NAME, "detach_child"),
    (ANSWER_TOOL_NAME, "answer_child"),
    (PEERS_TOOL_NAME, "peers"),
    (SEND_TOOL_NAME, "send_peer"),
    (HISTORY_TOOL_NAME, "peer_history"),
    (ROOM_TOOL_NAME, "room"),
    (USER_ACTION_ADD_TOOL_NAME, "user_action_add"),
    (USER_ACTION_TICK_TOOL_NAME, "user_action_tick"),
    (OUTCOME_TOOL_NAME, "outcome"),
    (TIMER_TOOL_NAME, "timer"),
    (SCHEDULE_TOOL_NAME, "schedule"),
    (SPEAK_TOOL_NAME, "speak"),
    (CONTEXT_TOOL_NAME, "context"),
];

/// The socket `kind` a tool call becomes. `spawn_agent` is the only kind that
/// follows a child; every other takes [`USAGE_TIMEOUT`].
#[must_use]
pub fn tool_kind(name: &str) -> Option<&'static str> {
    if name == TOOL_NAME {
        return Some("spawn_agent");
    }
    ROUND_TRIP_KINDS.iter().find(|(tool, _)| *tool == name).map(|(_, kind)| *kind)
}

/// The tool a socket `kind` came from, for naming it in an error.
fn tool_of_kind(kind: &str) -> &'static str {
    ROUND_TRIP_KINDS.iter().find(|(_, k)| *k == kind).map_or(TOOL_NAME, |(tool, _)| *tool)
}

/// MCP protocol revision this server implements.
const PROTOCOL_VERSION: &str = "2024-11-05";

/// Socket line protocol revision: ≥2 tells the daemon this relay understands
/// interim `progress` frames before the final result line.
const SOCKET_PROTO: u64 = 2;

/// Ceiling on a single tool call, and the default when the call names none.
/// Generous: a child review session can legitimately run for many minutes.
const DEFAULT_TIMEOUT_SECS: u64 = 1800;
const MAX_TIMEOUT_SECS: u64 = 7200;

/// For a harness that puts its own limit on a tool call: above
/// `MAX_TIMEOUT_SECS`, so the relay's answer, which names the child, comes first.
pub const HARNESS_TOOL_TIMEOUT_SECS: u64 = MAX_TIMEOUT_SECS + 600;

/// How long a `CctuiAgent` call whose daemon dropped it keeps trying to reach
/// the daemon again, and how often one call may reattach. A self-update
/// re-exec is back within seconds.
const REATTACH_WINDOW: Duration = Duration::from_secs(90);
const MAX_REATTACHES: u32 = 3;

/// Every ACP agent row id, each wrapped in `quote`, comma-separated.
fn acp_agent_ids(quote: &str) -> String {
    crate::adapters::acp::rows::ROWS
        .iter()
        .map(|r| format!("{quote}{}{quote}", r.id))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One tool's advertisement; `properties` and `required` describe its arguments.
fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    with_input(json!({ "name": name, "description": description }), properties, required)
}

fn read_only_tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    let tool = json!({
        "name": name,
        "description": description,
        "annotations": { "readOnlyHint": true },
    });
    with_input(tool, properties, required)
}

fn with_input(mut tool: Value, properties: Value, required: &[&str]) -> Value {
    tool["inputSchema"] =
        json!({ "type": "object", "required": required, "additionalProperties": false });
    tool["inputSchema"]["properties"] = properties;
    tool
}

/// `CctuiAgent`'s `hook_rules`: what `agenttool` parses into `SpawnChildRequest`.
fn hook_rules_schema() -> Value {
    json!({
        "type": "array",
        "description": "Extra hook rules for the child, add-only: the child always keeps \
    every rule this session runs under, and a rule restating one of them with another timeout \
    is refused. Each rule is a shell command run on a harness event; exit 2 blocks.",
        "items": {
            "type": "object",
            "properties": {
                "event": {
                    "type": "string",
                    "enum": [
                        "SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop",
                    ],
                },
                "tool": {
                    "type": "string",
                    "enum": ["shell", "file_edit", "file_write", "subagent", "any"],
                    "description": "Tool events only. Default: any.",
                },
                "command": { "type": "string" },
                "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 600 },
            },
            "required": ["event", "command"],
            "additionalProperties": false,
        },
    })
}

/// The `CctuiAgent` input schema, as advertised to the model.
#[must_use]
pub fn tool_schema() -> Value {
    // readOnlyHint also makes Claude Code auto-allow the call in ask/auto; spawns are
    // gated server-side (child policy, posture ceiling, budget).
    read_only_tool(
        TOOL_NAME,
        "Spawn a cctui subagent session, follow it while it works, and return \
    its final message. The child is a real cctui session: it appears nested under this one in \
    the UI, its token usage is metered, its spend is capped, and it can be killed. Progress \
    (current tool, status, latest message) streams back while it runs. Parallel calls are \
    supported. To send a follow-up prompt to a child from an earlier call, pass its session_id \
    (returned in the reply) together with the new prompt. To collect the answer of a child \
    whose call was cut off (lost connection, expired follow window), pass only its session_id, \
    without a prompt: that returns its last finished turn's final message, or waits for the \
    turn still running.",
        json!({
            "adapter": {
                "type": "string",
                "description": format!(
                    "Harness to run the child under, e.g. \"opencode\", \"codex\", \
                     \"claude_code\", or an ACP agent: {}. Only the adapters this session \
                     is permitted to spawn are accepted. Ignored when session_id is set.",
                    acp_agent_ids("\"")
                ),
            },
            "prompt": {
                "type": "string",
                "description": "The task for the child agent (or the follow-up message \
        when session_id is set).",
            },
            "session_id": {
                "type": "string",
                "description": "Session id of a child spawned earlier by this session: \
        send `prompt` to it as a follow-up and wait for its answer instead of spawning anew. \
        Without a prompt, reattach to it and return its answer.",
            },
            "model": {
                "type": "string",
                "description": "REQUIRED. Model id to run the child on — there is no \
        account default, and a call without one is rejected. Use your own model id (your \
        environment names it) or one CctuiUsage lists under per_model; an alias from the \
        account's own catalog also works. Ignored when session_id is set, but still name the \
        child's model so the call records what it is talking to.",
            },
            "effort": {
                "type": "string",
                "description": effort_doc(),
            },
            "agent_profile": {
                "type": "string",
                "description": "Named agent profile to run under, e.g. \"cctui-reviewer\" \
        (a locked-down opencode reviewer).",
            },
            "permission_mode": {
                "type": "string",
                "enum": ["yolo", "auto", "ask"],
                "description": "Child permission posture, never more permissive than this \
        session's own (ask < auto < yolo). Default: this session's posture.",
            },
            "name": {
                "type": "string",
                "description": "Display name for the child session in the UI.",
            },
            "budget_usd": {
                "type": "number",
                "description": "Optional dollar ceiling for this child's own spend. Must not \
        exceed this session's ceiling when it has one; omit to inherit it (no limit by default). \
        Only models cctui has a price for count: Claude and ChatGPT logins usually have none.",
            },
            "cwd": {
                "type": "string",
                "description": "Working directory for the child. Defaults to this session's.",
            },
            "room": {
                "type": "string",
                "description": "Id or name of a room this session is in: the child joins it \
        as it starts and is told who else is there. Its CctuiRoom posts and those of the others then \
        reach each other directly, which makes the children you spawn this way a team.",
            },
            "detached": {
                "type": "boolean",
                "description": "Start a separate session of the user's own instead of a \
        child: it has its own place in their list, the call returns at once with its session id, and \
        its answer is not delivered here. Only when the user asked for a separate session; never to \
        delegate work whose answer you need. The limits of this session still apply to it. Talk to \
        it with CctuiSend and read it with CctuiHistory. Default: false.",
            },
            "hook_rules": hook_rules_schema(),
            "timeout_secs": {
                "type": "integer",
                "description": "How long to wait for the child before giving up \
        (default 1800, max 7200). Expiry is not a failure of the child: it keeps running, its \
        work stays on disk, and it can be reattached via session_id. Raise it for work that \
        routinely runs long. The effective window is echoed in the result.",
            },
        }),
        &["model"],
    )
}

fn effort_doc() -> String {
    let levels = |adapter| {
        cctui_proto::api::SpawnChildRequest::effort_levels(adapter).unwrap_or_default().join("|")
    };
    format!(
        "Reasoning effort for the child. claude_code: {}; codex: {}; opencode takes none; an \
         ACP agent takes the levels its own model catalog lists. An unknown level is rejected. \
         Pass it here, never as a `model:effort` suffix. Omit for the harness default. Ignored \
         when session_id is set.",
        levels("claude-code"),
        levels("codex"),
    )
}

#[must_use]
pub fn speak_tool_schema() -> Value {
    tool(
        SPEAK_TOOL_NAME,
        "Post a voice note into this session's conversation: the text is \
    synthesized to speech and shown to the user as a playable audio message with its \
    transcript. Use it sparingly, for something the user should hear. Keep it short and \
    speakable: plain sentences, no markdown, no code, no URLs, no lists. With when_quiet, \
    if the user has this session in a live voice call, it is also said aloud there at the \
    next moment nobody talks; otherwise it stays the voice note it is anyway. Returns the \
    note's duration, or an error when speech is disabled or unreachable.",
        json!({
            "text": {
                "type": "string",
                "maxLength": SPEAK_MAX_CHARS,
                "description": "What to say, as plain spoken prose.",
            },
            "voice": {
                "type": "string",
                "description": "Voice id; omit to use the instance default.",
            },
            "when_quiet": {
                "type": "boolean",
                "description": "Also speak up in the user's live voice call once it is quiet. At most 600 characters.",
            },
            "needs_user": {
                "type": "boolean",
                "description": "With when_quiet: you are blocked on the user (a question, an approval, something broken), so it goes before what others queued.",
            },
            "replaces": {
                "type": "boolean",
                "description": "With when_quiet: what you queued before and was not heard yet is outdated and dropped.",
            },
        }),
        &["text"],
    )
}

/// The `CctuiUsage` input schema. No required arguments: the session id is
/// already baked into this relay's argv, so the tool always answers for the
/// caller and can never be pointed at another session.
#[must_use]
pub fn usage_tool_schema() -> Value {
    read_only_tool(
        USAGE_TOOL_NAME,
        "Report the rate limits and budget that apply to THIS session: the \
    account it is pinned to (which may be a shared or pool-elected one, not your own), that \
    account's usage windows, the caps in force, this session's dollar spend, how many of its \
    CctuiAgent child slots are used, which account a child of each adapter would run on \
    (child_accounts, or the reason its spawn would be refused), and whether each model it \
    could run on is currently allowed or soft-limit blocked. Use it before dispatching \
    a batch of work, and when deciding which model to give a child: a blocked model wastes the \
    whole fan-out on 429s. Returns a one-line summary followed by the full JSON.",
        json!({
            "model": {
                "type": "string",
                "description": "Ask about one model instead of this session's current one. \
        The per-model map is returned either way.",
            },
        }),
        &[],
    )
}

#[must_use]
pub fn archive_tool_schema() -> Value {
    tool(
        ARCHIVE_TOOL_NAME,
        "Archive a subagent session this session spawned (or one spawned \
    below it), freeing its CctuiAgent slot. A child that is still running is KILLED, and its \
    own children are archived with it. Only sessions in this session's own spawn tree can be \
    archived; a session the user pinned is always refused. Use it once you are done with a \
    child — finished children keep their slot until archived. Returns the archived session \
    ids and the slots now used.",
        json!({
            "session_id": {
                "type": "string",
                "description": "Session id of the child to archive, as returned by \
        CctuiAgent.",
            },
        }),
        &["session_id"],
    )
}

#[must_use]
pub fn detach_tool_schema() -> Value {
    tool(
        DETACH_TOOL_NAME,
        "Let go of a child session this session spawned: it becomes the user's \
    own top-level session. It keeps running and keeps its conversation and its own children, but \
    its answer is not delivered here any more, and archiving this session leaves it alone. Only \
    a direct child can be detached, and not back again; it still counts against this session's \
    child slots until the user archives it. Use it when the user wants to go on with a child \
    themselves. Talk to it with CctuiSend afterwards.",
        json!({
            "session_id": {
                "type": "string",
                "description": "Session id of the child to detach, as returned by \
        CctuiAgent.",
            },
        }),
        &["session_id"],
    )
}

#[must_use]
pub fn answer_tool_schema() -> Value {
    tool(
        ANSWER_TOOL_NAME,
        "Answer an open permission or folder-trust prompt of a direct child of \
    this session. Refused unless the user allowed it, for the kind of prompt and for this \
    session; then tell the user that the prompt waits. Questions and plans are always theirs to \
    answer. The request_id is in CctuiPeers and CctuiHistory. The child's transcript records \
    that this session answered.",
        json!({
            "session_id": { "type": "string", "description": "The child." },
            "request_id": { "type": "string", "description": "Its open prompt." },
            "allow": { "type": "boolean", "description": "true to allow, false to deny." },
        }),
        &["session_id", "request_id", "allow"],
    )
}

/// `CctuiPeers`: no arguments — the roster is whatever THIS session may address,
/// and the session id is already baked into the relay's argv.
#[must_use]
pub fn peers_tool_schema() -> Value {
    read_only_tool(
        PEERS_TOOL_NAME,
        &format!(
            "List the cctui sessions this session is allowed to talk to: its parent, its \
             children, its siblings, and any session explicitly shared with it — across machines \
             and across harnesses (claude_code, codex, opencode, ACP agents: {}). Each entry \
             gives session_id, name, adapter, machine, state (live / ended / archived) and the \
             relation. A session on ANOTHER cctui that its owner linked to yours appears as \
             `remote:<id>` with relation `remote` (`remote-room` for a room hosted elsewhere): \
             someone else's agent, not yours. Use it before CctuiSend or CctuiHistory: an id \
             not on this list is refused.",
            acp_agent_ids("")
        ),
        json!({}),
        &[],
    )
}

/// `CctuiSend`: one message into a peer's turn queue.
#[must_use]
pub fn send_tool_schema() -> Value {
    tool(
        SEND_TOOL_NAME,
        "Send a message to another cctui session, on any machine and under any \
    harness. It arrives as a turn in that session, wrapped in <cctui-peer-message> naming this \
    one as the sender, and appears in both transcripts as a peer message. This is not a \
    request/response call: the peer is a \
    session with its own work, not a subagent — it answers when and if it chooses, by calling \
    CctuiSend back at you. Only sessions CctuiPeers lists may be addressed; an ended or archived \
    peer cannot receive anything (read it with CctuiHistory instead). Rate-limited to 10 messages \
    a minute, and capped in size — send a pointer (a path, a session id), not a payload. A \
    `remote:<id>` peer lives on another cctui: the message may come back `queued` (retried until \
    the other side takes it) or held for your owner's review instead of delivered.",
        json!({
            "session_id": {
                "type": "string",
                "description": "The peer to send to, as reported by CctuiPeers.",
            },
            "message": {
                "type": "string",
                "description": "What to say. Write it for another agent: state what you need \
        and what you already know, not a greeting.",
            },
        }),
        &["session_id", "message"],
    )
}

/// `CctuiHistory`: a bounded page of a peer's transcript. Reads Postgres, so it
/// answers for an archived session and for one whose machine is long gone.
#[must_use]
pub fn history_tool_schema() -> Value {
    read_only_tool(
        HISTORY_TOOL_NAME,
        "Read the conversation of another cctui session — what it was asked and \
    what it did. Works for a live session, an ended one, and an archived one whose machine no \
    longer exists: cctui keeps the transcript. Same addressing rules as CctuiSend (see \
    CctuiPeers). Returns compact markdown by default, newest events first-priority within a size \
    budget; page backwards with `before` using the oldest seq the previous call reported. The call \
    is noted in your own transcript, not in the one you read. A `remote:<id>` peer can be read \
    only if its owner shares its transcript, and there its owner sees that you read it; otherwise \
    the call is refused. With `thread: \
    true` it reads the whole follow-up line ending at that session (pass your own id for yours): \
    every earlier generation in order, with a marker where each follow-up started, user and \
    assistant turns unless `roles` says otherwise.",
        json!({
            "session_id": {
                "type": "string",
                "description": "The peer whose history to read, as reported by CctuiPeers.",
            },
            "before": {
                "type": "integer",
                "description": "Return events older than this seq — the `oldest seq` of the \
        previous page. This is how you page back through a long conversation.",
            },
            "after": {
                "type": "integer",
                "description": "Return events newer than this seq, oldest-first: a delta \
        catch-up on a session you already read.",
            },
            "limit": {
                "type": "integer",
                "description": "Events to read (default 200, max 1000). The reply is also \
        bounded by a byte budget, so a big transcript comes back truncated with a cursor.",
            },
            "roles": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Keep only these roles, e.g. [\"user\", \"assistant\"] for the \
        conversation without tool noise. Known roles: user, context, assistant, peer, thinking, tool, \
        result, mcp, error, summary, compact, system. Omit for everything.",
            },
            "thread": {
                "type": "boolean",
                "description": "Read the follow-up line ending at `session_id`, root first, \
        instead of that one session. Page back with `cursor`, not `before`.",
            },
            "cursor": {
                "type": "string",
                "description": "With `thread`: the cursor the previous page reported, to read \
        the entries before it.",
            },
            "format": {
                "type": "string",
                "enum": ["markdown", "json"],
                "description": "`markdown` (default) is what you want to read; `json` returns \
        the raw normalized events.",
            },
        }),
        &["session_id"],
    )
}

/// `CctuiRoom`: post to, read, or inspect a room this session belongs to.
#[must_use]
pub fn room_tool_schema() -> Value {
    tool(
        ROOM_TOOL_NAME,
        "Broadcast to your cctui ROOM: the named group of sessions a human put \
    you in (you may be in several). You cannot join or leave one yourself. `post` delivers your message to every other \
    LIVE session in the room as a turn, and reports per-session whether it landed — a session \
    that is archived, ended or whose machine is offline is skipped and named, not queued, so \
    re-post later if it matters. IMPORTANT: only an explicit post reaches the room — your ordinary \
    replies stay in your own conversation, so working normally never echoes you into the room. \
    Messages you receive wrapped in <cctui-room> came from another session in the room, not from \
    the human who runs you. `peek` reads the room's past messages, `members` lists who is in it. \
    Being in a room also lets you use CctuiPeers, CctuiSend and CctuiHistory on its sessions. A \
    post starts a turn in every other live session of the room, so check how many that is with \
    `members` when the room is large. Omit room_id unless you are in more than one room. A room \
    may include remote members (sessions on another \
    cctui), and your room may itself be hosted on another cctui: then post, peek and members go \
    through its host. A post counts against the same rate limit as CctuiSend and is size-capped \
    — post a pointer, not a payload.",
        json!({
            "action": {
                "type": "string",
                "enum": ["post", "peek", "members"],
                "description": "`post` to say something to the room, `peek` to read the \
        timeline, `members` to see who is in it.",
            },
            "room_id": {
                "type": "string",
                "description": "Which room, by id or name. Needed only when you are in more than \
        one; the error names them.",
            },
            "message": {
                "type": "string",
                "description": "What to post. Required for `post`, ignored otherwise. Write \
        it for the other agents and the human reading along.",
            },
        }),
        &["action"],
    )
}

/// The split both user-action tools must state, so a model does not file its own
/// steps here or the user's here into its own plan.
const USER_ACTION_SPLIT: &str = "This list is what YOU are waiting on from the USER — approvals, \
    commands only they can run, secrets, decisions, a yubikey touch. Track your OWN work in \
    your own task list instead (TaskCreate / TaskUpdate, TodoWrite or update_plan); never put \
    your own steps here, and never put a request for the user into your task list. The tools \
    never block: they return immediately and the user answers in their own time.";

#[must_use]
pub fn user_action_add_schema() -> Value {
    tool(
        USER_ACTION_ADD_TOOL_NAME,
        &format!(
            "Pin one thing you need from the user onto this session's \"needs you\" list, shown as \
    a card in the conversation and a badge on the session card, so the request does not scroll away. \
    {USER_ACTION_SPLIT} Returns the item's id and the whole current list, including items the user \
    ticked in the UI — read it to learn what they have already done. Re-adding an identical open \
    title returns the existing item instead of a duplicate. Whenever the item is a choice, pass \
    `options`: the user answers with one tap, and the answer reaches you as a message from them, \
    \"Answer to <title>: <label>\", with a note if they wrote one."
        ),
        json!({
            "title": {
                "type": "string",
                "description": "One imperative line addressed to the user, e.g. \"Approve PR \
        #12\" or \"Run `! gcloud auth login`\". Trimmed to 120 characters; an empty title is rejected.",
            },
            "detail": {
                "type": "string",
                "description": "Markdown: why it is needed, the exact command to run, links.",
            },
            "kind": {
                "type": "string",
                "enum": ["action", "input", "decision"],
                "description": "action = the user must DO something; input = the user must TELL \
        you something; decision = the user must CHOOSE. Default: action.",
            },
            "blocking": {
                "type": "boolean",
                "description": "True when you cannot continue your main line of work without \
        it. A blocking item notifies the user the way a permission prompt does, so reserve it for a \
        real stop.",
            },
            "options": {
                "type": "array",
                "minItems": 2,
                "maxItems": 4,
                "description": "The answers to tap, for every decision that has them: never write \
        \"(yes / no)\" into the title or ask for a letter to be typed. The user can always answer in \
        their own words instead, so add no option for that.",
                "items": {
                    "type": "object",
                    "properties": {
                        "label": {
                            "type": "string",
                            "description": "The answer itself in a few words, e.g. \"Yes, delete \
        it\" rather than \"A\". At most 60 characters.",
                        },
                        "description": {
                            "type": "string",
                            "description": "One line on what choosing it means.",
                        },
                        "recommended": {
                            "type": "boolean",
                            "description": "Your own pick; at most one, unless `multi`.",
                        },
                    },
                    "required": ["label"],
                    "additionalProperties": false,
                },
            },
            "multi": {
                "type": "boolean",
                "description": "Several options may be chosen together. Default: false.",
            },
        }),
        &["title"],
    )
}

#[must_use]
pub fn user_action_tick_schema() -> Value {
    tool(
        USER_ACTION_TICK_TOOL_NAME,
        &format!(
            "Resolve one item on this session's \"needs you\" list by id — the user did it, or it \
    is no longer needed. {USER_ACTION_SPLIT} Returns the whole current list. An unknown id comes \
    back as an error that still carries the list, so you can re-read the real ids."
        ),
        json!({
            "id": {
                "type": "string",
                "description": "Id of the item, as returned by CctuiUserActionAdd or a previous \
        tick.",
            },
            "status": {
                "type": "string",
                "enum": ["done", "dropped"],
                "description": "done = you saw it happen (the user said so, or the command's \
        output landed); dropped = no longer needed.",
            },
            "note": {
                "type": "string",
                "description": "Short outcome, e.g. \"token received\".",
            },
        }),
        &["id", "status"],
    )
}

#[must_use]
pub fn context_tool_schema() -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    tool(
        CONTEXT_TOOL_NAME,
        "Keep durable notes in cctui context for future sessions, and attach \
    saved ones to this session. `list` names every item (no bodies), `show` reads one, `save` \
    creates or edits one, `attach` stages existing memories into THIS session and returns the file \
    path to read. A memory you save is enabled at once and only reaches a session that picks it. \
    A rule rides into every matching future session, so a rule you save or edit — and anything a \
    dispatched worker saves — becomes a pending proposal the user must approve before it applies. \
    There is no delete: deleting is the user's call, in the UI. Never store secrets here.",
        json!({
            "action": {
                "type": "string",
                "enum": ["list", "show", "save", "attach"],
                "description": "`list`, `show` one item, `save` one item, or `attach` \
        memories to this session.",
            },
            "kind": {
                "type": "string",
                "enum": ["memory", "rule", "prompt"],
                "description": "Filters `list`; picks the item for `show` (default memory); \
        `save` accepts only memory or rule.",
            },
            "name": {
                "type": "string",
                "description": "Slug: 1-64 chars of a-z, 0-9 and dashes. Required for `show` \
        and `save`.",
            },
            "title": {
                "type": "string",
                "description": "Human title, max 120 chars. Defaults to the name on create.",
            },
            "body": {
                "type": "string",
                "description": "Markdown. Required for `save`. A rule is capped at 4 KiB, a \
        memory at 64 KiB.",
            },
            "match": {
                "type": "object",
                "description": "When the item applies: keys are AND-ed, values within a key \
        OR-ed, an empty or missing key matches anything. `machines`, `groups` (machine groups: a \
        launch on any member matches) and `labels` take ids or unambiguous names, stored as ids.",
                "properties": {
                    "machines": strings,
                    "groups": strings,
                    "paths": strings,
                    "labels": strings,
                    "adapters": strings,
                },
                "additionalProperties": false,
            },
            "mode": {
                "type": "string",
                "enum": ["create", "replace", "append"],
                "description": "For `save`: create a new item (default), replace an existing \
        one's body, or append a dated paragraph to it.",
            },
            "names": {
                "type": "array",
                "items": { "type": "string" },
                "description": "For `attach`: exact memory names. Unknown ones are reported \
        back, not fatal.",
            },
        }),
        &["action"],
    )
}

#[must_use]
pub fn outcome_tool_schema() -> Value {
    tool(
        OUTCOME_TOOL_NAME,
        "Declare how this session's work ended, once you are done or blocked: \
    the result, that you need the user's input, or that you failed. Call it as the last step \
    of a task, before your final message. The headline shows on the session row and in its \
    drawer, only a `result` lands the session in Completed, and on a dispatched worker the \
    outcome is what the dispatch callback delivers. A worker that declares here needs no \
    RESULT_FILE. Declaring again replaces what the session row shows, not a callback already \
    queued.",
        json!({
            "status": {
                "type": "string",
                "enum": ["result", "needs_input", "failed"],
                "description": "result = the task is done; needs_input = you cannot go on \
        without the user; failed = you stopped without achieving it.",
            },
            "headline": {
                "type": "string",
                "description": "One line a reader acts on, e.g. \"Opened PR 12: fix the \
        login redirect\". Only the first line is kept, trimmed to 200 characters.",
            },
            "body": {
                "type": "string",
                "description": "Markdown detail: what changed, what is left, how to verify.",
            },
            "evidence": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Paths or links that prove it: PRs, test logs, artifacts.",
            },
        }),
        &["status", "headline"],
    )
}

#[must_use]
pub fn timer_tool_schema() -> Value {
    tool(
        TIMER_TOOL_NAME,
        "Wake up later with a prompt, then end your turn. Under the provider's \
    prompt-cache TTL (about an hour for Claude, 30 minutes for GPT-5.6+, 5 minutes otherwise) \
    this same session receives the prompt as its next turn. Past it, the prompt is queued \
    and this session is archived; a follow-up session that inherits a brief of this one \
    receives it at the due time. One pending wake per session: a new timer under the TTL \
    replaces the previous one. Six wakes in a row without a human message are the limit.",
        json!({
            "delay_secs": {
                "type": "integer",
                "minimum": 60,
                "description": "Seconds from now until the wake, at least 60, at most 30 \
        days.",
            },
            "prompt": {
                "type": "string",
                "description": "What you wake up to: the task to resume and what to check \
        first, written for a reader who may not have this session's context.",
            },
        }),
        &["delay_secs", "prompt"],
    )
}

#[must_use]
pub fn schedule_tool_schema() -> Value {
    tool(
        SCHEDULE_TOOL_NAME,
        "The person's schedules: work that starts again and again, without you, in a new session \
    each time. Use it when they ask for something \"every morning\" or \"at 18:00\". To be woken \
    yourself, in this session, use CctuiTimer instead. `list` and `show` read. `create`, `update`, \
    `pause`, `resume` and `delete` are proposals: they go onto the person's \"needs you\" list with \
    Approve and Reject, change nothing before that, and the answer reaches you as a message. \
    `run_now` starts one run of a schedule and `once` starts one session at a time you name; both \
    count against your limits for CctuiAgent, but the session is the person's own and does not \
    answer you. A schedule never gets more permissions than this session has. A session that \
    another session or a dispatcher started may only `list` and `show`.",
        json!({
            "action": {
                "type": "string",
                "enum": ["list", "show", "create", "update", "delete", "pause", "resume",
                         "run_now", "once"],
            },
            "schedule": {
                "type": "string",
                "description": "Name or id of the schedule, for every action but `list`, \
        `create` and `once`.",
            },
            "name": {
                "type": "string",
                "description": "Name of a new schedule or session, or the new name in `update`.",
            },
            "prompt": {
                "type": "string",
                "description": "The task, written for a session that knows nothing of this one. \
        Required for `create` and `once`. At most 8000 characters.",
            },
            "times": {
                "type": "string",
                "description": "For `create` and `update`: \"every day at 07:17\", \"every \
        weekday 9:00\", \"every monday and friday 18:30\", \"every 2 hours\", or 5 cron fields \
        such as \"17 7 * * *\".",
            },
            "at": {
                "type": "string",
                "description": "For `once`, at most 30 days ahead: \"in 2 hours\", \"tomorrow \
        07:00\", \"2026-12-31 18:30\" or an RFC 3339 time.",
            },
            "timezone": {
                "type": "string",
                "description": "Zone the times are in, e.g. \"Asia/Tokyo\". Default: the \
        person's.",
            },
            "machine": {
                "type": "string",
                "description": "Name or id of the person's machine. Default: this session's.",
            },
            "working_dir": {
                "type": "string",
                "description": "Absolute path. Default: this session's.",
            },
            "adapter": {
                "type": "string",
                "description": "Harness, e.g. claude-code, codex or opencode. Default: this \
        session's.",
            },
            "model": {
                "type": "string",
                "description": "Default: this session's model. Required with another adapter.",
            },
            "effort": { "type": "string" },
            "permission_mode": {
                "type": "string",
                "enum": ["ask", "auto", "yolo"],
                "description": "At most this session's own, which is the default.",
            },
        }),
        &["action"],
    )
}

/// Every tool name, in [`tool_schemas`] order.
pub const TOOL_NAMES: [&str; 16] = [
    TOOL_NAME,
    USAGE_TOOL_NAME,
    ARCHIVE_TOOL_NAME,
    DETACH_TOOL_NAME,
    ANSWER_TOOL_NAME,
    PEERS_TOOL_NAME,
    SEND_TOOL_NAME,
    HISTORY_TOOL_NAME,
    ROOM_TOOL_NAME,
    USER_ACTION_ADD_TOOL_NAME,
    USER_ACTION_TICK_TOOL_NAME,
    OUTCOME_TOOL_NAME,
    TIMER_TOOL_NAME,
    SCHEDULE_TOOL_NAME,
    SPEAK_TOOL_NAME,
    CONTEXT_TOOL_NAME,
];

/// The feature whose server routes a tool calls; `None` is core.
#[must_use]
pub fn tool_feature(name: &str) -> Option<Feature> {
    match name {
        TOOL_NAME | ARCHIVE_TOOL_NAME | DETACH_TOOL_NAME | ANSWER_TOOL_NAME => {
            Some(Feature::ChildSessions)
        }
        PEERS_TOOL_NAME | SEND_TOOL_NAME | HISTORY_TOOL_NAME | ROOM_TOOL_NAME => {
            Some(Feature::Rooms)
        }
        SPEAK_TOOL_NAME => Some(Feature::Voice),
        CONTEXT_TOOL_NAME => Some(Feature::Context),
        TIMER_TOOL_NAME | SCHEDULE_TOOL_NAME => Some(Feature::Automation),
        _ => None,
    }
}

/// The tools a session holding a spawn grant is offered under `features`.
#[must_use]
pub fn offered_tools(features: FeatureSet) -> Vec<&'static str> {
    TOOL_NAMES.into_iter().filter(|t| features.allows(tool_feature(t))).collect()
}

/// The relay's `--tools` value under `features`; `None` when every tool is
/// offered, so the argv stays what a relay without the flag understands.
#[must_use]
pub fn tools_arg(features: FeatureSet) -> Option<String> {
    let offered = offered_tools(features);
    (offered.len() < TOOL_NAMES.len()).then(|| offered.join(","))
}

/// What one relay process offers: everything, or the `--tools` list.
#[derive(Debug, Clone, Default)]
pub struct Offered(Option<Vec<String>>);

impl Offered {
    #[must_use]
    pub fn parse(tools: Option<&str>) -> Self {
        Self(tools.map(|raw| {
            raw.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).collect()
        }))
    }

    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.0.as_ref().is_none_or(|list| list.iter().any(|t| t == name))
    }

    fn schemas(&self) -> Vec<Value> {
        tool_schemas()
            .into_iter()
            .filter(|s| s.get("name").and_then(Value::as_str).is_some_and(|n| self.contains(n)))
            .collect()
    }
}

/// Every tool this relay can advertise, in a stable order.
///
/// One list, one relay: registering it for codex or opencode
/// (`adapters::agent_mcp`) offers exactly the same surface as `claude_code`'s
/// `--mcp-config`.
#[must_use]
pub fn tool_schemas() -> Vec<Value> {
    vec![
        tool_schema(),
        usage_tool_schema(),
        archive_tool_schema(),
        detach_tool_schema(),
        answer_tool_schema(),
        peers_tool_schema(),
        send_tool_schema(),
        history_tool_schema(),
        room_tool_schema(),
        user_action_add_schema(),
        user_action_tick_schema(),
        outcome_tool_schema(),
        timer_tool_schema(),
        schedule_tool_schema(),
        speak_tool_schema(),
        context_tool_schema(),
    ]
}

/// What a context item's `match` holds beyond the advertised fields; `show` returns them, so a
/// `save` may bring them back.
const MATCH_UNADVERTISED: [&str; 5] =
    ["group_machines", "reach", "dispatch", "dispatchers", "profiles"];

/// Fields a client adds to every call for itself, so that no model can leave them out: Gemini CLI
/// writes `wait_for_previous` into every schema and passes it on.
/// The others are habits from the agent tool of Claude Code, and change nothing here.
const CLIENT_FIELDS: [&str; 4] =
    ["wait_for_previous", "description", "subagent_type", "run_in_background"];

/// Tools that refuse a field they don't know. Misread, it starts a child that costs money or
/// saves a rule or a schedule that is not what was meant; the other tools leave it out.
const STRICT_TOOLS: [&str; 3] = [TOOL_NAME, CONTEXT_TOOL_NAME, SCHEDULE_TOOL_NAME];

/// The largest whole number a JSON float holds exactly.
const MAX_WHOLE_FLOAT: f64 = 9_007_199_254_740_992.0;

/// `args` as the tool's schema wants them, or why the call is refused.
///
/// The daemon reads an argument it cannot use as one not given, so a misspelt `session_id`
/// would start a new child. A clean number in quotes and the letter case of a listed word are
/// put right; null and blank count as not given, and what is missing is the daemon's to refuse.
/// A tool without arguments has nothing to misread: some clients send it a filler.
fn fitted_args(name: &str, args: &Value) -> Result<Value, String> {
    let schema = tool_schemas().into_iter().find(|tool| tool["name"] == name).unwrap_or_default();
    let takes_none =
        schema["inputSchema"]["properties"].as_object().is_some_and(serde_json::Map::is_empty);
    let known = |key: &str| {
        let own = !schema["inputSchema"]["properties"][key].is_null();
        own || (STRICT_TOOLS.contains(&name) && !CLIENT_FIELDS.contains(&key))
    };
    let blank = args.as_str().is_some_and(|text| text.trim().is_empty())
        || args.as_array().is_some_and(Vec::is_empty);
    if takes_none || blank || args.is_null() {
        return Ok(json!({}));
    }
    let read = args.as_object().map(|fields| {
        fields.iter().filter(|(key, _)| known(key)).map(|(k, v)| (k.clone(), v.clone())).collect()
    });
    let args = read.map_or_else(|| args.clone(), Value::Object);
    fitted_fields("arguments", &schema["inputSchema"], &args)
        .map_err(|why| format!("{name} was not called: {why}"))
}

fn fitted_fields(at: &str, schema: &Value, value: &Value) -> Result<Value, String> {
    let known = &schema["properties"];
    let fields = value.as_object().ok_or_else(|| format!("{at} must be of type object"))?;
    fields
        .iter()
        .map(|(key, field)| {
            if at == "match" && MATCH_UNADVERTISED.contains(&key.as_str()) {
                return Ok((key.clone(), field.clone()));
            }
            let Some(want) = known.get(key) else {
                let names: Vec<&str> = known
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(name, _)| name.as_str())
                    .collect();
                let takes = if names.is_empty() { "none".to_owned() } else { names.join(", ") };
                return Err(format!("there is no field `{key}` in {at}; it takes: {takes}"));
            };
            let path = if at == "arguments" { key.clone() } else { format!("{key} in {at}") };
            fitted(&path, want, field).map(|field| (key.clone(), field))
        })
        .collect::<Result<serde_json::Map<_, _>, _>>()
        .map(Value::Object)
}

fn fitted(at: &str, schema: &Value, value: &Value) -> Result<Value, String> {
    let text = value.as_str().map(str::trim);
    if value.is_null() || text == Some("") {
        return Ok(value.clone());
    }
    let misfit = |kind: &str| format!("{at} must be of type {kind}");
    match (schema["type"].as_str().unwrap_or_default(), value) {
        ("object", _) => fitted_fields(at, schema, value),
        ("array", Value::Array(items)) => {
            let at = format!("an item of {at}");
            items.iter().map(|item| fitted(&at, &schema["items"], item)).collect()
        }
        // The daemon also takes the roles as one comma list.
        ("array", Value::String(_)) if at == "roles" => Ok(value.clone()),
        // Not advertised, but the server takes it from a session that has it itself.
        ("string", _) if at == "permission_mode" && text == Some("whip") => Ok("whip".into()),
        ("string", Value::String(word)) => listed_word(at, &schema["enum"], word),
        ("boolean", Value::Bool(_)) => Ok(value.clone()),
        ("boolean", _) if text == Some("true") => Ok(true.into()),
        ("boolean", _) if text == Some("false") => Ok(false.into()),
        // `after: -1` reads a transcript from its start.
        ("integer", _) if at == "after" && value.as_i64().is_some() => Ok(value.clone()),
        ("integer", _) => {
            whole_number(value).map(Value::from).ok_or_else(|| misfit("integer, zero or more"))
        }
        ("number", _) => clean_number(value).ok_or_else(|| misfit("number")),
        (kind, _) => Err(misfit(kind)),
    }
}

/// `word` as `listed` spells it, whatever its letter case; free text stays as it is.
fn listed_word(at: &str, listed: &Value, word: &str) -> Result<Value, String> {
    let Some(words) = listed.as_array() else { return Ok(word.into()) };
    words
        .iter()
        .find(|one| one.as_str().is_some_and(|one| one.eq_ignore_ascii_case(word.trim())))
        .cloned()
        .ok_or_else(|| format!("{at} must be one of {listed}"))
}

/// A number, or a text that is nothing but a JSON number.
fn clean_number(value: &Value) -> Option<Value> {
    value
        .as_str()
        .map_or_else(|| Some(value.clone()), |text| serde_json::from_str(text).ok())
        .filter(Value::is_number)
}

fn whole_number(value: &Value) -> Option<u64> {
    let number = clean_number(value)?;
    number.as_u64().or_else(|| {
        let float = number.as_f64()?;
        (float.fract() == 0.0 && (0.0..=MAX_WHOLE_FLOAT).contains(&float)).then_some(float as u64)
    })
}

/// Clamp a caller-supplied timeout into the supported range.
#[must_use]
pub fn resolve_timeout(requested: Option<u64>) -> Duration {
    Duration::from_secs(requested.unwrap_or(DEFAULT_TIMEOUT_SECS).clamp(1, MAX_TIMEOUT_SECS))
}

/// Build the `.mcp.json`-shaped config registering this server for a session.
///
/// `exe` is the daemon binary; the session id and socket are baked into argv so
/// the tool call carries no session identity of its own.
#[must_use]
pub fn mcp_config(exe: &str, session_id: &str, sock: &Path, tools: Option<&str>) -> Value {
    json!({
        "mcpServers": {
            "cctui": {
                "type": "stdio",
                "command": exe,
                "args": relay_argv(session_id, sock, tools),
            }
        }
    })
}

/// The `mcp-agent` argv every harness launches the relay with.
#[must_use]
pub fn relay_argv(session_id: &str, sock: &Path, tools: Option<&str>) -> Vec<String> {
    let mut argv = vec![
        "mcp-agent".to_owned(),
        "--session".to_owned(),
        session_id.to_owned(),
        "--sock".to_owned(),
        sock.to_string_lossy().into_owned(),
    ];
    if let Some(tools) = tools {
        argv.extend(["--tools".to_owned(), tools.to_owned()]);
    }
    argv
}

/// Serialize one JSON-RPC frame to stdout. The lock is per-line so concurrent
/// tool calls interleave whole frames, never bytes.
#[derive(Clone)]
struct Outbox(Arc<Mutex<std::io::Stdout>>);

impl Outbox {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(std::io::stdout())))
    }

    fn send(&self, frame: &Value) {
        if let Ok(mut out) = self.0.lock() {
            let _ = writeln!(out, "{frame}");
            let _ = out.flush();
        }
    }
}

fn reply(id: Option<&Value>, result: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.cloned().unwrap_or(Value::Null), "result": result })
}

/// A tool result carrying `text`. `is_error` marks a failed call so the model
/// sees the failure instead of a hang.
fn tool_result(id: Option<&Value>, text: &str, is_error: bool) -> Value {
    reply(id, &json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
}

fn progress_notification(token: &Value, seq: u64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": { "progressToken": token, "progress": seq, "message": message },
    })
}

/// The `_meta.progressToken` of a request, when the client sent one.
fn progress_token(req: &Value) -> Option<Value> {
    req.pointer("/params/_meta/progressToken").cloned().filter(|t| !t.is_null())
}

/// Handle one decoded JSON-RPC request inline; `None` for notifications (no
/// reply) AND for `tools/call`, which replies asynchronously from its own
/// thread via the outbox.
fn handle_request(
    session_id: &str,
    sock: &Path,
    offered: &Offered,
    req: &Value,
    outbox: &Outbox,
) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str)?;
    let id = req.get("id");
    match method {
        "initialize" => {
            announce_ready(session_id, sock);
            Some(reply(
                id,
                &json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "cctui", "version": env!("CARGO_PKG_VERSION") },
                }),
            ))
        }
        "tools/list" => Some(reply(id, &json!({ "tools": offered.schemas() }))),
        "tools/call" => {
            let params = req.get("params");
            let name = params.and_then(|p| p.get("name")).and_then(Value::as_str).unwrap_or("");
            let Some(kind) = tool_kind(name) else {
                return Some(tool_result(id, &format!("unknown tool {name:?}"), true));
            };
            if !offered.contains(name) {
                let text =
                    format!("{name} is not offered: this server has its feature switched off");
                return Some(tool_result(id, &text, true));
            }
            let args = params.and_then(|p| p.get("arguments")).unwrap_or(&Value::Null);
            let args = match fitted_args(name, args) {
                Ok(args) => args,
                Err(why) => return Some(tool_result(id, &why, true)),
            };
            let id = id.cloned();
            let token = progress_token(req);
            let session_id = session_id.to_owned();
            let sock = sock.to_owned();
            let outbox = outbox.clone();
            let reattach =
                Reattach { window: REATTACH_WINDOW, peers: offered.contains(PEERS_TOOL_NAME) };
            std::thread::spawn(move || {
                let (text, is_error) = call_daemon_with(
                    &session_id,
                    &sock,
                    kind,
                    &args,
                    token.as_ref(),
                    &outbox,
                    reattach,
                );
                outbox.send(&tool_result(id.as_ref(), &text, is_error));
            });
            None
        }
        _ if id.is_none() => None,
        _ => Some(reply(id, &json!({}))),
    }
}

/// [`call_daemon_with`] on a relay that offers every tool.
#[cfg(test)]
fn call_daemon(
    session_id: &str,
    sock: &Path,
    kind: &str,
    args: &Value,
    token: Option<&Value>,
    outbox: &Outbox,
) -> (String, bool) {
    let reattach = Reattach { window: REATTACH_WINDOW, peers: true };
    call_daemon_with(session_id, sock, kind, args, token, outbox, reattach)
}

/// How a dropped `CctuiAgent` follow recovers: how long one reattach keeps
/// trying, and whether `CctuiPeers` is offered to find the child's id.
#[derive(Debug, Clone, Copy)]
struct Reattach {
    window: Duration,
    peers: bool,
}

/// Send the tool call to the daemon and block on its final result line.
///
/// Interim progress frames are forwarded, and a `CctuiAgent` follow the daemon
/// dropped (a restart, a self-update re-exec) is reattached. Every failure
/// returns text: the model must see an error, never a hang.
fn call_daemon_with(
    session_id: &str,
    sock: &Path,
    kind: &str,
    args: &Value,
    token: Option<&Value>,
    outbox: &Outbox,
    reattach: Reattach,
) -> (String, bool) {
    let tool = tool_of_kind(kind);
    let timeout = match kind {
        "spawn_agent" => resolve_timeout(args.get("timeout_secs").and_then(Value::as_u64)),
        "speak" => SPEAK_TIMEOUT,
        _ => USAGE_TIMEOUT,
    };
    let deadline = Instant::now() + timeout;
    let mut request = json!({
        "kind": kind,
        "session_id": session_id,
        "args": args,
        "timeout_secs": timeout.as_secs(),
        "proto": SOCKET_PROTO,
    });
    let mut stream = match UnixStream::connect(sock) {
        Ok(s) => s,
        Err(err) => {
            return (format!("{tool} unavailable: cannot reach the cctui daemon ({err})"), true);
        }
    };
    let target = args
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| kind == "spawn_agent" && !s.is_empty())
        .map(str::to_owned);
    let has_prompt =
        args.get("prompt").and_then(Value::as_str).is_some_and(|p| !p.trim().is_empty());
    // A follow-up's child is known only once the daemon confirms delivery:
    // reattaching before that would answer with the child's previous turn.
    let follow_up = target.clone().filter(|_| has_prompt);
    let mut child = target.filter(|_| !has_prompt);
    let detached = args.get("detached").and_then(Value::as_bool) == Some(true);
    let lost = |child: Option<&str>| match (child, follow_up.as_deref()) {
        (None, Some(target)) => undelivered_error(tool, target, reattach.peers),
        (None, None) if detached => detached_error(tool),
        _ => dropped_error(tool, kind, child, reattach.peers),
    };
    let mut progress = Progress { token, outbox, seq: 0 };
    let mut reattaches = 0;
    loop {
        // Outlive the daemon's own wait so the daemon's timeout message wins.
        let remaining = deadline.saturating_duration_since(Instant::now());
        match exchange(
            &stream,
            &request,
            remaining + Duration::from_secs(30),
            &mut progress,
            &mut child,
        ) {
            Exchange::Done(text, is_error) => return (text, is_error),
            Exchange::Malformed => return (format!("{tool} failed: malformed daemon reply"), true),
            Exchange::Lost { closed: false } => return (lost(child.as_deref()), true),
            Exchange::Lost { closed: true } => {}
        }
        let Some(target) = child.clone().filter(|_| reattaches < MAX_REATTACHES) else {
            return (lost(child.as_deref()), true);
        };
        let Some(next) = reconnect(sock, reattach.window) else {
            return (lost(Some(&target)), true);
        };
        reattaches += 1;
        stream = next;
        let remaining =
            deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
        request = json!({
            "kind": kind,
            "session_id": session_id,
            "args": { "session_id": target },
            "timeout_secs": remaining.as_secs(),
            "proto": SOCKET_PROTO,
        });
    }
}

struct Progress<'a> {
    token: Option<&'a Value>,
    outbox: &'a Outbox,
    seq: u64,
}

enum Exchange {
    Done(String, bool),
    Malformed,
    /// No result line. `closed` is a dropped connection, worth a reattach; a
    /// read timeout means the daemon is alive but hung.
    Lost {
        closed: bool,
    },
}

/// One request on `stream`, read through to its result line. A frame naming
/// the child records it in `child`, for a reattach after a drop.
fn exchange(
    stream: &UnixStream,
    request: &Value,
    read_timeout: Duration,
    progress: &mut Progress<'_>,
    child: &mut Option<String>,
) -> Exchange {
    let _ = stream.set_read_timeout(Some(read_timeout.max(Duration::from_secs(1))));
    let mut writer = stream;
    if writeln!(writer, "{request}").and_then(|()| writer.flush()).is_err() {
        return Exchange::Lost { closed: true };
    }
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(_) if !line.trim().is_empty() => {}
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Exchange::Lost { closed: false };
            }
            Ok(_) | Err(_) => return Exchange::Lost { closed: true },
        }
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            // A daemon that went away in the middle of a line leaves half of it.
            let whole = line.ends_with('\n');
            return if whole { Exchange::Malformed } else { Exchange::Lost { closed: true } };
        };
        if let Some(id) = frame.get("child").and_then(Value::as_str).filter(|id| !id.is_empty()) {
            *child = Some(id.to_owned());
        }
        if let Some(message) = frame.get("progress").and_then(Value::as_str) {
            if let Some(token) = progress.token {
                progress.seq += 1;
                progress.outbox.send(&progress_notification(token, progress.seq, message));
            }
            continue;
        }
        let ok = frame.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let text = frame
            .get(if ok { "result" } else { "error" })
            .and_then(Value::as_str)
            .unwrap_or("no output")
            .to_owned();
        return Exchange::Done(text, !ok);
    }
}

/// Connect to a daemon that is coming back, polling for up to `window`.
fn reconnect(sock: &Path, window: Duration) -> Option<UnixStream> {
    let until = Instant::now() + window;
    loop {
        if let Ok(stream) = UnixStream::connect(sock) {
            return Some(stream);
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// What the model reads when a call ends without a result.
///
/// A follow names how the child's answer still reaches it; `peers` is whether
/// `CctuiPeers` is offered to look up a child whose id was never seen.
fn dropped_error(tool: &str, kind: &str, child: Option<&str>, peers: bool) -> String {
    if kind != "spawn_agent" {
        return format!("{tool} failed: the daemon closed the connection without a result");
    }
    child.map_or_else(
        || {
            let wait = if peers {
                format!(
                    " To wait for it here instead, find its id with {PEERS_TOOL_NAME} and call \
                     {tool} with that session_id and no prompt."
                )
            } else {
                String::new()
            };
            format!(
                "{tool} lost its connection to the cctui daemon (most likely a daemon restart or \
             self-update) before the child's session id was known. A child that was spawned keeps \
             running, and its final message is delivered to this session as a message when its \
             turn ends.{wait}"
            )
        },
        |child| {
            format!(
                "{tool} lost its connection to the cctui daemon (most likely a daemon restart or \
             self-update) and could not reattach. THE CHILD IS NOT AFFECTED: {child} keeps \
             running. When its turn ends, its final message is delivered to this session as a \
             message. To wait for it here instead, call {tool} with session_id {child:?} and no \
             prompt: that returns its final message, at once if it already finished."
            )
        },
    )
}

fn detached_error(tool: &str) -> String {
    format!(
        "{tool} lost its connection to the cctui daemon (most likely a daemon restart or \
         self-update) before the new session's id was known. If it was started, it runs on as the \
         user's own session and its answer is not delivered here: ask the user before you start it \
         again."
    )
}

fn undelivered_error(tool: &str, child: &str, peers: bool) -> String {
    let check = if peers {
        format!("check its transcript with {HISTORY_TOOL_NAME}")
    } else {
        format!("read its last answer by calling {tool} with that session_id and no prompt")
    };
    format!(
        "{tool} lost its connection to the cctui daemon (most likely a daemon restart or \
         self-update) before the follow-up to {child} was confirmed delivered. It may never have \
         reached the child: {check}, and send the prompt again with session_id {child:?} if it is \
         missing."
    )
}

/// One fire-and-forget line on the daemon socket, ignoring any reply. Used for
/// signalling that must never delay or fail the caller.
fn notify_daemon(sock: &Path, frame: &Value) {
    let Ok(stream) = UnixStream::connect(sock) else { return };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut writer = &stream;
    let _ = writeln!(writer, "{frame}").and_then(|()| writer.flush());
}

/// Tell the daemon this session's relay is up, so the `SessionStart` hook
/// holding the first turn can release it. Off-thread: `initialize` must be
/// answered immediately even if the daemon socket is slow or absent.
fn announce_ready(session_id: &str, sock: &Path) {
    let frame = json!({ "kind": "relay_ready", "session_id": session_id, "proto": SOCKET_PROTO });
    let sock = sock.to_owned();
    std::thread::spawn(move || notify_daemon(&sock, &frame));
}

/// Block until this session's relay has announced itself, or `timeout` elapses.
///
/// Infallible on purpose: the hook that calls this releases the first turn
/// either way, so a daemon that is unreachable costs the launch nothing.
pub fn wait_ready(session_id: &str, sock: &Path, timeout: Duration) {
    let request = json!({
        "kind": "relay_wait",
        "session_id": session_id,
        "timeout_secs": timeout.as_secs().max(1),
        "proto": SOCKET_PROTO,
    });
    let Ok(stream) = UnixStream::connect(sock) else { return };
    let _ = stream.set_read_timeout(Some(timeout + Duration::from_secs(5)));
    let mut writer = &stream;
    if writeln!(writer, "{request}").and_then(|()| writer.flush()).is_err() {
        return;
    }
    let mut line = String::new();
    let _ = BufReader::new(&stream).read_line(&mut line);
}

/// One line from the client as a request, or the answer to a line that is no JSON.
///
/// The usual cause is half of a cut emoji. Without an answer the client waits for its call until
/// its own limit.
fn read_request(line: &[u8]) -> Result<Value, Value> {
    serde_json::from_slice(line).map_err(|err| {
        let message = format!(
            "nothing was done: this message is not readable JSON ({err}). A text with half of an \
             emoji or another broken character does this; send it again without that character."
        );
        json!({
            "jsonrpc": "2.0",
            "id": lost_id(&String::from_utf8_lossy(line)),
            "error": { "code": -32700, "message": message },
        })
    })
}

/// The request id of a line that is no JSON as a whole.
///
/// Only the `id` of the outermost object counts, and only with something after it: a number at
/// the very end may be cut short and belong to another call.
fn lost_id(line: &str) -> Option<Value> {
    let (mut depth, mut text_from, mut escaped, mut last_text) = (0_usize, None, false, "");
    for (at, c) in line.char_indices() {
        if let Some(from) = text_from {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                last_text = &line[from..at];
                text_from = None;
            }
            continue;
        }
        match c {
            '"' => text_from = Some(at + 1),
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            ':' if depth == 1 && last_text == "id" => {
                let rest = line[at + 1..].trim_end();
                let mut values = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
                let id = values.next()?.ok()?;
                let ended = values.byte_offset() < rest.len();
                return (ended && (id.is_string() || id.is_number())).then_some(id);
            }
            _ => {}
        }
    }
    None
}

/// The answer to one line from the client, if it gets one now.
///
/// An unreadable line without an id is skipped: no call can be told about it, and a client may
/// take an error for no request as a broken server.
fn answer_line(
    session_id: &str,
    sock: &Path,
    offered: &Offered,
    line: &[u8],
    outbox: &Outbox,
) -> Option<Value> {
    match read_request(line) {
        Ok(req) => handle_request(session_id, sock, offered, &req, outbox),
        Err(unreadable) => Some(unreadable).filter(|answer| !answer["id"].is_null()),
    }
}

/// Serve MCP on stdio, offering every tool, until the client closes it.
pub fn run(session_id: &str, sock: &Path) -> anyhow::Result<()> {
    run_offering(session_id, sock, None)
}

/// [`run`] offering only the `--tools` list; `None` offers every tool.
pub fn run_offering(session_id: &str, sock: &Path, tools: Option<&str>) -> anyhow::Result<()> {
    let mut stdin = BufReader::new(std::io::stdin());
    let outbox = Outbox::new();
    let offered = Offered::parse(tools);
    let mut line = Vec::new();
    while stdin.read_until(b'\n', &mut line)? > 0 {
        if !line.trim_ascii().is_empty()
            && let Some(answer) = answer_line(session_id, sock, &offered, &line, &outbox)
        {
            outbox.send(&answer);
        }
        line.clear();
    }
    Ok(())
}

#[cfg(test)]
mod every_case;

#[cfg(test)]
mod tests {
    use super::*;

    fn handle(session_id: &str, sock: &Path, req: &Value) -> Option<Value> {
        handle_request(session_id, sock, &Offered::default(), req, &Outbox::new())
    }

    #[test]
    fn the_tool_text_names_every_acp_agent_as_a_harness() {
        let adapter = tool_schema()["inputSchema"]["properties"]["adapter"]["description"]
            .as_str()
            .unwrap()
            .to_owned();
        let peers = peers_tool_schema()["description"].as_str().unwrap().to_owned();
        for row in crate::adapters::acp::rows::ROWS {
            assert!(adapter.contains(&format!("\"{}\"", row.id)), "{adapter}");
            assert!(peers.contains(row.id), "{peers}");
        }
    }

    #[test]
    fn tool_schema_offers_effort_with_each_adapters_levels() {
        let effort = &tool_schema()["inputSchema"]["properties"]["effort"];
        assert_eq!(effort["type"], "string");
        let doc = effort["description"].as_str().unwrap();
        assert!(doc.contains("claude_code: low|medium|high|xhigh|max;"), "{doc}");
        assert!(doc.contains("codex: low|medium|high|xhigh|max|ultra;"), "{doc}");
        assert!(doc.contains("Ignored when session_id is set"), "{doc}");
    }

    #[test]
    fn tool_schema_names_the_tool_and_its_required_args() {
        let schema = tool_schema();
        assert_eq!(schema["name"], TOOL_NAME);
        assert_eq!(
            schema["inputSchema"]["required"],
            json!(["model"]),
            "a reattach passes only session_id, so prompt cannot be required"
        );
        let model_doc =
            schema["inputSchema"]["properties"]["model"]["description"].as_str().unwrap();
        assert!(model_doc.contains("REQUIRED"), "{model_doc}");
        assert!(model_doc.contains("per_model"), "{model_doc}");
        for stale in ["claude-opus", "claude-sonnet", "claude-haiku", "claude-fable", "gpt-5"] {
            assert!(!model_doc.contains(stale), "compiled-in model id {stale:?} in: {model_doc}");
        }
        assert!(model_doc.contains("no account default"), "{model_doc}");
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        for key in [
            "adapter",
            "prompt",
            "session_id",
            "model",
            "effort",
            "agent_profile",
            "permission_mode",
            "name",
            "budget_usd",
            "cwd",
            "timeout_secs",
            "hook_rules",
        ] {
            assert!(props.contains_key(key), "{key} missing from the schema");
        }
        assert_eq!(props["budget_usd"]["type"], "number");
        assert_eq!(props["hook_rules"]["type"], "array");
        assert!(props["hook_rules"]["description"].as_str().unwrap().contains("add-only"));
        let rule: cctui_proto::hook_policy::HookRule = serde_json::from_value(json!({
            "event": props["hook_rules"]["items"]["properties"]["event"]["enum"][2],
            "tool": props["hook_rules"]["items"]["properties"]["tool"]["enum"][0],
            "command": "audit",
        }))
        .expect("the schema's enums are the wire names");
        assert_eq!(rule.tool, cctui_proto::hook_policy::ToolClass::Shell);
        assert_eq!(schema["inputSchema"]["additionalProperties"], json!(false));
    }

    #[test]
    fn tool_schema_round_trips_as_json() {
        let raw = serde_json::to_string(&tool_schema()).unwrap();
        let back: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, tool_schema());
    }

    #[test]
    fn initialize_advertises_tools() {
        let req = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" });
        let resp = handle("s1", Path::new("/tmp/x.sock"), &req).unwrap();
        assert_eq!(resp["id"], json!(1));
        assert_eq!(resp["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert!(resp["result"]["capabilities"]["tools"].is_object());
    }

    #[test]
    fn tools_list_returns_the_agent_usage_peer_and_user_action_tools() {
        let req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let resp = handle("s1", Path::new("/tmp/x.sock"), &req).unwrap();
        let tools = resp["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            vec![
                TOOL_NAME,
                USAGE_TOOL_NAME,
                ARCHIVE_TOOL_NAME,
                DETACH_TOOL_NAME,
                ANSWER_TOOL_NAME,
                PEERS_TOOL_NAME,
                SEND_TOOL_NAME,
                HISTORY_TOOL_NAME,
                ROOM_TOOL_NAME,
                USER_ACTION_ADD_TOOL_NAME,
                USER_ACTION_TICK_TOOL_NAME,
                OUTCOME_TOOL_NAME,
                TIMER_TOOL_NAME,
                SCHEDULE_TOOL_NAME,
                SPEAK_TOOL_NAME,
                CONTEXT_TOOL_NAME,
            ]
        );
    }

    /// Without the approval line a model would assume a saved rule is live.
    #[test]
    fn the_context_tool_enumerates_its_actions_and_states_the_approval_gate() {
        let schema = context_tool_schema();
        assert_eq!(schema["inputSchema"]["required"], json!(["action"]));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(props["action"]["enum"], json!(["list", "show", "save", "attach"]));
        assert_eq!(props["mode"]["enum"], json!(["create", "replace", "append"]));
        assert_eq!(props["kind"]["enum"], json!(["memory", "rule", "prompt"]));
        for key in ["machines", "groups", "paths", "labels", "adapters"] {
            assert_eq!(props["match"]["properties"][key]["type"], json!("array"), "{key}");
        }
        for key in ["name", "title", "body", "names"] {
            assert!(props.contains_key(key), "{key} missing from the schema");
        }
        let desc = schema["description"].as_str().unwrap();
        assert!(desc.contains("pending proposal"), "{desc}");
        assert!(desc.contains("no delete"), "{desc}");
        assert!(desc.contains("THIS session"), "{desc}");
        assert_eq!(tool_kind(CONTEXT_TOOL_NAME), Some("context"));
    }

    /// A room tool that let a model pick its own action strings would fail
    /// server-side; the enum is what keeps the three actions honest.
    #[test]
    fn the_room_tool_enumerates_its_actions_and_states_the_loop_guard() {
        let schema = room_tool_schema();
        assert_eq!(schema["inputSchema"]["required"], json!(["action"]));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(props["action"]["enum"], json!(["post", "peek", "members"]));
        for key in ["action", "room_id", "message"] {
            assert!(props.contains_key(key), "{key} missing from the schema");
        }
        let desc = schema["description"].as_str().unwrap();
        assert!(
            desc.contains("only an explicit post reaches the room"),
            "the loop guard must be in the tool description too: {desc}"
        );
        assert!(desc.contains("<cctui-room>"), "{desc}");
        assert!(desc.contains("remote members"), "{desc}");
        assert!(desc.contains("unless you are in more than one room"), "{desc}");
        assert!(
            desc.contains("skipped and named, not queued"),
            "a broadcast is best effort; the model must not assume delivery: {desc}"
        );
        assert_eq!(tool_kind(ROOM_TOOL_NAME), Some("room"));
    }

    /// Every advertised tool must map onto a socket kind, or a model would call
    /// something the daemon answers "unsupported request kind" to.
    #[test]
    fn every_advertised_tool_has_a_socket_kind_and_a_closed_schema() {
        for schema in tool_schemas() {
            let name = schema["name"].as_str().unwrap();
            let kind = tool_kind(name).unwrap_or_else(|| panic!("{name} has no socket kind"));
            assert!(!kind.is_empty());
            assert_eq!(schema["inputSchema"]["additionalProperties"], json!(false), "{name}");
            assert!(schema["inputSchema"]["required"].is_array(), "{name}");
            assert!(
                schema["description"].as_str().is_some_and(|d| d.len() > 60),
                "{name} needs a description a model can act on"
            );
        }
        assert!(tool_kind("NoSuchTool").is_none());
    }

    #[test]
    fn the_peer_tool_kinds_are_the_ones_the_daemon_parses() {
        assert_eq!(tool_kind(TOOL_NAME), Some("spawn_agent"));
        assert_eq!(tool_kind(USAGE_TOOL_NAME), Some("usage"));
        assert_eq!(tool_kind(ARCHIVE_TOOL_NAME), Some("archive_child"));
        assert_eq!(tool_kind(DETACH_TOOL_NAME), Some("detach_child"));
        assert_eq!(tool_kind(PEERS_TOOL_NAME), Some("peers"));
        assert_eq!(tool_kind(SEND_TOOL_NAME), Some("send_peer"));
        assert_eq!(tool_kind(HISTORY_TOOL_NAME), Some("peer_history"));
    }

    #[test]
    fn only_the_spawn_and_pure_read_tools_are_hinted_read_only() {
        let read_only = [TOOL_NAME, USAGE_TOOL_NAME, PEERS_TOOL_NAME, HISTORY_TOOL_NAME];
        for schema in tool_schemas() {
            let name = schema["name"].as_str().unwrap();
            let hint = &schema["annotations"]["readOnlyHint"];
            if read_only.contains(&name) {
                assert_eq!(hint, &json!(true), "{name}");
            } else {
                assert!(hint.is_null(), "{name} mutates state and must stay serial: {hint}");
            }
        }
        assert_eq!(tool_schema()["annotations"]["readOnlyHint"], json!(true));
        assert!(archive_tool_schema().get("annotations").is_none());
    }

    #[test]
    fn the_roster_tool_takes_no_arguments_at_all() {
        let schema = peers_tool_schema();
        assert_eq!(schema["inputSchema"]["required"], json!([]));
        assert!(schema["inputSchema"]["properties"].as_object().unwrap().is_empty());
        let desc = schema["description"].as_str().unwrap();
        for word in ["parent", "children", "siblings", "shared", "archived", "remote:<id>"] {
            assert!(desc.contains(word), "{word} missing: {desc}");
        }
    }

    /// The send tool must say it is not request/response: a model that treats a
    /// peer like a subagent blocks waiting for an answer that never comes.
    #[test]
    fn the_send_tool_requires_a_target_and_a_message_and_warns_it_is_one_way() {
        let schema = send_tool_schema();
        assert_eq!(schema["inputSchema"]["required"], json!(["session_id", "message"]));
        let desc = schema["description"].as_str().unwrap();
        assert!(desc.contains("not a request/response"), "{desc}");
        assert!(desc.contains("remote:<id>") && desc.contains("queued"), "{desc}");
        assert!(desc.contains("CctuiPeers"), "{desc}");
        assert!(desc.contains("archived"), "{desc}");
        assert!(desc.contains("<cctui-peer-message>"), "{desc}");
    }

    #[test]
    fn the_history_tool_documents_its_cursors_roles_and_formats() {
        let schema = history_tool_schema();
        assert_eq!(schema["inputSchema"]["required"], json!(["session_id"]));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        let keys =
            ["session_id", "before", "after", "limit", "roles", "format", "thread", "cursor"];
        for key in keys {
            assert!(props.contains_key(key), "{key} missing from the schema");
        }
        assert_eq!(props["roles"]["type"], "array");
        assert_eq!(props["thread"]["type"], "boolean");
        assert_eq!(props["format"]["enum"], json!(["markdown", "json"]));
        let desc = schema["description"].as_str().unwrap();
        assert!(desc.contains("archived"), "{desc}");
        assert!(desc.contains("no longer exists"), "{desc}");
        assert!(desc.contains("shares its transcript"), "{desc}");
        assert!(desc.contains("follow-up line"), "{desc}");
        assert!(desc.contains("noted in your own transcript"), "{desc}");
        assert!(!desc.contains("target session sees"), "{desc}");
    }

    #[test]
    fn a_peer_call_reaches_the_daemon_under_its_own_kind() {
        for (tool, kind, args) in [
            (ARCHIVE_TOOL_NAME, "archive_child", json!({ "session_id": "c1" })),
            (DETACH_TOOL_NAME, "detach_child", json!({ "session_id": "c1" })),
            (PEERS_TOOL_NAME, "peers", json!({})),
            (SEND_TOOL_NAME, "send_peer", json!({ "session_id": "t", "message": "hi" })),
            (HISTORY_TOOL_NAME, "peer_history", json!({ "session_id": "t", "limit": 10 })),
            (ROOM_TOOL_NAME, "room", json!({ "action": "post", "message": "hi" })),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sock_path = dir.path().join("agent.sock");
            let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
            let expect_kind = kind.to_owned();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(req["kind"], json!(expect_kind));
                assert_eq!(req["session_id"], json!("s1"));
                assert_eq!(
                    req["timeout_secs"],
                    json!(USAGE_TIMEOUT.as_secs()),
                    "a peer call is a round-trip, not a child follow",
                );
                writeln!(stream, "{}", json!({ "ok": true, "result": "fine" })).unwrap();
            });
            let (text, is_error) = call_daemon("s1", &sock_path, kind, &args, None, &Outbox::new());
            server.join().unwrap();
            assert!(!is_error, "{tool}: {text}");
            assert_eq!(text, "fine");
        }
    }

    #[test]
    fn a_dead_socket_names_the_peer_tool_that_failed() {
        for (tool, kind) in [
            (ARCHIVE_TOOL_NAME, "archive_child"),
            (PEERS_TOOL_NAME, "peers"),
            (SEND_TOOL_NAME, "send_peer"),
            (HISTORY_TOOL_NAME, "peer_history"),
            (ROOM_TOOL_NAME, "room"),
        ] {
            let (text, is_error) = call_daemon(
                "s1",
                Path::new("/nonexistent/cctui-agent.sock"),
                kind,
                &json!({}),
                None,
                &Outbox::new(),
            );
            assert!(is_error);
            assert!(text.starts_with(tool), "{text}");
        }
    }

    #[test]
    fn the_archive_tool_requires_a_session_and_warns_it_kills_and_respects_pins() {
        let schema = archive_tool_schema();
        assert_eq!(schema["name"], ARCHIVE_TOOL_NAME);
        assert_eq!(schema["inputSchema"]["required"], json!(["session_id"]));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(props.keys().collect::<Vec<_>>(), vec!["session_id"]);
        let desc = schema["description"].as_str().unwrap();
        for word in ["KILLED", "pinned", "slot", "spawn tree"] {
            assert!(desc.contains(word), "{word} missing: {desc}");
        }
    }

    #[test]
    fn the_speak_tool_requires_text_and_asks_for_speakable_prose() {
        let schema = speak_tool_schema();
        assert_eq!(tool_kind(SPEAK_TOOL_NAME), Some("speak"));
        assert_eq!(schema["inputSchema"]["required"], json!(["text"]));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(props["text"]["maxLength"], json!(SPEAK_MAX_CHARS));
        for key in ["voice", "when_quiet", "needs_user", "replaces"] {
            assert!(props.contains_key(key), "{key}");
        }
        let desc = schema["description"].as_str().unwrap();
        assert!(desc.contains("no markdown"), "{desc}");
    }

    #[test]
    fn a_speak_call_reaches_the_daemon_with_the_longer_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["kind"], json!("speak"));
            assert_eq!(req["args"]["text"], json!("hello"));
            assert_eq!(req["timeout_secs"], json!(SPEAK_TIMEOUT.as_secs()));
            writeln!(stream, "{}", json!({ "ok": true, "result": "{\"ok\":true}" })).unwrap();
        });
        let (_, is_error) = call_daemon(
            "s1",
            &sock_path,
            "speak",
            &json!({ "text": "hello" }),
            None,
            &Outbox::new(),
        );
        server.join().unwrap();
        assert!(!is_error);
    }

    #[test]
    fn the_usage_tool_needs_no_arguments_and_takes_only_an_optional_model() {
        let schema = usage_tool_schema();
        assert_eq!(schema["name"], USAGE_TOOL_NAME);
        assert_eq!(schema["inputSchema"]["required"], json!([]));
        assert_eq!(schema["inputSchema"]["additionalProperties"], json!(false));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(props.keys().collect::<Vec<_>>(), vec!["model"]);
        let desc = schema["description"].as_str().unwrap();
        assert!(desc.contains("THIS session"), "{desc}");
        assert!(desc.contains("blocked"), "{desc}");
    }

    #[test]
    fn a_usage_call_reaches_the_daemon_as_a_usage_kind_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["kind"], json!("usage"));
            assert_eq!(req["session_id"], json!("s1"));
            assert_eq!(req["args"]["model"], json!("claude-opus-5"));
            writeln!(stream, "{}", json!({ "ok": true, "result": "5h 46% · weekly 71%" })).unwrap();
        });
        let (text, is_error) = call_daemon(
            "s1",
            &sock_path,
            "usage",
            &json!({ "model": "claude-opus-5" }),
            None,
            &Outbox::new(),
        );
        server.join().unwrap();
        assert!(!is_error);
        assert_eq!(text, "5h 46% · weekly 71%");
    }

    #[test]
    fn a_dead_socket_fails_the_usage_call_by_name_instead_of_hanging() {
        let (text, is_error) = call_daemon(
            "s1",
            Path::new("/nonexistent/cctui-agent.sock"),
            "usage",
            &json!({}),
            None,
            &Outbox::new(),
        );
        assert!(is_error);
        assert!(text.starts_with(USAGE_TOOL_NAME), "{text}");
        assert!(text.contains("cannot reach the cctui daemon"), "{text}");
    }

    #[test]
    fn the_add_schema_requires_only_a_title_and_states_the_todo_split() {
        let schema = user_action_add_schema();
        assert_eq!(schema["name"], USER_ACTION_ADD_TOOL_NAME);
        assert_eq!(schema["inputSchema"]["required"], json!(["title"]));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        for key in ["title", "detail", "kind", "blocking"] {
            assert!(props.contains_key(key), "{key} missing from the schema");
        }
        assert_eq!(props["kind"]["enum"], json!(["action", "input", "decision"]));
        assert_eq!(props["blocking"]["type"], "boolean");
        let desc = schema["description"].as_str().unwrap();
        assert!(desc.contains("TodoWrite"), "{desc}");
        assert!(desc.contains("TaskCreate / TaskUpdate"), "{desc}");
        assert!(desc.contains("waiting on from the USER"), "{desc}");
        assert_eq!(tool_kind(USER_ACTION_ADD_TOOL_NAME), Some("user_action_add"));
    }

    #[test]
    fn the_outcome_schema_requires_a_declared_status_and_a_headline() {
        let schema = outcome_tool_schema();
        assert_eq!(schema["name"], OUTCOME_TOOL_NAME);
        assert_eq!(schema["inputSchema"]["required"], json!(["status", "headline"]));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(props["status"]["enum"], json!(["result", "needs_input", "failed"]));
        assert_eq!(props["evidence"]["type"], "array");
        assert!(props.contains_key("body"));
        assert_eq!(tool_kind(OUTCOME_TOOL_NAME), Some("outcome"));
        assert!(tool_feature(OUTCOME_TOOL_NAME).is_none(), "every session can declare one");
        let raw = serde_json::to_string(&schema).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), schema);
    }

    #[test]
    fn the_timer_schema_requires_a_delay_and_a_prompt_and_follows_automation() {
        let schema = timer_tool_schema();
        assert_eq!(schema["name"], TIMER_TOOL_NAME);
        assert_eq!(schema["inputSchema"]["required"], json!(["delay_secs", "prompt"]));
        assert_eq!(schema["inputSchema"]["properties"]["delay_secs"]["minimum"], json!(60));
        assert_eq!(tool_kind(TIMER_TOOL_NAME), Some("timer"));
        assert_eq!(tool_feature(TIMER_TOOL_NAME), Some(Feature::Automation));
        assert!(schema["description"].as_str().unwrap().contains("archived"));
    }

    #[test]
    fn the_tick_schema_requires_an_id_and_a_terminal_status() {
        let schema = user_action_tick_schema();
        assert_eq!(schema["name"], USER_ACTION_TICK_TOOL_NAME);
        assert_eq!(schema["inputSchema"]["required"], json!(["id", "status"]));
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(props["status"]["enum"], json!(["done", "dropped"]));
        assert!(props.contains_key("note"));
        let desc = schema["description"].as_str().unwrap();
        assert!(desc.contains("TodoWrite"), "{desc}");
        assert_eq!(tool_kind(USER_ACTION_TICK_TOOL_NAME), Some("user_action_tick"));
    }

    #[test]
    fn user_action_schemas_round_trip_as_json() {
        for schema in [user_action_add_schema(), user_action_tick_schema()] {
            let raw = serde_json::to_string(&schema).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), schema);
        }
    }

    #[test]
    fn an_add_call_reaches_the_daemon_as_a_user_action_add_kind() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["kind"], json!("user_action_add"));
            assert_eq!(req["session_id"], json!("s1"));
            assert_eq!(req["args"]["title"], json!("Approve PR #12"));
            assert_eq!(req["timeout_secs"], json!(USAGE_TIMEOUT.as_secs()));
            writeln!(stream, "{}", json!({ "ok": true, "result": "user actions (1 open of 1):" }))
                .unwrap();
        });
        let (text, is_error) = call_daemon(
            "s1",
            &sock_path,
            "user_action_add",
            &json!({ "title": "Approve PR #12", "blocking": true }),
            None,
            &Outbox::new(),
        );
        server.join().unwrap();
        assert!(!is_error);
        assert!(text.contains("1 open"), "{text}");
    }

    #[test]
    fn a_dead_socket_fails_a_tick_by_name_instead_of_hanging() {
        let (text, is_error) = call_daemon(
            "s1",
            Path::new("/nonexistent/cctui-agent.sock"),
            "user_action_tick",
            &json!({ "id": "x", "status": "done" }),
            None,
            &Outbox::new(),
        );
        assert!(is_error);
        assert!(text.starts_with(USER_ACTION_TICK_TOOL_NAME), "{text}");
    }

    #[test]
    fn notifications_get_no_reply() {
        let req = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle("s1", Path::new("/tmp/x.sock"), &req).is_none());
    }

    #[test]
    fn unknown_tool_is_an_error_result_not_a_hang() {
        let req = json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "SomethingElse", "arguments": {} },
        });
        let resp = handle("s1", Path::new("/tmp/x.sock"), &req).unwrap();
        assert_eq!(resp["result"]["isError"], json!(true));
    }

    #[test]
    fn a_dead_daemon_socket_returns_an_error_result() {
        let (text, is_error) = call_daemon(
            "s1",
            Path::new("/nonexistent/cctui-agent.sock"),
            "spawn_agent",
            &json!({ "adapter": "opencode", "prompt": "hi", "timeout_secs": 1 }),
            None,
            &Outbox::new(),
        );
        assert!(is_error);
        assert!(text.contains("cannot reach the cctui daemon"));
    }

    #[test]
    fn progress_frames_forward_as_notifications_and_final_line_ends_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["proto"], json!(SOCKET_PROTO));
            writeln!(stream, "{}", json!({ "progress": "child working · tool: Bash" })).unwrap();
            writeln!(stream, "{}", json!({ "ok": true, "result": "verdict: ship" })).unwrap();
        });
        let (text, is_error) = call_daemon(
            "s1",
            &sock_path,
            "spawn_agent",
            &json!({ "adapter": "codex", "prompt": "go", "timeout_secs": 5 }),
            Some(&json!("tok-1")),
            &Outbox::new(),
        );
        server.join().unwrap();
        assert!(!is_error);
        assert_eq!(text, "verdict: ship");
    }

    #[test]
    fn a_follow_the_daemon_drops_is_reattached_by_the_child_id_it_named() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(first.try_clone().unwrap()).read_line(&mut line).unwrap();
            let progress =
                json!({ "progress": "spawned child session child-7", "child": "child-7" });
            writeln!(first, "{progress}").unwrap();
            drop(first);
            let (mut second, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(second.try_clone().unwrap()).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            writeln!(second, "{}", json!({ "ok": true, "result": "the answer" })).unwrap();
            req
        });
        let (text, is_error) = call_daemon_with(
            "parent-1",
            &sock_path,
            "spawn_agent",
            &json!({ "adapter": "codex", "prompt": "go", "model": "m", "timeout_secs": 30 }),
            None,
            &Outbox::new(),
            Reattach { window: Duration::from_secs(5), peers: true },
        );
        let reattach = server.join().unwrap();
        assert!(!is_error, "{text}");
        assert_eq!(text, "the answer");
        assert_eq!(reattach["kind"], json!("spawn_agent"));
        assert_eq!(reattach["session_id"], json!("parent-1"));
        assert_eq!(
            reattach["args"],
            json!({ "session_id": "child-7" }),
            "a reattach carries no prompt"
        );
    }

    #[test]
    fn a_daemon_that_never_returns_ends_the_call_with_reattach_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let gone = sock_path.clone();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            drop(listener);
            std::fs::remove_file(&gone).unwrap();
            drop(stream);
        });
        let (text, is_error) = call_daemon_with(
            "parent-1",
            &sock_path,
            "spawn_agent",
            &json!({ "session_id": "child-9", "timeout_secs": 30 }),
            None,
            &Outbox::new(),
            Reattach { window: Duration::from_millis(600), peers: true },
        );
        server.join().unwrap();
        assert!(is_error);
        assert!(text.contains("THE CHILD IS NOT AFFECTED"), "{text}");
        assert!(text.contains("delivered to this session as a message"), "{text}");
        assert!(text.contains("session_id \"child-9\" and no prompt"), "{text}");
    }

    #[test]
    fn a_follow_up_dropped_before_delivery_is_not_reattached() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (first, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(first.try_clone().unwrap()).read_line(&mut line).unwrap();
            drop(first);
            listener.set_nonblocking(true).unwrap();
            std::thread::sleep(Duration::from_millis(800));
            listener.accept().is_ok()
        });
        let (text, is_error) = call_daemon_with(
            "parent-1",
            &sock_path,
            "spawn_agent",
            &json!({ "session_id": "child-9", "prompt": "now fix the tests", "timeout_secs": 30 }),
            None,
            &Outbox::new(),
            Reattach { window: Duration::from_secs(5), peers: true },
        );
        let reattached = server.join().unwrap();
        assert!(!reattached, "an attach would answer with the child's previous turn");
        assert!(is_error);
        assert!(text.contains("before the follow-up to child-9 was confirmed delivered"), "{text}");
        assert!(text.contains("session_id \"child-9\""), "{text}");
    }

    #[test]
    fn a_delivered_follow_up_is_reattached_without_its_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(first.try_clone().unwrap()).read_line(&mut line).unwrap();
            let delivered = json!({ "progress": "follow-up sent", "child": "child-9" });
            writeln!(first, "{delivered}").unwrap();
            drop(first);
            let (mut second, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(second.try_clone().unwrap()).read_line(&mut line).unwrap();
            writeln!(second, "{}", json!({ "ok": true, "result": "tests fixed" })).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        });
        let (text, is_error) = call_daemon_with(
            "parent-1",
            &sock_path,
            "spawn_agent",
            &json!({ "session_id": "child-9", "prompt": "now fix the tests", "timeout_secs": 30 }),
            None,
            &Outbox::new(),
            Reattach { window: Duration::from_secs(5), peers: true },
        );
        let reattach = server.join().unwrap();
        assert!(!is_error, "{text}");
        assert_eq!(text, "tests fixed");
        assert_eq!(reattach["args"], json!({ "session_id": "child-9" }));
    }

    #[test]
    fn a_follow_lost_before_its_child_id_names_cctui_peers_only_when_offered() {
        let with = dropped_error(TOOL_NAME, "spawn_agent", None, true);
        assert!(with.contains("find its id with CctuiPeers and call CctuiAgent"), "{with}");
        let without = dropped_error(TOOL_NAME, "spawn_agent", None, false);
        assert!(!without.contains("CctuiPeers"), "{without}");
        assert!(without.ends_with("when its turn ends."), "{without}");
        let known = dropped_error(TOOL_NAME, "spawn_agent", Some("child-3"), false);
        assert!(known.contains("session_id \"child-3\" and no prompt"), "{known}");
    }

    #[test]
    fn a_dropped_round_trip_tool_is_never_reattached() {
        assert_eq!(
            dropped_error("CctuiUsage", "usage", None, true),
            "CctuiUsage failed: the daemon closed the connection without a result"
        );
    }

    #[test]
    fn concurrent_tool_calls_reply_out_of_order() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let mut streams = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                streams.push((stream, req["args"]["prompt"].as_str().unwrap().to_owned()));
            }
            // Answer in reverse arrival order: the second call must not be
            // blocked behind the first.
            streams.reverse();
            for (mut stream, prompt) in streams {
                writeln!(stream, "{}", json!({ "ok": true, "result": format!("done: {prompt}") }))
                    .unwrap();
            }
        });
        let sock_a = sock_path.clone();
        let a = std::thread::spawn(move || {
            call_daemon(
                "s1",
                &sock_a,
                "spawn_agent",
                &json!({ "adapter": "codex", "prompt": "first", "timeout_secs": 5 }),
                None,
                &Outbox::new(),
            )
        });
        std::thread::sleep(Duration::from_millis(50));
        let b = std::thread::spawn(move || {
            call_daemon(
                "s1",
                &sock_path,
                "spawn_agent",
                &json!({ "adapter": "codex", "prompt": "second", "timeout_secs": 5 }),
                None,
                &Outbox::new(),
            )
        });
        let (text_a, err_a) = a.join().unwrap();
        let (text_b, err_b) = b.join().unwrap();
        server.join().unwrap();
        assert!(!err_a && !err_b);
        assert_eq!(text_a, "done: first");
        assert_eq!(text_b, "done: second");
    }

    #[test]
    fn progress_token_is_read_from_meta() {
        let req = json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": TOOL_NAME,
                "_meta": { "progressToken": 7 },
                "arguments": {},
            },
        });
        assert_eq!(progress_token(&req), Some(json!(7)));
        assert!(progress_token(&json!({ "params": {} })).is_none());
    }

    #[test]
    fn timeout_is_clamped_to_the_supported_range() {
        assert_eq!(resolve_timeout(None).as_secs(), DEFAULT_TIMEOUT_SECS);
        assert_eq!(resolve_timeout(Some(60)).as_secs(), 60);
        assert_eq!(resolve_timeout(Some(0)).as_secs(), 1);
        assert_eq!(resolve_timeout(Some(999_999)).as_secs(), MAX_TIMEOUT_SECS);
    }

    #[test]
    fn mcp_config_bakes_the_session_and_socket_into_argv() {
        let sock = Path::new("/run/cctui/agent.sock");
        let cfg = mcp_config("/usr/bin/cctui-daemon", "sess-1", sock, None);
        let server = &cfg["mcpServers"]["cctui"];
        assert_eq!(server["command"], "/usr/bin/cctui-daemon");
        assert_eq!(server["type"], "stdio");
        assert_eq!(
            server["args"],
            json!(["mcp-agent", "--session", "sess-1", "--sock", "/run/cctui/agent.sock"])
        );
        let cfg = mcp_config("/usr/bin/cctui-daemon", "sess-1", sock, Some("CctuiUsage"));
        assert_eq!(
            cfg["mcpServers"]["cctui"]["args"],
            json!([
                "mcp-agent",
                "--session",
                "sess-1",
                "--sock",
                "/run/cctui/agent.sock",
                "--tools",
                "CctuiUsage"
            ])
        );
    }

    fn core_tools() -> Vec<&'static str> {
        vec![
            USAGE_TOOL_NAME,
            USER_ACTION_ADD_TOOL_NAME,
            USER_ACTION_TICK_TOOL_NAME,
            OUTCOME_TOOL_NAME,
        ]
    }

    fn listed(offered: &Offered) -> Vec<String> {
        let req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let resp =
            handle_request("s1", Path::new("/tmp/x.sock"), offered, &req, &Outbox::new()).unwrap();
        resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn every_feature_on_offers_every_tool_and_needs_no_tools_flag() {
        assert_eq!(offered_tools(FeatureSet::all()), TOOL_NAMES);
        assert_eq!(tools_arg(FeatureSet::all()), None);
        let names: Vec<String> =
            tool_schemas().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(names, TOOL_NAMES);
    }

    #[test]
    fn every_switchable_feature_off_offers_only_usage_outcome_and_the_user_action_tools() {
        assert_eq!(offered_tools(FeatureSet::none()), core_tools());
        let arg = tools_arg(FeatureSet::none()).expect("a restricted set names its tools");
        assert_eq!(arg, "CctuiUsage,CctuiUserActionAdd,CctuiUserActionTick,CctuiOutcome");
        assert_eq!(listed(&Offered::parse(Some(arg.as_str()))), core_tools());
    }

    #[test]
    fn each_tool_follows_the_feature_of_the_server_route_it_calls() {
        let without = |f: Feature| offered_tools(FeatureSet::all().without(f));
        let child = without(Feature::ChildSessions);
        assert!(!child.contains(&TOOL_NAME) && !child.contains(&ARCHIVE_TOOL_NAME));
        assert_eq!(child.len(), 12);
        let rooms = without(Feature::Rooms);
        for tool in [PEERS_TOOL_NAME, SEND_TOOL_NAME, HISTORY_TOOL_NAME, ROOM_TOOL_NAME] {
            assert!(!rooms.contains(&tool), "{tool} needs rooms");
        }
        assert_eq!(rooms.len(), 12);
        assert_eq!(without(Feature::Voice).len(), 15);
        assert_eq!(without(Feature::Automation).len(), 14);
        assert!(!without(Feature::Automation).contains(&TIMER_TOOL_NAME));
        assert!(!without(Feature::Automation).contains(&SCHEDULE_TOOL_NAME));
        assert!(!without(Feature::Voice).contains(&SPEAK_TOOL_NAME));
        assert!(!without(Feature::Context).contains(&CONTEXT_TOOL_NAME));
        assert_eq!(without(Feature::Files), TOOL_NAMES, "no tool reads files");
    }

    #[test]
    fn a_relay_launched_without_a_tools_flag_offers_every_tool() {
        assert_eq!(listed(&Offered::parse(None)), TOOL_NAMES);
    }

    #[test]
    fn a_call_to_a_tool_not_offered_is_refused_without_reaching_the_daemon() {
        let offered = Offered::parse(Some("CctuiUsage,CctuiUserActionAdd,CctuiUserActionTick"));
        let req = json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": PEERS_TOOL_NAME, "arguments": {} },
        });
        let dead = Path::new("/nonexistent/cctui-refusal.sock");
        let resp = handle_request("s1", dead, &offered, &req, &Outbox::new())
            .expect("a refusal is answered inline, not from a daemon thread");
        assert_eq!(resp["id"], json!(4));
        assert_eq!(resp["result"]["isError"], json!(true));
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("CctuiPeers is not offered"), "{text}");
    }
}
