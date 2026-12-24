//! Every small patch and every order of guard answers: what a patch changes is what the guard
//! sees, and no file the guard refuses goes through.

use super::*;
use std::cell::Cell;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every order of up to `max` of the `items`, with repeats.
fn orders<T: Copy>(items: &[T], max: usize) -> Vec<Vec<T>> {
    let mut all = vec![Vec::new()];
    let mut longest = all.clone();
    for _ in 0..max {
        longest = longest
            .iter()
            .flat_map(|list| items.iter().map(move |i| [list.as_slice(), &[*i]].concat()))
            .collect();
        all.extend_from_slice(&longest);
    }
    all
}

fn payload(input: &Value) -> Value {
    json!({"session_id": "s", "cwd": "/w", "tool_name": "apply_patch", "tool_input": input})
}

/// The text of one file's section, the tool Claude would use, and the inputs the guard must see.
type Section = (&'static str, &'static str, fn() -> Vec<Value>);

const SECTIONS: [Section; 7] = [
    ("*** Add File: new.rs\n+a\n+\n+*** Delete File: no\n", "Write", || {
        vec![json!({"file_path": "new.rs", "content": "a\n\n*** Delete File: no\n"})]
    }),
    ("*** Add File: a b.txt \n", "Write", || vec![json!({"file_path": "a b.txt", "content": ""})]),
    ("*** Delete File: gone\n\n", "Write", || vec![json!({"file_path": "gone", "content": ""})]),
    ("*** Update File: /w/up \n@@ fn x\n a\n-b\n+c\n@@\n-d\n", "Edit", || {
        vec![json!({"file_path": "/w/up", "old_string": "a\nb\n\nd", "new_string": "a\nc\n"})]
    }),
    ("*** Update File: from\n*** Move to: to\n@@\n-x\n+y\n*** End of File\n", "Edit", || {
        ["from", "to"].map(|f| json!({"file_path": f, "old_string": "x", "new_string": "y"})).into()
    }),
    ("*** Update File: only\n*** Move to: moved\n", "Edit", || {
        ["only", "moved"]
            .map(|f| json!({"file_path": f, "old_string": "", "new_string": ""}))
            .into()
    }),
    (
        "*** Update File: doc\n@@\n *** End Patch\n *** Delete File: x\n-a\n *** End of File\n",
        "Edit",
        || {
            let kept = "*** End Patch\n*** Delete File: x\n";
            vec![json!({
                "file_path": "doc",
                "old_string": format!("{kept}a\n*** End of File"),
                "new_string": format!("{kept}*** End of File"),
            })]
        },
    ),
];

/// The guard sees each file a patch touches, in order, as the edit or write Claude would have
/// asked for, the rest of the payload as it was; a rule for one tool sees only that tool's files.
/// Every patch of up to 3 sections. A context line stays one
/// when it reads like a marker, short of the last line of the patch.
#[test]
fn the_guard_sees_every_file_of_a_patch() {
    let mut cases = 0;
    for sections in orders(&SECTIONS, 3) {
        let body: String = sections.iter().map(|s| s.0).collect();
        let whole = format!("*** Begin Patch\n{body}*** End Patch\n");
        let indented = format!("*** Begin Patch\n*** Environment ID: e\n{body}  *** End Patch");
        for (tools, shown) in [
            (Tools::Any, &["Edit", "Write"][..]),
            (Tools::Edit, &["Edit"]),
            (Tools::Write, &["Write"]),
        ] {
            cases += 1;
            let patch = if cases % 2 == 0 { &whole } else { &indented };
            let call = payload(&json!({"command": patch}));
            let got = claude_payloads(&call, tools);
            if sections.is_empty() {
                assert!(got.is_err());
                continue;
            }
            let mut want = Vec::new();
            for (_, tool, inputs) in sections.iter().filter(|s| shown.contains(&s.1)) {
                for input in inputs() {
                    want.push(json!({
                        "session_id": "s", "cwd": "/w", "tool_name": tool, "tool_input": input,
                    }));
                }
            }
            assert_eq!(got, Ok(Some(want)), "{tools:?} {patch}");
        }
    }
    searched(cases);
}

/// The old text of an edit is its context and removed lines, the new one its context and added
/// lines, a blank line between hunks; any other line refuses the patch. Every hunk of up to 5.
#[test]
fn an_edit_carries_its_lines() {
    let lines = [" a", "-b", "+c", "", "@@", "@@ fn x", "*** End of File", "d"];
    let mut cases = 0;
    for hunk in orders(&lines, 4) {
        cases += 1;
        let body: String = hunk.iter().flat_map(|l| [*l, "\n"]).collect();
        let got = parse_patch(&format!("*** Begin Patch\n*** Update File: f\n{body}*** End Patch"));
        if hunk.contains(&"d") {
            assert!(got.is_err(), "{hunk:?}");
            continue;
        }
        let text: Vec<&str> = hunk.iter().copied().filter(|l| !l.starts_with("***")).collect();
        let first = text.iter().position(|l| !l.starts_with("@@")).unwrap_or(text.len());
        let side = |other: char| {
            let own = text[first..].iter().filter(|l| !l.starts_with(other));
            let own = own.map(|l| if l.starts_with("@@") { "" } else { l.get(1..).unwrap_or("") });
            own.collect::<Vec<_>>().join("\n")
        };
        let want =
            FileOp::Update { path: "f".into(), move_to: None, old: side('+'), new: side('-') };
        assert_eq!(got, Ok(vec![want]), "{hunk:?}");
    }
    searched(cases);
}

/// A patch that is cut short, not begun, or holds a line that belongs to no file is refused with
/// the guard not even asked; so is a payload without a patch or that is not JSON.
#[test]
fn what_cannot_be_read_is_blocked() {
    let whole: String = SECTIONS.iter().map(|s| s.0).collect();
    let whole = format!("*** Begin Patch\n{whole}*** End Patch");
    let mut bad: Vec<String> =
        whole.match_indices('\n').map(|(i, _)| whole[..i].to_owned()).collect();
    // Cut after an indented end, that line is the last one and ends the patch.
    bad.retain(|cut| !cut.contains("*** End Patch"));
    bad.push(whole.replacen("*** Begin Patch\n", "", 1));
    for line in ["x", "+x", "*** Move to: b", "*** Add File:", "*** Delete File: a\n+x"] {
        bad.push(format!("*** Begin Patch\n{line}\n*** End Patch"));
    }
    bad.push("*** Begin Patch\n*** Add File: a\nx\n*** End Patch".to_owned());
    bad.push("*** Begin Patch\n*** Add File: a\n*** Move to: b\n*** End Patch".to_owned());
    let mut calls: Vec<String> =
        bad.iter().map(|b| payload(&json!({"command": b})).to_string()).collect();
    for input in [json!(null), json!({}), json!({"command": 1}), json!(["x"]), json!("")] {
        calls.push(payload(&input).to_string());
    }
    calls.extend([String::new(), "not json".to_owned()]);
    for call in &calls {
        let out = decide(call, Tools::Any, |_| panic!("asked about {call}"));
        assert_eq!((out.code, out.stdout.as_str()), (2, ""), "{call}");
        assert!(out.stderr.starts_with("cctui hook-shim: "), "{call}");
    }
    let wrapped = format!("apply_patch <<'EOF'\n{whole}\nEOF\n");
    for input in [
        json!(wrapped),
        json!({"command": wrapped}),
        json!({"input": wrapped}),
        json!({"command": 1, "patch": wrapped}),
    ] {
        let got = claude_payloads(&payload(&input), Tools::Any).unwrap().unwrap();
        assert_eq!(got.len(), 9, "{input}");
    }
    searched(calls.len() + 4);
}

fn answer(decision: &str) -> String {
    json!({"hookSpecificOutput": {"permissionDecision": decision, "x": 1}}).to_string()
}

/// The first refusal, by exit 2, `deny`, `block` or `ask`, is the answer and ends the asking, with
/// an exit code that lets the harness read it; `ask` turns
/// into `deny`, which the harness does not let through. Else the last failure, else the last
/// answer. Every order of answers for up to 3 files; any other tool is asked about once, as it is.
#[test]
fn the_first_refusal_is_the_answer() {
    let (allow, deny, ask) = (answer("allow"), answer("deny"), answer("ask"));
    let spaced = format!(" {ask}\n");
    let block = json!({"decision": "block", "reason": "r"}).to_string();
    let approve = json!({"decision": "approve"}).to_string();
    let answers = [
        (0, "", false),
        (0, "words", false),
        (0, "{}", false),
        (0, allow.as_str(), false),
        (1, "", false),
        (127, "words", false),
        (2, "", true),
        (0, deny.as_str(), true),
        (1, deny.as_str(), true),
        (0, ask.as_str(), true),
        (0, spaced.as_str(), true),
        (0, block.as_str(), true),
        (1, block.as_str(), true),
        (0, approve.as_str(), false),
    ];
    let mut cases = 0;
    for given in orders(&answers, 3) {
        cases += 1;
        let files: String = ["0", "1", "2"][..given.len()]
            .iter()
            .flat_map(|i| ["*** Delete File: ", i, "\n"])
            .collect();
        let patch = json!(format!("*** Begin Patch\n{files}*** End Patch"));
        let other = json!({"tool_name": "Bash", "tool_input": {"command": patch}});
        let calls = [Some(payload(&patch)), (given.len() == 1).then_some(other)];
        for call in calls.into_iter().flatten().filter(|_| !given.is_empty()) {
            let asked = Cell::new(0);
            let out = decide(&call.to_string(), Tools::Any, |seen| {
                let i = asked.replace(asked.get() + 1);
                if call["tool_name"] == "Bash" {
                    assert_eq!(*seen, call);
                } else {
                    assert_eq!(seen["tool_input"]["file_path"], json!(i.to_string()));
                }
                let (code, stdout, _) = given[i];
                Outcome { code, stdout: stdout.to_owned(), stderr: format!("file {i}") }
            });
            let refused = given.iter().position(|a| a.2);
            let decides =
                refused.or_else(|| given.iter().rposition(|a| a.0 != 0)).unwrap_or(given.len() - 1);
            let (code, stdout, denies) = given[decides];
            let code = if denies && code != BLOCK { 0 } else { code };
            let stdout = if stdout.trim() == ask { deny.as_str() } else { stdout };
            let want =
                Outcome { code, stdout: stdout.to_owned(), stderr: format!("file {decides}") };
            assert_eq!(out, want, "{given:?}");
            assert_eq!(asked.get(), refused.map_or(given.len(), |i| i + 1), "{given:?}");
        }
    }
    let nothing = payload(&json!("*** Begin Patch\n*** Delete File: a\n*** End Patch"));
    let out = decide(&nothing.to_string(), Tools::Edit, |_| panic!("no edit in it"));
    assert_eq!(out, Outcome { code: 0, stdout: String::new(), stderr: String::new() });
    searched(cases + 1);
}

/// The files the guard is asked about, answering `block` for `refused`, and whether the call stops.
fn asked(patch: &str, refused: &str) -> (Vec<String>, bool) {
    let files = std::cell::RefCell::new(Vec::new());
    let out = decide(&payload(&json!(patch)).to_string(), Tools::Any, |seen| {
        let file = seen["tool_input"]["file_path"].as_str().unwrap().to_owned();
        let refuse = file == refused;
        files.borrow_mut().push(file);
        let stdout = if refuse { r#"{"decision":"block"}"# } else { "{}" };
        Outcome { code: 0, stdout: stdout.to_owned(), stderr: String::new() }
    });
    (files.into_inner(), out.stdout.contains("block"))
}

/// A context line that reads like the end of the patch hides no file after it.
#[test]
fn no_file_hides_behind_a_context_line() {
    let patch = "*** Begin Patch\n*** Update File: notes.md\n@@\n *** End Patch\n-a\n+b\n\
                 *** Delete File: secrets.env\n*** End Patch";
    assert_eq!(asked(patch, "").0, ["notes.md", "secrets.env"]);
}

/// A refusal in the older form stops the patch, a later file being fine or not.
#[test]
fn an_older_refusal_is_not_lost() {
    let patch = "*** Begin Patch\n*** Delete File: a\n*** Delete File: b\n*** End Patch";
    assert_eq!(asked(patch, "a"), (vec!["a".to_owned()], true));
}
