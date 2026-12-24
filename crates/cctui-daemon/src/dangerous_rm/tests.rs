//! Every removal target in every place a command can stand.

use super::*;
use RmRisk::{CriticalPath, RelativeGlobAfterCd, UnexpandedVariable, WorkingDirectory};

const CWD: &str = "/home/dorsk/Documents/repo";

/// (as written, as reported, the risk alone, the risk after a `cd`)
const TARGETS: &[(&str, &str, Option<RmRisk>, Option<RmRisk>)] = &[
    ("$D", "$D", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("$D/*.json", "$D/*.json", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("\"$X\"/a", "$X/a", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("${X}/build", "${X}/build", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("$(cat (l))", "$(cat (l))", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("a$?", "a$?", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("\"${D:?}\"/*.json", "${D:?}/*.json", None, None),
    ("'$D'/a", "$D/a", None, None),
    ("\\$D", "$D", None, None),
    ("\"\\$D\"", "$D", None, None),
    ("/", "/", Some(CriticalPath), Some(CriticalPath)),
    ("//", "//", Some(CriticalPath), Some(CriticalPath)),
    ("/*", "/*", Some(CriticalPath), Some(CriticalPath)),
    ("/usr/", "/usr/", Some(CriticalPath), Some(CriticalPath)),
    ("'/etc'/*", "/etc/*", Some(CriticalPath), Some(CriticalPath)),
    ("~", "~", Some(CriticalPath), Some(CriticalPath)),
    ("/usrx", "/usrx", None, None),
    ("/tmp/work", "/tmp/work", None, None),
    ("~/x*", "~/x*", None, None),
    ("/tmp/w/*.o", "/tmp/w/*.o", None, None),
    (CWD, CWD, Some(WorkingDirectory), Some(WorkingDirectory)),
    (
        "/home/dorsk/Documents/",
        "/home/dorsk/Documents/",
        Some(WorkingDirectory),
        Some(WorkingDirectory),
    ),
    ("/home/dorsk/Doc", "/home/dorsk/Doc", None, None),
    ("/home/dorsk/Documents/repo/tmp", "/home/dorsk/Documents/repo/tmp", None, None),
    (".", ".", Some(WorkingDirectory), Some(WorkingDirectory)),
    ("../*", "../*", Some(WorkingDirectory), Some(WorkingDirectory)),
    ("../../*", "../../*", Some(WorkingDirectory), Some(WorkingDirectory)),
    ("*.json", "*.json", None, Some(RelativeGlobAfterCd)),
    ("build/x?", "build/x?", None, Some(RelativeGlobAfterCd)),
    ("[ab]", "[ab]", None, Some(RelativeGlobAfterCd)),
    ("'*'", "*", None, None),
    ("out.json", "out.json", None, None),
];

/// A target is judged the same behind any prefix, wrapper, shell keyword, flag or other target.
#[test]
#[allow(clippy::literal_string_with_formatting_args)]
fn a_removal_is_seen_wherever_it_stands() {
    let before = [
        "",
        "true; ",
        "a && ",
        "a || ",
        "a | ",
        "a & ",
        "x\n",
        "(",
        "{ ",
        "if t; then ",
        "for f in a b; do ",
        "if ! ",
        "else ",
        "while ",
        "X=1 _y=\"2 3\" ",
        "sudo ",
        "sudo -n ",
        "env A=b ",
        "command ",
        "time -p ",
        "nohup ",
        "exec ",
        "!\t",
    ];
    let verbs = ["rm ", "/bin/rmdir ", "\\rm -rf ", "rm --force -v -- ", "rm\t-f ok '' "];
    let after = ["", " ok", ";ls"];
    let mut cases = 0;
    for (written, target, alone, after_cd) in TARGETS {
        for b in before {
            for verb in verbs {
                for a in after {
                    for (cd, risk) in
                        [("", alone), ("cd /tmp && ", after_cd), ("pushd x; ", after_cd)]
                    {
                        cases += 1;
                        let line = format!("{cd}{b}{verb}{written}{a}");
                        let want =
                            risk.map(|risk| DangerousRm { target: (*target).to_owned(), risk });
                        assert_eq!(dangerous_removal(&line, Some(CWD)), want, "{line:?}");
                    }
                }
            }
        }
        // Without a working directory only the rule about it goes.
        let absolute = target.starts_with('/') && *alone == Some(WorkingDirectory);
        let want = alone.filter(|_| !absolute);
        assert_eq!(dangerous_removal(&format!("rm {written}"), None).map(|d| d.risk), want);
        // Not a removal: the words are an argument.
        for line in ["echo rm ", "git rm ", "grep -rn 'rm -rf /' ", "rmx ", "find . -name "] {
            assert_eq!(dangerous_removal(&format!("{line}{written}"), Some(CWD)), None, "{line}");
        }
    }
    for (line, risk) in [
        // Only `--` turns a word with a dash into a target.
        ("cd a; rm -- -x*", Some(RelativeGlobAfterCd)),
        ("cd a; rm -- -- -x*", Some(RelativeGlobAfterCd)),
        ("cd a; rm -x*", None),
        ("cd a; rm - *", Some(RelativeGlobAfterCd)),
        ("9X=1 rm /", None),
        ("a.b=1 rm /", None),
        ("rm \"a\\\"b\"/$X", Some(UnexpandedVariable)),
        ("rm \"a\\\"b\" /etc", Some(CriticalPath)),
        ("rm ${X:?}/a /etc", Some(CriticalPath)),
        ("rm a/../b", None),
        ("rm a$_x /etc", Some(UnexpandedVariable)),
        ("a&rm /", Some(CriticalPath)),
        ("a||rm /&&b", Some(CriticalPath)),
    ] {
        assert_eq!(dangerous_removal(line, Some(CWD)).map(|d| d.risk), risk, "{line}");
    }
    for path in CRITICAL_PATHS {
        let got = dangerous_removal(&format!("rm {path}"), None);
        assert_eq!(got.map(|d| d.risk), Some(CriticalPath), "{path}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The text of a here-document is not a command, however its end word is written and whatever the
/// text holds, and the commands after it still count. It is one when a shell stands on the line,
/// and when the end word never comes.
#[test]
fn a_here_document_is_text_unless_a_shell_reads_it() {
    // (how the end word is announced, the line that ends the text, one that does not)
    let words = [
        ("<<EOF", "EOF", "\tEOF"),
        ("<< 'EOF'", "EOF", "EOF "),
        ("<<-\"END\"", "\t\tEND", " END"),
        ("<<\\E.1", "E.1", "E"),
    ];
    let bodies = ["rm -rf /", "it's\nrm $X", "1) ; rm ~\n\"", "$((1 << 2)) rm /", "<<EOF\nrm /etc"];
    let mut cases = 0;
    for (word, end, no_end) in words {
        for body in bodies {
            for (before, after, shell) in [
                ("cat ", " > a.md", false),
                ("cat ", " | tee b; true", false),
                ("X=1 python3 - ", "", false),
                ("bash ", "", true),
                ("cat ", " | sudo /bin/sh -s", true),
                ("ssh host ", "", true),
            ] {
                let doc = format!("{before}{word}{after}\n{no_end}\n{body}\n{end}");
                let found = |line: &str| dangerous_removal(line, Some(CWD)).map(|d| d.target);
                cases += 1;
                if !shell {
                    assert_eq!(found(&doc), None, "{doc:?}");
                    let then = found(&format!("{doc}\nrm /usr"));
                    assert_eq!(then.as_deref(), Some("/usr"), "{doc:?}");
                    let quoted = format!("git commit -m \"$({doc}\n)\" && rm /usr");
                    assert_eq!(found(&quoted).as_deref(), Some("/usr"), "{quoted:?}");
                } else if body == "rm -rf /" {
                    assert_eq!(found(&doc).as_deref(), Some("/"), "{doc:?}");
                }
            }
        }
        let open = format!("cat {word}\nrm -rf /\n{no_end}");
        assert!(dangerous_removal(&open, None).is_some(), "{open:?}");
    }
    let two = "cat <<A - <<B\nrm /\nB\nA\nrm /\nB\n";
    assert_eq!(dangerous_removal(two, None), None);
    assert!(dangerous_removal("cat <<<A\nrm /\nA", None).is_some(), "one word, no text after");
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A text whose end word is bare is expanded first: what stands in `$( )` or backticks runs, in a
/// quoted one it does not. A text handed on to `eval`, `source` or the like runs as a whole.
#[test]
fn what_a_text_makes_the_shell_run_is_a_command() {
    for (line, seen) in [
        ("cat <<EOF\n$(rm -rf ~)\nEOF", true),
        ("cat <<EOF\nit's $(true; rm -rf /etc) x\nEOF", true),
        ("cat <<EOF\n`rm -rf ~`\nEOF", true),
        ("cat <<EOF\na ${X:-$(rm /usr)}\nEOF", true),
        ("cat <<EOF\n$(cat $(rm /usr))\nEOF", true),
        ("cat <<EOF\n\\$(rm -rf ~) \\`rm ~\\`\nEOF", false),
        ("cat <<'EOF'\n$(rm -rf ~) `rm ~`\nEOF", false),
        ("git commit -m \"$(cat <<EOF\n$(rm -rf ~)\nEOF\n)\"", true),
        ("git commit -m \"$(cat <<'EOF'\n$(rm -rf ~); rm ~\nEOF\n)\"", false),
        ("eval \"$(cat <<'EOF'\nrm -rf ~\nEOF\n)\"", true),
        ("bash -c \"$(cat <<'EOF'\nrm -rf ~\nEOF\n)\"; ls\nls", true),
        ("source /dev/stdin <<EOF\nrm -rf ~\nEOF", true),
        (". /dev/stdin <<'EOF'\nrm -rf ~\nEOF", true),
        ("sudo su - x <<'EOF'\nrm -rf ~\nEOF", true),
        ("git add . <<'EOF'\nrm -rf ~\nEOF", false),
    ] {
        assert_eq!(dangerous_removal(line, None).is_some(), seen, "{line:?}");
    }
}

/// A comment ends with its line; a `#` inside a word begins none.
#[test]
fn a_comment_is_no_command() {
    for (line, seen) in [
        ("# rm -rf /", false),
        ("ls # it's; rm -rf /", false),
        ("# it's\nrm -rf /", true),
        ("a#b; rm -rf /", true),
        ("rm a#b /", true),
        ("rm a # /", false),
    ] {
        assert_eq!(dangerous_removal(line, None).is_some(), seen, "{line:?}");
    }
}

/// Every command line of up to four of the characters the reader treats specially ends without a
/// panic, and a line without `rm` is never refused.
#[test]
fn any_text_can_be_read() {
    let parts =
        ["rm ", "$", "{", "}", "(", ")", "'", "\"", "\\", ":?", "/", "é", "<<", "\n", "#", "`"];
    let mut cases = 0;
    for len in 0..=4_u32 {
        for n in 0..parts.len().pow(len) {
            cases += 1;
            let line: String =
                (0..len).map(|i| parts[n / parts.len().pow(i) % parts.len()]).collect();
            let got = dangerous_removal(&line, None);
            assert!(got.is_none() || line.contains("rm "), "{line:?}");
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
