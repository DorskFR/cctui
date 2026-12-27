//! Tail the standard Claude transcript at
//! `~/.claude/projects/<encoded-cwd>/<sessionId>.jsonl`.
//!
//! The `subscribe` op (deferred) and the `timeline.jsonl` daemon log
//! both lack tool-call detail (§6.2 of the protocol doc). The transcript
//! here is the canonical source for `tool_use` blocks, agent text, and
//! `post_turn_summary` events.
//!
//! Design choice: rather than running a separate `notify` watcher per
//! session, we tail incrementally on the driver's 2s poll tick using a
//! persisted byte offset. The transcript file grows monotonically (only
//! `/clear` truncates), so seek-and-read-new is sufficient and avoids
//! the rename / debounce complications a watcher would carry.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use cctui_proto::adapter::{AdapterEvent, PermissionMode, TitleSource};
use serde_json::{Value, json};

use crate::adapters::{StatusFields, message};

/// Encode a working directory into the path-segment Claude uses under
/// `~/.claude/projects/`. Per protocol §6.1: replace every `/` AND every
/// `.` with `-`. Empirically `/.` collapses to `--`.
///
/// Claude normalizes the cwd before deriving this segment: a trailing slash
/// is dropped, so `/a/b/` and `/a/b` map to the SAME `<encoded>` dir. We must
/// match that. A cctui-dispatched session whose `working_dir` carried a
/// trailing slash (the UI sends `/home/you/proj/`) otherwise encodes to
/// `-home-you-proj-` (an extra trailing dash) — a directory that never exists.
/// `tail_once` then treats the missing file as silent success (`NotFound` →
/// empty), so the session shows live status but "No events yet" forever.
#[must_use]
pub fn encode_cwd(cwd: &str) -> String {
    cwd.trim_end_matches('/')
        .chars()
        .map(|c| match c {
            '/' | '.' => '-',
            other => other,
        })
        .collect()
}

/// The working dir a session was launched in, for a daemon that did not launch it: the one its
/// transcript names and is filed under. The agent can write the file, so the two have to agree.
#[must_use]
pub fn launch_cwd(projects_root: &Path, session_id: &str) -> Option<String> {
    use std::io::BufRead as _;
    let plain = |path: &str| -> String {
        path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
    };
    let path = newest_transcript_for_session(projects_root, session_id)?;
    let filed = plain(path.parent()?.file_name()?.to_str()?);
    let lines = std::io::BufReader::new(std::fs::File::open(&path).ok()?).lines();
    lines.map_while(Result::ok).take(200).find_map(|line| {
        let value: serde_json::Value = serde_json::from_str(&line).ok()?;
        let cwd = value["cwd"].as_str()?;
        (cwd.starts_with('/') && plain(cwd.trim_end_matches('/')) == filed).then(|| cwd.to_owned())
    })
}

/// Resolve the transcript path for a session.
#[must_use]
pub fn transcript_path(projects_root: &Path, cwd: &str, session_id: &str) -> PathBuf {
    projects_root.join(encode_cwd(cwd)).join(format!("{session_id}.jsonl"))
}

/// Newest `<session_id>.jsonl` across every project dir under `projects_root`.
/// `EnterWorktree` moves cwd, so claude relocates the session's transcript to a
/// new project-slug dir and the launch-cwd path stops existing; resolve the live
/// file by session id across dirs and pick the most recently modified so the
/// daemon can follow the move instead of tailing a dead path.
#[must_use]
pub fn newest_transcript_for_session(projects_root: &Path, session_id: &str) -> Option<PathBuf> {
    let file_name = format!("{session_id}.jsonl");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(projects_root).ok()?.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let candidate = entry.path().join(&file_name);
        let Ok(meta) = std::fs::metadata(&candidate) else { continue };
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(best_mtime, _)| mtime > *best_mtime) {
            best = Some((mtime, candidate));
        }
    }
    best.map(|(_, path)| path)
}

/// Directory holding per-subagent (Task-tool) transcripts for a parent
/// session: `<encoded-cwd>/<parent-session-id>/subagents/`. Derived from
/// the parent's own transcript path `<encoded-cwd>/<parent-session-id>.jsonl`
/// by stripping the `.jsonl` extension and descending into `subagents/`.
#[must_use]
pub fn subagents_dir(parent_transcript: &Path) -> PathBuf {
    parent_transcript.with_extension("").join("subagents")
}

/// Workflow-tool context for a subagent transcript discovered under
/// `subagents/workflows/<runId>/`. The Task tool's flat
/// `subagents/agent-*.jsonl` layout has no workflow, so this is `None` there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowContext {
    /// The workflow run id (e.g. `wf_fab6efd5-4bf`), = the `<runId>` dir name.
    pub run_id: String,
    /// Human workflow name (e.g. `deep-research`) from `workflows/<runId>.json`,
    /// if resolvable.
    pub name: Option<String>,
}

/// The `.meta.json` sidecar Claude writes next to every subagent transcript —
/// flat Task-tool agents included. `description` is the human label the Task
/// call was given; `tool_use_id` correlates the agent back to the parent's
/// `Task` tool call exactly, with no positional guesswork.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubagentMeta {
    pub agent_type: Option<String>,
    pub description: Option<String>,
    pub tool_use_id: Option<String>,
    pub parent_agent_id: Option<String>,
    pub spawn_depth: Option<u64>,
}

/// A discovered subagent transcript: its agent id, transcript path, and (for
/// Workflow-tool agents) the enclosing workflow run context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentEntry {
    pub agent_id: String,
    pub path: PathBuf,
    pub workflow: Option<WorkflowContext>,
    /// Sidecar meta, when the agent has a readable `.meta.json`.
    pub meta: Option<SubagentMeta>,
}

/// The last `max` bytes of `path`, and whether anything came before them.
pub(super) fn read_tail(path: &Path, max: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let mut file = std::fs::File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(max);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((bytes, start > 0))
}

/// Bytes read from the end of a subagent transcript to find its last entry.
const LAST_ENTRY_WINDOW: u64 = 256 * 1024;

/// What a transcript's last entry says about its agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastStep {
    /// A finished assistant turn (`stop_reason` `end_turn` / `stop_sequence`) or
    /// the note Claude writes when a turn is interrupted: nothing follows.
    Finished,
    /// A tool call without its result.
    Calling,
    /// A tool result awaiting the model, an unreadable or oversized tail.
    Other,
}

#[must_use]
pub fn last_step(path: &Path) -> LastStep {
    last_entry(path).map_or(LastStep::Other, |entry| {
        let text = |at: &str| entry.pointer(at).and_then(Value::as_str);
        match (text("/type"), text("/message/stop_reason")) {
            (Some("assistant"), Some("end_turn" | "stop_sequence")) => LastStep::Finished,
            (Some("assistant"), Some("tool_use")) => LastStep::Calling,
            (Some("user"), _)
                if text("/message/content/0/text")
                    .is_some_and(|text| text.starts_with("[Request interrupted by user")) =>
            {
                LastStep::Finished
            }
            _ => LastStep::Other,
        }
    })
}

fn last_entry(path: &Path) -> Option<Value> {
    let (tail, _) = read_tail(path, LAST_ENTRY_WINDOW).ok()?;
    let last =
        tail.split(|b| *b == b'\n').map(<[u8]>::trim_ascii).rfind(|line| !line.is_empty())?;
    serde_json::from_slice(last).ok()
}

/// Discover every subagent transcript reachable from a parent session's
/// `subagents/` dir. Covers two layouts:
///
/// 1. Task tool — flat `subagents/agent-<agentId>.jsonl`.
/// 2. Workflow tool — nested `subagents/workflows/<runId>/agent-<agentId>.jsonl`,
///    with per-agent `.meta.json` (`agentType`) and a run-state
///    `workflows/<runId>.json` one level up under the session dir carrying the
///    workflow name. Nested `workflow()` calls reuse the same dir shape, so the
///    single-level glob below covers them too.
///
/// A missing directory (the common case — most sessions spawn no subagents)
/// yields an empty vec. The `agentId` is the stable subagent identifier Claude
/// assigns (also the id the Agent tool returns).
#[must_use]
pub fn discover_subagents(dir: &Path) -> Vec<SubagentEntry> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(agent_id) = name.strip_prefix("agent-").and_then(strip_jsonl) {
            let meta = subagent_meta(dir, agent_id);
            out.push(SubagentEntry { agent_id: agent_id.to_owned(), path, workflow: None, meta });
        } else if name == "workflows" && path.is_dir() {
            discover_workflow_subagents(&path, &mut out);
        }
    }
    out
}

fn strip_jsonl(name: &str) -> Option<&str> {
    name.strip_suffix(".jsonl")
}

/// Scan `subagents/workflows/` — one `<runId>/` dir per workflow run, each
/// holding `agent-<id>.jsonl` transcripts (+ `.meta.json` sidecars).
fn discover_workflow_subagents(workflows_dir: &Path, out: &mut Vec<SubagentEntry>) {
    let Ok(runs) = std::fs::read_dir(workflows_dir) else {
        return;
    };
    for run in runs.flatten() {
        let run_dir = run.path();
        if !run_dir.is_dir() {
            continue;
        }
        let Some(run_id) = run_dir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let name = workflow_name(workflows_dir, &run_id);
        let Ok(agents) = std::fs::read_dir(&run_dir) else {
            continue;
        };
        for agent in agents.flatten() {
            let path = agent.path();
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(agent_id) = fname.strip_prefix("agent-").and_then(strip_jsonl) else {
                continue;
            };
            let meta = subagent_meta(&run_dir, agent_id);
            out.push(SubagentEntry {
                agent_id: agent_id.to_owned(),
                path: path.clone(),
                workflow: Some(WorkflowContext { run_id: run_id.clone(), name: name.clone() }),
                meta,
            });
        }
    }
}

/// Read the workflow name from the run-state file
/// `<session-dir>/workflows/<runId>.json` (one level up from the subagents
/// `workflows/` dir). The run state lives under `<session>/workflows/`, while
/// transcripts live under `<session>/subagents/workflows/` — siblings of the
/// session dir.
fn workflow_name(subagents_workflows_dir: &Path, run_id: &str) -> Option<String> {
    // subagents_workflows_dir = <session>/subagents/workflows
    // run state              = <session>/workflows/<runId>.json
    let session_dir = subagents_workflows_dir.parent()?.parent()?;
    let run_state = session_dir.join("workflows").join(format!("{run_id}.json"));
    let bytes = std::fs::read(run_state).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/script/name").and_then(Value::as_str))
        .or_else(|| value.pointer("/script/meta/name").and_then(Value::as_str))
        .map(str::to_owned)
}

/// Read an agent's `.meta.json` sidecar (`<dir>/agent-<id>.meta.json`).
/// `Some` means the sidecar told us something usable; everything else —
/// missing, unreadable, malformed, not an object, or an object holding none
/// of these fields at a type we can use — is `None`. Discovery never fails
/// on a bad sidecar.
fn subagent_meta(dir: &Path, agent_id: &str) -> Option<SubagentMeta> {
    let bytes = std::fs::read(dir.join(format!("agent-{agent_id}.meta.json"))).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let meta = SubagentMeta {
        agent_type: text("agentType"),
        description: text("description"),
        tool_use_id: text("toolUseId"),
        parent_agent_id: text("parentAgentId"),
        spawn_depth: value.get("spawnDepth").and_then(Value::as_u64),
    };
    (meta != SubagentMeta::default()).then_some(meta)
}

/// Read new lines from `path` starting at `offset`. Returns the parsed
/// events plus the new offset. If the file is shorter than `offset`
/// (rotation / `/clear`), the offset is reset to 0 and the file is
/// re-read from the beginning.
pub fn tail_once(
    path: &Path,
    local_id: &str,
    offset: u64,
) -> std::io::Result<(Vec<AdapterEvent>, u64)> {
    tail_bounded(path, local_id, offset, u64::MAX)
}

/// [`tail_once`], stopping at the first line boundary past `max_bytes` read.
/// The live poll uses it so a large backlog (a resume replay, a revived
/// subagent catching up hours of transcript) is spread over several polls:
/// the driver serves commands, spawns included, between polls, and a poll that
/// emits megabytes at once holds them until a slow server has ingested it all.
pub fn tail_bounded(
    path: &Path,
    local_id: &str,
    mut offset: u64,
    max_bytes: u64,
) -> std::io::Result<(Vec<AdapterEvent>, u64)> {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((vec![], offset));
        }
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    if len < offset {
        // Rotation: start over.
        offset = 0;
    }
    if len == offset {
        return Ok((vec![], offset));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut events = Vec::new();
    let read = parse_lines(&mut BufReader::new(file), local_id, max_bytes, &mut events)?;
    Ok((events, offset + read))
}

/// Parse whole lines off `reader` until its end or the first boundary past
/// `max_bytes`, returning the bytes they span. A trailing line without its
/// '\n' is left for the next read.
fn parse_lines(
    reader: &mut impl BufRead,
    local_id: &str,
    max_bytes: u64,
    events: &mut Vec<AdapterEvent>,
) -> std::io::Result<u64> {
    let mut read = 0;
    while read < max_bytes {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if !line.ends_with('\n') {
            break;
        }
        read += n as u64;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            tracing::debug!(?trimmed, "ignoring non-JSON transcript line");
            continue;
        };
        parse_line(local_id, &value, events);
    }
    Ok(read)
}

/// How far behind the persisted offset a reconciliation re-tail backs up
/// before re-reading. Large enough to recover several missed
/// turns' worth of transcript, small enough that the re-emitted volume
/// stays cheap (the server's content-hash dedup drops every dup).
pub const RECONCILE_BACKUP_BYTES: u64 = 64 * 1024;

/// Re-tail `path` from a checkpoint a fixed window BEHIND `persisted_offset`
/// to self-heal any gap left when an event was emitted but never persisted
/// server-side (a send dropped while the offset advanced) or when roster
/// churn re-homed the tail. Returns the parsed events; the caller
/// MUST NOT advance/persist any offset from this — it deliberately re-reads
/// already-seen lines, relying on the server's `ON CONFLICT … DO NOTHING`
/// dedup to drop the dups and surface only real gaps.
///
/// The checkpoint is realigned to a JSONL line boundary so parsing never
/// starts mid-line: `persisted_offset` always sits just after a `\n` (only
/// complete lines advance it in `tail_once`), but `persisted_offset -
/// backup` lands in the middle of an earlier line. We scan forward from the
/// backed-up position to the next `\n` and resume after it, so the first
/// line read is always whole. When the backup reaches the start of the file
/// (offset 0) we read from 0 directly — byte 0 is already a line boundary.
pub fn reconcile_tail(
    path: &Path,
    local_id: &str,
    persisted_offset: u64,
) -> std::io::Result<Vec<AdapterEvent>> {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(vec![]);
    }
    // Clamp the offset to the current length (the file may have rotated /
    // been truncated since the offset was taken) so the backup math stays
    // in bounds, then back up the window.
    let anchor = persisted_offset.min(len);
    let start = anchor.saturating_sub(RECONCILE_BACKUP_BYTES);

    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file);

    if start > 0 {
        let mut partial = String::new();
        reader.read_line(&mut partial)?;
        // If that "line" had no terminating '\n' it ran to EOF with no
        // complete line after the checkpoint — nothing to reconcile.
        if !partial.ends_with('\n') {
            return Ok(vec![]);
        }
    }

    let mut events = Vec::new();
    parse_lines(&mut reader, local_id, u64::MAX, &mut events)?;
    Ok(events)
}

/// Process-local tally of transcript shapes that produce no event, keyed by a
/// namespaced label (`unknown:<type>`, `unknown-assistant-block:<t>`,
/// `unknown-user-block:<t>`, `unknown-streamjson-system:<subtype>`,
/// `ignored:<kind>`). The daemon has no metrics
/// exporter, so counts live here rather than in a registry.
static DROP_TALLY: LazyLock<Mutex<BTreeMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Increment `label` and return its new count (0 if the lock is poisoned —
/// observability must never take the parser down).
fn tally(label: &str) -> u64 {
    let Ok(mut counts) = DROP_TALLY.lock() else { return 0 };
    let count = counts.entry(label.to_owned()).or_insert(0);
    *count += 1;
    *count
}

/// A shape we do not handle and did not expect: count it, and warn once.
pub(super) fn record_unknown(namespace: &str, kind: &str) {
    let label = format!("{namespace}:{kind}");
    if tally(&label) == 1 {
        tracing::warn!(
            line_type = %label,
            "unhandled claude transcript shape — content is being dropped"
        );
    }
}

/// A shape we handle by deliberately producing nothing. Counted, never warned.
fn record_ignored(kind: &str) {
    tally(&format!("ignored:{kind}"));
}

/// Snapshot of [`DROP_TALLY`].
#[cfg(test)]
#[must_use]
pub fn transcript_drop_tally() -> Vec<(String, u64)> {
    let Ok(counts) = DROP_TALLY.lock() else { return Vec::new() };
    counts.iter().map(|(k, v)| (k.clone(), *v)).collect()
}

/// First non-empty string among `keys`. Claude has renamed fields between
/// releases on several of these records, and this parser cannot see the schema.
fn first_str<'a>(line: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| line.get(*k))
        .filter_map(Value::as_str)
        .find(|s| !s.trim().is_empty())
}

/// First numeric value among `keys`, tolerating the string encodings Claude
/// has used for the same field across releases.
fn first_num(line: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .filter_map(|k| line.get(*k))
        .find_map(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
}

const EXCERPT_CHARS: usize = 120;

/// Claude enumerates no closed set of queue-operation `reason`s, and a prompt it
/// consumed mid-turn must never read as one the human withdrew: a remove counts
/// as a cancel only on positive evidence of one.
fn user_cancelled(reason: &str) -> bool {
    let r = reason.to_ascii_lowercase();
    ["cancel", "user", "abort", "escape", "interrupt"].iter().any(|w| r.contains(w))
}

/// One-line, length-capped excerpt for a marker label.
fn excerpt(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default().trim();
    if line.chars().count() <= EXCERPT_CHARS {
        return line.to_owned();
    }
    let head: String = line.chars().take(EXCERPT_CHARS).collect();
    format!("{head}…")
}

/// Map one transcript / stream-json JSON line (`type:"assistant"|"user"|…`)
/// to zero or more [`AdapterEvent`]s. Shared with the stream-json drivers:
/// the CLI's `--output-format stream-json` `assistant`/`user`
/// frames carry the same `message.content` shape as transcript lines, so the
/// same normalization applies.
pub(super) fn parse_line(local_id: &str, line: &Value, out: &mut Vec<AdapterEvent>) {
    let kind = line.get("type").and_then(Value::as_str).unwrap_or_default();
    // `/compact` appends an `isCompactSummary` line (a `type:"user"`
    // entry whose content is the auto-generated summary) into the SAME
    // transcript — no session-id rotation, so the rotation marker never
    // fires. Surface it as a dedicated compact event instead of letting it
    // render as a giant user-typed bubble.
    if line.get("isCompactSummary").and_then(Value::as_bool).unwrap_or(false) {
        out.push(message(
            local_id,
            json!({ "role": "compact_summary", "text": compact_summary_text(line) }),
        ));
        return;
    }
    match kind {
        "assistant" => parse_assistant(local_id, line, out),
        "user" => parse_user(local_id, line, out),
        "post_turn_summary" => {
            out.push(message(
                local_id,
                json!({
                    "role": "summary",
                    "status_category": line.get("status_category"),
                    "status_detail": line.get("status_detail"),
                    "needs_action": line.get("needs_action"),
                }),
            ));
        }
        "pr-link" => {
            if let Some(child) = pr_link_child(line) {
                out.push(AdapterEvent::PrLink {
                    local_id: local_id.to_owned(),
                    children: vec![child],
                });
            }
        }
        "permission-mode" | "ai-title" | "custom-title" | "agent-name" => {
            let titles = crate::servercaps::server_supports(cctui_proto::capability::TITLES);
            session_fact(local_id, kind, line, titles, out);
        }
        "attachment" => attachment_annotation(local_id, line, out),
        "file-history-snapshot" | "file-history-delta" => {
            out.push(turn_annotation(local_id, "file_history", &file_history_detail(kind, line)));
        }
        "worktree-state" | "agent-setting" | "mode" | "bridge-session" | "cost-state"
        | "queue-operation" => {
            out.push(message(local_id, system_marker_payload(kind, line)));
        }
        "system" => parse_system(local_id, line, out),
        // `last-prompt` is a composer-restore pointer and `atis-latch` internal
        // latch state: no user meaning, and `last-prompt` embeds `leafUuid` so
        // every one survives payload dedup as its own bubble.
        // `call-started` and `tools-used` repeat what the assistant lines say,
        // and `fork-context-ref` only points at the parent's transcript.
        "last-prompt" | "atis-latch" | "call-started" | "tools-used" | "fork-context-ref" => {
            record_ignored(kind);
        }
        // Claude Code's own request bookkeeping (`api-request`, `-blob`,
        // `-shape`): the conversation is already in the user/assistant lines.
        k if k.starts_with("api-request") => record_ignored(kind),
        _ => record_unknown("unknown", kind),
    }
}

/// A [`AdapterEvent::Status`] carrying only session-identity fields; every
/// other field stays `None` so the server's `COALESCE` update leaves the
/// signals the live-status path owns untouched.
fn session_status(
    local_id: &str,
    name: Option<String>,
    permission_mode: Option<PermissionMode>,
) -> AdapterEvent {
    StatusFields { name, permission_mode, ..StatusFields::default() }.event(local_id)
}

/// Claude's `--permission-mode` vocabulary. `plan` has no [`PermissionMode`]
/// counterpart, so it falls through to the marker path rather than being
/// misreported as one of the postures cctui can actually spawn.
pub(super) fn permission_mode_from_claude(raw: &str) -> Option<PermissionMode> {
    match raw {
        "bypassPermissions" => Some(PermissionMode::Yolo),
        "auto" | "acceptEdits" => Some(PermissionMode::Auto),
        "default" => Some(PermissionMode::Ask),
        _ => None,
    }
}

/// The mode the transcript at `path` last reports after `from`, in Claude's words; `plan` is none. Looks at its last 8 MiB only.
pub(super) fn last_mode(path: &std::path::Path, from: u64) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(8 << 20).max(from);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    tail.rsplit(|b| *b == b'\n').find_map(|line| {
        let line: Value = serde_json::from_slice(line).ok()?;
        let mode = line.get("permissionMode")?.as_str()?;
        permission_mode_from_claude(mode).map(|_| mode.to_owned())
    })
}

/// Last-value-wins session state, not a timeline event. A value that does not
/// map stays a marker so the information is not simply lost. A `Title` goes
/// only to a server that advertised `titles`; the `Status` name always does.
fn session_fact(
    local_id: &str,
    kind: &str,
    line: &Value,
    titles: bool,
    out: &mut Vec<AdapterEvent>,
) {
    let fact = match kind {
        "permission-mode" => {
            let raw = line.get("permissionMode").and_then(Value::as_str).unwrap_or_default();
            permission_mode_from_claude(raw).map(|m| session_status(local_id, None, Some(m)))
        }
        "ai-title" | "custom-title" | "agent-name" => {
            let (keys, source): (&[&str], _) = match kind {
                "ai-title" => (&["aiTitle", "title"], Some(TitleSource::Agent)),
                "custom-title" => (&["customTitle", "title"], Some(TitleSource::User)),
                _ => (&["agentName", "name"], None),
            };
            first_str(line, keys).map(|n| {
                if let Some(source) = source.filter(|_| titles) {
                    out.push(AdapterEvent::Title {
                        local_id: local_id.to_owned(),
                        title: n.to_owned(),
                        source,
                    });
                }
                session_status(local_id, Some(n.to_owned()), None)
            })
        }
        _ => None,
    };
    match fact {
        Some(status) => {
            record_ignored(&format!("session-fact/{kind}"));
            out.push(status);
        }
        None => out.push(message(local_id, system_marker_payload(kind, line))),
    }
}

/// Bookkeeping that belongs on the turn it annotates rather than in the
/// timeline. The detail rides in `text` as `<kind>:<detail>`; the webui
/// re-anchors it onto the owning line and never renders a bubble for it.
fn turn_annotation(local_id: &str, annotation: &str, detail: &str) -> AdapterEvent {
    let text =
        if detail.is_empty() { annotation.to_owned() } else { format!("{annotation}:{detail}") };
    message(local_id, json!({ "role": "turn_annotation", "annotation": annotation, "text": text }))
}

/// `attachment` records are the harness's own per-turn bookkeeping (context
/// rehydration, prompt snapshots, hook errors), never a user upload: a real
/// upload arrives as an `image` block or an `Attached file(s):` prose block.
/// Counted so the diagnose report still shows what the transcript carried.
/// `queued_command` is the exception: a prompt absorbed into a running turn gets
/// no `type:"user"` record at all, so this is the only copy of its body.
fn attachment_annotation(local_id: &str, line: &Value, out: &mut Vec<AdapterEvent>) {
    let att = line.get("attachment");
    let kind =
        att.and_then(|a| a.get("type")).and_then(Value::as_str).unwrap_or("unknown").to_owned();
    if kind == "queued_command"
        && let Some(att) = att
        && let Some(prompt) = queued_command_body(att)
    {
        let prompt = prompt.as_str();
        let mut payload =
            json!({"role": "user", "text": prompt, "meta": user_text_is_meta(prompt)});
        let id = first_str(att, &["source_uuid", "sourceUuid", "uuid"])
            .or_else(|| first_str(line, &["uuid", "timestamp"]))
            .filter(|s| !s.is_empty());
        if let (Some(id), Some(obj)) = (id, payload.as_object_mut()) {
            obj.insert("line_id".to_owned(), Value::String(id.to_owned()));
        }
        out.push(message(local_id, with_task_origin(payload, att)));
        return;
    }
    record_ignored(&format!("attachment/{kind}"));
}

/// A queued prompt carrying an image is stored as a content-block array rather
/// than a string, so both shapes have to be accepted here.
fn queued_command_body(att: &Value) -> Option<String> {
    let text = match first_str(att, &["prompt", "command", "text", "content"]) {
        Some(s) => s.to_owned(),
        None => collapse_user_blocks(att.get("prompt")?.as_array()?, &mut Vec::new())?,
    };
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Claude expands attached files into synthetic `[Image #N]` text blocks plus
/// raw `image` blocks, so one turn spans several blocks: joining them into one
/// body (order preserved) is what keeps it from fanning out into duplicate
/// bubbles in the webui. `tool_result` blocks are handed back to the caller.
fn collapse_user_blocks<'a>(
    blocks: &'a [Value],
    tool_results: &mut Vec<&'a Value>,
) -> Option<String> {
    let mut texts: Vec<&str> = Vec::new();
    let mut has_attachment = false;
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                texts.push(block.get("text").and_then(Value::as_str).unwrap_or_default());
            }
            Some("image") => has_attachment = true,
            Some("tool_result") => tool_results.push(block),
            other => record_unknown("unknown-user-block", other.unwrap_or("<none>")),
        }
    }
    if texts.is_empty() && !has_attachment {
        return None;
    }
    let joined = texts.join("\n");
    Some(if has_attachment && joined.trim().is_empty() {
        "[image attachment]".to_owned()
    } else {
        context_first(joined)
    })
}

/// Claude names the pictures of a turn ahead of its text, also ahead of the
/// blocks cctui wrapped it in, which are only known at the very front.
fn context_first(text: String) -> String {
    let mut rest = text.trim_start();
    while let Some((number, after)) = rest.strip_prefix("[Image #").and_then(|r| r.split_once(']'))
        && number.bytes().all(|b| b.is_ascii_digit())
    {
        rest = after.trim_start();
    }
    let markers = text[..text.len() - rest.len()].trim();
    let (blocks, prose) = cctui_proto::injected::split_injected(rest);
    if markers.is_empty() || blocks.is_empty() {
        return text;
    }
    format!("{}{markers} {prose}", &rest[..rest.len() - prose.len()])
}

fn file_history_detail(kind: &str, line: &Value) -> String {
    let verb = if kind.ends_with("delta") { "delta" } else { "snapshot" };
    first_str(line, &["filePath", "path", "file"])
        .map_or_else(|| verb.to_owned(), |path| format!("{verb}:{path}"))
}

/// `type:"system"` covers both genuine timeline events and per-turn bookkeeping
/// (`turn_duration`, `stop_hook_summary`) that belongs on the owning turn rather
/// than in the timeline; the latter is counted, not emitted.
fn parse_system(local_id: &str, line: &Value, out: &mut Vec<AdapterEvent>) {
    let subtype = line.get("subtype").and_then(Value::as_str).unwrap_or_default();
    let body = || {
        first_str(line, &["summary", "content", "message", "text", "command"])
            .map(excerpt)
            .unwrap_or_default()
    };
    let text = match subtype {
        "away_summary" => format!("away summary: {}", body()),
        "scheduled_task_fire" => format!("scheduled task fired: {}", body()),
        "model_refusal_fallback" => format!("model refusal fallback: {}", body()),
        "informational" => body(),
        "local_command" => format!("local command: {}", body()),
        "turn_duration" => {
            let ms = first_num(line, &["durationMs", "duration_ms", "duration"]).unwrap_or(0);
            out.push(turn_annotation(local_id, "turn_duration", &ms.to_string()));
            return;
        }
        "stop_hook_summary" => {
            out.push(turn_annotation(local_id, "stop_hook_summary", &body()));
            return;
        }
        other => {
            record_unknown("unknown", &format!("system/{other}"));
            return;
        }
    };
    let text = if text.trim().is_empty() { subtype.to_owned() } else { text };
    out.push(message(
        local_id,
        json!({
            "role": "system_marker",
            "marker": format!("system/{subtype}"),
            "text": text,
        }),
    ));
}

/// Never embeds the raw line — attachment bodies can be huge; only the marker,
/// a few useful fields, and a short `text` survive.
fn system_marker_payload(marker: &str, line: &Value) -> Value {
    session_state_marker(marker, line)
        .or_else(|| identity_marker(marker, line))
        .unwrap_or_else(|| json!({ "role": "system_marker", "marker": marker, "text": marker }))
}

/// A marker whose own fields sit between its name and its `text`: the server
/// dedupes on the serialized payload, so the order is part of its identity.
fn marker_with(marker: &str, fields: Value, text: &str) -> Value {
    let mut payload = json!({ "role": "system_marker", "marker": marker });
    if let (Some(payload), Value::Object(fields)) = (payload.as_object_mut(), fields) {
        payload.extend(fields);
    }
    payload["text"] = json!(text);
    payload
}

/// Session posture and accounting: the records that describe how the session is
/// running rather than who it is.
fn session_state_marker(marker: &str, line: &Value) -> Option<Value> {
    let payload = match marker {
        "mode" => {
            let mode = first_str(line, &["mode", "value"]).unwrap_or("unknown");
            marker_with(marker, json!({ "mode": mode }), &format!("mode: {mode}"))
        }
        "bridge-session" => {
            let id = first_str(line, &["bridgeSessionId", "sessionId", "id"]).unwrap_or_default();
            let text = if id.is_empty() {
                "bridge session".to_owned()
            } else {
                format!("bridge session: {id}")
            };
            json!({ "role": "system_marker", "marker": marker, "text": text })
        }
        "cost-state" => {
            let cost = line
                .get("totalCostUSD")
                .or_else(|| line.get("costUSD"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let added = first_num(line, &["totalLinesAdded", "linesAdded"]).unwrap_or(0);
            let removed = first_num(line, &["totalLinesRemoved", "linesRemoved"]).unwrap_or(0);
            marker_with(
                marker,
                json!({ "cost_usd": cost, "lines_added": added, "lines_removed": removed }),
                &format!("cost: ${cost:.2} (+{added}/-{removed})"),
            )
        }
        "permission-mode" => {
            let mode = line.get("permissionMode").and_then(Value::as_str).unwrap_or_default();
            marker_with(
                marker,
                json!({ "permission_mode": mode }),
                &format!("permission mode: {mode}"),
            )
        }
        "worktree-state" => {
            let state = line.get("worktreeState").cloned().unwrap_or(Value::Null);
            let text = state.as_str().map_or_else(
                || "worktree state updated".to_owned(),
                |s| format!("worktree state: {s}"),
            );
            marker_with(marker, json!({ "worktree_state": state }), &text)
        }
        "queue-operation" => {
            let op = first_str(line, &["operation", "op", "action"]).unwrap_or("queue");
            let reason = first_str(line, &["reason"]).unwrap_or_default();
            let verb = match op {
                "enqueue" | "add" | "queued" => "queued",
                "dequeue" | "dequeued" => "dequeued",
                "remove" | "removed" if user_cancelled(reason) => "removed",
                "remove" | "removed" => "absorbed",
                "popAll" | "clear" => "cleared",
                other => other,
            };
            let raw = first_str(line, &["prompt", "text", "content", "value"]).unwrap_or_default();
            let body = excerpt(raw);
            let text = if body.is_empty() { verb.to_owned() } else { format!("{verb}: {body}") };
            // The client renders the queued prompt itself, so it needs the whole
            // body; `text` stays the one-line excerpt the session list previews.
            let queue_text = raw.trim();
            marker_with(
                marker,
                json!({ "operation": verb, "reason": reason, "queue_text": queue_text }),
                &text,
            )
        }
        _ => return None,
    };
    Some(payload)
}

/// Titles and agent identity — the fallback shape for the records that normally
/// reach [`AdapterEvent::Status`] and only become markers when their value is
/// missing or unmappable.
fn identity_marker(marker: &str, line: &Value) -> Option<Value> {
    let str_field = |k: &str| line.get(k).and_then(Value::as_str).unwrap_or_default();
    let payload = match marker {
        "ai-title" => {
            let title = str_field("aiTitle");
            marker_with(marker, json!({ "title": title }), &format!("title: {title}"))
        }
        "agent-name" => {
            let name = str_field("agentName");
            marker_with(marker, json!({ "agent_name": name }), &format!("agent name: {name}"))
        }
        "agent-setting" => {
            let setting = str_field("agentSetting");
            marker_with(
                marker,
                json!({ "agent_setting": setting }),
                &format!("agent setting: {setting}"),
            )
        }
        "custom-title" => {
            let title = first_str(line, &["customTitle", "title"]).unwrap_or_default();
            marker_with(marker, json!({ "title": title }), &format!("title: {title}"))
        }
        _ => return None,
    };
    Some(payload)
}

/// Extract a linked-PR [`SessionChild`] from a transcript `pr-link` line. The
/// carrier is tolerant of shape drift: the PR fields may sit at the top level
/// or nested under `pr`/`child`. A line with no resolvable `href` is dropped.
fn pr_link_child(line: &Value) -> Option<cctui_proto::adapter::SessionChild> {
    let obj = line.get("pr").or_else(|| line.get("child")).unwrap_or(line);
    let href = obj
        .get("href")
        .or_else(|| obj.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let id = obj
        .get("id")
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_i64().map(|n| n.to_string())))
        .or_else(|| obj.get("number").and_then(|v| v.as_i64().map(|n| n.to_string())))
        .unwrap_or_else(|| href.clone());
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("pr").to_owned();
    Some(cctui_proto::adapter::SessionChild { id, href, kind })
}

fn parse_assistant(local_id: &str, line: &Value, out: &mut Vec<AdapterEvent>) {
    let message = line.get("message");
    let message_id = message.and_then(|m| m.get("id")).and_then(Value::as_str);
    // Token usage — one row per assistant message, idempotent on
    // `(session_id, message_id)`. Skip when either the usage block or
    // the message id is missing (older transcripts).
    if let (Some(usage), Some(msg_id)) = (
        message.and_then(|m| m.get("usage")),
        message.and_then(|m| m.get("id")).and_then(Value::as_str),
    ) {
        let pick = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
        let input = pick("input_tokens");
        let output = pick("output_tokens");
        let cache_read = pick("cache_read_input_tokens");
        let cache_creation = pick("cache_creation_input_tokens");
        if input | output | cache_read | cache_creation > 0 {
            out.push(AdapterEvent::TokenUsage {
                local_id: local_id.to_owned(),
                message_id: msg_id.to_owned(),
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: cache_read,
                cache_creation_tokens: cache_creation,
            });
        }
    }
    // Model id of what actually ran (`message.model`, e.g. "claude-opus-4-8").
    // Surfaces the model for sessions started without an explicit `--model`
    // flag; the server writes it only when `sessions.model` is still unset, so
    // an explicit `--model` alias keeps priority. Subagent transcripts carry
    // the parent's model too, so each gets labelled.
    // Claude Code's own local messages (API errors) carry `<synthetic>`: not a
    // model, so never reported.
    if let Some(model) = message
        .and_then(|m| m.get("model"))
        .and_then(Value::as_str)
        .and_then(cctui_proto::adapter::observed_model_id)
    {
        out.push(AdapterEvent::SessionModel {
            local_id: local_id.to_owned(),
            model: model.to_owned(),
        });
    }
    let Some(content) = message.and_then(|m| m.get("content")).and_then(Value::as_array) else {
        return;
    };
    let stop_reason = message.and_then(|m| m.get("stop_reason")).and_then(Value::as_str);
    for block in content {
        parse_assistant_block(local_id, message_id, stop_reason, block, out);
    }
}

fn parse_assistant_block(
    local_id: &str,
    message_id: Option<&str>,
    stop_reason: Option<&str>,
    block: &Value,
    out: &mut Vec<AdapterEvent>,
) {
    match block.get("type").and_then(Value::as_str) {
        Some("text") => {
            out.push(message(
                local_id,
                json!({
                    "role": "assistant",
                    "text": block.get("text"),
                    "message_id": message_id,
                    // `end_turn` is the only proof this text was the turn's last
                    // output; anything else means more work follows.
                    "stop_reason": stop_reason,
                }),
            ));
        }
        Some("thinking") => {
            out.push(message(
                local_id,
                json!({
                    "role": "assistant_thinking",
                    "text": block.get("thinking").or_else(|| block.get("text")),
                    "message_id": message_id,
                }),
            ));
        }
        Some("tool_use") => {
            out.push(AdapterEvent::ToolUse {
                local_id: local_id.to_owned(),
                payload: json!({
                    "id": block.get("id"),
                    "tool": block.get("name"),
                    "input": block.get("input"),
                }),
            });
        }
        Some("redacted_thinking") => {
            out.push(message(
                local_id,
                json!({
                    "role": "assistant_redacted_thinking",
                    "text": "[redacted thinking]",
                    "message_id": message_id,
                }),
            ));
        }
        Some("image") => {
            out.push(message(
                local_id,
                json!({
                    "role": "assistant_attachment",
                    "text": "[image attachment]",
                    "message_id": message_id,
                }),
            ));
        }
        Some("server_tool_use") => {
            out.push(AdapterEvent::ToolUse {
                local_id: local_id.to_owned(),
                payload: json!({
                    "kind": "server_tool_use",
                    "id": block.get("id"),
                    "tool": block.get("name"),
                    "input": block.get("input"),
                }),
            });
        }
        Some(t) if t.ends_with("_tool_result") => {
            out.push(AdapterEvent::ToolUse {
                local_id: local_id.to_owned(),
                payload: json!({
                    "kind": "server_tool_result",
                    "tool_use_id": block.get("tool_use_id"),
                    "content": server_result_snippet(block.get("content")),
                }),
            });
        }
        other => {
            record_unknown("unknown-assistant-block", other.unwrap_or("<none>"));
        }
    }
}

const SERVER_RESULT_SNIPPET_CHARS: usize = 2000;

/// Web-search results can run to tens of KB; keep only a leading snippet.
fn server_result_snippet(content: Option<&Value>) -> Value {
    let Some(v) = content else { return Value::Null };
    let s = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    if s.chars().count() <= SERVER_RESULT_SNIPPET_CHARS {
        json!(s)
    } else {
        json!(s.chars().take(SERVER_RESULT_SNIPPET_CHARS).collect::<String>())
    }
}

/// Markers that prefix content injected *to* the agent (not typed by the
/// human): background-task notifications, slash-command expansions, bash
/// passthrough, injected reminders, skill preambles, hook feedback. These are
/// fixed strings Claude Code / the cctui harness emit, so the match is exact,
/// not a fuzzy guess.
///
/// We deliberately do NOT trust Claude's top-level `isMeta` flag:
/// cctui delivers a human's composer reply through Claude's control-socket
/// `reply` op, and Claude records that non-interactively-injected turn with
/// `isMeta:true` even though it is genuine human input. Trusting `isMeta`
/// reclassified those turns from `user` to `system` on reload, so they appeared
/// to vanish. Classifying purely by these structural markers keeps real human
/// prose visible while still hiding machine-injected content.
const META_MARKERS: [&str; 12] = [
    "<task-notification",
    "<system-reminder",
    "<command-name",
    "<command-message",
    "<local-command",
    "<bash-input",
    "<bash-stdout",
    "<bash-stderr",
    "[SYSTEM NOTIFICATION",
    "Base directory for this skill:",
    "Stop hook feedback:",
    "# Autonomous loop",
];

/// How deep into a turn a [`META_MARKERS`] hit still identifies harness text.
const META_HEAD_LINES: usize = 4;

/// Claude echoes an ingested image back as a *user* turn of pure bookkeeping.
/// The wording changes between releases (`[Image: source: …]`,
/// `[Image: original 1440x3120, displayed at 923x2000. …]`, `[Image #2]`), so
/// match the family by its bracket shape rather than any one literal.
fn is_image_notice_line(line: &str) -> bool {
    let t = line.trim();
    let Some(rest) = t.strip_prefix("[Image") else { return false };
    rest.ends_with(']') && rest.starts_with([']', ':', ' ', '#'])
}

/// A turn made of nothing but image-notice lines carries no human content.
fn is_image_notice_turn(text: &str) -> bool {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty()).peekable();
    lines.peek().is_some() && lines.all(is_image_notice_line)
}

/// Whether a user-role transcript message is really a system/agent-directed
/// message rather than human input, decided solely from the message body
/// (`text`). See [`META_MARKERS`] for why Claude's `isMeta` flag is ignored.
///
/// Markers count only at the HEAD of the turn — the first
/// [`META_HEAD_LINES`] non-blank lines. The harness prefixes at most its own
/// sentence before the wrapper it injects, so a prefix-only test misses it,
/// while a human pasting a transcript or an export quotes markers arbitrarily
/// deep and must stay human. Line-anchored rather than a bare substring scan so
/// a human quoting `<system-reminder>` inside a sentence stays human too.
pub(super) fn user_text_is_meta(text: &str) -> bool {
    if is_image_notice_turn(text) {
        return true;
    }
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(META_HEAD_LINES)
        .any(|line| META_MARKERS.iter().any(|m| line.starts_with(m)))
}

/// Extract the summary text from a `/compact` line. The content lives under
/// `message.content`, which is either a plain string or an array of `text`
/// blocks (same shape as a normal user message) — join the latter.
fn compact_summary_text(line: &Value) -> String {
    let Some(content) = line.get("message").and_then(|m| m.get("content")) else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    let Some(blocks) = content.as_array() else { return String::new() };
    blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Claude writes this user line when ESC (or ESC ESC) aborts a turn. It also
/// means the TUI composer likely holds the restored previous prompt.
const INTERRUPTED_MARKER: &str = "[Request interrupted by user";
const TASK_ORIGIN: &str = "task-notification";

fn interrupted_marker_payload(text: &str) -> Option<Value> {
    text.trim_start()
        .starts_with(INTERRUPTED_MARKER)
        .then(|| json!({ "role": "system_marker", "marker": "interrupted", "text": text.trim() }))
}

/// Stamp a user-line payload with the transcript line's identity.
///
/// The server dedupes on `digest(payload)`, so a user turn — the only payload
/// made purely of content — must carry a discriminator or the same prose sent
/// twice is dropped. It has to come from the line itself (`uuid`, or
/// `timestamp` for stream-json frames that have none), never be generated at
/// emit time, so a replay of the same line still hashes identically.
fn with_line_id(mut payload: Value, line: &Value) -> Value {
    let id = line
        .get("uuid")
        .or_else(|| line.get("timestamp"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if let (Some(id), Some(obj)) = (id, payload.as_object_mut()) {
        obj.insert("line_id".to_owned(), Value::String(id.to_owned()));
    }
    payload
}

/// Claude marks beside the text that it wrote a turn itself because a task
/// ended. The server takes this for a turn of nobody, so only this mark counts.
fn with_task_origin(mut payload: Value, source: &Value) -> Value {
    let kind = source.get("origin").and_then(|o| o.get("kind")).and_then(Value::as_str);
    if kind == Some(TASK_ORIGIN)
        && payload.get("role").and_then(Value::as_str) == Some("user")
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("origin".to_owned(), Value::String(TASK_ORIGIN.to_owned()));
    }
    payload
}

fn parse_user(local_id: &str, line: &Value, out: &mut Vec<AdapterEvent>) {
    // User lines can be plain text or carry tool_result blocks.
    let Some(content) = line.get("message").and_then(|m| m.get("content")) else {
        return;
    };
    if let Some(text) = content.as_str() {
        let payload = interrupted_marker_payload(text).unwrap_or_else(
            || json!({"role": "user", "text": text, "meta": user_text_is_meta(text)}),
        );
        out.push(message(local_id, with_task_origin(with_line_id(payload, line), line)));
        return;
    }
    let Some(blocks) = content.as_array() else { return };
    let mut tool_results: Vec<&Value> = Vec::new();
    if let Some(joined) = collapse_user_blocks(blocks, &mut tool_results) {
        let payload = interrupted_marker_payload(&joined).unwrap_or_else(
            || json!({"role": "user", "text": joined, "meta": user_text_is_meta(&joined)}),
        );
        out.push(message(local_id, with_task_origin(with_line_id(payload, line), line)));
    }
    let blocked = super::auto_mode::blocked_notice(line);
    out.extend(tool_results.into_iter().map(|block| {
        let mut payload = json!({
            "kind": "tool_result",
            "tool_use_id": block.get("tool_use_id"),
            "content": block.get("content"),
            "is_error": block.get("is_error"),
        });
        if blocked.is_some() {
            payload["denial"] = json!("auto_mode");
        }
        AdapterEvent::ToolUse { local_id: local_id.to_owned(), payload }
    }));
    if let Some(text) = blocked {
        out.push(message(local_id, with_line_id(super::auto_mode::marker_payload(&text), line)));
    }
}

pub use crate::offsets::OffsetStore;

#[must_use]
pub fn default_projects_root() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")).join(".claude").join("projects")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_session_is_found_again_in_the_folder_it_is_filed_under() {
        let root = tempfile::tempdir().unwrap();
        let file = |dir: &str, id: &str, lines: &str| {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
            std::fs::write(root.path().join(dir).join(format!("{id}.jsonl")), lines).unwrap();
        };
        let line = |cwd: &str| format!("{{\"type\":\"mode\"}}\n{{\"cwd\":\"{cwd}\"}}\n");
        file("-home-me-my-app-v2", "a", &line("/home/me/my_app.v2"));
        file("-home-me-x", "b", &line("/etc"));
        file("-home-me-x", "c", &(line("/etc") + &line("/home/me/x")));
        file("-home-me-x", "d", "no json\n");
        let found = |id: &str| launch_cwd(root.path(), id);
        assert_eq!(found("a").as_deref(), Some("/home/me/my_app.v2"));
        assert_eq!(found("b"), None, "a folder that is not its own");
        assert_eq!(found("c").as_deref(), Some("/home/me/x"));
        assert_eq!((found("d"), found("e")), (None, None));
    }

    #[test]
    fn encode_cwd_replaces_slash_and_dot() {
        assert_eq!(encode_cwd("/Users/me/.claude/feedbacks"), "-Users-me--claude-feedbacks");
        assert_eq!(encode_cwd("/tmp/test"), "-tmp-test");
        assert_eq!(encode_cwd("/a.b/c"), "-a-b-c");
    }

    #[test]
    fn encode_cwd_drops_trailing_slash() {
        // a dispatched session's working_dir often carries a trailing
        // slash (`/home/you/proj/`). Claude normalizes it away before deriving
        // the projects-dir segment, so we must too — otherwise the encoded dir
        // gets a spurious trailing dash and the transcript is never found.
        assert_eq!(encode_cwd("/home/you/proj/"), "-home-you-proj");
        assert_eq!(encode_cwd("/home/you/proj"), "-home-you-proj");
        // Multiple trailing slashes collapse the same way.
        assert_eq!(encode_cwd("/tmp/test//"), "-tmp-test");
    }

    #[test]
    fn transcript_path_is_built_correctly() {
        let p = transcript_path(Path::new("/projects"), "/Users/me", "abc-123");
        assert_eq!(p, PathBuf::from("/projects/-Users-me/abc-123.jsonl"));
    }

    #[test]
    fn newest_transcript_follows_a_worktree_move() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let sess = "sess-1";
        let repo = root.join(encode_cwd("/workspace/repo"));
        let worktree = root.join(encode_cwd("/workspace/repo/.claude/worktrees/wt"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();

        // No transcript yet anywhere.
        assert_eq!(newest_transcript_for_session(root, sess), None);

        // Session starts in the repo cwd.
        let repo_file = repo.join(format!("{sess}.jsonl"));
        std::fs::write(&repo_file, b"{}\n").unwrap();
        assert_eq!(newest_transcript_for_session(root, sess), Some(repo_file));

        // EnterWorktree relocates the file; the newest wins even if the stale
        // one lingers on disk.
        std::thread::sleep(std::time::Duration::from_millis(10));
        let worktree_file = worktree.join(format!("{sess}.jsonl"));
        std::fs::write(&worktree_file, b"{}\n{}\n").unwrap();
        assert_eq!(newest_transcript_for_session(root, sess), Some(worktree_file));

        // A different session id is never matched.
        assert_eq!(newest_transcript_for_session(root, "other"), None);
    }

    #[test]
    fn subagents_dir_descends_from_parent_transcript() {
        let parent = transcript_path(Path::new("/projects"), "/Users/me", "sess-1");
        assert_eq!(subagents_dir(&parent), PathBuf::from("/projects/-Users-me/sess-1/subagents"));
    }

    #[test]
    fn discover_subagents_lists_agent_files_only() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("agent-a8412884de5cc5396.jsonl"), b"{}\n").unwrap();
        std::fs::write(dir.join("agent-b0c27d990208c793.jsonl"), b"{}\n").unwrap();
        // Non-matching entries are ignored.
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(dir.join("agent-partial.json"), b"x").unwrap();
        let mut found = discover_subagents(dir);
        found.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        assert_eq!(
            found,
            vec![
                SubagentEntry {
                    agent_id: "a8412884de5cc5396".to_owned(),
                    path: dir.join("agent-a8412884de5cc5396.jsonl"),
                    workflow: None,
                    meta: None,
                },
                SubagentEntry {
                    agent_id: "b0c27d990208c793".to_owned(),
                    path: dir.join("agent-b0c27d990208c793.jsonl"),
                    workflow: None,
                    meta: None,
                },
            ]
        );
    }

    #[test]
    fn discover_subagents_finds_nested_workflow_agents() {
        // Workflow-tool agents live under subagents/workflows/<runId>/.
        let tmp = tempfile::tempdir().unwrap();
        // Lay out a realistic <session>/ tree.
        let session = tmp.path().join("-home-user").join("bea6c407");
        let subagents = session.join("subagents");
        let run_dir = subagents.join("workflows").join("wf_fab6efd5-4bf");
        std::fs::create_dir_all(&run_dir).unwrap();
        // Two workflow agents, one with a meta sidecar.
        std::fs::write(run_dir.join("agent-aaa.jsonl"), b"{}\n").unwrap();
        std::fs::write(run_dir.join("agent-bbb.jsonl"), b"{}\n").unwrap();
        std::fs::write(
            run_dir.join("agent-aaa.meta.json"),
            br#"{"agentType":"workflow-subagent"}"#,
        )
        .unwrap();
        // Run-state file carries the workflow name.
        let wf_state = session.join("workflows");
        std::fs::create_dir_all(&wf_state).unwrap();
        std::fs::write(wf_state.join("wf_fab6efd5-4bf.json"), br#"{"name":"deep-research"}"#)
            .unwrap();
        // Also a flat Task-tool agent alongside.
        std::fs::write(subagents.join("agent-flat.jsonl"), b"{}\n").unwrap();

        let mut found = discover_subagents(&subagents);
        found.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        assert_eq!(found.len(), 3);

        let aaa = found.iter().find(|e| e.agent_id == "aaa").unwrap();
        assert_eq!(
            aaa.workflow,
            Some(WorkflowContext {
                run_id: "wf_fab6efd5-4bf".to_owned(),
                name: Some("deep-research".to_owned()),
            })
        );
        assert_eq!(
            aaa.meta.as_ref().and_then(|m| m.agent_type.as_deref()),
            Some("workflow-subagent")
        );
        let bbb = found.iter().find(|e| e.agent_id == "bbb").unwrap();
        assert_eq!(
            bbb.workflow,
            Some(WorkflowContext {
                run_id: "wf_fab6efd5-4bf".to_owned(),
                name: Some("deep-research".to_owned()),
            })
        );
        assert_eq!(bbb.meta, None); // no meta sidecar
        let flat = found.iter().find(|e| e.agent_id == "flat").unwrap();
        assert_eq!(flat.workflow, None);
    }

    #[test]
    fn workflow_name_falls_back_to_script_name() {
        let tmp = tempfile::tempdir().unwrap();
        let session = tmp.path().join("sess");
        let run_dir = session.join("subagents").join("workflows").join("wf_x");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(run_dir.join("agent-z.jsonl"), b"{}\n").unwrap();
        let wf_state = session.join("workflows");
        std::fs::create_dir_all(&wf_state).unwrap();
        // No top-level `name`, but script.name present.
        std::fs::write(wf_state.join("wf_x.json"), br#"{"script":{"name":"scripted"}}"#).unwrap();

        let found = discover_subagents(&session.join("subagents"));
        let z = found.iter().find(|e| e.agent_id == "z").unwrap();
        assert_eq!(z.workflow.as_ref().unwrap().name.as_deref(), Some("scripted"));
    }

    #[test]
    fn flat_task_subagents_carry_their_sidecar_meta() {
        // The shape Claude writes next to a flat Task-tool transcript.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("agent-a1e5bd0f2c3d4e5f6.jsonl"), b"{}\n").unwrap();
        std::fs::write(
            dir.join("agent-a1e5bd0f2c3d4e5f6.meta.json"),
            br#"{"agentType":"general-purpose","description":"Global competitors research",
                 "toolUseId":"toolu_018vjjY9mx2Dfmjwv1mQs6nX","spawnDepth":1}"#,
        )
        .unwrap();
        // A depth-2 spawn also names its parent agent.
        std::fs::write(dir.join("agent-bb.jsonl"), b"{}\n").unwrap();
        std::fs::write(
            dir.join("agent-bb.meta.json"),
            br#"{"agentType":"Explore","description":"Research site-selection vendors",
                 "toolUseId":"toolu_01BXjN1arwk6Zzu6pbPN7kth",
                 "parentAgentId":"af547156cb073af1e","spawnDepth":2}"#,
        )
        .unwrap();

        let found = discover_subagents(dir);
        let first = found.iter().find(|e| e.agent_id == "a1e5bd0f2c3d4e5f6").unwrap();
        assert_eq!(first.workflow, None);
        assert_eq!(
            first.meta,
            Some(SubagentMeta {
                agent_type: Some("general-purpose".to_owned()),
                description: Some("Global competitors research".to_owned()),
                tool_use_id: Some("toolu_018vjjY9mx2Dfmjwv1mQs6nX".to_owned()),
                parent_agent_id: None,
                spawn_depth: Some(1),
            })
        );
        let nested = found.iter().find(|e| e.agent_id == "bb").unwrap();
        assert_eq!(
            nested.meta,
            Some(SubagentMeta {
                agent_type: Some("Explore".to_owned()),
                description: Some("Research site-selection vendors".to_owned()),
                tool_use_id: Some("toolu_01BXjN1arwk6Zzu6pbPN7kth".to_owned()),
                parent_agent_id: Some("af547156cb073af1e".to_owned()),
                spawn_depth: Some(2),
            })
        );
    }

    #[test]
    fn a_missing_or_malformed_sidecar_degrades_to_no_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // No sidecar at all.
        std::fs::write(dir.join("agent-none.jsonl"), b"{}\n").unwrap();
        // Truncated JSON.
        std::fs::write(dir.join("agent-broken.jsonl"), b"{}\n").unwrap();
        std::fs::write(dir.join("agent-broken.meta.json"), b"{\"agentType\": ").unwrap();
        // Valid JSON, but not an object.
        std::fs::write(dir.join("agent-array.jsonl"), b"{}\n").unwrap();
        std::fs::write(dir.join("agent-array.meta.json"), b"[1,2,3]").unwrap();
        // An object whose fields are the wrong types, and one with none of
        // the fields we read.
        std::fs::write(dir.join("agent-typed.jsonl"), b"{}\n").unwrap();
        std::fs::write(
            dir.join("agent-typed.meta.json"),
            br#"{"agentType":7,"description":null,"toolUseId":{},"spawnDepth":"deep"}"#,
        )
        .unwrap();

        let found = discover_subagents(dir);
        assert_eq!(found.len(), 4);
        let meta_of = |id: &str| {
            found.iter().find(|e| e.agent_id == id).unwrap_or_else(|| panic!("{id}")).meta.clone()
        };
        // Every transcript is still discovered, and nothing panics. A sidecar
        // that parses but yields no usable field is `None` like the rest: an
        // all-empty `Some` would claim the sidecar said something.
        for id in ["none", "broken", "array", "typed"] {
            assert_eq!(meta_of(id), None, "{id} must degrade to no meta");
        }
    }

    #[test]
    fn one_usable_sidecar_field_is_enough_to_be_some() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("agent-partialmeta.jsonl"), b"{}\n").unwrap();
        // Unknown keys alongside, and every field we read but one unusable.
        std::fs::write(
            dir.join("agent-partialmeta.meta.json"),
            br#"{"description":"Research vendors","agentType":null,"spawnDepth":"deep","extra":1}"#,
        )
        .unwrap();
        let found = discover_subagents(dir);
        assert_eq!(
            found[0].meta,
            Some(SubagentMeta {
                description: Some("Research vendors".to_owned()),
                ..SubagentMeta::default()
            })
        );
    }

    #[test]
    fn discover_subagents_missing_dir_is_empty() {
        assert!(discover_subagents(Path::new("/no/such/dir")).is_empty());
    }

    fn write_lines(path: &Path, lines: &[&str]) {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        for l in lines {
            f.write_all(l.as_bytes()).unwrap();
            f.write_all(b"\n").unwrap();
        }
    }

    #[test]
    fn pr_link_line_emits_pr_child() {
        let mut out = Vec::new();
        parse_line(
            "sess1",
            &json!({
                "type": "pr-link",
                "id": "1972",
                "href": "https://github.com/o/r/pull/1972",
                "kind": "pr"
            }),
            &mut out,
        );
        match out.as_slice() {
            [AdapterEvent::PrLink { local_id, children }] => {
                assert_eq!(local_id, "sess1");
                assert_eq!(children.len(), 1);
                assert_eq!(children[0].href, "https://github.com/o/r/pull/1972");
                assert_eq!(children[0].kind, "pr");
            }
            other => panic!("expected one PrLink event, got {other:?}"),
        }
    }

    #[test]
    fn pr_link_nested_url_and_number_shape() {
        let mut out = Vec::new();
        parse_line(
            "sess1",
            &json!({
                "type": "pr-link",
                "pr": { "number": 42, "url": "https://github.com/o/r/pull/42" }
            }),
            &mut out,
        );
        match out.as_slice() {
            [AdapterEvent::PrLink { children, .. }] => {
                assert_eq!(children[0].id, "42");
                assert_eq!(children[0].href, "https://github.com/o/r/pull/42");
                assert_eq!(children[0].kind, "pr");
            }
            other => panic!("expected one PrLink event, got {other:?}"),
        }
    }

    #[test]
    fn pr_link_without_href_is_dropped() {
        let mut out = Vec::new();
        parse_line("sess1", &json!({ "type": "pr-link", "id": "x" }), &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn tail_emits_assistant_text_and_tool_use() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello"},{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]}}"#,
            ],
        );
        let (events, offset) = tail_once(&path, "sess1", 0).unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], AdapterEvent::Message { .. }));
        assert!(matches!(&events[1], AdapterEvent::ToolUse { .. }));
        assert!(offset > 0);
    }

    #[test]
    fn tail_is_incremental() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"a"}]}}"#],
        );
        let (e1, off1) = tail_once(&path, "s", 0).unwrap();
        assert_eq!(e1.len(), 1);
        write_lines(
            &path,
            &[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"b"}]}}"#],
        );
        let (e2, off2) = tail_once(&path, "s", off1).unwrap();
        assert_eq!(e2.len(), 1);
        assert!(off2 > off1);
    }

    #[test]
    fn split_block_lines_keep_text_across_a_mid_turn_peer_message() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                r#"{"type":"assistant","uuid":"u1","apiBlockIndex":0,"message":{"id":"m1","role":"assistant","stop_reason":"tool_use","content":[{"type":"thinking","thinking":"plan","signature":"s"}]}}"#,
                r#"{"type":"queue-operation","operation":"enqueue","content":"<cctui-peer-message from=\"p\">hi</cctui-peer-message>"}"#,
                r#"{"type":"assistant","uuid":"u2","apiBlockIndex":1,"message":{"id":"m1","role":"assistant","stop_reason":"tool_use","content":[{"type":"text","text":"Look: ![shot](/tmp/a.png)"}]}}"#,
            ],
        );
        let (mut events, off) = tail_once(&path, "s", 0).unwrap();
        write_lines(
            &path,
            &[
                r#"{"type":"assistant","uuid":"u3","apiBlockIndex":2,"message":{"id":"m1","role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_1","name":"mcp__cctui__CctuiSend","input":{"message":"x"}}]}}"#,
                r#"{"type":"queue-operation","operation":"remove"}"#,
                r#"{"type":"assistant","uuid":"u4","apiBlockIndex":0,"message":{"id":"m2","role":"assistant","stop_reason":"tool_use","content":[{"type":"text","text":"next"}]}}"#,
            ],
        );
        events.extend(tail_once(&path, "s", off).unwrap().0);

        let texts: Vec<(&str, &str)> = message_payloads(&events)
            .into_iter()
            .filter(|p| p["role"] == "assistant")
            .map(|p| (p["message_id"].as_str().unwrap(), p["text"].as_str().unwrap()))
            .collect();
        assert_eq!(texts, [("m1", "Look: ![shot](/tmp/a.png)"), ("m2", "next")]);
        assert!(events.iter().any(|e| matches!(e, AdapterEvent::ToolUse { .. })));
    }

    #[test]
    fn tail_handles_rotation() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        // Write a bunch of lines so the offset is meaningfully large.
        for _ in 0..10 {
            write_lines(
                &path,
                &[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"x"}]}}"#],
            );
        }
        let (_, off) = tail_once(&path, "s", 0).unwrap();
        // Simulate /clear: truncate and write a single short line.
        std::fs::write(&path, b"").unwrap();
        write_lines(
            &path,
            &[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"y"}]}}"#],
        );
        let (events, new_off) = tail_once(&path, "s", off).unwrap();
        assert_eq!(events.len(), 1);
        assert!(new_off > 0 && new_off < off + 1024); // restarted from 0
    }

    #[test]
    fn reconcile_tail_closes_a_gap_behind_the_offset() {
        // Simulate the failure: the forward tail advanced (and
        // persisted) its offset past lines whose events never reached the
        // server. The reconcile re-tail backs up behind that offset and
        // re-emits them so the gap self-heals.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        let line = |t: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"{t}"}}]}}}}"#
            )
        };
        write_lines(&path, &[&line("a"), &line("b"), &line("c")]);
        // The persisted offset sits at EOF (all three lines "tailed"), but
        // say b and c never made it to the server.
        let persisted = std::fs::metadata(&path).unwrap().len();

        // A reconcile from a checkpoint behind the offset re-reads the lines.
        // The backup window is larger than the file, so it re-reads from the
        // start (byte 0) and re-emits every line.
        let events = reconcile_tail(&path, "s", persisted).unwrap();
        assert_eq!(events.len(), 3, "all lines behind the offset are re-emitted for dedup");
    }

    #[test]
    fn reconcile_tail_realigns_to_a_line_boundary() {
        // Build a transcript larger than the backup window so the checkpoint
        // (offset - RECONCILE_BACKUP_BYTES) genuinely lands MID-LINE, not at
        // byte 0. The realignment must discard that partial line and emit only
        // whole, fully-parsed messages — never a mangled half-line.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        let line = |t: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"{t}"}}]}}}}"#
            )
        };
        // ~80 bytes/line; ~1200 lines comfortably exceeds the 64 KiB window.
        let lines: Vec<String> = (0..1200).map(|i| line(&format!("msg-{i}"))).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_lines(&path, &refs);
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len > RECONCILE_BACKUP_BYTES, "fixture must exceed the backup window");

        // Persisted offset at EOF -> checkpoint = len - 64KiB, mid-line.
        let events = reconcile_tail(&path, "s", len).unwrap();

        // Boundary safety: every event is a fully-parsed assistant message
        // (a mid-line start would have produced a fragment that fails JSON
        // parse and is dropped — so a corrupted bubble would never appear, but
        // the FIRST whole line after the checkpoint must parse cleanly).
        assert!(!events.is_empty(), "the window's worth of lines is re-emitted");
        for e in &events {
            assert!(matches!(e, AdapterEvent::Message { .. }));
        }
        // It re-emits only the window behind the offset, not the whole file.
        assert!(events.len() < lines.len(), "only the backup window is re-read, not all of it");
    }

    #[test]
    fn tail_skips_trailing_partial_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(
            br#"{"type":"assistant","message":{"content":[{"type":"text","text":"complete"}]}}"#,
        )
        .unwrap();
        f.write_all(b"\n").unwrap();
        f.write_all(br#"{"type":"assistant","message":{"content":[{"type":"text","text":"partial"#)
            .unwrap();
        // no trailing newline
        let (events, off) = tail_once(&path, "s", 0).unwrap();
        assert_eq!(events.len(), 1, "only the complete line should be emitted");
        // Append the rest.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"\"}]}}\n").unwrap();
        let (events2, _) = tail_once(&path, "s", off).unwrap();
        assert_eq!(events2.len(), 1, "partial line replayed once complete");
    }

    #[test]
    fn user_tool_result_emits_tool_use_event() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok","is_error":false}]}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], AdapterEvent::ToolUse { .. }));
    }

    #[test]
    fn an_auto_mode_block_marks_its_result_and_adds_a_line() {
        let line: Value =
            serde_json::from_str(include_str!("fixtures/auto_mode_blocked.json")).unwrap();
        let mut events = Vec::new();
        parse_line("s", &line, &mut events);
        let [
            AdapterEvent::ToolUse { payload: result, .. },
            AdapterEvent::Message { payload: note, .. },
        ] = events.as_slice()
        else {
            panic!("a result and a line, got {events:?}");
        };
        assert_eq!(result["denial"], "auto_mode");
        assert_eq!(result["tool_use_id"], "toolu_blocked");
        assert_eq!(note["role"], "system_marker");
        assert_eq!(note["line_id"], line["uuid"], "a replayed line is stored once");
    }

    fn user_payloads(lines: &[&str]) -> Vec<Value> {
        let mut events = Vec::new();
        for line in lines {
            parse_line("s", &serde_json::from_str::<Value>(line).unwrap(), &mut events);
        }
        events
            .iter()
            .filter_map(|e| match e {
                AdapterEvent::Message { payload, .. } if payload["role"] == "user" => {
                    Some(payload.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// The server's idempotency index is `(session_id, event_type,
    /// digest(payload::text))`, so payload equality is exactly what decides
    /// whether a turn survives.
    #[test]
    fn repeated_user_text_on_distinct_lines_yields_distinct_payloads() {
        for content in [r#""continue""#, r#"[{"type":"text","text":"continue"}]"#] {
            let payloads = user_payloads(&[
                &format!(
                    r#"{{"type":"user","uuid":"u-1","message":{{"role":"user","content":{content}}}}}"#
                ),
                &format!(
                    r#"{{"type":"user","uuid":"u-2","message":{{"role":"user","content":{content}}}}}"#
                ),
            ]);
            assert_eq!(payloads.len(), 2, "{content}");
            assert_eq!(payloads[0]["text"], payloads[1]["text"]);
            assert_ne!(payloads[0], payloads[1], "{content}");
        }
    }

    /// The turn-end policy in `childwatch` reads `stop_reason` off assistant
    /// text: without it, narration that precedes a tool call is mistaken for a
    /// final answer.
    #[test]
    fn assistant_text_carries_the_messages_stop_reason() {
        let cases = [
            (r#""end_turn""#, Some("end_turn")),
            (r#""tool_use""#, Some("tool_use")),
            ("null", None),
        ];
        for (raw, want) in cases {
            let line = format!(
                r#"{{"type":"assistant","message":{{"role":"assistant","stop_reason":{raw},"content":[{{"type":"text","text":"hi"}}]}}}}"#
            );
            let mut events = Vec::new();
            parse_line("s", &serde_json::from_str::<Value>(&line).unwrap(), &mut events);
            let payload = events
                .iter()
                .find_map(|e| match e {
                    AdapterEvent::Message { payload, .. } if payload["role"] == "assistant" => {
                        Some(payload.clone())
                    }
                    _ => None,
                })
                .expect("assistant text event");
            assert_eq!(payload["stop_reason"].as_str(), want, "{raw}");
        }

        // A line with no stop_reason at all must not invent one.
        let mut events = Vec::new();
        let bare = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#;
        parse_line("s", &serde_json::from_str::<Value>(bare).unwrap(), &mut events);
        let payload = events
            .iter()
            .find_map(|e| match e {
                AdapterEvent::Message { payload, .. } if payload["role"] == "assistant" => {
                    Some(payload.clone())
                }
                _ => None,
            })
            .expect("assistant text event");
        assert!(payload["stop_reason"].is_null(), "{payload}");
    }

    #[test]
    fn replayed_user_line_yields_an_identical_payload() {
        let line = r#"{"type":"user","uuid":"u-1","message":{"role":"user","content":"continue"}}"#;
        let payloads = user_payloads(&[line, line]);
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[0], payloads[1]);
    }

    #[test]
    fn user_line_without_uuid_falls_back_to_timestamp() {
        let payloads = user_payloads(&[
            r#"{"type":"user","timestamp":"2026-09-08T10:00:00Z","message":{"role":"user","content":"go"}}"#,
            r#"{"type":"user","timestamp":"2026-09-08T10:00:01Z","message":{"role":"user","content":"go"}}"#,
        ]);
        assert_eq!(payloads[0]["line_id"], "2026-09-08T10:00:00Z");
        assert_ne!(payloads[0], payloads[1]);
    }

    #[test]
    fn interrupted_user_line_becomes_marker_not_user_message() {
        for content in [
            r#""[Request interrupted by user]""#,
            r#"[{"type":"text","text":"[Request interrupted by user for tool use]"}]"#,
        ] {
            let mut events = Vec::new();
            let line: Value = serde_json::from_str(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":{content}}}}}"#
            ))
            .unwrap();
            parse_line("s", &line, &mut events);
            assert_eq!(events.len(), 1, "{content}");
            let AdapterEvent::Message { payload, .. } = &events[0] else {
                panic!("expected Message for {content}");
            };
            assert_eq!(payload["role"], "system_marker");
            assert_eq!(payload["marker"], "interrupted");
            assert!(payload["text"].as_str().unwrap().starts_with("[Request interrupted by user"));
        }
    }

    #[test]
    fn user_meta_detection() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                // genuine human input → not meta
                r#"{"type":"user","message":{"content":"do the thing"}}"#,
                // harness tag, isMeta absent → meta via marker match
                r#"{"type":"user","message":{"content":"<task-notification><status>completed</status></task-notification>"}}"#,
                // injected reminder, no angle-bracket tag → meta via prose marker
                r##"{"type":"user","isMeta":true,"message":{"content":[{"type":"text","text":"# Autonomous loop check"}]}}"##,
                // a human composer reply that cctui delivered through
                // Claude's control-socket `reply` op gets recorded `isMeta:true`,
                // but it is genuine human input with no machine marker → not meta.
                r#"{"type":"user","isMeta":true,"message":{"content":[{"type":"text","text":"resume coverart e2e verification"}]}}"#,
                // skill preamble injection, no tag → meta via prose marker
                r#"{"type":"user","isMeta":true,"message":{"content":"Base directory for this skill: /home/you/.claude/skills/x"}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        let metas: Vec<bool> = events
            .iter()
            .filter_map(|e| match e {
                AdapterEvent::Message { payload, .. } => {
                    Some(payload.get("meta").and_then(Value::as_bool).unwrap_or(false))
                }
                _ => None,
            })
            .collect();
        assert_eq!(metas, vec![false, true, true, false, true]);
    }

    #[test]
    fn emits_session_model_from_assistant_message() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                r#"{"type":"assistant","message":{"id":"m1","model":"claude-opus-4-8","content":[{"type":"text","text":"hi"}]}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        let model = events.iter().find_map(|e| match e {
            AdapterEvent::SessionModel { local_id, model } => {
                Some((local_id.clone(), model.clone()))
            }
            _ => None,
        });
        assert_eq!(model, Some(("s".to_owned(), "claude-opus-4-8".to_owned())));
    }

    #[test]
    fn no_session_model_when_field_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            // older transcripts / sessions with no model field on the message
            &[
                r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"hi"}]}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        assert!(!events.iter().any(|e| matches!(e, AdapterEvent::SessionModel { .. })));
    }

    #[test]
    fn no_session_model_for_synthetic_api_error_message() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            // Claude Code writes local API errors as assistant messages with
            // the placeholder model `<synthetic>`.
            &[
                r#"{"type":"assistant","message":{"id":"m1","model":"<synthetic>","content":[{"type":"text","text":"API Error: 502 Bad Gateway"}]}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        assert!(!events.iter().any(|e| matches!(e, AdapterEvent::SessionModel { .. })));
        assert!(events.iter().any(|e| matches!(e, AdapterEvent::Message { .. })));
    }

    #[test]
    fn compact_summary_emits_compact_role_not_user() {
        // /compact appends an `isCompactSummary` user line in place
        // (no rotation). It must surface as a `compact_summary` message, not a
        // plain user bubble.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                r#"{"type":"user","isCompactSummary":true,"message":{"role":"user","content":[{"type":"text","text":"summary of the conversation"}]}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            AdapterEvent::Message { payload, .. } => {
                assert_eq!(payload.get("role").and_then(Value::as_str), Some("compact_summary"));
                assert_eq!(
                    payload.get("text").and_then(Value::as_str),
                    Some("summary of the conversation")
                );
            }
            other => panic!("expected compact_summary Message, got {other:?}"),
        }
    }

    #[test]
    fn compact_summary_string_content() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                r#"{"type":"user","isCompactSummary":true,"message":{"role":"user","content":"plain string summary"}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            AdapterEvent::Message { payload, .. } => {
                assert_eq!(
                    payload.get("text").and_then(Value::as_str),
                    Some("plain string summary")
                );
            }
            other => panic!("expected compact_summary Message, got {other:?}"),
        }
    }

    #[test]
    fn assistant_usage_emits_token_usage_event() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                r#"{"type":"assistant","message":{"id":"msg_abc","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":900,"cache_creation_input_tokens":10}}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        let tu = events
            .iter()
            .find(|e| matches!(e, AdapterEvent::TokenUsage { .. }))
            .expect("expected TokenUsage event");
        match tu {
            AdapterEvent::TokenUsage {
                message_id,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                ..
            } => {
                assert_eq!(message_id, "msg_abc");
                assert_eq!(*input_tokens, 100);
                assert_eq!(*output_tokens, 50);
                assert_eq!(*cache_read_tokens, 900);
                assert_eq!(*cache_creation_tokens, 10);
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn assistant_without_usage_emits_no_token_event() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        write_lines(
            &path,
            &[
                r#"{"type":"assistant","message":{"id":"msg_x","content":[{"type":"text","text":"hi"}]}}"#,
            ],
        );
        let (events, _) = tail_once(&path, "s", 0).unwrap();
        assert!(!events.iter().any(|e| matches!(e, AdapterEvent::TokenUsage { .. })));
    }

    fn message_payloads(events: &[AdapterEvent]) -> Vec<&Value> {
        events
            .iter()
            .filter_map(|e| match e {
                AdapterEvent::Message { payload, .. } => Some(payload),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn redacted_thinking_emits_placeholder_message() {
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"assistant","message":{"id":"m1","content":[
                {"type":"redacted_thinking","data":"EncRypTed=="}
            ]}}),
            &mut out,
        );
        let msgs = message_payloads(&out);
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            msgs[0].get("role").and_then(Value::as_str),
            Some("assistant_redacted_thinking")
        );
        assert_eq!(msgs[0].get("text").and_then(Value::as_str), Some("[redacted thinking]"));
        assert_eq!(msgs[0].get("message_id").and_then(Value::as_str), Some("m1"));
    }

    #[test]
    fn assistant_image_emits_attachment_message() {
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"assistant","message":{"id":"m2","content":[
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}
            ]}}),
            &mut out,
        );
        let msgs = message_payloads(&out);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].get("role").and_then(Value::as_str), Some("assistant_attachment"));
        assert_eq!(msgs[0].get("text").and_then(Value::as_str), Some("[image attachment]"));
        assert_eq!(msgs[0].get("message_id").and_then(Value::as_str), Some("m2"));
    }

    #[test]
    fn server_tool_use_emits_tool_use_event() {
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"assistant","message":{"content":[
                {"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}}
            ]}}),
            &mut out,
        );
        match out.as_slice() {
            [AdapterEvent::ToolUse { payload, .. }] => {
                assert_eq!(payload.get("kind").and_then(Value::as_str), Some("server_tool_use"));
                assert_eq!(payload.get("id").and_then(Value::as_str), Some("srvtoolu_1"));
                assert_eq!(payload.get("tool").and_then(Value::as_str), Some("web_search"));
                assert_eq!(payload.pointer("/input/query").and_then(Value::as_str), Some("rust"));
            }
            other => panic!("expected one ToolUse event, got {other:?}"),
        }
    }

    #[test]
    fn server_tool_result_blocks_emit_snipped_tool_use() {
        let big: String = "x".repeat(10_000);
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"assistant","message":{"content":[
                {"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":big},
                {"type":"code_execution_tool_result","tool_use_id":"srvtoolu_2","content":{"stdout":"ok","return_code":0}}
            ]}}),
            &mut out,
        );
        assert_eq!(out.len(), 2);
        match &out[0] {
            AdapterEvent::ToolUse { payload, .. } => {
                assert_eq!(payload.get("kind").and_then(Value::as_str), Some("server_tool_result"));
                assert_eq!(payload.get("tool_use_id").and_then(Value::as_str), Some("srvtoolu_1"));
                let content = payload.get("content").and_then(Value::as_str).unwrap();
                assert_eq!(content.chars().count(), SERVER_RESULT_SNIPPET_CHARS);
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
        match &out[1] {
            AdapterEvent::ToolUse { payload, .. } => {
                assert_eq!(payload.get("kind").and_then(Value::as_str), Some("server_tool_result"));
                let content = payload.get("content").and_then(Value::as_str).unwrap();
                assert!(content.contains("stdout"));
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn skipped_line_types_emit_system_markers() {
        let lines = [
            json!({"type":"worktree-state","worktreeState":"active","sessionId":"x"}),
            json!({"type":"agent-setting","agentSetting":"claude","sessionId":"x"}),
            json!({"type":"queue-operation","operation":"enqueue","prompt":"<task-notification>go"}),
        ];
        let mut out = Vec::new();
        for l in &lines {
            parse_line("s", l, &mut out);
        }
        let msgs = message_payloads(&out);
        assert_eq!(msgs.len(), lines.len());
        for m in &msgs {
            assert_eq!(m.get("role").and_then(Value::as_str), Some("system_marker"));
            assert!(m.get("marker").and_then(Value::as_str).is_some());
            assert!(!m.get("text").and_then(Value::as_str).unwrap_or_default().is_empty());
        }
        let by_marker = |marker: &str| {
            *msgs.iter().find(|m| m.get("marker").and_then(Value::as_str) == Some(marker)).unwrap()
        };
        assert_eq!(
            by_marker("worktree-state").get("text").and_then(Value::as_str),
            Some("worktree state: active")
        );
        assert_eq!(
            by_marker("agent-setting").get("agent_setting").and_then(Value::as_str),
            Some("claude")
        );
        assert_eq!(
            by_marker("queue-operation").get("text").and_then(Value::as_str),
            Some("queued: <task-notification>go")
        );
    }

    #[test]
    fn queue_verbs_map_to_the_client_operations() {
        let cases = [
            ("enqueue", "queued"),
            ("add", "queued"),
            ("dequeue", "dequeued"),
            ("remove", "absorbed"),
            ("popAll", "cleared"),
        ];
        for (op, want) in cases {
            let mut out = Vec::new();
            parse_line(
                "s",
                &json!({"type":"queue-operation","operation":op,"prompt":"deploy the thing"}),
                &mut out,
            );
            let msgs = message_payloads(&out);
            assert_eq!(msgs.len(), 1, "{op}");
            assert_eq!(msgs[0].get("operation").and_then(Value::as_str), Some(want), "{op}");
        }
    }

    #[test]
    fn a_remove_keeps_its_reason_and_only_a_user_cancel_is_a_cancel() {
        for reason in ["absorbed_mid_turn", "", "consumed", "delivered_to_turn"] {
            let mut out = Vec::new();
            parse_line(
                "s",
                &json!({"type":"queue-operation","operation":"remove","reason":reason,"prompt":"ship it"}),
                &mut out,
            );
            let msgs = message_payloads(&out);
            assert_eq!(
                msgs[0].get("operation").and_then(Value::as_str),
                Some("absorbed"),
                "reason {reason:?} is not a user cancel"
            );
            assert_eq!(msgs[0].get("reason").and_then(Value::as_str), Some(reason));
        }

        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"queue-operation","operation":"remove","reason":"user_cancelled","prompt":"ship it"}),
            &mut out,
        );
        let msgs = message_payloads(&out);
        assert_eq!(msgs[0].get("operation").and_then(Value::as_str), Some("removed"));
        assert_eq!(msgs[0].get("reason").and_then(Value::as_str), Some("user_cancelled"));
    }

    #[test]
    fn only_claudes_own_mark_makes_a_turn_that_of_a_task() {
        let note = "<task-notification><task-id>b1</task-id></task-notification>";
        let origin = |line: Value| {
            let mut out = Vec::new();
            parse_line("s", &line, &mut out);
            message_payloads(&out)[0].get("origin").cloned()
        };
        let user =
            |origin: Value| json!({"type":"user","origin":origin,"message":{"content":note}});
        let queued = |origin: Value| {
            json!({"type":"attachment",
                   "attachment":{"type":"queued_command","prompt":note,"origin":origin}})
        };
        let task = json!({"kind":"task-notification"});
        assert_eq!(origin(user(task.clone())), Some(json!("task-notification")));
        assert_eq!(origin(queued(task.clone())), Some(json!("task-notification")));
        let blocks = json!({"type":"user","origin":task,
                            "message":{"content":[{"type":"text","text":note}]}});
        assert_eq!(origin(blocks), Some(json!("task-notification")));
        for other in [
            json!({"kind":"human"}),
            json!({"kind":"new"}),
            json!("task-notification"),
            Value::Null,
        ] {
            assert_eq!(origin(user(other.clone())), None, "{other}");
            assert_eq!(origin(queued(other.clone())), None, "{other}");
        }
    }

    #[test]
    fn a_queued_command_attachment_becomes_a_user_event() {
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"attachment","attachment":{
                "type":"queued_command",
                "source_uuid":"6cf018f9",
                "prompt":"just testing\n\nAttached file:\n- /tmp/cctui-uploads/s/paste-1-2.txt"
            }}),
            &mut out,
        );
        let msgs = message_payloads(&out);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].get("role").and_then(Value::as_str), Some("user"));
        assert_eq!(msgs[0].get("line_id").and_then(Value::as_str), Some("6cf018f9"));
        let text = msgs[0].get("text").and_then(Value::as_str).unwrap();
        assert!(text.starts_with("just testing"));
        assert!(text.contains("paste-1-2.txt"), "the staged-path block survives: {text}");
    }

    #[test]
    fn the_pictures_of_a_spoken_message_are_named_after_its_context() {
        let spoken = "<cctui-session-context voice=\"spoken\">\nn\n</cctui-session-context>\n\n";
        let said = "[shot.png]\nlook\n\nAttached file:\n- /up/shot.png";
        let text = context_first(format!("[Image #1][Image #2]{spoken}{said}"));
        assert_eq!(text, format!("{spoken}[Image #1][Image #2] {said}"));
        assert!(cctui_proto::injected::is_spoken_prompt(&text));
        for kept in ["[Image #1]I'm on", "look at [Image #1]", "[Image #1]", said, "[Image #x]<b>"]
        {
            assert_eq!(context_first(kept.to_owned()), kept);
        }
    }

    #[test]
    fn a_queued_command_attachment_with_an_image_keeps_every_line() {
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"attachment","attachment":{
                "type":"queued_command",
                "source_uuid":"ea412466",
                "prompt":[
                    {"type":"text","text":"[Image #1]I'm on \nui v0.21.1\nsrv v0.21.1\nsettings > plugins is an empty screen"},
                    {"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBOR"}}
                ]
            }}),
            &mut out,
        );
        let msgs = message_payloads(&out);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].get("role").and_then(Value::as_str), Some("user"));
        assert_eq!(msgs[0].get("line_id").and_then(Value::as_str), Some("ea412466"));
        let text = msgs[0].get("text").and_then(Value::as_str).unwrap();
        assert!(text.starts_with("[Image #1]I'm on"), "{text}");
        assert!(text.contains("ui v0.21.1"), "{text}");
        assert!(text.contains("srv v0.21.1"), "{text}");
        assert!(text.contains("settings > plugins is an empty screen"), "{text}");
    }

    #[test]
    fn an_image_only_queued_command_attachment_still_becomes_one_event() {
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"attachment","attachment":{
                "type":"queued_command",
                "source_uuid":"aa11bb22",
                "prompt":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBOR"}}]
            }}),
            &mut out,
        );
        let msgs = message_payloads(&out);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].get("text").and_then(Value::as_str), Some("[image attachment]"));
        assert_eq!(msgs[0].get("line_id").and_then(Value::as_str), Some("aa11bb22"));
    }

    #[test]
    fn a_bodiless_queued_command_attachment_is_still_dropped() {
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"attachment","attachment":{"type":"queued_command","prompt":"  "}}),
            &mut out,
        );
        assert!(out.is_empty());
        assert!(tally_for("ignored:attachment/queued_command") >= 1);
    }

    #[test]
    fn queue_operations_carry_the_untruncated_body() {
        let first = "x".repeat(200);
        let body = format!("{first}\nsecond line");
        let mut out = Vec::new();
        parse_line(
            "s",
            &json!({"type":"queue-operation","operation":"enqueue","prompt":body}),
            &mut out,
        );
        let msgs = message_payloads(&out);
        let queue_text = msgs[0].get("queue_text").and_then(Value::as_str).unwrap();
        assert_eq!(queue_text, body, "queue_text keeps every line of the prompt");
        let text = msgs[0].get("text").and_then(Value::as_str).unwrap();
        assert!(text.starts_with("queued: "), "the legacy excerpt stays: {text}");
        assert!(text.chars().count() < queue_text.chars().count(), "excerpt is still truncated");
    }

    #[test]
    fn a_bodiless_queue_operation_carries_an_empty_queue_text() {
        let mut out = Vec::new();
        parse_line("s", &json!({"type":"queue-operation","operation":"dequeue"}), &mut out);
        let msgs = message_payloads(&out);
        assert_eq!(msgs[0].get("queue_text").and_then(Value::as_str), Some(""));
        assert_eq!(msgs[0].get("text").and_then(Value::as_str), Some("dequeued"));
    }

    #[test]
    fn attachment_records_are_dropped_and_counted() {
        for subtype in ["skill_listing", "prompt_snapshot", "environment", "total_tokens_reminder"]
        {
            let mut out = Vec::new();
            parse_line(
                "s",
                &json!({"type":"attachment","attachment":{"type":subtype,"content":"huge blob"}}),
                &mut out,
            );
            assert!(out.is_empty(), "{subtype} must emit nothing");
            assert!(tally_for(&format!("ignored:attachment/{subtype}")) >= 1, "{subtype} counted");
        }
    }

    #[test]
    fn meta_markers_match_in_the_head_of_the_turn_not_only_on_line_one() {
        // The case that fails a prefix-only test: the harness prefixes its own
        // sentence before the wrapper it injects.
        assert!(user_text_is_meta(
            "Another session sent a message:\n<task-notification>done</task-notification>"
        ));
        assert!(user_text_is_meta("preamble\n  <system-reminder>hi</system-reminder>"));
        assert!(user_text_is_meta("<system-reminder>hi</system-reminder>"));
    }

    #[test]
    fn a_pasted_transcript_quoting_a_marker_deep_down_stays_human() {
        use std::fmt::Write as _;
        let mut quoted = String::new();
        for i in 0..195 {
            writeln!(quoted, "**User:** turn {i}\n**Assistant:** ok").unwrap();
        }
        let text = format!(
            "We reached 1M context, take over please\n{quoted}\
             <task-notification>a job finished</task-notification>\n"
        );
        assert!(!user_text_is_meta(&text));
    }

    #[test]
    fn a_marker_past_the_head_of_the_turn_does_not_flip_it() {
        let text = "please read this\nit is long\nand rambling\nbut mine\n\
             <system-reminder>x</system-reminder>";
        assert!(!user_text_is_meta(text));
        // Blank lines do not count against the head budget.
        let padded = "Another session sent a message:\n\n\n\
             <task-notification>x</task-notification>";
        assert!(user_text_is_meta(padded));
    }

    #[test]
    fn human_prose_quoting_a_marker_inline_stays_human() {
        assert!(!user_text_is_meta("the <system-reminder> tag keeps firing, can we mute it?"));
        assert!(!user_text_is_meta("ship it"));
    }

    #[test]
    fn image_bookkeeping_turns_are_meta_whatever_the_wording() {
        for text in [
            "[Image: source: /tmp/a.png]",
            "[Image: original 1440x3120, displayed at 923x2000. Multiply coordinates by 1.56 to map to original image.]",
            "[Image #2]",
            "[Image]",
            "[Image #1]\n[Image #2]",
        ] {
            assert!(user_text_is_meta(text), "must be meta: {text}");
        }
        // A human turn that merely mentions an image is not bookkeeping.
        assert!(!user_text_is_meta("[Image #1]\nwhat is in this screenshot?"));
        assert!(!user_text_is_meta("look at [Image #1] please"));
    }

    fn tally_for(label: &str) -> u64 {
        transcript_drop_tally().into_iter().find(|(k, _)| k == label).map_or(0, |(_, v)| v)
    }

    #[test]
    fn system_subtypes_map_to_timeline_markers() {
        let lines = [
            (
                json!({"type":"system","subtype":"away_summary","summary":"stepped out"}),
                "away summary: stepped out",
            ),
            (
                json!({"type":"system","subtype":"scheduled_task_fire","content":"nightly"}),
                "scheduled task fired: nightly",
            ),
            (
                json!({"type":"system","subtype":"model_refusal_fallback","message":"downgraded"}),
                "model refusal fallback: downgraded",
            ),
            (json!({"type":"system","subtype":"informational","content":"heads up"}), "heads up"),
            (
                json!({"type":"system","subtype":"local_command","command":"/clear"}),
                "local command: /clear",
            ),
        ];
        for (line, want) in &lines {
            let mut out = Vec::new();
            parse_line("s", line, &mut out);
            let msgs = message_payloads(&out);
            assert_eq!(msgs.len(), 1, "one marker per system line: {line}");
            assert_eq!(msgs[0].get("role").and_then(Value::as_str), Some("system_marker"));
            assert_eq!(msgs[0].get("text").and_then(Value::as_str), Some(*want));
        }
    }

    #[test]
    fn turn_bookkeeping_and_pointer_records_are_dropped_but_counted() {
        let lines = [
            json!({"type":"last-prompt","leafUuid":"07cc9471"}),
            json!({"type":"atis-latch","value":1}),
            json!({"type":"call-started","requestId":"req_1"}),
            json!({"type":"tools-used","tools":["Bash"]}),
            json!({"type":"fork-context-ref","parentSessionId":"p"}),
        ];
        let mut out = Vec::new();
        for l in &lines {
            parse_line("s", l, &mut out);
        }
        assert!(out.is_empty(), "deliberate drops must emit nothing");
        for kind in ["last-prompt", "atis-latch", "call-started", "tools-used", "fork-context-ref"]
        {
            assert!(tally_for(&format!("ignored:{kind}")) >= 1, "{kind} must be counted");
            assert_eq!(tally_for(&format!("unknown:{kind}")), 0, "{kind} must not warn");
        }
    }

    #[test]
    fn api_request_records_are_metadata_not_unknown_shapes() {
        let lines = [
            json!({"type":"api-request","requestId":"req_1","model":"claude-opus-5-5"}),
            json!({"type":"api-request-blob","hash":"d858","message":{"role":"system","content":[{"type":"text","text":"<task-notification>"}]}}),
            json!({"type":"api-request-shape","shape":{"tools":3}}),
        ];
        let mut out = Vec::new();
        for l in &lines {
            parse_line("s", l, &mut out);
        }
        assert!(out.is_empty(), "request bookkeeping must emit nothing");
        for kind in ["api-request", "api-request-blob", "api-request-shape"] {
            assert!(tally_for(&format!("ignored:{kind}")) >= 1, "{kind} counted as ignored");
            assert_eq!(tally_for(&format!("unknown:{kind}")), 0, "{kind} must not warn");
        }
    }

    #[test]
    fn claude_auto_mode_reads_back_as_auto() {
        assert_eq!(permission_mode_from_claude("auto"), Some(PermissionMode::Auto));
        assert_eq!(permission_mode_from_claude("acceptEdits"), Some(PermissionMode::Auto));
        assert_eq!(permission_mode_from_claude("plan"), None);
    }

    #[test]
    fn session_facts_become_status_not_timeline_lines() {
        let cases = [
            (
                json!({"type":"permission-mode","permissionMode":"bypassPermissions"}),
                None,
                Some(PermissionMode::Yolo),
            ),
            (
                json!({"type":"permission-mode","permissionMode":"acceptEdits"}),
                None,
                Some(PermissionMode::Auto),
            ),
            (
                json!({"type":"permission-mode","permissionMode":"auto"}),
                None,
                Some(PermissionMode::Auto),
            ),
            (
                json!({"type":"permission-mode","permissionMode":"default"}),
                None,
                Some(PermissionMode::Ask),
            ),
            (json!({"type":"agent-name","agentName":"lane-a"}), Some("lane-a"), None),
        ];
        for (line, want_name, want_mode) in &cases {
            let mut out = Vec::new();
            parse_line("s", line, &mut out);
            assert!(message_payloads(&out).is_empty(), "no timeline bubble for {line}");
            assert_eq!(out.len(), 1, "exactly one Status for {line}");
            match &out[0] {
                AdapterEvent::Status { name, permission_mode, tempo, model, .. } => {
                    assert_eq!(name.as_deref(), *want_name, "{line}");
                    assert_eq!(permission_mode, want_mode, "{line}");
                    assert!(tempo.is_none() && model.is_none(), "session facts set nothing else");
                }
                other => panic!("expected Status for {line}, got {other:?}"),
            }
        }
    }

    /// A title says who chose it, so the server can pin a user name; the
    /// `Status` that follows keeps every other consumer's view unchanged.
    #[test]
    fn titles_carry_their_source_ahead_of_the_status() {
        let cases = [
            (
                json!({"type":"ai-title","aiTitle":"fix the parser"}),
                "fix the parser",
                TitleSource::Agent,
            ),
            (
                json!({"type":"custom-title","customTitle":"my session"}),
                "my session",
                TitleSource::User,
            ),
        ];
        for (line, want, want_source) in &cases {
            let kind = line["type"].as_str().unwrap();
            let mut out = Vec::new();
            session_fact("s", kind, line, true, &mut out);
            assert!(message_payloads(&out).is_empty(), "no timeline bubble for {line}");
            assert_eq!(out.len(), 2, "a Title then a Status for {line}");
            match &out[0] {
                AdapterEvent::Title { local_id, title, source } => {
                    assert_eq!(local_id, "s");
                    assert_eq!(title, want, "{line}");
                    assert_eq!(source, want_source, "{line}");
                }
                other => panic!("expected Title for {line}, got {other:?}"),
            }
            match &out[1] {
                AdapterEvent::Status { name, .. } => assert_eq!(name.as_deref(), Some(*want)),
                other => panic!("expected Status for {line}, got {other:?}"),
            }
        }
    }

    /// A server that never advertised `titles` would reject the whole frame
    /// carrying a `Title`, so it gets only the `Status` name it always knew.
    #[test]
    fn titles_are_status_only_for_a_server_without_the_capability() {
        for line in [
            json!({"type":"ai-title","aiTitle":"fix the parser"}),
            json!({"type":"custom-title","customTitle":"my session"}),
        ] {
            let kind = line["type"].as_str().unwrap();
            let mut out = Vec::new();
            session_fact("s", kind, &line, false, &mut out);
            assert_eq!(out.len(), 1, "a Status alone for {line}");
            assert!(
                matches!(&out[0], AdapterEvent::Status { name: Some(n), .. } if !n.is_empty()),
                "expected a named Status for {line}, got {:?}",
                out[0]
            );
        }
    }

    #[test]
    fn the_last_reported_mode_is_the_top_level_one() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let lines = [
            json!({"type":"permission-mode","permissionMode":"bypassPermissions"}),
            json!({"type":"user","permissionMode":"default"}),
            json!({"type":"user","permissionMode":"plan"}),
            json!({"type":"assistant","message":{"permissionMode":"bypassPermissions"}}),
        ];
        let text = lines.map(|l| l.to_string()).join("\n");
        std::fs::write(tmp.path(), format!("{text}\n{{\"permissionMode\":\"auto")).unwrap();
        assert_eq!(last_mode(tmp.path(), 0).as_deref(), Some("default"));
        assert_eq!(last_mode(tmp.path(), 90), None, "nothing new names a mode");
        std::fs::write(tmp.path(), "").unwrap();
        assert_eq!(last_mode(tmp.path(), 0), None);
    }

    #[test]
    fn unmappable_permission_mode_falls_back_to_a_marker() {
        let mut out = Vec::new();
        parse_line("s", &json!({"type":"permission-mode","permissionMode":"plan"}), &mut out);
        let msgs = message_payloads(&out);
        assert_eq!(msgs.len(), 1, "an unmapped posture must not be silently lost");
        assert_eq!(msgs[0].get("role").and_then(Value::as_str), Some("system_marker"));
        assert_eq!(msgs[0].get("text").and_then(Value::as_str), Some("permission mode: plan"));
    }

    #[test]
    fn turn_bookkeeping_becomes_annotations_on_the_owning_turn() {
        let cases = [
            (
                json!({"type":"system","subtype":"turn_duration","durationMs":1200}),
                "turn_duration:1200",
            ),
            (
                json!({"type":"system","subtype":"stop_hook_summary","summary":"ok"}),
                "stop_hook_summary:ok",
            ),
            (
                json!({"type":"file-history-snapshot","filePath":"src/a.rs"}),
                "file_history:snapshot:src/a.rs",
            ),
            (
                json!({"type":"file-history-delta","filePath":"src/b.rs"}),
                "file_history:delta:src/b.rs",
            ),
        ];
        for (line, want) in &cases {
            let mut out = Vec::new();
            parse_line("s", line, &mut out);
            let msgs = message_payloads(&out);
            assert_eq!(msgs.len(), 1, "one annotation per line: {line}");
            assert_eq!(
                msgs[0].get("role").and_then(Value::as_str),
                Some("turn_annotation"),
                "{line} must not be a timeline bubble"
            );
            assert_eq!(msgs[0].get("text").and_then(Value::as_str), Some(*want), "{line}");
        }
    }

    #[test]
    fn remaining_session_records_stay_markers() {
        let cases = [
            (json!({"type":"mode","mode":"normal"}), "mode: normal"),
            (json!({"type":"worktree-state","worktreeState":"clean"}), "worktree state: clean"),
            (json!({"type":"agent-setting","agentSetting":"verbose"}), "agent setting: verbose"),
            (json!({"type":"bridge-session","bridgeSessionId":"abc"}), "bridge session: abc"),
            (
                json!({"type":"cost-state","totalCostUSD":1.5,"totalLinesAdded":40,
                       "totalLinesRemoved":12}),
                "cost: $1.50 (+40/-12)",
            ),
            (
                json!({"type":"queue-operation","operation":"enqueue","prompt":"do the thing"}),
                "queued: do the thing",
            ),
        ];
        for (line, want) in &cases {
            let mut out = Vec::new();
            parse_line("s", line, &mut out);
            let msgs = message_payloads(&out);
            assert_eq!(msgs.len(), 1, "one marker per line: {line}");
            assert_eq!(
                msgs[0].get("role").and_then(Value::as_str),
                Some("system_marker"),
                "{line}"
            );
            assert_eq!(msgs[0].get("text").and_then(Value::as_str), Some(*want), "{line}");
        }
    }

    #[test]
    fn unknown_shapes_are_counted_by_namespaced_label() {
        let lines = [
            json!({"type":"quantum-entanglement-log","x":1}),
            json!({"type":"system","subtype":"tachyon_burst"}),
            json!({"type":"assistant","message":{"content":[{"type":"holodeck_block"}]}}),
            json!({"type":"user","message":{"content":[{"type":"warp_core_block"}]}}),
        ];
        let mut out = Vec::new();
        for l in &lines {
            parse_line("s", l, &mut out);
        }
        assert!(out.is_empty(), "unknown shapes must not fabricate events");
        for label in [
            "unknown:quantum-entanglement-log",
            "unknown:system/tachyon_burst",
            "unknown-assistant-block:holodeck_block",
            "unknown-user-block:warp_core_block",
        ] {
            assert!(tally_for(label) >= 1, "{label} must be counted");
        }
    }

    #[test]
    fn offset_store_persists() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("offsets.json");
        let mut s = OffsetStore::open(Some(path.clone()));
        s.set("sess1".into(), 42);
        s.flush();
        let s2 = OffsetStore::open(Some(path));
        assert_eq!(s2.get("sess1"), 42);
    }

    #[test]
    fn finished_turn_is_read_from_the_last_entry_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-x.jsonl");
        let end = r#"{"type":"assistant","message":{"stop_reason":"end_turn","content":[]}}"#;
        let tool = r#"{"type":"assistant","message":{"stop_reason":"tool_use","content":[]}}"#;
        let result = r#"{"type":"user","message":{"content":[{"type":"tool_result"}]}}"#;

        std::fs::write(&path, format!("{tool}\n{end}\n")).unwrap();
        assert_eq!(last_step(&path), LastStep::Finished, "closes on end_turn");
        std::fs::write(&path, format!("{end}\n{tool}\n")).unwrap();
        assert_eq!(last_step(&path), LastStep::Calling);
        std::fs::write(&path, format!("{end}\n{result}\n\n")).unwrap();
        assert_eq!(last_step(&path), LastStep::Other, "a tool result awaits the model");
        for note in ["[Request interrupted by user]", "[Request interrupted by user for tool use]"]
        {
            let stopped = serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": [{"type": "text", "text": note}]},
            });
            std::fs::write(&path, format!("{result}\n{stopped}\n")).unwrap();
            assert_eq!(last_step(&path), LastStep::Finished, "{note}");
        }
        std::fs::write(&path, format!("{end}\n{{\"type\":\"assist")).unwrap();
        assert_eq!(last_step(&path), LastStep::Other, "a half-written line");
        assert_eq!(last_step(&dir.path().join("missing.jsonl")), LastStep::Other);
    }

    #[test]
    fn bounded_tail_resumes_on_line_boundaries_until_eof() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"x"}]}}"#;
        let body = format!("{line}\n").repeat(10);
        std::fs::write(&path, &body).unwrap();
        let one = line.len() as u64 + 1;

        let (mut seen, mut off, mut polls) = (0, 0, 0);
        loop {
            let (events, next) = tail_bounded(&path, "s", off, one * 3).unwrap();
            if next == off {
                break;
            }
            assert_eq!((next - off) % one, 0, "never stops mid-line");
            assert!(next - off <= one * 3);
            seen += events.len();
            off = next;
            polls += 1;
        }
        assert_eq!(off, body.len() as u64);
        assert_eq!(polls, 4, "10 lines at 3 per poll");
        assert_eq!(seen, tail_once(&path, "s", 0).unwrap().0.len());
        let (_, whole) = tail_bounded(&path, "s", 0, 1).unwrap();
        assert_eq!(whole, one, "a line longer than the budget is still read whole");
    }
}
