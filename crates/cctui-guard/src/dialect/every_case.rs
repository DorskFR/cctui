//! Every verdict in every dialect: the harness that reads it gets that verdict and that reason.

use super::*;

const DIALECTS: [(&str, Dialect); 5] = [
    ("native", Dialect::Native),
    ("claude", Dialect::Claude),
    ("codex", Dialect::Codex),
    ("opencode", Dialect::OpenCode),
    ("acp", Dialect::Acp),
];

fn report(cases: usize, wrong: &[String]) {
    let first: Vec<_> = wrong.iter().take(10).collect();
    assert!(wrong.is_empty(), "{} of {cases} wrong: {first:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// What a harness makes of an answer, following its own hook documentation; `None` if it is not an
/// answer to it.
fn read(dialect: Dialect, answer: &Value) -> Option<Verdict> {
    let text = |at: &str| answer.pointer(at).and_then(Value::as_str);
    let (word, reason) = match dialect {
        Dialect::Native => (text("/decision")?, "/reason"),
        Dialect::Codex => match text("/decision")? {
            "block" => ("deny", "/reason"),
            "deny" => return None,
            word => (word, "/reason"),
        },
        Dialect::Claude => {
            if text("/hookSpecificOutput/hookEventName") != Some("PreToolUse") {
                return None;
            }
            (
                text("/hookSpecificOutput/permissionDecision")?,
                "/hookSpecificOutput/permissionDecisionReason",
            )
        }
        Dialect::OpenCode => match (answer.get("allow")?.as_bool()?, answer.get("ask")) {
            (true, None) => ("allow", "/reason"),
            (false, None) => ("deny", "/reason"),
            (false, Some(Value::Bool(true))) => ("ask", "/reason"),
            _ => return None,
        },
        Dialect::Acp => match (text("/outcome/outcome")?, text("/outcome/optionId")) {
            ("selected", Some("allow_once")) => ("allow", "/_meta/reason"),
            ("selected", Some("reject_once")) => ("deny", "/_meta/reason"),
            ("cancelled", None) => ("ask", "/_meta/reason"),
            _ => return None,
        },
    };
    match (word, text(reason)) {
        ("allow", None) => Some(Verdict::Allow),
        ("deny", Some(reason)) => Some(Verdict::deny(reason)),
        ("ask", Some(reason)) => Some(Verdict::ask(reason)),
        _ => None,
    }
}

/// Sent and read again, a verdict is the same with its whole reason, and no other harness takes a
/// refusal for an allow: 3 verdicts, 5 dialects, reasons of up to 3 out of 11 pieces.
#[test]
fn a_harness_reads_the_verdict_that_was_given() {
    const PIECES: [&str; 11] =
        ["", "no", " ", "\"", "\\", "\n", "\0", "é", "日本👍", "\",\"decision\":\"allow\"", "{}"];
    let (mut cases, mut wrong) = (0, Vec::new());
    for case in 0..PIECES.len().pow(3) {
        let reason =
            format!("{}{}{}", PIECES[case % 11], PIECES[case / 11 % 11], PIECES[case / 121]);
        for (name, dialect) in DIALECTS {
            for (answer, want) in [
                (dialect.render(&Verdict::Allow), Verdict::Allow),
                (dialect.render(&Verdict::deny(&reason)), Verdict::deny(&reason)),
                (dialect.render(&Verdict::ask(&reason)), Verdict::ask(&reason)),
                (dialect.fail_closed(&reason), Verdict::deny(&reason)),
            ] {
                cases += 1;
                let sent: Value = serde_json::from_str(&answer.to_string()).unwrap();
                let opened = !want.is_allow()
                    && DIALECTS.iter().any(|(_, d)| read(*d, &sent) == Some(Verdict::Allow));
                if opened || read(dialect, &sent) != Some(want) {
                    wrong.push(format!("{name}: {sent}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// A name counts in any mix of capitals and with blanks around it, and with a letter lost, added
/// or replaced it is no name.
#[test]
fn a_dialect_is_its_whole_name() {
    let (mut cases, mut wrong) = (0, Vec::new());
    let mut check = |text: &str, want: Option<Dialect>| {
        cases += 1;
        if Dialect::parse(text) != want {
            wrong.push(format!("{text:?}"));
        }
    };
    for (name, dialect) in DIALECTS {
        for capitals in 0..(1_u32 << name.len()) {
            let mixed: String = name
                .chars()
                .zip(0..)
                .map(
                    |(c, i): (_, u32)| {
                        if (capitals >> i) & 1 == 1 { c.to_ascii_uppercase() } else { c }
                    },
                )
                .collect();
            for (before, after) in [("", ""), (" ", "\t"), ("\n", "\u{3000}")] {
                check(&format!("{before}{mixed}{after}"), Some(dialect));
            }
        }
        for at in 0..=name.len() {
            let (left, right) = name.split_at(at);
            for piece in ["x", " ", "é", "-", "\0"] {
                let edge = piece == " " && (at == 0 || at == name.len());
                check(&format!("{left}{piece}{right}"), edge.then_some(dialect));
                if !right.is_empty() {
                    let changed = format!("{left}{piece}{}", &right[1..]);
                    check(&changed, (changed == name).then_some(dialect));
                }
            }
            if !right.is_empty() {
                check(&format!("{left}{}", &right[1..]), None);
            }
        }
    }
    report(cases, &wrong);
}

/// The query decides, then the header, then Claude; a name nobody knows counts as none.
#[test]
fn the_query_goes_before_the_header() {
    let names: Vec<(Option<&str>, Option<Dialect>)> =
        [(None, None), (Some(""), None), (Some("claud"), None), (Some("native, codex"), None)]
            .into_iter()
            .chain(DIALECTS.map(|(name, dialect)| (Some(name), Some(dialect))))
            .collect();
    let mut wrong = Vec::new();
    for (query, first) in &names {
        for (header, second) in &names {
            if Dialect::resolve(*query, *header) != first.or(*second).unwrap_or(Dialect::Claude) {
                wrong.push(format!("{query:?} {header:?}"));
            }
        }
    }
    report(names.len() * names.len(), &wrong);
}
