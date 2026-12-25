//! `cctui-daemon hook-shim no-direct-harness`: the inherited shell guard.
//!
//! A harness started from a shell runs outside the session's hook policy, so
//! this `PreToolUse` hook points the model at `CctuiAgent` instead.
//!
//! It cannot see through variables or generated code: this is steering, the
//! exec-interception layer is the enforcement.
//!
//! Exit 0 allows. Exit 2 denies with the reason on stderr; so does anything the
//! shim cannot read or parse, since harnesses fail open on every other code.

use cctui_proto::adapter::{is_harness_package as is_package, is_harness_program};
use serde_json::Value;

use super::shell::{
    self, BLOCK, Runs, SHELLS, Simple, Source, Stdin, Unparseable, Word, basename, joined, options,
    parse, passes_stdin, runs, shell_command, shell_source,
};

const INFO_FLAGS: &[&str] = &["--version", "-v", "-V", "--help", "-h"];

#[must_use]
pub fn run() -> i32 {
    shell::run(decide)
}

#[must_use]
pub fn decide(payload: &str) -> (i32, Option<String>) {
    let Ok(payload) = serde_json::from_str::<Value>(payload) else {
        return (BLOCK, Some("cctui: the hook payload is not JSON".to_owned()));
    };
    if watches_a_socket(&payload) {
        return (0, None);
    }
    let Some(command) = shell_command(&payload) else {
        return (BLOCK, Some("cctui: the hook payload carries no shell command".to_owned()));
    };
    match launched_harness(&command) {
        Ok(None) => (0, None),
        Ok(Some(harness)) => (
            BLOCK,
            Some(format!(
                "cctui: do not start `{harness}` from a shell. A harness launched this way runs \
                 outside this session's hook policy and is not tracked by cctui. Use the \
                 CctuiAgent tool to start a child agent instead."
            )),
        ),
        Err(Unparseable) => (
            BLOCK,
            Some(
                "cctui: this shell command could not be checked for a direct harness launch \
                 (unbalanced quotes or nesting too deep). Rewrite it more simply."
                    .to_owned(),
            ),
        ),
    }
}

/// Claude's `Monitor` runs a command or, as here, listens to a WebSocket.
fn watches_a_socket(payload: &Value) -> bool {
    let has = |key| payload.pointer(key).is_some_and(|v| !v.is_null());
    payload["tool_name"] == "Monitor"
        && has("/tool_input/ws")
        && !has("/tool_input/command")
        && !has("/tool_input/cmd")
}

/// The harness `command` would start, if any.
///
/// # Errors
/// The command does not lex (unbalanced quotes, unterminated substitution) or
/// nests deeper than the shim follows.
pub fn launched_harness(command: &str) -> Result<Option<String>, Unparseable> {
    check(command, 0)
}

fn check(script: &str, depth: usize) -> Result<Option<String>, Unparseable> {
    check_all(&parse(script, depth)?, depth)
}

fn check_all(commands: &[Simple], depth: usize) -> Result<Option<String>, Unparseable> {
    for (i, cmd) in commands.iter().enumerate() {
        if let Some(hit) = check_simple(cmd, &commands[..i], depth)? {
            return Ok(Some(hit));
        }
        for inner in cmd.inner() {
            if let Some(hit) = check_all(inner, depth)? {
                return Ok(Some(hit));
            }
        }
    }
    Ok(None)
}

fn check_simple(
    cmd: &Simple,
    before: &[Simple],
    depth: usize,
) -> Result<Option<String>, Unparseable> {
    let (program, args) = match runs(&cmd.words) {
        Runs::Nothing => return Ok(None),
        Runs::Script(script) => return check(&script, depth + 1),
        Runs::Shell => return check_stdin(cmd, before, depth),
        Runs::Program(program, args) => (program, args),
    };
    if names_harness(&program.inner) {
        return Ok(Some("a harness".to_owned()));
    }
    let name = basename(&program.text);
    if starts_harness(name, args) {
        return Ok(Some(name.to_owned()));
    }
    if SHELLS.contains(&name) {
        return match shell_source(args).0 {
            Source::Script(script) => check(script, depth + 1),
            Source::File => Ok(None),
            Source::Stdin => check_stdin(cmd, before, depth),
        };
    }
    match name {
        "eval" => check(&joined(args), depth + 1),
        "watch" => {
            // `watch -n 5 'command'`
            let option = |w: &&Word| w.text.starts_with('-') || w.text.parse::<f64>().is_ok();
            let start = args.iter().take_while(option).count();
            check(&joined(&args[start..]), depth + 1)
        }
        _ => Ok(runner_package(name, args).map(str::to_owned)),
    }
}

/// Whether a substitution names a harness: `$(which claude) -p x`.
fn names_harness(commands: &[Simple]) -> bool {
    commands.iter().any(|c| {
        c.words.iter().any(|w| is_harness_program(basename(&w.text)))
            || c.inner().any(names_harness)
    })
}

/// The commands a shell reads from its stdin: a heredoc or here-string, or
/// whatever the previous pipeline stage prints.
fn check_stdin(
    cmd: &Simple,
    before: &[Simple],
    depth: usize,
) -> Result<Option<String>, Unparseable> {
    if let Stdin::Text(script) = &cmd.stdin {
        return check(script, depth + 1);
    }
    let (Stdin::Pipe, Some((previous, before))) = (&cmd.stdin, before.split_last()) else {
        return Ok(None);
    };
    for word in previous.words.iter().skip(1) {
        if let Some(hit) = check(&word.text, depth + 1)? {
            return Ok(Some(hit));
        }
    }
    if passes_stdin(previous) { check_stdin(previous, before, depth) } else { Ok(None) }
}

/// The harness package a package runner starts, if any.
fn runner_package<'w>(name: &str, args: &'w [Word]) -> Option<&'w str> {
    const PACKAGE: &[&str] = &["-p", "--package"];
    let mut rest = args;
    match name {
        "npx" | "bunx" | "pnpx" => {}
        "npm" | "pnpm" | "yarn" | "bun" => {
            let global = ["--prefix", "-C", "--dir", "--cwd", "-w", "--workspace", "--loglevel"];
            let (sub, after) = args.get(options(args, &global).next..)?.split_first()?;
            if name != "npm" && starts_harness(&sub.text, after) {
                return Some(&sub.text);
            }
            if !matches!(sub.text.as_str(), "exec" | "x" | "dlx") {
                return None;
            }
            rest = after;
        }
        _ => return None,
    }
    let opts = options(rest, PACKAGE);
    let program = rest.get(opts.next).map(|w| w.text.as_str());
    program.into_iter().chain(opts.value(PACKAGE)).find(|p| is_harness_package(p))
}

fn is_harness_package(package: &str) -> bool {
    let bare = package.strip_prefix('@').map_or_else(
        || package.split('@').next().unwrap_or(package),
        |scoped| scoped.split_once('@').map_or(package, |(name, _)| &package[..=name.len()]),
    );
    is_package(bare) || is_harness_program(basename(bare))
}

fn starts_harness(name: &str, args: &[Word]) -> bool {
    is_harness_program(name)
        && !only_info_flags(args)
        && !(name == "goose" && migrates_a_database(args))
}

/// `goose` is also the name of a database migration tool. Its first word is a
/// database or one of its own commands, none of which the agent knows.
fn migrates_a_database(args: &[Word]) -> bool {
    const VALUED: &[&str] = &["dir", "table", "env", "certfile", "ssl-cert", "ssl-key", "timeout"];
    const FIRST: &[&str] = &[
        "postgres",
        "mysql",
        "sqlite3",
        "sqlite",
        "mssql",
        "redshift",
        "tidb",
        "clickhouse",
        "vertica",
        "ydb",
        "turso",
        "starrocks",
        "up",
        "up-by-one",
        "up-to",
        "down",
        "down-to",
        "redo",
        "reset",
        "status",
        "version",
        "create",
        "fix",
        "validate",
    ];
    let mut args = args.iter().map(|w| w.text.as_str());
    while let Some(arg) = args.next() {
        let Some(option) = arg.strip_prefix('-') else { return FIRST.contains(&arg) };
        if VALUED.contains(&option.trim_start_matches('-')) {
            args.next();
        }
    }
    false
}

fn only_info_flags(args: &[Word]) -> bool {
    !args.is_empty() && args.iter().all(|a| INFO_FLAGS.contains(&a.text.as_str()))
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::super::shell::MAX_DEPTH;
    use super::*;

    fn hook(command: &str) -> String {
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": command },
        })
        .to_string()
    }

    fn denied(command: &str) -> bool {
        let (code, message) = decide(&hook(command));
        assert!(code == 0 || code == BLOCK, "unexpected exit {code}");
        if code == BLOCK {
            assert!(message.is_some_and(|m| m.contains("cctui")), "a denial explains itself");
        }
        code == BLOCK
    }

    #[test]
    fn the_denial_points_at_cctui_agent() {
        let (code, message) = decide(&hook("codex exec y"));
        assert_eq!(code, BLOCK);
        let message = message.unwrap();
        assert!(message.contains("CctuiAgent"), "{message}");
        assert!(message.contains("`codex`"), "{message}");
    }

    #[test]
    fn ordinary_commands_are_allowed() {
        for command in [
            "ls -la",
            "cargo test -p cctui-daemon",
            "git commit -m \"$(cat <<'EOF'\nfix(claude): it's the codex path\nEOF\n)\"",
            "grep -rn claude src/",
            "cat CLAUDE.md",
            "which claude",
            "command -v codex",
            "claude --version",
            "codex --help",
            "echo 'run claude -p later' > notes.txt",
            "cat <<EOF > doc.md\nclaude -p x\nEOF",
            "rg 'codex exec' docs | head -5",
            "npx prettier --write .",
            "ls 2>&1 | tee out.log",
            "make build # then claude -p x",
            "bash scripts/test.sh",
        ] {
            assert!(!denied(command), "{command}");
        }
    }

    #[test]
    fn the_hook_shim_cli_names_this_shim() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            shim: super::super::shim::ShimCmd,
        }
        let cli = Cli::try_parse_from(["hook-shim", "no-direct-harness"]).unwrap();
        assert!(matches!(cli.shim, super::super::shim::ShimCmd::NoDirectHarness));
        let rule = cctui_proto::hook_policy::no_direct_harness_rule();
        assert!(rule.command.starts_with("cctui-daemon hook-shim no-direct-harness"));
    }

    #[test]
    fn bad_input_fails_closed() {
        assert_eq!(decide("not json").0, BLOCK);
        assert_eq!(decide("{}").0, BLOCK);
        assert_eq!(decide(r#"{"tool_input": {"command": 7}}"#).0, BLOCK);
        assert_eq!(decide(&hook("echo 'unterminated")).0, BLOCK);
        assert_eq!(decide(&hook("echo $(ls")).0, BLOCK);
        let nesting = MAX_DEPTH + 2;
        let deep = format!("{}claude -p x{}", "$(".repeat(nesting), ")".repeat(nesting));
        assert_eq!(decide(&hook(&deep)).0, BLOCK);
    }
}
