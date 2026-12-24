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
    ] {
        assert_eq!(dangerous_removal(line, Some(CWD)).map(|d| d.risk), risk, "{line}");
    }
    for path in CRITICAL_PATHS {
        let got = dangerous_removal(&format!("rm {path}"), None);
        assert_eq!(got.map(|d| d.risk), Some(CriticalPath), "{path}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every command line of up to four of the characters the reader treats specially ends without a
/// panic, and a line without `rm` is never refused.
#[test]
fn any_text_can_be_read() {
    let parts = ["rm ", "$", "{", "}", "(", ")", "'", "\"", "\\", ":?", "/", "é"];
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
