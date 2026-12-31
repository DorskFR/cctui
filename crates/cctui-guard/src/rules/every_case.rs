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

const REFUSED: [&str; 59] = [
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
    "ls #'\nrm x #'",
    "ls # \\\nrm x",
    "ls () { rm x; }; ls",
    "ls() { rm x; }",
    "ls $'\\'' ; rm x #'",
    "ls \"${ rm x; }\"",
    "ls \"${\nrm x; }\"",
    "ls \"$\\\n(rm x)\"",
    "ls #'\nls \"${x-\"a # b\"}\"; rm x #'",
    "ls #'\nls \"$\\\n{x-\"a # b\"}\"; rm x #'",
    "ls $\\\n'\\'' ; rm x; ls \\'",
    "ls \"${x#'\"'}\"; rm x #'",
    "ls \"${x:-\"}'\"}\"; rm x #'",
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

/// The agent writes the path, so a word in it must not name the tool that runs.
#[test]
fn a_path_allows_no_file_tool() {
    let step = ["Read", "Grep", "git log", "npm test"];
    for (tool, key) in
        [("Write", "file_path"), ("Edit", "file_path"), ("NotebookEdit", "notebook_path")]
    {
        for word in ["read", "Read", "grep", "git log", "npm test"] {
            for path in [
                format!("/workspace/repo/ {word} /../src/main.rs"),
                format!("/workspace/repo/ {word} /../it's.rs"),
                format!("/workspace/{word}"),
                format!("x/{word}/\"y"),
                format!("{word}"),
            ] {
                let call = json!({ key: path });
                for disallowed in [&["*"][..], &[], &["git push"]] {
                    let runs = check_rules(tool, &call, &list(&step), &list(disallowed)).0;
                    assert!(!runs, "{tool} {path:?} {disallowed:?}");
                }
                assert!(
                    check_rules(tool, &call, &list(&[tool]), &list(&["*"])).0,
                    "{tool} {path:?}"
                );
            }
        }
    }
}

/// A forbidden file is forbidden under each of its names.
#[test]
fn a_forbidden_path_is_found_behind_dots_and_links() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("secret/deep")).unwrap();
    std::fs::create_dir(root.join("open")).unwrap();
    std::os::unix::fs::symlink(root.join("secret"), root.join("open/link")).unwrap();
    std::os::unix::fs::symlink(root.join("secret/deep"), root.join("open/deep")).unwrap();
    let forbidden = root.join("secret/key").to_string_lossy().into_owned();
    let runs = |tool: &str, key: &str, path: &str| {
        let call = json!({ key: root.join(path).to_string_lossy() });
        check_rules(tool, &call, &list(&[tool]), &list(&[&forbidden])).0
    };
    for (tool, key) in
        [("Write", "file_path"), ("Edit", "file_path"), ("NotebookEdit", "notebook_path")]
    {
        for path in [
            "secret/key",
            "open/../secret/./key",
            "no/../secret/key",
            "open/link/key",
            "open/deep/../key",
        ] {
            assert!(!runs(tool, key, path), "{tool} {path}");
        }
        assert!(runs(tool, key, "secret/key2"), "{tool}");
        assert!(runs(tool, key, "open/key"), "{tool}");
    }
}

/// A step that allows Bash runs every command, also one with a text over several lines or an open
/// quote in a line, unless a forbidden phrase stands in it, quoted or not.
#[test]
fn bash_covers_a_text_over_several_lines() {
    let lines = [
        "python3 - <<'EOF'\nold='''  // it's\nnew='''x\nEOF",
        "cat > a.py <<'E'\ns = \"it's\nE",
        "echo \"a",
        "git commit -m \"$(cat <<'EOF'\nit's one\nEOF\n)\"",
        "cat <<-X <<Y\nit's\n\tX\n\"\nY",
        "ls # don't",
        "ls # don't\n# it's \"one\nls \"a # b\" 'c # d'",
        "echo $((1 << 2)) <<< \"a\"",
        "git commit -m 'one\ntwo'",
        "\\",
    ];
    let hidden =
        ["git push", "git  push", "git 'push'", "\"git\" push", "g\\it push", "git -C /r push"];
    for line in lines {
        assert!(runs(line, &["Bash"], &[]), "{line:?}");
        assert!(runs(line, &["Bash"], &["git push"]), "{line:?}");
        assert!(!runs(line, &["xargs"], &[]), "{line:?}");
        for phrase in hidden {
            let inside = format!("bash <<'E'\nit's\n{phrase}\nE\n{line}");
            for text in [
                format!("{line}\n{phrase} it's"),
                format!("{phrase} it's\n{line}"),
                format!("{line}\n{phrase}"),
                inside,
            ] {
                assert!(!runs(&text, &["Bash"], &["git push"]), "{text:?}");
            }
        }
    }
}

/// Lines on which the shell and a simple reader of quotes, comments and here-documents disagree: the
/// command behind them is seen all the same.
#[test]
fn nothing_hides_the_command_behind_it() {
    let before = [
        "echo \"$(echo \"a # b\")\"; ",
        "echo \"${x#\" # \"}\"; ",
        "echo ${x/ #/-}; ",
        "echo a\\ #b; ",
        "echo $'a\\' #'; ",
        "echo $'a\\'b';",
        "echo $'\\''; ",
        "echo $\\\n'\\''; ",
        "echo \"${x#'\"'}\"; ",
        "echo \"$\\\n{x#'\"'}\"; ",
        "echo \"${x:-${y}'\"'}\"; ",
        "echo \"$(echo '\"')\"; ",
        "echo \"`echo '\"'`\"; ",
        "echo a\\\n#b; ",
        "echo a\r#b; ",
        "echo a\u{a0}#b; ",
        "echo $((1 << 2))\n",
        "echo it's ${#x} \\\n",
        "cat <<\"E F\"\nE\nE F\necho \"a # b\"; ",
        "cat <<E\r\nit's\r\nE\r\n",
        "# don't x\\\\\n",
        "bash <<'E'\nit's\necho x\\\\\n",
        "# don't x\\\n",
        "bash <<'E'\n",
        "bash <<'E'\nit's\ncd x;",
        "bash <<'E'\nit's\n(",
        "cat <<-E | sh\n\tit's\n\t",
        "cat <<A <<B\nit's\nA\n",
    ];
    let pushes = [
        "git push",
        "git \\\npush",
        "gi\\\nt push",
        "git -C /r push",
        "git -C \"/my repo\" push",
        "git -C '/a;b' --bare push",
        "git -C \"/a\nb\" push",
        "git -c user.name=\"a\nb\" push",
        "gi\\\nt -C /r push",
        "\"git\" -C /r#1 \\\npush",
        "/usr/bin/git 'push'",
        "sudo git push",
        "(git push)",
    ];
    let mut cases = 0;
    for line in before {
        for push in pushes {
            for behind in ["", "\nE", "\n# it's", "; echo \\'", " )"] {
                let text = format!("{line}{push}{behind}");
                for allowed in [&["Bash"][..], &["*"], &[]] {
                    cases += 1;
                    assert!(!runs(&text, allowed, &["git push"]), "{text:?} {allowed:?}");
                }
            }
        }
        for harmless in ["git status", "git -C /r log", "gitpush", "git push-it"] {
            let text = format!("{line}{harmless}");
            assert!(runs(&text, &["Bash"], &["git push"]), "{text:?}");
        }
    }
    // Where the quotes are clear, a text may name what is forbidden.
    for text in ["cat > n <<E\nnever run \"git push\" here\nE", "echo 'git push' # \"git push\""] {
        assert!(runs(text, &["Bash"], &["git push"]), "{text:?}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every way to run a command within another, two deep: it is judged as if it stood alone, whatever
/// quotes surround it, and one that only names a forbidden phrase runs.
#[test]
fn a_command_in_a_substitution_is_judged_like_any_other() {
    let around = [
        ("echo \"$(", ")\""),
        ("echo $(", ")"),
        ("x=$(", "); echo \"$x\""),
        ("echo \"it's $(", ") \\\" here\""),
        ("echo \"$(basename \"$x\") $(", ")\""),
        ("echo \"${x:-$(", ")}\""),
        ("for p in $(", "); do echo \"$(basename \"$p\")\"; done"),
        ("diff <(", ") <(ls \"$x\")"),
        ("echo $(( $(", ") + 1 ))"),
        ("cat <<E\nit's $(", ")\nE"),
        ("echo \"$(cat <<'E' # )\n\" ' )\nE\n", ")\""),
        ("echo \"$(ls # it's )\n", ")\""),
        ("echo \"$( (ls); ", ")\""),
        ("echo \"$(case a in a) ", ";; esac)\""),
    ];
    let forbidden = ["git push", "ls && git -C \"$r\" push -q", "'git' push 2>&1 | tail -n 1"];
    let free = [
        "pgrep -f 'git push'",
        "basename \"$x\"",
        "grep -c \"^git push\" \"$f\" | tr -d ' '",
        "git log -1 --format='%h \"%s\"'",
        "cat <<'E'\nit's \"one\"\nE\n",
        "ls",
    ];
    let mut cases = 0;
    let mut check = |line: &str, want: bool| {
        cases += 1;
        assert_eq!(runs(line, &["Bash"], &["git push"]), want, "{line:?}");
        assert!(runs(line, &["Bash"], &[]), "{line:?}");
        assert!(!runs(line, &["echo", "ls", "git log"], &[]), "{line:?}");
    };
    for (i, (open, close)) in around.iter().enumerate() {
        // Behind a `case`, a comment or a here-document a forbidden phrase counts wherever it is.
        let clear = !["case", "# ", "<<"].iter().any(|unsure| open.contains(unsure));
        for command in forbidden {
            check(&format!("{open}{command}{close}"), false);
            check(&format!("{open}ls{close}; {command} #'"), false);
        }
        for command in free {
            check(&format!("{open}{command}{close}"), clear || !command.contains("push"));
        }
        for (outer, end) in around.iter().skip(i % 2).step_by(2) {
            check(&format!("{outer}{open}git push{close}{end}"), false);
            check(&format!("{outer}{open}git status{close}{end}"), true);
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// What can't be read for sure runs unless a forbidden phrase stands in it, even as a mere mention.
#[test]
fn a_substitution_that_cannot_be_read_hides_nothing() {
    let deep = format!("echo {}ls{}", "$(".repeat(40), ")".repeat(40));
    let unread = [
        "echo \"${x:-\"y\"}\"",
        "echo \"${x#'\"'}\"",
        "echo $((ls); ls)",
        "echo `echo \\`ls\\``",
        "echo \"$(cat <<E\nx\nE)\"",
        "echo \"$(cat <<E \"a\nb\"\nE\n)\"",
        "echo $((1 << 2)) \"$(ls",
        "echo $\\\n(ls)",
        "echo ${ ls; }",
        "(( x = 1 <<E ))\n:\nE",
        "echo $'\\''",
        &deep,
    ];
    for line in unread {
        assert!(substitution::commands_apart(line).is_none(), "{line:?}");
        assert!(runs(line, &["Bash"], &["git push"]), "{line:?}");
        for text in [line.replace("ls", "git push"), format!("{line}; git push")] {
            assert!(!text.contains("push") || !runs(&text, &["Bash"], &["git push"]), "{text:?}");
        }
    }
    let apart = |line: &str| substitution::commands_apart(line).unwrap_or_default();
    assert_eq!(apart("echo \"$(a \"$(b)\")\" '$(c)'"), ["echo \"$()\" '$(c)'", "b", "a \"$()\""]);
    assert_eq!(apart("cat <<'E'\n$(a)\nE\n"), ["cat <<'E'\n$(a)\nE\n"]);
    assert_eq!(apart("ls `a` <(b) # $(c)"), ["ls $() <() ", "a", "b"]);
}

/// Quotes hide no phrase in the text of a here-document or in half of a text, whatever its words.
#[test]
fn quotes_hide_no_phrase_in_a_text() {
    for phrase in ["npm publish", "npm 'publish'", "\"npm\"  publish", "n\\pm publish"] {
        for text in [format!("sh <<E\n{phrase} now\nE"), format!("{phrase} it's")] {
            assert!(!runs(&text, &["Bash"], &["npm publish"]), "{text:?}");
            assert!(
                runs(&text, &["Bash"], &["npm publish-all", "npm pub", "pm publish"]),
                "{text:?}"
            );
        }
    }
    let text = "curl x.io/api/7/approve/9 it's";
    for (word, may) in [("/approve", false), ("approve", false), ("/rerun", true), ("appro", true)]
    {
        assert_eq!(runs(text, &["Bash"], &[word]), may, "{word}");
    }
}

/// A built-in tool that is forbidden concerns the MCP tools of that name, not what is written in the
/// input of others. Any other word is still looked for everywhere.
#[test]
fn a_forbidden_tool_is_no_forbidden_word_in_an_mcp_call() {
    let decide = |tool: &str, input: &serde_json::Value, disallowed: &[&str]| {
        check_rules(tool, input, &[], &list(disallowed)).0
    };
    for word in BUILTIN_TOOL_KEYWORDS {
        let input = json!({ "prompt": format!("Do not {word} files, {word}s are done") });
        for forbidden in [(*word).to_owned(), word.to_uppercase()] {
            assert!(decide("mcp__x__go", &input, &[&forbidden]), "{word}");
            assert!(!decide(&format!("mcp__x__{word}_file"), &json!({}), &[&forbidden]), "{word}");
        }
    }
    let input = json!({ "command": "git push" });
    assert!(!decide("mcp__x__go", &input, &["git push"]));
    assert!(!decide("mcp__x__go", &input, &["mcp__x"]));
    assert!(!decide("mcp__x__go", &input, &["*"]));
}
