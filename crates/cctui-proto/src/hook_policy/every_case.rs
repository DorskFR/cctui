use super::*;
use serde_json::{Value, json};

const EVENTS: [HookEvent; 5] = [
    HookEvent::SessionStart,
    HookEvent::UserPromptSubmit,
    HookEvent::PreToolUse,
    HookEvent::PostToolUse,
    HookEvent::Stop,
];
const TOOLS: [ToolClass; 5] = [
    ToolClass::Shell,
    ToolClass::FileEdit,
    ToolClass::FileWrite,
    ToolClass::Subagent,
    ToolClass::Any,
];

fn rule(event: HookEvent, tool: ToolClass, command: &str, timeout_secs: Option<u32>) -> HookRule {
    HookRule { event, tool, command: command.to_owned(), timeout_secs }
}

fn guard(command: &str, timeout_secs: Option<u32>) -> HookRule {
    rule(HookEvent::PreToolUse, ToolClass::Shell, command, timeout_secs)
}

/// Every list of at most `max` of the `of` things.
fn lists(of: usize, max: u32) -> impl Iterator<Item = Vec<usize>> {
    (0..=max).flat_map(move |len| {
        (0..of.pow(len)).map(move |n| (0..len).map(|i| n / of.pow(i) % of).collect())
    })
}

/// A rule alone comes out without the spaces around its command, and with a tool only on the two
/// tool events. A blank one is nothing, whatever else it says. A command holds 4096 bytes, spaces
/// around it not counted, a timeout 1 to 600 seconds. Every event, tool, command and timeout.
#[test]
fn a_rule_is_cleaned_or_refused() {
    let long = "x".repeat(4096);
    let commands = [
        (String::new(), Ok("")),
        (" \n\t".to_owned(), Ok("")),
        ("a  b".to_owned(), Ok("a  b")),
        ("\n a  b ".to_owned(), Ok("a  b")),
        (format!(" {long} "), Ok(long.as_str())),
        (format!("{long}x"), Err("hook command longer than 4096 bytes")),
        ("é".repeat(2049), Err("hook command longer than 4096 bytes")),
    ];
    let timeouts = [None, Some(0), Some(1), Some(600), Some(601), Some(u32::MAX)];
    let mut cases = 0;
    for event in EVENTS {
        let of_a_tool = ["PreToolUse", "PostToolUse"].contains(&format!("{event:?}").as_str());
        for tool in TOOLS {
            for (command, clean) in &commands {
                for timeout in timeouts {
                    cases += 1;
                    let in_time = timeout.is_none_or(|t| (1..=600).contains(&t));
                    let want = clean.map_err(str::to_owned).and_then(|command| {
                        let tool = if of_a_tool { tool } else { ToolClass::Any };
                        match command {
                            "" => Ok(vec![]),
                            _ if in_time => Ok(vec![rule(event, tool, command, timeout)]),
                            _ => Err("hook timeout must be 1..=600 seconds".to_owned()),
                        }
                    });
                    let got = normalize_rules(vec![rule(event, tool, command, timeout)]);
                    assert_eq!(got, want, "{event:?} {tool:?} {timeout:?}");
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Rules that differ in one thing, two that are the same once cleaned, a blank one, a refused one.
/// The number says which are the same: 0 for none, 9 for the refused one.
fn palette() -> Vec<(u8, HookRule)> {
    let (pre, stop) = (HookEvent::PreToolUse, HookEvent::Stop);
    vec![
        (1, guard("a", None)),
        (1, guard(" a ", None)),
        (2, guard("a", Some(1))),
        (3, guard("a", Some(600))),
        (4, guard("b", None)),
        (5, rule(pre, ToolClass::Any, "a", None)),
        (6, rule(HookEvent::PostToolUse, ToolClass::Shell, "a", None)),
        (7, rule(stop, ToolClass::Shell, "a", None)),
        (7, rule(stop, ToolClass::Any, "a", None)),
        (0, guard(" ", None)),
        (9, guard("a", Some(601))),
    ]
}

/// The rules of the list as they should come out: each once, in order of first appearance; `None`
/// when one is refused.
fn cleaned(list: &[usize]) -> Option<Vec<u8>> {
    let palette = palette();
    let mut out = Vec::new();
    for at in list {
        let kind = palette[*at].0;
        if kind != 0 && !out.contains(&kind) {
            out.push(kind);
        }
    }
    (!out.contains(&9)).then_some(out)
}

fn written(kinds: &[u8]) -> Vec<HookRule> {
    let of = |kind: &u8| palette().into_iter().find(|(k, _)| k == kind).unwrap().1;
    let any =
        |r: HookRule| if r.event.takes_tool() { r } else { HookRule { tool: ToolClass::Any, ..r } };
    kinds.iter().map(of).map(any).collect()
}

fn listed(list: &[usize]) -> Vec<HookRule> {
    list.iter().map(|at| palette().swap_remove(*at).1).collect()
}

/// A list keeps the first of equal rules and its order, and one refused rule refuses all of it.
/// Every list of up to three of eleven rules.
#[test]
fn a_list_keeps_each_rule_once() {
    let mut cases = 0;
    for list in lists(palette().len(), 3) {
        cases += 1;
        let want = cleaned(&list).map(|kinds| written(&kinds));
        assert_eq!(normalize_rules(listed(&list)).ok(), want, "{list:?}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The inherited rules always come out, first and unchanged; additions follow. An addition that is
/// an inherited rule with another timeout is refused, naming the inherited one, unless exactly that
/// rule is inherited as well. Every list of up to two of eleven rules with every other.
#[test]
fn an_addition_never_changes_an_inherited_rule() {
    // Rules 1, 2 and 3 are the same guard with different timeouts.
    let twins = |a: u8, b: u8| a != b && a <= 3 && b <= 3;
    let all: Vec<_> = lists(palette().len(), 2).collect();
    for inherited in &all {
        for added in &all {
            let got = effective_rules(&listed(inherited), listed(added));
            let (Some(old), Some(new)) = (cleaned(inherited), cleaned(added)) else {
                let why = "hook timeout must be 1..=600 seconds".to_owned();
                assert_eq!(got, Err(AddOnlyError::Invalid(why)), "{inherited:?} + {added:?}");
                continue;
            };
            let fresh: Vec<_> = new.into_iter().filter(|kind| !old.contains(kind)).collect();
            let changed =
                fresh.iter().find_map(|kind| old.iter().find(|parent| twins(**parent, *kind)));
            let want = changed.map_or_else(
                || Ok(written(&[old.clone(), fresh.clone()].concat())),
                |parent| Err(AddOnlyError::Weakens(written(&[*parent]).remove(0))),
            );
            assert_eq!(got, want, "{inherited:?} + {added:?}");
        }
    }
    println!("akashi: {{\"cases\": {}, \"complete\": true}}", all.len() * all.len());
}

/// 64 different rules fit, 65 do not, whether from one list or two; one that is there twice counts
/// once. Every split of 63 to 66 rules, without and with one rule in both halves.
#[test]
fn at_most_64_different_rules_fit() {
    let mut cases = 0;
    for total in 63..=66 {
        let rules: Vec<_> = (0..total).map(|i| guard(&format!("r{i}"), None)).collect();
        for split in 0..=total {
            for twice in [false, true] {
                cases += 1;
                let (old, new) = rules.split_at(split);
                let mut new = new.to_vec();
                new.extend(old.first().filter(|_| twice).cloned());
                let want = if total <= 64 {
                    Ok(rules.clone())
                } else {
                    Err(AddOnlyError::Invalid("at most 64 hook rules".to_owned()))
                };
                assert_eq!(effective_rules(old, new), want, "{split} of {total}");
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The refusal tells the rule, its event and the timeout that stands; the side-door guard is on
/// every shell call, blocks when it cannot run and is a valid rule. Both limits of a timeout.
#[test]
fn a_refusal_says_what_stands() {
    for (timeout, said) in
        [(None, "of the default and"), (Some(1), "of 1s and"), (Some(600), "of 600s and")]
    {
        let told = AddOnlyError::Weakens(guard("deny", timeout)).to_string();
        for part in ["add-only", "`deny`", "PreToolUse", said] {
            assert!(told.contains(part), "{told}");
        }
    }
    assert_eq!(AddOnlyError::Invalid("why".to_owned()).to_string(), "why");

    let side_door = guard("cctui-daemon hook-shim no-direct-harness || exit 2", Some(10));
    assert_eq!(no_direct_harness_rule(), side_door);
    assert_eq!(normalize_rules(vec![side_door.clone()]), Ok(vec![side_door]));
    for (adapter, takes) in
        [("claude-code", true), ("codex", true), ("opencode", false), ("Codex", false), ("", false)]
    {
        assert_eq!(supports_hook_policy(adapter), takes, "{adapter:?}");
    }
    println!("akashi: {{\"cases\": 10, \"complete\": true}}");
}

/// A launch carries the policy it was given, or none: absent, empty and unreadable are all none.
/// Every form of the field, in a payload that is an object or not.
#[test]
fn a_launch_payload_has_a_policy_or_none() {
    let rules = json!([no_direct_harness_rule()]);
    let kept = Some(HookPolicy { rules: vec![no_direct_harness_rule()] });
    let fields: [(Value, Option<HookPolicy>); 7] = [
        (json!({ "rules": &rules }), kept.clone()),
        (json!({ "rules": &rules, "later": 1 }), kept),
        (json!({ "rules": [] }), None),
        (json!({}), None),
        (json!({ "rules": [{ "event": "Never", "command": "x" }] }), None),
        (rules, None),
        (Value::Null, None),
    ];
    for (field, want) in &fields {
        assert_eq!(
            from_dispatch_payload(&json!({ "hook_policy": field, "p": 1 })),
            *want,
            "{field}"
        );
        assert_eq!(from_dispatch_payload(&json!({ "hook_rules": field })), None, "{field}");
        assert_eq!(from_dispatch_payload(&json!([field])), None, "{field}");
    }
    println!("akashi: {{\"cases\": {}, \"complete\": true}}", fields.len() * 3);
}
