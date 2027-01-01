//! `cctui-daemon ask-hook` — the Claude Code hook command wired up by the
//! managed settings file the daemon injects into every fleet-spawned session.
//!
//! `AskUserQuestion` is the one interactive prompt the agents control socket
//! cannot surface live: the socket only reports coarse status (`state`/
//! `detail`), reporting `state:"done"` while a question is pending, and the
//! transcript flushes the `tool_use` block only *after* the turn advances. A
//! `PreToolUse` hook on `AskUserQuestion`, by contrast, fires the instant
//! before the form renders, with the full question payload on stdin.
//!
//! This subcommand reads that hook payload, formats the question, and forwards
//! it to the long-lived daemon over its local Unix socket. It is observe-only:
//! it prints nothing on stdout and always exits 0, so it never blocks or
//! alters the form Claude Code shows the user.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::dangerous_rm::dangerous_removal;

/// Run the hook for `event` (`"pre"` = question appeared, `"post"` = answered).
///
/// Always returns `Ok(())` — a delivery failure must not break the user's
/// prompt — but logs to stderr so failures are still diagnosable.
///
/// `deny` (whip mode): after forwarding the question to the daemon
/// for visibility, emit a `PreToolUse` `deny` decision on stdout so the form
/// never renders and the model is told to decide and keep working instead of
/// asking. Only meaningful for the `pre` event.
pub fn run(event: &str, sock: &Path, deny: bool) -> anyhow::Result<()> {
    let mut input = String::new();
    if let Err(err) = std::io::stdin().read_to_string(&mut input) {
        eprintln!("cctui-daemon ask-hook: failed to read stdin: {err}");
        return Ok(());
    }
    let payload: Value = match serde_json::from_str(&input) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("cctui-daemon ask-hook: stdin was not JSON: {err}");
            return Ok(());
        }
    };

    let Some(session_id) = payload.get("session_id").and_then(Value::as_str) else {
        eprintln!("cctui-daemon ask-hook: payload missing session_id");
        return Ok(());
    };

    if event == "perm-ask" {
        run_perm_ask(sock, session_id, &payload);
        return Ok(());
    }

    if event == "perm" {
        run_perm(sock, session_id, &payload);
        return Ok(());
    }

    // `SessionStart` stdout is injected into the conversation, so stay silent.
    if event == "start" {
        report_session_start(sock, session_id);
        return Ok(());
    }

    // A `Stop` hook must stay silent on stdout: anything printed there is read
    // back as a hook decision.
    if event == "stop" {
        report_turn_end(sock, session_id);
        return Ok(());
    }

    let tool_name = payload.get("tool_name").and_then(Value::as_str).unwrap_or_default();

    if tool_name == "EnterPlanMode" {
        if let Some(decision) = enter_plan_mode_decision(&payload, deny) {
            println!("{decision}");
        }
        return Ok(());
    }

    if tool_name == "Agent" || tool_name == "Task" {
        if let Some(decision) = worktree_isolation_decision(&payload) {
            println!("{decision}");
        }
        return Ok(());
    }

    let line = if event == "post" {
        // One PostToolUse hook fires for both AskUserQuestion and ExitPlanMode;
        // tell the daemon which kind resolved so it drops the right live card.
        if tool_name == "ExitPlanMode" {
            json!({ "kind": "plan_resolved", "session_id": session_id })
        } else {
            json!({ "kind": "resolved", "session_id": session_id })
        }
    } else if tool_name == "ExitPlanMode" {
        // Plan-approval prompt. `tool_input.plan` carries the plan
        // markdown; fall back to the most recent on-disk plan file if it's
        // absent/truncated. Reuse `read_preamble` for the prose that preceded
        // the `ExitPlanMode` call in the same turn.
        let tool_input = payload.get("tool_input");
        let plan = tool_input
            .and_then(|t| t.get("plan"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(read_latest_plan_file)
            .unwrap_or_default();
        let preamble =
            payload.get("transcript_path").and_then(Value::as_str).and_then(read_preamble);
        json!({
            "kind": "plan",
            "session_id": session_id,
            "plan": plan,
            "preamble": preamble,
        })
    } else {
        let tool_input = payload.get("tool_input");
        let question = format_questions(tool_input);
        // Forward the raw `questions` array too (header/options/multiSelect) so
        // the webui can render the interactive form live, not just the
        // flattened `question` text. Falls back to text alone if the
        // payload shape is unexpected.
        let questions = tool_input.and_then(|t| t.get("questions")).cloned();
        // The assistant prose preceding the question lives in the transcript as
        // its own earlier `type:"assistant"` text line (Claude writes one line
        // per content block); `transcript_path` is handed to us on stdin. Read
        // it so the live question card shows its context instead of being
        // answered blind. Without it the preamble would arrive up to
        // ~2s later over the daemon's transcript poll as a detached bubble.
        let preamble =
            payload.get("transcript_path").and_then(Value::as_str).and_then(read_preamble);
        json!({
            "kind": "ask",
            "session_id": session_id,
            "question": question,
            "questions": questions,
            "preamble": preamble,
        })
    };

    report(sock, "ask-hook", &line);

    // Whip mode: deny the tool so the form never renders. We forward the
    // question above purely for UI visibility, then return a `deny` decision
    // that Claude Code surfaces back to the model as the tool result.
    if deny && event != "post" && tool_name != "ExitPlanMode" {
        let decision = deny_decision(
            "Whip mode (🐎): AskUserQuestion is disabled. Do not ask the user to choose, confirm, \
             or review — decide using your best judgment and keep working. Only stop when the task \
             is genuinely complete or you hit a concrete blocker you cannot resolve yourself.",
        );
        println!("{decision}");
    }
    Ok(())
}

fn deny_decision(reason: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        },
    })
}

/// Report a finished turn to the daemon.
///
/// The `Stop` hook is the only authoritative turn-end signal a claude session
/// has — every other path (transcript tail, quiet window) is inference. Failures
/// are logged and swallowed: the turn ends regardless of whether the daemon
/// heard about it.
pub fn report_turn_end(sock: &Path, session_id: &str) {
    report(sock, "stop-hook", &json!({ "kind": "turn_end", "session_id": session_id }));
}

/// The hook canary: proves to the daemon that this worker loaded cctui's
/// `--settings` hooks.
pub fn report_session_start(sock: &Path, session_id: &str) {
    let cctui = std::env::var(crate::preview::SESSION_ID_VAR).unwrap_or_default();
    report(sock, "start-hook", &session_start_line(session_id, &cctui));
}

/// The daemon may simply be down, which is not fatal for the user.
fn report(sock: &Path, hook: &str, line: &Value) {
    if let Err(err) = send(sock, &line.to_string()) {
        eprintln!("cctui-daemon {hook}: could not reach daemon at {}: {err}", sock.display());
    }
}

fn session_start_line(session_id: &str, cctui_session: &str) -> Value {
    json!({ "kind": "session_start", "session_id": session_id, "cctui_session": cctui_session })
}

/// Whether the bidirectional permission hook should defer (return no decision,
/// letting Claude Code's normal flow proceed) instead of parking for a human
/// decision over the daemon socket.
///
/// Three cases defer:
/// - `AskUserQuestion` — answered via its own pre/post hook + the reply path,
///   never as a tool permission.
/// - `permission_mode == "bypassPermissions"` (yolo) — the user has explicitly
///   opted out of every prompt. Claude Code still fires `PreToolUse` hooks in this
///   mode, so without this guard the hook would park every tool for a human
///   decision and resurrect a permission prompt for every action, defeating
///   bypass mode.
/// - `permission_mode == "auto"` — Claude Code's classifier decides; parking
///   first would turn auto mode into asking a human.
///
/// Only `default`/`acceptEdits`/`plan` modes — where a prompt would otherwise
/// render — use the hook.
fn perm_hook_defers(payload: &Value, tool: &str) -> bool {
    if tool == "AskUserQuestion" {
        return true;
    }
    matches!(
        payload.get("permission_mode").and_then(Value::as_str),
        Some("bypassPermissions" | "auto")
    )
}

/// `EnterPlanMode` deny decision. Approving a plan switches the
/// session to whichever mode the approval selects and never restores
/// `bypassPermissions`; the default Bg control socket has no in-place
/// set-permission-mode op, so a yolo/whip worker that enters plan mode silently
/// and unrecoverably drops out of bypass and wedges on prompts. Returns a `deny`
/// only while the live payload `permission_mode` is `bypassPermissions`;
/// otherwise `None` (defer, print nothing) so plan mode works normally in every
/// prompting mode. `whip` only picks the posture label in the reason.
fn enter_plan_mode_decision(payload: &Value, whip: bool) -> Option<Value> {
    if payload.get("permission_mode").and_then(Value::as_str) != Some("bypassPermissions") {
        return None;
    }
    let posture = if whip { "Whip" } else { "Yolo" };
    Some(deny_decision(&format!(
        "{posture} mode: plan mode is disabled because approving a plan would drop the session \
         out of bypassPermissions with no way to restore it in place. Proceed and do the work \
         directly."
    )))
}

/// Refuse an `Agent` call asking for `isolation: "worktree"`; every other
/// subagent call defers.
fn worktree_isolation_decision(payload: &Value) -> Option<Value> {
    let isolation =
        payload.get("tool_input").and_then(|t| t.get("isolation")).and_then(Value::as_str)?;
    (isolation == "worktree").then(|| {
        deny_decision(
            "This account's settings deny worktrees: drop `isolation` and run the subagent in the \
             shared checkout.",
        )
    })
}

/// Refuse a `Bash` call in `bypassPermissions` whose `rm`/`rmdir` would trip
/// Claude Code's `dangerousRemoval` check. That check is bypass-immune, so it
/// renders a prompt even in yolo/whip, where nothing answers it and the worker
/// parks. Denying instead hands the agent a rewrite it can retry immediately.
/// `None` (defer) for every other command and every other mode.
fn bypass_rm_decision(payload: &Value, tool: &str) -> Option<Value> {
    if tool != "Bash" {
        return None;
    }
    if payload.get("permission_mode").and_then(Value::as_str) != Some("bypassPermissions") {
        return None;
    }
    let command =
        payload.get("tool_input").and_then(|t| t.get("command")).and_then(Value::as_str)?;
    let found = dangerous_removal(command, payload.get("cwd").and_then(Value::as_str))?;
    Some(deny_decision(&format!(
        "Refused: this rm targets {} (`{}`), which trips Claude Code's bypass-immune \
         dangerousRemoval check — it cannot be auto-approved and would park this session on a \
         prompt nobody can answer.\nRewrite it with an explicit, literal target — e.g. \
         `find \"$D\" -maxdepth 1 -name '*.json' -delete` or `rm -f -- \"${{D:?}}\"/*.json` — and \
         retry.",
        found.risk.description(),
        found.target,
    )))
}

/// Handle the `perm` (`PreToolUse` permission) hook event: send a
/// `perm-request` line to the daemon and block reading the decision back on the
/// same connection. An `allow` or `deny` is printed verbatim so Claude Code
/// applies it. A `defer`, an empty reply, or any error prints nothing (exit 0)
/// and the normal permission flow continues, where the keystroke fallback can
/// still answer.
fn run_perm(sock: &Path, session_id: &str, payload: &Value) {
    let tool = payload.get("tool_name").and_then(Value::as_str).unwrap_or_default();
    if let Some(decision) = bypass_rm_decision(payload, tool) {
        println!("{decision}");
        return;
    }
    if perm_hook_defers(payload, tool) {
        return;
    }
    // Made once, so that a daemon that restarts meanwhile knows the question again.
    let hook_id = uuid::Uuid::new_v4().to_string();
    let request = json!({
        "kind": "perm-request",
        "session_id": session_id,
        "hook_id": hook_id,
        "tool": tool,
        "input": payload.get("tool_input").cloned().unwrap_or(Value::Null),
    });
    match request_decision(sock, &request.to_string()) {
        Ok(Some(decision)) => {
            // Only emit a concrete allow/deny; a `defer` (or anything else)
            // means "let the normal flow run", so print nothing.
            let kind = decision
                .get("hookSpecificOutput")
                .and_then(|o| o.get("permissionDecision"))
                .and_then(Value::as_str)
                .unwrap_or("defer");
            if kind == "allow" || kind == "deny" {
                println!("{decision}");
            }
        }
        Ok(None) => {} // daemon deferred / closed without a decision
        Err(err) => {
            eprintln!("cctui-daemon ask-hook: perm decision unavailable: {err}");
        }
    }
}

/// Handle a `PermissionRequest` hook. It fires only when Claude Code shows its dialog, in any mode,
/// so no mode is skipped. Without an answer it prints nothing and the dialog stays.
fn run_perm_ask(sock: &Path, session_id: &str, payload: &Value) {
    let request = json!({
        "kind": "perm-request",
        "dialog": true,
        "session_id": session_id,
        "hook_id": uuid::Uuid::new_v4().to_string(),
        "tool": payload.get("tool_name").and_then(Value::as_str).unwrap_or_default(),
        "input": payload.get("tool_input").cloned().unwrap_or(Value::Null),
    });
    match request_decision(sock, &request.to_string()) {
        Ok(decision) => {
            if let Some(decision) = decision.filter(answers_dialog) {
                println!("{decision}");
            }
        }
        Err(err) => eprintln!("cctui-daemon ask-hook: perm decision unavailable: {err}"),
    }
}

/// A daemon older than this hook answers in the `PreToolUse` format.
fn answers_dialog(decision: &Value) -> bool {
    decision.pointer("/hookSpecificOutput/hookEventName").and_then(Value::as_str)
        == Some("PermissionRequest")
}

/// How long a permission question waits for a daemon that is away: up to four seconds at an update,
/// six after a crash.
const DAEMON_AWAY: Duration = Duration::from_secs(20);
/// How often it is asked again of a daemon that hangs up at once.
const ASK_AGAIN: usize = 3;
/// A daemon that held the question this long was replaced meanwhile, it did not hang up at once.
const HELD: Duration = Duration::from_secs(10);

/// Ask the daemon, and ask again under the same id when it went away without a word. The dialog
/// that takes over from this hook is not reported by every worker, so nobody might see it.
fn request_decision(sock: &Path, line: &str) -> std::io::Result<Option<Value>> {
    ask_until_answered(sock, line, DAEMON_AWAY, HELD)
}

/// Says that a question waited for the daemon of `sock` in vain, so that the next one does not. The
/// daemon removes it when it listens again.
pub(crate) fn stopped_mark(sock: &Path) -> std::path::PathBuf {
    let mut name = sock.as_os_str().to_owned();
    name.push(".stopped");
    name.into()
}

fn ask_until_answered(
    sock: &Path,
    line: &str,
    away: Duration,
    held: Duration,
) -> std::io::Result<Option<Value>> {
    let mut lost = Instant::now();
    let mut asked = 0;
    let stopped = stopped_mark(sock);
    loop {
        let sent = Instant::now();
        let result = ask_once(sock, line);
        if sent.elapsed() >= held {
            asked = 0;
        }
        match &result {
            Ok(answer) if !answer.trim().is_empty() => {
                return Ok(serde_json::from_str(answer.trim()).ok());
            }
            Ok(_) if asked < ASK_AGAIN => {
                asked += 1;
                lost = Instant::now();
            }
            Err(err) if err.kind() != std::io::ErrorKind::PermissionDenied && !stopped.exists() => {
                if lost.elapsed() >= away {
                    let _ = std::fs::write(&stopped, "");
                    return result.map(|_| None);
                }
            }
            _ => return result.map(|_| None),
        }
        std::thread::sleep(Duration::from_millis(500).min(away));
    }
}

/// Send `line` to the daemon and block reading a single newline-delimited JSON
/// decision back on the same connection. Empty when the daemon closes without one. The read has no
/// explicit timeout: the daemon bounds its own wait and always writes a
/// decision (`defer` on its timeout) before the hook's configured `timeout`.
fn ask_once(sock: &Path, line: &str) -> std::io::Result<String> {
    let mut stream = send(sock, line)?;
    let mut buf = String::new();
    // A daemon that dies resets the connection: the same as closing it without a word.
    match stream.read_to_string(&mut buf) {
        Err(err) if err.kind() != std::io::ErrorKind::ConnectionReset => Err(err),
        _ => Ok(buf),
    }
}

/// Fallback for a missing/truncated `tool_input.plan`: read the most
/// recently modified plan markdown Claude Code wrote under `~/.claude/plans`.
/// The plan-file naming is slug-based and not exposed in the hook payload, so
/// rather than guessing a slug we take the newest `*.md` — in practice the plan
/// being presented is the one just written. `None` if the directory is absent
/// or empty.
fn read_latest_plan_file() -> Option<String> {
    let dir = dirs::home_dir()?.join(".claude").join("plans");
    let newest = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("md"))
        .filter_map(|e| {
            let mtime = e.metadata().ok()?.modified().ok()?;
            Some((mtime, e.path()))
        })
        .max_by_key(|(mtime, _)| *mtime)
        .map(|(_, path)| path)?;
    let body = std::fs::read_to_string(newest).ok()?;
    if body.trim().is_empty() { None } else { Some(body) }
}

/// Read the assistant prose preceding the pending question from the transcript
/// at `path`.
///
/// Claude Code's transcript writer drains to disk on a 100ms timer
/// (`FLUSH_INTERVAL_MS`) independent of the turn loop, and writes one line per
/// content block — so the preamble `text` line lands ~100ms after it streams,
/// ~1s before the `tool_use` line that triggers this `PreToolUse` hook. We pause
/// briefly first to clear that sub-flush window (the hook can fire just before
/// the text line is drained), then scan the file. `None` on any read error or
/// when the model called the tool with no preceding text.
fn read_preamble(path: &str) -> Option<String> {
    // Let the preamble text line drain (FLUSH_INTERVAL_MS = 100). Cheap
    // insurance against the rare case where the hook beats the flush; the
    // delay is invisible next to the question card itself.
    std::thread::sleep(Duration::from_millis(120));
    let body = std::fs::read_to_string(path).ok()?;
    scan_preamble(&body)
}

/// Scan transcript `body` (newline-delimited JSON) backward for the assistant
/// prose of the current turn: the most recent `type:"assistant"` line carrying
/// a `{type:"text"}` block. Thinking-only and `tool_use`-only assistant lines
/// (the `AskUserQuestion` call itself) are skipped; a `type:"user"` line is a
/// turn boundary, so we stop there rather than grab text from an earlier turn.
fn scan_preamble(body: &str) -> Option<String> {
    for line in body.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            // A user / tool_result line is the turn boundary — if we reach it
            // before any assistant text, the tool was called with no preamble.
            Some("user") => return None,
            Some("assistant") => {
                let text = text_blocks(&v);
                if !text.trim().is_empty() {
                    return Some(text);
                }
                // thinking-only / tool_use-only line: same turn, keep scanning.
            }
            _ => {} // summaries, attachments, etc. — skip, not a boundary.
        }
    }
    None
}

/// The text blocks of one transcript line's message, joined; empty without any.
pub(crate) fn text_blocks(line: &Value) -> String {
    let blocks = line.get("message").and_then(|m| m.get("content")).and_then(Value::as_array);
    blocks
        .into_iter()
        .flatten()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render `tool_input.questions` into a readable plain-text prompt: each
/// question's header + text, then its options as bullet lines. This is the
/// show-only carrier for the existing `AskQuestion` event; a structured,
/// answer-from-webui form is a follow-up.
fn format_questions(tool_input: Option<&Value>) -> String {
    let Some(questions) = tool_input.and_then(|t| t.get("questions")).and_then(Value::as_array)
    else {
        return String::new();
    };
    let mut out = String::new();
    for q in questions {
        let header = q.get("header").and_then(Value::as_str).unwrap_or_default();
        let text = q.get("question").and_then(Value::as_str).unwrap_or_default();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if header.is_empty() {
            out.push_str(text);
        } else {
            let _ = write!(out, "{header}: {text}");
        }
        if let Some(options) = q.get("options").and_then(Value::as_array) {
            for opt in options {
                let label = opt.get("label").and_then(Value::as_str).unwrap_or_default();
                if label.is_empty() {
                    continue;
                }
                let desc = opt.get("description").and_then(Value::as_str).unwrap_or_default();
                if desc.is_empty() {
                    let _ = write!(out, "\n  • {label}");
                } else {
                    let _ = write!(out, "\n  • {label} — {desc}");
                }
            }
        }
    }
    out
}

/// Connect to the daemon socket and write one newline-delimited JSON line.
/// A connect timeout keeps the hook from ever hanging the agent's turn.
fn send(sock: &Path, line: &str) -> std::io::Result<UnixStream> {
    let mut stream = connect_trusted(sock)?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    Ok(stream)
}

fn check_owner(what: &str, owner: u32, own: u32) -> std::io::Result<()> {
    if owner == own {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{what} belongs to uid {owner}, not {own}; refusing"),
        ))
    }
}

/// Connect only to a daemon running as our own uid: the socket file must be
/// ours and, where the kernel reports it, so must the listening peer.
fn connect_trusted(sock: &Path) -> std::io::Result<UnixStream> {
    use std::os::unix::fs::MetadataExt;
    let own = rustix::process::getuid().as_raw();
    check_owner("daemon socket", std::fs::symlink_metadata(sock)?.uid(), own)?;
    let stream = UnixStream::connect(sock)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let cred = rustix::net::sockopt::socket_peercred(&stream)?;
        check_owner("daemon socket peer", cred.uid.as_raw(), own)?;
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_uid_is_refused() {
        check_owner("peer", 1000, 1000).unwrap();
        let err = check_owner("peer", 0, 1000).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn own_daemon_socket_is_trusted_and_missing_one_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("d.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || listener.accept().map(|_| ()));
        connect_trusted(&path).expect("own-uid socket and peer are trusted");
        handle.join().unwrap().unwrap();
        assert!(connect_trusted(&tmp.path().join("missing.sock")).is_err());
    }

    #[test]
    fn session_start_line_carries_both_session_ids() {
        let v = session_start_line("claude-1", "local-1");
        assert_eq!(v["kind"], "session_start");
        assert_eq!(v["session_id"], "claude-1");
        assert_eq!(v["cctui_session"], "local-1");
    }

    #[test]
    fn report_turn_end_sends_one_turn_end_line() {
        use std::io::BufRead as _;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("d.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stream).read_line(&mut line).unwrap();
            line
        });
        report_turn_end(&path, "sess-1");
        let line = handle.join().unwrap();
        let v: Value = serde_json::from_str(line.trim()).expect("one JSON line");
        assert_eq!(v["kind"], "turn_end");
        assert_eq!(v["session_id"], "sess-1");
    }

    #[test]
    fn formats_question_with_options() {
        let ti = json!({
            "questions": [{
                "header": "Scope",
                "question": "How should we handle it?",
                "options": [
                    {"label": "Show-only", "description": "minimal"},
                    {"label": "Full form"}
                ]
            }]
        });
        let s = format_questions(Some(&ti));
        assert!(s.contains("Scope: How should we handle it?"));
        assert!(s.contains("• Show-only — minimal"));
        assert!(s.contains("• Full form"));
    }

    #[test]
    fn formats_multiple_questions() {
        let ti = json!({
            "questions": [
                {"question": "First?"},
                {"question": "Second?"}
            ]
        });
        let s = format_questions(Some(&ti));
        assert!(s.contains("First?"));
        assert!(s.contains("Second?"));
        assert!(s.contains("\n\n"));
    }

    #[test]
    fn missing_questions_yields_empty() {
        assert_eq!(format_questions(None), "");
        assert_eq!(format_questions(Some(&json!({}))), "");
    }

    #[test]
    fn scan_preamble_finds_text_before_tool_use() {
        // the AskUserQuestion tool_use lands on its own line, preceded
        // by the assistant's text line in the same turn. Scanning backward must
        // skip the tool_use line and return the preceding prose.
        let body = concat!(
            r#"{"type":"user","message":{"content":"go"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Here is my analysis."}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"AskUserQuestion","input":{}}]}}"#,
            "\n",
        );
        assert_eq!(scan_preamble(body).as_deref(), Some("Here is my analysis."));
    }

    #[test]
    fn scan_preamble_skips_thinking_only_lines() {
        let body = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"the recommendation"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hmm"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"AskUserQuestion"}]}}"#,
            "\n",
        );
        assert_eq!(scan_preamble(body).as_deref(), Some("the recommendation"));
    }

    #[test]
    fn scan_preamble_stops_at_turn_boundary() {
        // The tool was called right after a tool_result/user line with no
        // preamble — must not reach back into the previous turn's text.
        let body = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"old turn text"}]}}"#,
            "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"AskUserQuestion"}]}}"#,
            "\n",
        );
        assert_eq!(scan_preamble(body), None);
    }

    #[test]
    fn scan_preamble_empty_or_garbage_is_none() {
        assert_eq!(scan_preamble(""), None);
        assert_eq!(scan_preamble("not json\n{also not\n"), None);
    }

    /// A daemon on `sock` that takes one question per answer; without one it hangs up.
    fn daemon(
        sock: std::path::PathBuf,
        answers: Vec<Option<&'static str>>,
    ) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            let mut heard = Vec::new();
            for answer in answers {
                let _ = std::fs::remove_file(&sock);
                let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(&stream), &mut line)
                    .unwrap();
                heard.push(line.trim().to_owned());
                if let Some(answer) = answer {
                    (&stream).write_all(answer.as_bytes()).unwrap();
                }
            }
            heard
        })
    }

    #[test]
    fn a_question_outlives_a_daemon_that_goes_away() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("d.sock");
        let secs = Duration::from_secs;
        let ask = |away, held| ask_until_answered(&sock, "q", away, held);
        let server = daemon(sock.clone(), vec![None, None, Some("{\"a\":1}\n")]);
        assert_eq!(ask(secs(5), secs(60)).unwrap(), Some(json!({ "a": 1 })));
        assert_eq!(server.join().unwrap(), ["q", "q", "q"], "the same question each time");

        let mut restarts = vec![None; ASK_AGAIN + 2];
        restarts.push(Some("{\"a\":1}\n"));
        let server = daemon(sock.clone(), restarts);
        assert_eq!(ask(secs(5), Duration::ZERO).unwrap(), Some(json!({ "a": 1 })), "each held it");
        server.join().unwrap();
        std::fs::remove_file(&sock).unwrap();
        assert!(ask(Duration::from_millis(50), secs(60)).is_err(), "nobody came back");
    }

    #[test]
    fn only_the_first_question_waits_for_a_daemon_that_is_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("d.sock");
        let took = || {
            let start = Instant::now();
            ask_until_answered(&sock, "q", Duration::from_secs(1), Duration::from_mins(1))
                .unwrap_err();
            start.elapsed()
        };
        assert!(took() >= Duration::from_secs(1));
        assert!(took() + took() < Duration::from_millis(200));
        std::fs::remove_file(stopped_mark(&sock)).unwrap();
        assert!(took() >= Duration::from_secs(1), "it had been back in between");
    }

    #[test]
    fn a_daemon_that_keeps_hanging_up_is_not_asked_for_ever() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("d.sock");
        let server = daemon(sock.clone(), vec![None; ASK_AGAIN + 1]);
        let answer = ask_until_answered(&sock, "q", Duration::from_secs(5), Duration::from_mins(1));
        assert_eq!(answer.unwrap(), None);
        assert_eq!(server.join().unwrap().len(), ASK_AGAIN + 1);
    }

    #[test]
    fn perm_hook_defers_in_bypass_mode() {
        // yolo (bypassPermissions) must never park a tool for a human
        // decision — Claude still fires PreToolUse hooks but the user opted out
        // of every prompt.
        let bypass = json!({"permission_mode": "bypassPermissions"});
        assert!(perm_hook_defers(&bypass, "Bash"));
        assert!(perm_hook_defers(&bypass, "Edit"));
        assert!(perm_hook_defers(&bypass, "Task"));
    }

    #[test]
    fn perm_hook_defers_to_the_auto_mode_classifier() {
        let auto = json!({"permission_mode": "auto"});
        for tool in ["Bash", "Edit", "Write", "WebFetch", "Task"] {
            assert!(perm_hook_defers(&auto, tool), "{tool}");
        }
    }

    #[test]
    fn perm_hook_parks_in_default_modes() {
        // default/acceptEdits/plan (and a missing field) still go through the
        // bidirectional hook so the prompt surfaces in the webui.
        assert!(!perm_hook_defers(&json!({"permission_mode": "default"}), "Bash"));
        assert!(!perm_hook_defers(&json!({"permission_mode": "acceptEdits"}), "Bash"));
        assert!(!perm_hook_defers(&json!({"permission_mode": "plan"}), "Bash"));
        assert!(!perm_hook_defers(&json!({}), "Bash"));
    }

    #[test]
    fn perm_hook_always_defers_ask_user_question() {
        // AskUserQuestion is never a tool permission, in any mode.
        assert!(perm_hook_defers(&json!({"permission_mode": "default"}), "AskUserQuestion"));
        assert!(perm_hook_defers(&json!({}), "AskUserQuestion"));
    }

    fn bash_payload(mode: &str, command: &str) -> Value {
        json!({
            "session_id": "c4f46329-163c-4faf-a72a-6e49168d1b88",
            "transcript_path": "/home/dorsk/.claude/projects/repo/c4f46329.jsonl",
            "cwd": "/home/dorsk/Documents/repo",
            "permission_mode": mode,
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": command, "description": "clean cache"},
        })
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn bypass_denies_dangerous_rm_with_guidance() {
        let payload = bash_payload(
            "bypassPermissions",
            "D=~/.claude/artifacts/win; mkdir -p $D; rm -f $D/*.json",
        );
        let decision = bypass_rm_decision(&payload, "Bash").expect("deny");
        let out = &decision["hookSpecificOutput"];
        assert_eq!(out["hookEventName"], "PreToolUse");
        assert_eq!(out["permissionDecision"], "deny");
        let reason = out["permissionDecisionReason"].as_str().unwrap();
        assert!(reason.contains("$D/*.json"), "{reason}");
        assert!(reason.contains("dangerousRemoval"), "{reason}");
        assert!(reason.contains("-name '*.json' -delete"), "{reason}");
        assert!(reason.contains("${D:?}"), "{reason}");
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn bypass_defers_ordinary_commands() {
        let payload = bash_payload("bypassPermissions", "cargo test -p cctui-daemon");
        assert!(bypass_rm_decision(&payload, "Bash").is_none());
        assert!(perm_hook_defers(&payload, "Bash"));

        let safe = bash_payload("bypassPermissions", r#"rm -f -- "${D:?}"/*.json"#);
        assert!(bypass_rm_decision(&safe, "Bash").is_none());
        assert!(perm_hook_defers(&safe, "Bash"));
    }

    #[test]
    fn dangerous_rm_outside_bypass_is_unchanged() {
        for mode in ["default", "acceptEdits", "plan"] {
            let payload = bash_payload(mode, "rm -rf $D");
            assert!(bypass_rm_decision(&payload, "Bash").is_none(), "{mode}");
            assert!(!perm_hook_defers(&payload, "Bash"), "{mode}");
        }
    }

    #[test]
    fn non_bash_tools_are_never_rm_denied() {
        let mut payload = bash_payload("bypassPermissions", "rm -rf $D");
        payload["tool_name"] = json!("Edit");
        assert!(bypass_rm_decision(&payload, "Edit").is_none());
    }

    #[test]
    fn enter_plan_mode_denies_only_in_bypass() {
        let bypass = json!({"tool_name": "EnterPlanMode", "permission_mode": "bypassPermissions"});
        let decision = enter_plan_mode_decision(&bypass, false).expect("deny in bypass");
        let out = &decision["hookSpecificOutput"];
        assert_eq!(out["hookEventName"], "PreToolUse");
        assert_eq!(out["permissionDecision"], "deny");
        assert!(
            out["permissionDecisionReason"].as_str().unwrap().starts_with("Yolo mode:"),
            "yolo posture label"
        );

        let whip = enter_plan_mode_decision(&bypass, true).expect("deny in bypass");
        assert!(
            whip["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .starts_with("Whip mode:"),
            "whip posture label"
        );
    }

    #[test]
    fn enter_plan_mode_defers_in_prompting_modes() {
        for mode in ["default", "acceptEdits", "plan"] {
            let payload = json!({"tool_name": "EnterPlanMode", "permission_mode": mode});
            assert!(enter_plan_mode_decision(&payload, false).is_none(), "defer in {mode}");
            assert!(enter_plan_mode_decision(&payload, true).is_none(), "defer in {mode} (whip)");
        }
        assert!(enter_plan_mode_decision(&json!({"tool_name": "EnterPlanMode"}), true).is_none());
    }

    #[test]
    fn agent_with_worktree_isolation_is_denied_in_every_mode() {
        for mode in ["default", "acceptEdits", "plan", "bypassPermissions"] {
            let payload = json!({
                "tool_name": "Agent",
                "permission_mode": mode,
                "tool_input": {"prompt": "x", "isolation": "worktree"},
            });
            let decision = worktree_isolation_decision(&payload).expect("deny");
            let out = &decision["hookSpecificOutput"];
            assert_eq!(out["hookEventName"], "PreToolUse");
            assert_eq!(out["permissionDecision"], "deny", "{mode}");
            let reason = out["permissionDecisionReason"].as_str().unwrap();
            assert!(!reason.contains('\n') && reason.contains("isolation"), "{reason}");
        }
    }

    #[test]
    fn agent_without_worktree_isolation_defers() {
        for input in [
            json!({"prompt": "x"}),
            json!({"prompt": "x", "isolation": "remote"}),
            json!({"prompt": "x", "isolation": null}),
        ] {
            let payload = json!({"tool_name": "Agent", "tool_input": input});
            assert!(worktree_isolation_decision(&payload).is_none(), "{payload}");
        }
        assert!(worktree_isolation_decision(&json!({"tool_name": "Agent"})).is_none());
    }

    #[test]
    fn a_dialog_hook_repeats_only_an_answer_to_a_dialog() {
        let answer = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest"}});
        assert!(answers_dialog(&answer));
        for other in [
            Value::Null,
            json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "defer"}}),
        ] {
            assert!(!answers_dialog(&other), "{other}");
        }
    }
}
