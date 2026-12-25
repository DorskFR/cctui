use super::*;
use crate::hook_policy::daemon_exe;

const EVENTS: [HookEvent; 5] = [
    HookEvent::SessionStart,
    HookEvent::UserPromptSubmit,
    HookEvent::PreToolUse,
    HookEvent::PostToolUse,
    HookEvent::Stop,
];
/// What Claude Code calls the tools of each family.
const TOOLS: [(ToolClass, &str); 5] = [
    (ToolClass::Shell, "Bash|Monitor"),
    (ToolClass::FileEdit, "Edit|MultiEdit|NotebookEdit"),
    (ToolClass::FileWrite, "Write"),
    (ToolClass::Subagent, "Task|Agent"),
    (ToolClass::Any, "*"),
];

/// Every rule becomes one group at the end of its event's list, in the order of the policy, with a
/// matcher on the two tool events only; what was there stays, and what is not a list gives way. The
/// daemon's own commands run the installed daemon. Every list of up to two of the 25 rules, one
/// with a timeout and one of the daemon's, over every form of the settings.
#[test]
fn every_rule_is_added_to_the_end_of_its_event() {
    let exe = daemon_exe().unwrap();
    assert!(!exe.contains('\''), "the expected command quotes simply");
    let mut rules = Vec::new();
    for (i, event) in EVENTS.into_iter().enumerate() {
        for (j, (tool, names)) in TOOLS.into_iter().enumerate() {
            let timeout_secs = (j == i).then_some(7);
            let (command, run) = if j == (i + 1) % 5 {
                ("cctui-daemon a 'b' || exit 2".to_owned(), format!("'{exe}' a 'b' || exit 2"))
            } else {
                (format!("say '{i}{j}'"), format!("say '{i}{j}'"))
            };
            let mut hook = json!({ "type": "command", "command": run });
            if j == i {
                hook["timeout"] = json!(7);
            }
            let group = if [2, 3].contains(&i) {
                json!({ "matcher": names, "hooks": [hook] })
            } else {
                json!({ "hooks": [hook] })
            };
            rules.push((HookRule { event, tool, command, timeout_secs }, group));
        }
    }
    let mine = json!({ "matcher": "AskUserQuestion", "hooks": [] });
    let starts = [
        (Value::Null, json!({})),
        (json!(["x"]), json!({})),
        (json!({}), json!({})),
        (
            json!({ "PreToolUse": [&mine], "Other": 1 }),
            json!({ "PreToolUse": [&mine], "Other": 1 }),
        ),
        (json!({ "Stop": [&mine, &mine] }), json!({ "Stop": [&mine, &mine] })),
        (json!({ "PostToolUse": {} }), json!({ "PostToolUse": {} })),
    ];
    let mut cases = 0;
    let n = rules.len();
    let one = (0..n).map(|a| vec![a]);
    let two = (0..n * n).map(|i| vec![i / n, i % n]);
    for picked in std::iter::once(vec![]).chain(one).chain(two) {
        let policy = HookPolicy { rules: picked.iter().map(|i| rules[*i].0.clone()).collect() };
        for (start, kept) in &starts {
            cases += 1;
            let mut want = kept.clone();
            for event in EVENTS.map(|e| format!("{e:?}")) {
                let mut added = picked
                    .iter()
                    .filter(|i| format!("{:?}", rules[**i].0.event) == event)
                    .map(|i| rules[*i].1.clone())
                    .peekable();
                if added.peek().is_some() {
                    let before = kept[&event].as_array().cloned().unwrap_or_default();
                    want[&event] = before.into_iter().chain(added).collect();
                }
            }
            let mut got = start.clone();
            assert_eq!(ClaudeCode.apply(&policy, &mut got), Ok(()));
            assert_eq!(got, want, "{policy:?} over {start}");
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
