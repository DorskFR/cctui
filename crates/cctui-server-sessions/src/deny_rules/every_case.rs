//! Every short rule, and every pair of a stored and a sent list.

use super::*;

/// Every sequence of up to `max` of the pieces.
fn sequences(pieces: &[&str], max: u32) -> impl Iterator<Item = String> {
    (0..=max).flat_map(move |len| {
        (0..pieces.len().pow(len)).map(move |n| {
            (0..len).map(|i| pieces[n / pieces.len().pow(i) % pieces.len()]).collect()
        })
    })
}

/// `Tool`, `Tool(what)` with one `:*` at the very end if any, or `mcp__name`: of every sequence of
/// up to four pieces exactly those are rules that are built this way.
#[test]
fn a_rule_is_taken_exactly_when_claude_code_can_read_it() {
    let mut rules = std::collections::HashSet::new();
    for tail in sequences(&["Bash", "b", "7"], 3) {
        rules.insert(format!("Bash{tail}"));
        for what in sequences(&["Bash", "b", "7", " ", "mcp__", "*", "-"], 2) {
            if !what.trim().is_empty() {
                rules.insert(format!("Bash{tail}({what})"));
            }
            rules.insert(format!("Bash{tail}({what}:*)"));
        }
    }
    let names = sequences(&["Bash", "b", "7", "mcp__", "*", "-"], 3).filter(|n| !n.is_empty());
    rules.extend(names.map(|name| format!("mcp__{name}")));
    let mut cases = 0;
    let mut taken = 0;
    for text in sequences(&["Bash", "b", "7", "(", ")", ":*", " ", "\n", "mcp__", "*", "-"], 4) {
        cases += 1;
        taken += usize::from(is_rule(&text));
        assert_eq!(is_rule(&text), rules.contains(&text), "{text:?}");
    }
    assert!(taken > 300, "{taken}");
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every list of up to two of these entries.
fn lists() -> Vec<Value> {
    let entries = [
        json!({ "rule": "Bash(sudo *)", "on": true }),
        json!({ "rule": "Bash(sudo *)", "on": false }),
        json!({ "rule": " Bash(sudo *) " }),
        json!({ "rule": "Read(~/.aws/**)", "on": true }),
        json!({ "rule": "EnterWorktree", "on": true }),
    ];
    let mut out = vec![json!([])];
    for a in &entries {
        out.push(json!([a]));
        out.extend(entries.iter().map(|b| json!([a, b])));
    }
    out
}

/// What a list means: each rule once, as first written, on unless it says otherwise.
fn meaning(list: &Value) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for e in list.as_array().unwrap() {
        let rule = e["rule"].as_str().unwrap().trim().to_owned();
        if out.iter().all(|(r, _)| *r != rule) {
            out.push((rule, e["on"].as_bool().unwrap_or(true)));
        }
    }
    out
}

/// A write changes the list only when it carries another one; a client that does not know the
/// list keeps it.
#[test]
fn a_write_never_loses_a_deny_rule_by_accident() {
    let mut cases = 0;
    for stored in lists() {
        let mut settled = json!({ SETTING_KEY: stored });
        settle(&mut settled, None).unwrap();
        assert_eq!(meaning(&settled[SETTING_KEY]), meaning(&stored));
        for sent in lists() {
            cases += 1;
            let mut data = json!({ "nav": "left", SETTING_KEY: sent });
            let changed = settle(&mut data, Some(&settled)).unwrap();
            assert_eq!(changed, meaning(&sent) != meaning(&stored), "{stored} to {sent}");
            assert_eq!(meaning(&data[SETTING_KEY]), meaning(&sent));
            assert_eq!(data["nav"], "left");
        }
        let mut unaware = json!({ "nav": "left" });
        assert!(!settle(&mut unaware, Some(&settled)).unwrap());
        assert_eq!(unaware, json!({ "nav": "left", SETTING_KEY: settled[SETTING_KEY] }));
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A launch denies what the account denies, then every rule that is on, each once, and touches
/// nothing else.
#[test]
fn a_launch_denies_the_accounts_rules_and_the_users() {
    let mut cases = 0;
    for stored in lists() {
        let mut settled = json!({ SETTING_KEY: stored });
        settle(&mut settled, None).unwrap();
        let on: Vec<String> =
            meaning(&stored).into_iter().filter(|(_, on)| *on).map(|(rule, _)| rule).collect();
        assert_eq!(switched_on(Some(&settled)), on);
        for account in [
            None,
            Some(json!({ "editorMode": "vim" })),
            Some(json!({ "permissions": { "allow": ["Bash(ls *)"] } })),
            Some(json!({ "permissions": { "deny": ["EnterWorktree", "Task"], "allow": ["x"] } })),
        ] {
            cases += 1;
            let got = add_to(account.clone(), Some(&settled));
            if on.is_empty() {
                assert_eq!(got, account);
                continue;
            }
            let mut want = account.unwrap_or_else(|| json!({}));
            let mut deny = want["permissions"]["deny"].as_array().cloned().unwrap_or_default();
            for rule in &on {
                if !deny.contains(&json!(rule)) {
                    deny.push(json!(rule));
                }
            }
            want["permissions"]["deny"] = json!(deny);
            assert_eq!(got, Some(want), "{stored}");
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[test]
fn a_list_that_cannot_be_read_is_refused_whole() {
    let good = json!({ "rule": "Bash" });
    let long = format!("Bash({})", "x".repeat(MAX_RULE_CHARS - 6));
    let refused = |list: Value| {
        let mut data = json!({ SETTING_KEY: list });
        settle(&mut data, None).err().map(|e| e.status())
    };
    let bad = Some(StatusCode::BAD_REQUEST);
    for list in [
        json!("Bash"),
        json!({}),
        json!([good, {}]),
        json!([good, "Bash"]),
        json!([{ "rule": "sudo" }]),
    ] {
        assert_eq!(refused(list.clone()), bad, "{list}");
    }
    assert_eq!(refused(json!([{ "rule": long }])), None);
    assert_eq!(refused(json!([{ "rule": long.replace('(', "(x") }])), bad);
    assert_eq!(refused(json!(vec![good.clone(); MAX_RULES])), None);
    assert_eq!(refused(json!(vec![good; MAX_RULES + 1])), bad);
}
