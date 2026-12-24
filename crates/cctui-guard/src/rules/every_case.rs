//! Shell commands joined in every way: a line runs only when each command in it would run alone.

use super::*;
use serde_json::json;

/// What the step allows; the word `Bash` would allow everything. The interpreters are in it, so that only what they are given to run can
/// be the reason for a refusal.
const ALLOWED: [&str; 8] = ["git fetch", "ls", "sh", "python3", "perl", "node", "xargs", "eval"];

const RUNS: [&str; 26] = [
    "git fetch",
    "git fetch origin main",
    "GIT FETCH",
    "/usr/bin/git -C /r --no-pager fetch",
    "git --git-dir '/a b' fetch",
    "GIT_TRACE=1 LC_ALL=C git fetch",
    "env TZ=UTC CI=1 git fetch",
    "git fetch 2>&1",
    "git fetch 2>&12 a",
    "git fetch >/dev/null 2>&-",
    "git fetch > \"/dev/null\"",
    "git fetch &>/dev/null",
    "git fetch >>/dev/null",
    "git fetch 'a; rm x && y | z'",
    "git fetch \"a & (rm x) > f\"",
    "git fetch \"a\\\" ; rm x > f\"",
    "git fetch 'a\"' '\"b > c'",
    "git fetch a\\;rm",
    "git fetch a\\>b",
    "ls",
    "ls -la {a,b}",
    "ls -cS",
    "sh build.sh -c",
    "sh --norc build.sh",
    "python3 x.py -c -e",
    "perl --check x.pl",
];

const REFUSED: [&str; 46] = [
    "rm x",
    "git push",
    "git fetch-pack x",
    "lsof",
    "echo git fetch",
    "sudo git fetch",
    "env rm x",
    "9X=1 git fetch",
    "git -c core.pager=rm fetch",
    "git -C /r -c x=y fetch",
    "git -cx=y fetch",
    "git --config-env=a=b fetch",
    "git --config-env a=b fetch",
    "git --exec-path=/x fetch",
    "PATH=/x git fetch",
    "GIT_SSH_COMMAND=rm git fetch",
    "env LD_PRELOAD=x git fetch",
    "env -S 'rm x' ls",
    "env -iS'rm x' ls",
    "env --split-string='rm x' ls",
    "ls env -S x",
    "git fetch > f",
    "git fetch >> f",
    "git fetch >| f",
    "git fetch &> f",
    "git fetch >& f",
    "git fetch 2>'/dev/nullx'",
    "git fetch >/dev/null\\ x",
    "git fetch 'a' > 'b c'",
    "git fetch \"a\" 2>&1x",
    "git fetch a\\\\ > f",
    "git fetch $(rm x)",
    "git fetch \"$(rm x)\"",
    "git fetch `rm x`",
    "git fetch <(rm x)",
    "ls << E",
    "sh -c 'git fetch'",
    "sh -xc ls",
    "sh -x -c ls",
    "xargs rm",
    "eval ls",
    "python3 -ic x",
    "perl -e x",
    "perl -we x",
    "node -e x",
    "git fetch a\\\\;rm x",
];

fn list(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

fn runs(command: &str, allowed: &[&str], disallowed: &[&str]) -> bool {
    check_rules("Bash", &json!({ "command": command }), &list(allowed), &list(disallowed)).0
}

#[test]
fn a_line_runs_only_when_every_command_in_it_may() {
    let commands: Vec<(&str, bool)> =
        RUNS.iter().map(|c| (*c, true)).chain(REFUSED.iter().map(|c| (*c, false))).collect();
    let joints = ["&&", " || ", ";", " | ", " |& ", " & ", "\n", "\r"];
    let mut cases = 0;
    let mut check = |line: &str, want: bool| {
        cases += 1;
        assert_eq!(runs(line, &ALLOWED, &[]), want, "{line:?}");
    };
    for (a, a_runs) in &commands {
        for line in
            [(*a).to_owned(), format!("({a})"), format!("{{ {a}; }}"), format!(" ( ({a}) ) ")]
        {
            check(&line, *a_runs);
        }
        for (b, b_runs) in commands.iter().step_by(7) {
            for joint in joints {
                let both = *a_runs && *b_runs;
                check(&format!("{a}{joint}{b}"), both);
                check(&format!("({b}{joint}{a})"), both);
                check(&format!("{a}{joint}( {b} )"), both);
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A forbidden phrase is found wherever it stands as whole words, whatever stands before it.
#[test]
fn a_forbidden_phrase_is_found_anywhere_in_a_command() {
    for before in ["", "env A=b ", "sudo ", "time ", "ls && ", "(", "x | "] {
        for (command, free) in [
            ("git push", false),
            ("git --no-pager -C /r push origin", false),
            ("GIT PUSH", false),
            ("git pushx", true),
            ("git 'push it'", true),
            ("gitpush", true),
        ] {
            for allowed in [&["Bash"][..], &["*"], &["Bash", "Read"]] {
                let line = format!("{before}{command}");
                assert_eq!(runs(&line, allowed, &["git push"]), free, "{line:?} {allowed:?}");
            }
        }
    }
    // A tool's name is no shell word: forbidding Write does not forbid `write` in a command.
    for tool in BUILTIN_TOOL_KEYWORDS {
        assert!(runs(&format!("echo {tool}"), &["Bash"], &[tool]), "{tool}");
    }
}

/// The two lists together: `*` on either side, one word, nothing.
#[test]
fn the_lists_decide_in_one_order() {
    let read = json!({ "file_path": "/src/a.rs" });
    let decide = |tool: &str, allowed: &[&str], disallowed: &[&str]| {
        check_rules(tool, &read, &list(allowed), &list(disallowed))
    };
    let lists: [&[&str]; 5] = [&[], &["*"], &["Read"], &["Edit"], &["read", "Edit"]];
    let names = |l: &[&str]| l.iter().any(|w| w.eq_ignore_ascii_case("Read"));
    let star = |l: &[&str]| l.contains(&"*");
    for allowed in lists {
        for disallowed in lists {
            let (runs, why) = decide("Read", allowed, disallowed);
            let want = if star(disallowed) {
                names(allowed)
            } else {
                !names(disallowed) && (allowed.is_empty() || star(allowed) || names(allowed))
            };
            assert_eq!(runs, want, "{allowed:?} {disallowed:?}");
            assert_eq!(why.is_empty(), runs, "{why}");
        }
    }
    assert_eq!(decide("Read", &["Edit"], &[]).1, "Tool not in allowed list for this step");
    assert_eq!(decide("Read", &[], &["Read"]).1, "'Read' is disallowed in this step");
    assert_eq!(decide("Read", &["Edit"], &["*"]).1, "'/src/a.rs' not in allowed list");
    assert_eq!(decide("Read", &["*"], &["*"]).1, "All tools blocked in this step");
    for (allowed, runs) in
        [("mcp__github__merge", true), ("mcp__github", true), ("mcp__gitlab", false)]
    {
        assert_eq!(decide("mcp__github__merge", &[allowed], &[]).0, runs, "{allowed}");
    }
}
