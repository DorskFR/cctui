//! Every way of starting a harness inside every two shell constructs, and as many harmless
//! commands that only name one.

use super::*;
use crate::hook_policy::shell_quote;
use serde_json::json;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Constructs that run the command in place of `@`.
const AROUND: [&str; 28] = [
    "@",
    "cd /w && @",
    "true || @",
    "ls; @",
    "ls\n@",
    "ls | @",
    "@ > out 2>&1",
    "2>/dev/null @",
    "@ &",
    "( @ )",
    "{ @; }",
    "if true; then @; fi",
    "while ! @; do ls; done",
    "echo \"a $(@) b\"",
    "diff <(ls) <(@)",
    "tee >(@) > /dev/null",
    "echo it\\'s # '\n@",
    "echo ${x%%(*}; @",
    "echo ${x:-$(@)}",
    "echo \"${x:-$(@)}\"",
    "echo $((1<<2)); @",
    "((x=1<<2)) && @",
    "a=(b c); @",
    "a=(b $(@) c)",
    "[[ $x =~ (a|b) ]] && @",
    "case $x in a|b) @;; esac",
    "case $x in\n(a) ls;;\n*) @\nesac",
    "case $x in a) ls;; esac; @",
];
/// Words that run the command after them.
const WRAPPERS: [&str; 20] = [
    "",
    "A=1 B= ",
    "env -u X A=1 ",
    "sudo -u bob ",
    "sudo -nu bob ",
    "sudo --user bob -- ",
    "timeout -k 5 30s ",
    "timeout --signal KILL 5 ",
    "nice -n 5 ",
    "nohup ",
    "exec ",
    "exec -a n ",
    "xargs -n 1 ",
    "time -p ",
    "time -f %e ",
    "stdbuf -o L ",
    "taskset 0x3 ",
    "chrt -f 10 ",
    "coproc ",
    "command ",
];
/// Shells that run the script in place of `@`, which is quoted there.
const SCRIPTS: [&str; 14] = [
    "bash -c @",
    "/bin/sh -lc @",
    "zsh -o pipefail -c @",
    "bash -euo pipefail -c @",
    "bash --rcfile f -c @",
    "eval @",
    "env -S @",
    "watch -n 5 @",
    "echo @ | bash",
    "echo @ |& bash",
    "echo @ |\n  bash -s -- x",
    "echo @ | cat | tee log | sudo -s",
    "bash <<< @",
    "sudo -i <<< @",
];

/// The command in every place: one construct in another, wrapped, and as a shell's script.
fn placed(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    for wrapper in WRAPPERS {
        let wrapped = format!("{wrapper}{command}");
        for inner in AROUND {
            let inside = inner.replace('@', &wrapped);
            let outer = if wrapper.is_empty() { &AROUND[..] } else { &AROUND[..1] };
            out.extend(outer.iter().map(|outer| outer.replace('@', &inside)));
            if !wrapper.is_empty() && inner != "@" {
                continue;
            }
            let script = shell_quote(&inside);
            out.extend(SCRIPTS.map(|shell| shell.replace('@', &script)));
            out.push(format!("bash <<'E'\n{inside}\nE\nls"));
            out.push(format!("cat <<'E' | bash\n{inside}\nE\nls"));
        }
    }
    out
}

/// A harness by name, path or package is refused wherever it is started, unless it is only asked
/// for its version or help.
#[test]
fn a_harness_is_refused_wherever_it_is_started() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (command, starts) in [
        ("claude", true),
        ("codex exec y", true),
        ("/usr/bin/opencode run z", true),
        ("\\gemini -p x", true),
        ("cl\"\"au'de' -p x", true),
        ("claude --version -p x", true),
        ("npx -y @anthropic-ai/claude-code@latest -p x", true),
        ("pnpm dlx @openai/codex", true),
        ("npm exec -- codex exec y", true),
        ("bunx opencode-ai@1 run z", true),
        ("npx --package @openai/codex x", true),
        ("npx -p x claude", true),
        ("npm --silent --prefix d exec codex", true),
        ("yarn codex exec y", true),
        ("$'claude' -p $'it\\'s'", true),
        ("$\"codex\" x", true),
        ("$(which claude) -p x", true),
        ("qwen -p x", true),
        ("npx @qwen-code/qwen-code -p x", true),
        ("goose", true),
        ("goose run -t up", true),
        ("goose --dir up run -t x", true),
        ("~/.local/bin/agy acp", true),
        ("goose up", false),
        ("goose -dir db -v postgres \"$DSN\" up", false),
        ("goose --dir=run sqlite3 a.db status", false),
        ("goose -dir db $DRIVER \"$DSN\" up", false),
        ("goose session --resume", true),
        ("yarn goose status", false),
        ("qwen --version", false),
        ("claude --version", false),
        ("codex -h", false),
        ("which claude", false),
        ("command -v codex", false),
        ("grep -rn claude src", false),
        ("echo 'run claude -p x'", false),
        ("cat claude/codex.md", false),
        ("npx prettier claude", false),
        ("npm run codex", false),
        ("yarn add codex", false),
        ("npx -p prettier prettier codex", false),
        ("claudette x", false),
        ("bash claude.sh", false),
    ] {
        for script in placed(command) {
            cases += 1;
            if launched_harness(&script).map(|hit| hit.is_some()) != Ok(starts) {
                wrong.push(script);
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}: {:?}", wrong.len(), &wrong[..wrong.len().min(8)]);
    searched(cases);
}

/// Every harness of the table is known by its program and its package, and the worker image looks
/// for the same programs.
#[test]
fn every_harness_of_the_table_is_refused() {
    let programs = cctui_proto::adapter::harness_programs();
    for program in &programs {
        let hit = launched_harness(&format!("{program} run x"));
        assert_eq!(hit, Ok(Some((*program).to_owned())));
    }
    let entrypoint = include_str!("../../../../../deploy/worker-entrypoint.sh");
    assert!(entrypoint.contains(&format!("AGENT_BINS=\"{}\"\n", programs.join(" "))));
}

/// `Monitor` runs its command like `Bash`; only a call without one, for a socket, passes unread.
#[test]
fn a_monitor_is_judged_by_its_command() {
    let answer = |tool: &str, input: &Value| {
        decide(&json!({ "tool_name": tool, "tool_input": input }).to_string()).0
    };
    let (codex, ls) = (json!("codex exec y"), json!("tail -f x.log"));
    let ws = json!({ "url": "wss://x" });
    for (tool, input, code) in [
        ("Monitor", json!({ "command": codex }), 2),
        ("Monitor", json!({ "command": ls }), 0),
        ("Monitor", json!({ "ws": ws }), 0),
        ("Monitor", json!({ "ws": ws, "command": codex }), 2),
        ("Monitor", json!({ "ws": ws, "cmd": codex }), 2),
        ("Monitor", json!({ "ws": ws, "command": 7 }), 2),
        ("Monitor", json!({ "ws": null }), 2),
        ("Monitor", json!({}), 2),
        ("Bash", json!({ "ws": ws }), 2),
    ] {
        assert_eq!(answer(tool, &input), code, "{tool} {input}");
    }
}

/// The answer is 0, or 2 with a reason; anything that cannot be read is refused. Every command
/// cut off inside a quote, substitution or nesting, every payload without one.
#[test]
fn what_cannot_be_read_is_refused() {
    let hook = |command: &Value| decide(&json!({"tool_input": {"command": command}}).to_string());
    let mut refused =
        vec![decide(""), decide("{}"), decide("[]"), hook(&json!(7)), hook(&json!([1]))];
    for open in ["'", "\"", "`", "$(", "\"$(", "ls <<"] {
        for before in ["", "ls ", "ls; "] {
            refused.push(hook(&json!(format!("{before}{open}"))));
        }
    }
    for nesting in 0..12 {
        let deep = format!("{}ls{}", "$(".repeat(nesting), ")".repeat(nesting));
        let got = hook(&json!(deep));
        assert_eq!(got.0, if nesting > 8 { 2 } else { 0 }, "{deep}");
    }
    refused.push(hook(&json!(["bash", "-lc", "claude -p 'it''s'"])));
    refused.push(decide(r#"{"tool_input": {"cmd": "codex"}}"#));
    for (code, reason) in &refused {
        assert!(
            *code == 2 && reason.as_ref().is_some_and(|r| r.starts_with("cctui: ")),
            "{reason:?}"
        );
    }
    assert_eq!(hook(&json!(["ls", "claude x"])), (0, None));
    searched(refused.len() + 13);
}
