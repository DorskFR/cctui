//! Every interactive program, fed and unfed, inside every two shell constructs.

use super::*;
use crate::hook_policy::shell_quote;

/// Constructs that run the command in place of `@` on the same terminal.
const AROUND: [&str; 13] = [
    "@",
    "cd /w && @",
    "true || @",
    "ls; @",
    "ls\n@",
    "cat <<'E'\nit's\nE\n@",
    "@ > out 2>&1",
    "2>/dev/null @",
    "( @ )",
    "{ @; }",
    "if true; then @; fi",
    "echo \"a $(@) b\"",
    "diff <(@) x",
];
const WRAPPED: [&str; 16] = [
    "@",
    "A=1 @",
    "env -u X A=1 @",
    "sudo -u root @",
    "sudo --user root @",
    "exec @",
    "exec -a n @",
    "timeout -k 5 30s @",
    "nice -n 5 @",
    "busybox @",
    "/usr/bin/@",
    "time @",
    "time -p @",
    "stdbuf -o L @",
    "taskset 0x3 @",
    "coproc @",
];
/// Where the input of the command in place of `@` comes from, and whether that is not the terminal.
const FEEDS: [(&str, bool); 14] = [
    ("@", false),
    ("ls | @", true),
    ("ls |& @", true),
    ("@ < f", true),
    ("@ <<< f", true),
    ("@ < <(ls)", true),
    ("cat f | @", true),
    ("ls | cat |\n @", true),
    ("cat | @", false),
    ("cat - | sudo tee x | @", false),
    ("@ < /dev/tty", false),
    ("@ <&0", false),
    ("@ 3< f", false),
    ("ls || @", false),
];

#[derive(Clone, Copy, PartialEq)]
enum Opens {
    Always,
    /// Unless its input comes from a pipe, a file or a heredoc.
    Unfed,
    Never,
}

const PROGRAMS: [(&str, Opens); 50] = {
    use Opens::{Always, Never, Unfed};
    [
        ("bash -i", Always),
        ("zsh --interactive", Always),
        ("sh -il", Always),
        ("bash -c 'python3 -i'", Always),
        ("python3 -i x.py", Always),
        ("node --interactive", Always),
        ("deno repl", Always),
        ("python3 -qi x.py", Always),
        ("python3 -ic 1", Always),
        ("python3 -vi x.py", Always),
        ("python3 -v", Unfed),
        ("env -S 'bash -i'", Always),
        ("$'bash' -i", Always),
        ("bash -euo pipefail -c 'exec bash -i'", Always),
        ("sudo -i", Unfed),
        ("doas -u bob -s", Unfed),
        ("bash -euo pipefail", Unfed),
        ("vim x", Always),
        ("ssh host", Always),
        ("docker exec -it app sh", Always),
        ("kubectl exec --stdin pod -- ls", Always),
        ("bash", Unfed),
        ("bash --norc -o pipefail", Unfed),
        ("bash -s -- x", Unfed),
        ("sh -", Unfed),
        ("python3.12", Unfed),
        ("node", Unfed),
        ("irb", Unfed),
        ("psql mydb", Unfed),
        ("sqlite3 app.db", Unfed),
        ("bash x.sh -i", Never),
        ("bash -c 'ls -i'", Never),
        ("sh -- run.sh", Never),
        ("python3 x.py -i", Never),
        ("python3 -m pytest", Never),
        ("node -e 1", Never),
        ("psql -c 'select 1' mydb", Never),
        ("sqlite3 app.db 'select 1'", Never),
        ("python3 --version", Never),
        ("vim -es x", Never),
        ("docker exec app ls", Never),
        ("pythonic", Never),
        ("grep bash -i", Never),
        ("sudo -l", Never),
        ("sudo -s ls", Never),
        ("python3 -Wignore x.py", Never),
        ("python3 -uc 'print(1)'", Never),
        ("bash -euo pipefail -c 'ls -i'", Never),
        ("bash -euo pipefail x.sh", Never),
        ("command -v bash", Never),
    ]
};

/// A program that takes what is typed later is refused, wherever it is started: a full screen one
/// or one told to be interactive always, a shell or REPL without a script when nothing feeds it.
#[test]
fn a_program_that_waits_for_typing_is_refused() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (program, opens) in PROGRAMS {
        for wrapper in WRAPPED {
            let wrapped = wrapper.replace('@', program);
            let bare = wrapper == "@";
            for (i, (feed, fed)) in FEEDS.iter().enumerate().take(if bare { 14 } else { 2 }) {
                let command = feed.replace('@', &wrapped);
                let want = opens == Opens::Always || (opens == Opens::Unfed && !fed);
                let outer = if bare && i < 2 { &AROUND[..] } else { &AROUND[..1] };
                for inner in AROUND {
                    let inside = inner.replace('@', &command);
                    let mut all: Vec<_> = outer.iter().map(|a| a.replace('@', &inside)).collect();
                    all.push(format!("bash -c {}", shell_quote(&inside)));
                    all.push(format!("eval {}", shell_quote(&inside)));
                    for script in all {
                        cases += 1;
                        if opened_session(&script).map(|hit| hit.is_some()) != Ok(want) {
                            wrong.push(script);
                        }
                    }
                }
            }
        }
    }
    for (command, want) in [
        ("PYTHONINSPECT=1 python3 x.py", true),
        ("env PYTHONINSPECT=1 python3 x.py", true),
        ("PYTHONINSPECT= python3 x.py", false),
        ("bash <<'E'\nls\nE", false),
        ("bash 3<<'E'\nls\nE", true),
        ("cat <<'E' | bash\nls\nE", false),
    ] {
        cases += 1;
        if opened_session(command).map(|hit| hit.is_some()) != Ok(want) {
            wrong.push(command.to_owned());
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}: {:?}", wrong.len(), &wrong[..wrong.len().min(8)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
