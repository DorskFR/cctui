//! `cctui-daemon hook-shim apply-patch`: runs a Claude-shaped guard against a
//! Codex hook payload.
//!
//! Codex reports every file edit as one `apply_patch` call carrying the whole
//! `*** Begin Patch … *** End Patch` text. The shim splits that patch per file
//! and runs the guard once per file with the payload Claude Code would have
//! sent: `Add File` and `Delete File` become `Write` (`content` is empty for a
//! delete), `Update File` becomes `Edit` (`old_string` / `new_string` from the
//! hunks; a `Move to` also runs the guard on the destination). Any other
//! payload, a shell call say, reaches the guard unchanged.
//!
//! Codex fails open on a hook that exits 1, prints bad JSON or answers `ask`,
//! so the shim never does: its own failures exit 2, and a guard's `ask` is
//! forwarded as `deny`.

use std::io::{Read as _, Write as _};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

pub const BLOCK: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Tools {
    Edit,
    Write,
    Any,
}

impl Tools {
    #[must_use]
    pub const fn as_arg(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Any => "any",
        }
    }

    const fn keeps(self, op: &FileOp) -> bool {
        matches!(
            (self, op),
            (Self::Any, _)
                | (Self::Edit, FileOp::Update { .. })
                | (Self::Write, FileOp::Add { .. } | FileOp::Delete { .. })
        )
    }
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum ShimCmd {
    /// Split a Codex `apply_patch` payload into per-file Claude `Edit`/`Write`
    /// payloads and run `--run` through `sh -c` on each.
    ApplyPatch {
        #[arg(long, value_enum, default_value = "any")]
        tools: Tools,
        #[arg(long)]
        run: String,
    },
    /// Deny starting a harness directly from a shell command.
    NoDirectHarness,
    /// Deny a shell command that opens an interactive session.
    NoInteractiveShell,
    /// On Stop: run `--run` through `sh -c` and hold the agent while it fails,
    /// `--tries` times at most.
    RunChecks {
        #[arg(long)]
        run: String,
        #[arg(long, default_value_t = 3)]
        tries: u32,
        /// Below the hook's own timeout, or the harness kills the hook first.
        #[arg(long, default_value_t = 570)]
        limit_secs: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOp {
    Add { path: String, content: String },
    Delete { path: String },
    Update { path: String, move_to: Option<String>, old: String, new: String },
}

#[derive(Default)]
struct Hunks {
    old: Vec<String>,
    new: Vec<String>,
}

impl Hunks {
    fn take(&mut self, line: &str) -> Result<(), String> {
        if line.trim_end() == "*** End of File" {
            return Ok(());
        }
        if line.starts_with("@@") {
            if !self.old.is_empty() || !self.new.is_empty() {
                self.old.push(String::new());
                self.new.push(String::new());
            }
            return Ok(());
        }
        let mut chars = line.chars();
        match chars.next() {
            Some('-') => self.old.push(chars.as_str().to_owned()),
            Some('+') => self.new.push(chars.as_str().to_owned()),
            Some(' ') => {
                self.old.push(chars.as_str().to_owned());
                self.new.push(chars.as_str().to_owned());
            }
            None => {
                self.old.push(String::new());
                self.new.push(String::new());
            }
            Some(_) => return Err(format!("unexpected patch line: {line}")),
        }
        Ok(())
    }
}

enum Open {
    None,
    Add { path: String, lines: Vec<String> },
    Update { path: String, move_to: Option<String>, hunks: Hunks },
}

impl Open {
    fn close(self, ops: &mut Vec<FileOp>) {
        match self {
            Self::None => {}
            Self::Add { path, lines } => {
                let mut content = lines.join("\n");
                if !lines.is_empty() {
                    content.push('\n');
                }
                ops.push(FileOp::Add { path, content });
            }
            Self::Update { path, move_to, hunks } => ops.push(FileOp::Update {
                path,
                move_to,
                old: hunks.old.join("\n"),
                new: hunks.new.join("\n"),
            }),
        }
    }
}

/// Parse an `apply_patch` envelope into one operation per file, reading its
/// markers as Codex does: what it applies must be what the guard sees.
///
/// # Errors
/// A text that is not a well-formed patch: the caller blocks the call.
pub fn parse_patch(text: &str) -> Result<Vec<FileOp>, String> {
    let mut lines = text.lines().skip_while(|l| l.trim() != "*** Begin Patch");
    if lines.next().is_none() {
        return Err("no `*** Begin Patch` line".to_owned());
    }
    let lines: Vec<&str> = lines.collect();
    let last = lines.iter().rposition(|l| l.trim() == "*** End Patch");
    let mut ops = Vec::new();
    let mut open = Open::None;
    for (i, line) in lines.into_iter().enumerate() {
        // In an update a leading space makes any line context, a marker too,
        // but for the last line of the patch.
        let updates = matches!(open, Open::Update { .. }) && Some(i) != last;
        let marker = if updates { line.trim_end() } else { line.trim() };
        if marker == "*** End Patch" {
            open.close(&mut ops);
            return if ops.is_empty() { Err("empty patch".to_owned()) } else { Ok(ops) };
        }
        if let Some(path) = marker.strip_prefix("*** Add File: ") {
            std::mem::replace(&mut open, Open::Add { path: path.to_owned(), lines: Vec::new() })
                .close(&mut ops);
        } else if let Some(path) = marker.strip_prefix("*** Delete File: ") {
            std::mem::replace(&mut open, Open::None).close(&mut ops);
            ops.push(FileOp::Delete { path: path.to_owned() });
        } else if let Some(path) = marker.strip_prefix("*** Update File: ") {
            let next =
                Open::Update { path: path.to_owned(), move_to: None, hunks: Hunks::default() };
            std::mem::replace(&mut open, next).close(&mut ops);
        } else if let Some(dest) = marker.strip_prefix("*** Move to: ") {
            let Open::Update { move_to, .. } = &mut open else {
                return Err("`*** Move to` outside an `*** Update File`".to_owned());
            };
            *move_to = Some(dest.to_owned());
        } else {
            match &mut open {
                Open::Add { lines, .. } => match line.strip_prefix('+') {
                    Some(rest) => lines.push(rest.to_owned()),
                    None => return Err(format!("added file line without `+`: {line}")),
                },
                Open::Update { hunks, .. } => hunks.take(line)?,
                Open::None if marker.is_empty() => {}
                Open::None if ops.is_empty() && marker.starts_with("*** Environment ID: ") => {}
                Open::None => return Err(format!("line outside a file section: {line}")),
            }
        }
    }
    Err("no `*** End Patch` line".to_owned())
}

fn patch_text(payload: &Value) -> Option<&str> {
    let input = payload.get("tool_input")?;
    input
        .as_str()
        .or_else(|| input.get("command").and_then(Value::as_str))
        .or_else(|| input.get("input").and_then(Value::as_str))
        .or_else(|| input.get("patch").and_then(Value::as_str))
}

fn reshaped(payload: &Value, tool: &str, input: Value) -> Value {
    let mut out = payload.clone();
    out["tool_name"] = json!(tool);
    out["tool_input"] = input;
    out
}

/// The payloads the guard runs on. `None`: not an `apply_patch` call, run the
/// guard on the original payload.
///
/// # Errors
/// An `apply_patch` call whose patch does not parse.
pub fn claude_payloads(payload: &Value, tools: Tools) -> Result<Option<Vec<Value>>, String> {
    if payload.get("tool_name").and_then(Value::as_str) != Some("apply_patch") {
        return Ok(None);
    }
    let text = patch_text(payload).ok_or("apply_patch payload carries no patch text")?;
    let mut out = Vec::new();
    for op in parse_patch(text)?.iter().filter(|op| tools.keeps(op)) {
        match op {
            FileOp::Add { path, content } => out.push(reshaped(
                payload,
                "Write",
                json!({ "file_path": path, "content": content }),
            )),
            FileOp::Delete { path } => {
                out.push(reshaped(payload, "Write", json!({ "file_path": path, "content": "" })));
            }
            FileOp::Update { path, move_to, old, new } => {
                for file in std::iter::once(path).chain(move_to) {
                    out.push(reshaped(
                        payload,
                        "Edit",
                        json!({ "file_path": file, "old_string": old, "new_string": new }),
                    ));
                }
            }
        }
    }
    Ok(Some(out))
}

/// A guard's stdout with any `ask` decision turned into `deny`, and whether
/// it refuses: by `deny`, or by the older top-level `"decision": "block"`.
#[must_use]
pub fn deny_not_ask(stdout: &str) -> (String, bool) {
    let Ok(mut v) = serde_json::from_str::<Value>(stdout.trim()) else {
        return (stdout.to_owned(), false);
    };
    let blocks = v.get("decision").is_some_and(|d| d == "block");
    let Some(decision) = v.pointer_mut("/hookSpecificOutput/permissionDecision") else {
        return (stdout.to_owned(), blocks);
    };
    if *decision == "ask" {
        *decision = json!("deny");
        return (v.to_string(), true);
    }
    let denied = blocks || *decision == "deny";
    (stdout.to_owned(), denied)
}

/// What one guard run decided, ready to be written out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn blocked(reason: &str) -> Self {
        Self { code: BLOCK, stdout: String::new(), stderr: format!("cctui hook-shim: {reason}\n") }
    }

    const fn stops(&self, denied: bool) -> bool {
        self.code == BLOCK || denied
    }
}

fn run_guard(command: &str, payload: &Value) -> Outcome {
    let child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => return Outcome::blocked(&format!("cannot start the guard: {err}")),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    match child.wait_with_output() {
        Ok(out) => Outcome {
            code: out.status.code().unwrap_or(BLOCK),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Err(err) => Outcome::blocked(&format!("guard did not finish: {err}")),
    }
}

/// Run `guard` on every payload `stdin` reshapes into; stop at the first block.
#[must_use]
pub fn decide(stdin: &str, tools: Tools, guard: impl Fn(&Value) -> Outcome) -> Outcome {
    let payload: Value = match serde_json::from_str(stdin) {
        Ok(v) => v,
        Err(err) => return Outcome::blocked(&format!("hook payload is not JSON: {err}")),
    };
    let payloads = match claude_payloads(&payload, tools) {
        Ok(Some(payloads)) => payloads,
        Ok(None) => vec![payload],
        Err(err) => return Outcome::blocked(&format!("unreadable apply_patch: {err}")),
    };
    let mut last = Outcome { code: 0, stdout: String::new(), stderr: String::new() };
    for payload in &payloads {
        let mut out = guard(payload);
        let (stdout, denied) = deny_not_ask(&out.stdout);
        out.stdout = stdout;
        if out.stops(denied) {
            // Codex may ignore what a hook that failed prints.
            out.code = if out.code == BLOCK { BLOCK } else { 0 };
            return out;
        }
        if out.code != 0 || last.code == 0 {
            last = out;
        }
    }
    last
}

#[must_use]
pub fn run(cmd: &ShimCmd) -> i32 {
    let (tools, guard) = match cmd {
        ShimCmd::ApplyPatch { tools, run } => (tools, run),
        ShimCmd::NoDirectHarness => return super::no_direct_harness::run(),
        ShimCmd::NoInteractiveShell => return super::codex::interactive::run(),
        ShimCmd::RunChecks { run, tries, limit_secs } => {
            let limit = std::time::Duration::from_secs(*limit_secs);
            return super::run_checks::run(run, *tries, limit);
        }
    };
    let mut stdin = String::new();
    let out = match std::io::stdin().read_to_string(&mut stdin) {
        Ok(_) => decide(&stdin, *tools, |payload| run_guard(guard, payload)),
        Err(err) => Outcome::blocked(&format!("cannot read the hook payload: {err}")),
    };
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    out.code
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    fn apply_patch(patch: &str) -> Value {
        json!({
            "session_id": "s1",
            "hook_event_name": "PreToolUse",
            "cwd": "/w",
            "tool_name": "apply_patch",
            "tool_input": { "command": patch },
        })
    }

    /// Codex runs the call after an `ask`, so a shell rule that asks must refuse.
    #[test]
    fn a_shell_guard_that_asks_refuses() {
        let call = json!({ "tool_name": "Bash", "tool_input": { "command": "git push" } });
        let say = |decision: &str| {
            let answer = json!({ "hookSpecificOutput": { "permissionDecision": decision } });
            decide(&call.to_string(), Tools::Any, |p| {
                assert_eq!(p, &call);
                run_guard(&format!("cat >/dev/null; echo '{answer}'"), p)
            })
        };
        for (decision, told) in [("ask", "deny"), ("deny", "deny"), ("allow", "allow")] {
            let out = say(decision);
            let answer: Value = serde_json::from_str(&out.stdout).unwrap();
            assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], told, "{out:?}");
            assert_eq!(out.code, 0);
        }
    }

    #[test]
    fn a_real_guard_receives_the_claude_payload_on_stdin() {
        let patch = "*** Begin Patch\n*** Add File: /w/blocked.txt\n+x\n*** End Patch";
        let guard = r#"p=$(cat)
case "$p" in *'"tool_name":"Write"'*) ;; *) exit 0 ;; esac
case "$p" in *blocked.txt*) echo denied >&2; exit 2 ;; esac
exit 0"#;
        let out = decide(&apply_patch(patch).to_string(), Tools::Any, |p| run_guard(guard, p));
        assert_eq!(out.code, BLOCK, "{out:?}");
        assert_eq!(out.stderr, "denied\n");
    }
}
