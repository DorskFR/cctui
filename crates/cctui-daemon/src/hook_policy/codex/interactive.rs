//! `cctui-daemon hook-shim no-interactive-shell`: refuses interactive sessions.
//!
//! Codex's `write_stdin` into a `tty` session never fires `PreToolUse`.
//! `tool_input.tty: false` passes: Codex refuses stdin writes to those.
//! Steering only.
//!
//! Exit 2 denies; so does anything unreadable, as Codex fails open otherwise.

use serde_json::Value;

use crate::hook_policy::shell::{
    self, BLOCK, Runs, SHELLS, Simple, Source, Stdin, Unparseable, Word, basename, joined, parse,
    passes_stdin, runs, shell_command, shell_source,
};

/// Interactive whatever their arguments, short of one of their batch flags.
const FULL_SCREEN: &[(&str, &[&str])] = &[
    ("vi", &["-es", "-Es"]),
    ("vim", &["-es", "-Es"]),
    ("nvim", &["-es", "-Es", "--headless"]),
    ("view", &[]),
    ("vimdiff", &[]),
    ("emacs", &["--batch", "--script"]),
    ("nano", &[]),
    ("pico", &[]),
    ("less", &[]),
    ("more", &[]),
    ("most", &[]),
    ("man", &[]),
    ("top", &["-b"]),
    ("htop", &[]),
    ("tmux", &[]),
    ("screen", &[]),
    ("ssh", &[]),
    ("telnet", &[]),
    ("su", &[]),
    ("script", &[]),
    ("gdb", &["-batch", "--batch"]),
    ("lldb", &["--batch", "-b"]),
];
const CONTAINER_CLIS: &[&str] = &["docker", "podman", "nerdctl", "kubectl", "oc"];

#[derive(Clone, Copy)]
enum Operands {
    /// The first operand is a script to run.
    Run,
    /// A second operand is the input to run (`sqlite3 db 'select 1'`).
    Second,
    /// Operands name a target, never input (`psql mydb`).
    Target,
}

struct Repl {
    names: &'static [&'static str],
    batch: &'static [&'static str],
    interactive: &'static [&'static str],
    operands: Operands,
}

const INFO: &[&str] = &["-v", "-V", "--version", "-h", "--help"];

const REPLS: &[Repl] = &[
    Repl {
        names: &["node", "nodejs"],
        batch: &["-e", "--eval", "-p", "--print", "-c", "--check", "--test"],
        interactive: &["-i", "--interactive"],
        operands: Operands::Run,
    },
    Repl {
        names: &["deno", "bun"],
        batch: &["eval", "run", "test", "task", "install", "x", "add", "build", "fmt", "check"],
        interactive: &["repl"],
        operands: Operands::Run,
    },
    Repl {
        names: &["ruby", "perl", "irb", "pry", "tclsh", "wish", "expect", "guile", "racket"],
        batch: &["-e", "-E", "-c", "--eval", "-n", "-p"],
        interactive: &[],
        operands: Operands::Run,
    },
    Repl {
        names: &["lua", "luajit", "julia", "ipython", "bpython", "ghci", "ocaml", "R", "octave"],
        batch: &["-e", "--eval", "-c", "--vanilla", "--no-gui"],
        interactive: &["-i", "--interactive"],
        operands: Operands::Run,
    },
    Repl {
        names: &["php"],
        batch: &["-r", "-l", "-S", "-f", "-m", "-i"],
        interactive: &["-a", "--interactive"],
        operands: Operands::Run,
    },
    Repl {
        names: &["scala", "jshell", "erl", "iex", "sbcl", "clojure", "clj"],
        batch: &["-e", "--eval", "-noshell", "--script", "-M"],
        interactive: &[],
        operands: Operands::Run,
    },
    Repl {
        names: &["sqlite3", "duckdb"],
        batch: &["-cmd", "-init", "-c", "-batch"],
        interactive: &["-interactive"],
        operands: Operands::Second,
    },
    Repl {
        names: &[
            "psql",
            "mysql",
            "mariadb",
            "mongosh",
            "mongo",
            "redis-cli",
            "cqlsh",
            "clickhouse",
        ],
        batch: &["-c", "-e", "-f", "--command", "--execute", "--file", "--eval", "-x", "-l"],
        interactive: &[],
        operands: Operands::Target,
    },
];

const PYTHON: Repl =
    Repl { names: &[], batch: &["-c", "-m"], interactive: &["-i"], operands: Operands::Run };

#[must_use]
pub fn run() -> i32 {
    shell::run(decide)
}

#[must_use]
pub fn decide(payload: &str) -> (i32, Option<String>) {
    let Ok(payload) = serde_json::from_str::<Value>(payload) else {
        return (BLOCK, Some("cctui: the hook payload is not JSON".to_owned()));
    };
    if payload.pointer("/tool_input/tty") == Some(&Value::Bool(false)) {
        return (0, None);
    }
    let Some(command) = shell_command(&payload) else {
        return (BLOCK, Some("cctui: the hook payload carries no shell command".to_owned()));
    };
    match opened_session(&command) {
        Ok(None) => (0, None),
        Ok(Some(program)) => (
            BLOCK,
            Some(format!(
                "cctui: `{program}` opens an interactive session. Input typed into it later \
                 skips this session's hook policy, so interactive sessions are refused. Run the \
                 work non-interactively instead: a script file, `-c`/`-e`, a heredoc or a pipe, \
                 with `tty` off."
            )),
        ),
        Err(Unparseable) => (
            BLOCK,
            Some(
                "cctui: this shell command could not be checked for an interactive session \
                 (unbalanced quotes or nesting too deep). Rewrite it more simply."
                    .to_owned(),
            ),
        ),
    }
}

/// The interactive program `command` would open, if any.
///
/// # Errors
/// The command does not lex or nests deeper than the shim follows.
pub fn opened_session(command: &str) -> Result<Option<String>, Unparseable> {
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

/// Whether stdin comes from a pipe, a file or a heredoc, not the terminal,
/// also not through a `cat` that reads the terminal itself.
fn is_fed(cmd: &Simple, before: &[Simple]) -> bool {
    match (&cmd.stdin, before.split_last()) {
        (Stdin::Terminal, _) => false,
        (Stdin::Pipe, Some((previous, before))) if passes_stdin(previous) => {
            is_fed(previous, before)
        }
        _ => true,
    }
}

fn check_simple(
    cmd: &Simple,
    before: &[Simple],
    depth: usize,
) -> Result<Option<String>, Unparseable> {
    let fed = is_fed(cmd, before);
    let (program, args) = match runs(&cmd.words) {
        Runs::Nothing => return Ok(None),
        Runs::Script(script) => return check(&script, depth + 1),
        Runs::Shell => return Ok((!fed).then(|| "sudo -s".to_owned())),
        Runs::Program(program, args) => (program, args),
    };
    let name = basename(&program.text);
    if name == "eval" {
        return check(&joined(args), depth + 1);
    }
    if SHELLS.contains(&name) {
        return match shell_source(args) {
            (_, true) => Ok(Some(format!("{name} -i"))),
            (Source::Script(script), _) => check(script, depth + 1),
            (Source::File, _) => Ok(None),
            (Source::Stdin, _) => Ok((!fed).then(|| name.to_owned())),
        };
    }
    if let Some((_, batch)) = FULL_SCREEN.iter().find(|(n, _)| *n == name) {
        let batched = args.iter().any(|a| batch.contains(&a.text.as_str()));
        return Ok((!batched).then(|| name.to_owned()));
    }
    if CONTAINER_CLIS.contains(&name) {
        return Ok(container_attaches(args).then(|| format!("{name} -i")));
    }
    if let Some(repl) = REPLS.iter().find(|r| r.names.contains(&name)) {
        return Ok(repl_opens(repl, args, fed).then(|| name.to_owned()));
    }
    if is_python(name) {
        let set = &cmd.words[..cmd.words.len() - args.len()];
        let inspects = set
            .iter()
            .any(|w| w.text.strip_prefix("PYTHONINSPECT=").is_some_and(|value| !value.is_empty()));
        let args = python_flags(args);
        return Ok((inspects || repl_opens(&PYTHON, &args, fed)).then(|| name.to_owned()));
    }
    Ok(None)
}

/// Python's joined short flags one by one: `-qi` is `-q -i`, `-ic x` is
/// `-i -c x`. The rest of a flag that takes a value is the value.
fn python_flags(args: &[Word]) -> Vec<Word> {
    let mut out = Vec::new();
    for arg in args {
        let text = arg.text.as_str();
        if !text.starts_with('-') || text.starts_with("--") {
            out.push(Word { text: text.to_owned(), ..Word::default() });
            continue;
        }
        // Python's `-v` is verbose, not its version.
        for c in text.chars().skip(1).filter(|c| *c != 'v') {
            out.push(Word { text: format!("-{c}"), ..Word::default() });
            if "cmWXQ".contains(c) {
                break;
            }
        }
    }
    out
}

fn repl_opens(repl: &Repl, args: &[Word], fed: bool) -> bool {
    let mut operands = 0;
    for arg in args.iter().map(|w| w.text.as_str()) {
        let key = arg.split_once('=').map_or(arg, |(k, _)| k);
        if repl.interactive.contains(&key) {
            return true;
        }
        if repl.batch.contains(&key) || INFO.contains(&key) {
            return false;
        }
        if arg.starts_with('-') {
            continue;
        }
        operands += 1;
        match repl.operands {
            Operands::Run => return false,
            Operands::Second if operands >= 2 => return false,
            Operands::Second | Operands::Target => {}
        }
    }
    !fed
}

fn container_attaches(args: &[Word]) -> bool {
    args.iter().any(|a| {
        let a = a.text.as_str();
        matches!(a, "attach" | "--interactive" | "--stdin" | "--interactive=true" | "--stdin=true")
            || (a.len() > 1
                && a.starts_with('-')
                && !a.starts_with("--")
                && a[1..].chars().all(|c| c.is_ascii_alphabetic())
                && a.contains('i'))
    })
}

fn is_python(name: &str) -> bool {
    let rest = name.strip_prefix("python").or_else(|| name.strip_prefix("pypy"));
    rest.is_some_and(|r| r.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook_policy::shell::MAX_DEPTH;

    fn opens(command: &str) -> Option<String> {
        opened_session(command).unwrap_or_else(|_| panic!("unparseable: {command}"))
    }

    #[test]
    fn repls_without_a_script_are_refused() {
        for command in [
            "python3",
            "python",
            "python3.12 -i script.py",
            "pypy3",
            "node",
            "node --interactive",
            "deno repl",
            "irb",
            "ruby",
            "perl",
            "php -a",
            "lua",
            "psql mydb",
            "mysql -u root",
            "sqlite3 app.db",
            "ghci",
        ] {
            assert!(opens(command).is_some(), "{command}");
        }
    }

    #[test]
    fn full_screen_programs_and_container_attaches_are_refused() {
        for command in [
            "vim src/main.rs",
            "git log | less",
            "man bash",
            "top",
            "tmux new -s x",
            "ssh host",
            "docker exec -it app sh",
            "kubectl exec --stdin pod -- ls",
            "docker attach app",
            "gdb ./a.out",
        ] {
            assert!(opens(command).is_some(), "{command}");
        }
        for command in [
            "emacs --batch -l x.el",
            "top -b -n 1",
            "nvim --headless +q",
            "gdb -batch -ex bt ./a.out",
            "docker exec app ls",
            "docker run --rm -e X=1 img",
            "kubectl get pods",
        ] {
            assert_eq!(opens(command), None, "{command}");
        }
    }

    #[test]
    fn the_hook_denies_with_a_reason_and_fails_closed() {
        let deny = |command: &str| {
            let payload =
                serde_json::json!({ "tool_name": "Bash", "tool_input": { "command": command } });
            decide(&payload.to_string())
        };
        let (code, reason) = deny("bash -i");
        assert_eq!(code, BLOCK);
        assert!(reason.unwrap().contains("`bash -i` opens an interactive session"));
        let (code, reason) = deny("vim notes.md");
        assert_eq!(code, BLOCK);
        assert!(reason.unwrap().contains("`vim` opens an interactive session"));
        assert_eq!(deny("cargo test"), (0, None));
        let (code, reason) = deny("echo 'unterminated");
        assert_eq!(code, BLOCK);
        assert!(reason.unwrap().contains("could not be checked"));
        assert_eq!(decide("not json").0, BLOCK);
        assert_eq!(decide(r#"{"tool_input":{}}"#).0, BLOCK);
        let argv = serde_json::json!({ "tool_input": { "command": ["bash", "-i"] } });
        assert_eq!(decide(&argv.to_string()).0, BLOCK);
    }

    #[test]
    fn a_session_without_a_tty_passes() {
        let payload = serde_json::json!({ "tool_input": { "command": "bash -i", "tty": false } });
        assert_eq!(decide(&payload.to_string()), (0, None));
        let payload = serde_json::json!({ "tool_input": { "cmd": "bash -i", "tty": true } });
        assert_eq!(decide(&payload.to_string()).0, BLOCK);
    }

    #[test]
    fn nesting_past_the_limit_is_unparseable() {
        let mut command = "bash -i".to_owned();
        for _ in 0..=MAX_DEPTH {
            command = format!("eval {command}");
        }
        assert_eq!(opened_session(&command), Err(Unparseable));
    }
}
