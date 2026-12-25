//! Every small prompt and rule list: compiled into what was written, and never into a weaker rule.

use super::*;
use crate::parser::parse_guard_rules_str;
use crate::rules::{check_rules, names_only_tools};
use serde_json::{Value, json};

fn sequences<T: Copy>(blocks: &[T], most: usize) -> Vec<Vec<T>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..most {
        let last = all[from..].to_vec();
        from = all.len();
        for sequence in &last {
            for block in blocks {
                let mut next = sequence.clone();
                next.push(*block);
                all.push(next);
            }
        }
    }
    all
}

fn report(cases: usize, wrong: &[String]) {
    let first: Vec<_> = wrong.iter().take(10).collect();
    assert!(wrong.is_empty(), "{} of {cases} wrong: {first:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

#[derive(Clone, Copy)]
enum Line {
    Prose,
    Title,
    Step,
    Fence,
    /// `[guard]`, and whether its version exists.
    Guard(bool),
    /// `[network-default]`, and its value if it is one.
    Network(Option<NetworkDefault>),
}

const PROSE: (&str, Line) = ("prose é", Line::Prose);
const V1: (&str, Line) = ("[guard]: v1", Line::Guard(true));
const V2: (&str, Line) = ("[guard]: v2", Line::Guard(false));
const ALLOW: (&str, Line) =
    ("[network-default]: allow", Line::Network(Some(NetworkDefault::Allow)));
const DENY: (&str, Line) = (" [Network-Default] : DENY", Line::Network(Some(NetworkDefault::Deny)));
const STEP: (&str, Line) = ("# Step 1: A", Line::Step);

/// The egress default of a prompt, or that it is refused.
fn header(lines: &[(&str, Line)]) -> Result<Option<NetworkDefault>, ()> {
    let (mut fenced, mut guard, mut network) = (false, None, None);
    for (_, line) in lines {
        match line {
            Line::Fence => fenced = !fenced,
            _ if fenced => {}
            Line::Step => break,
            Line::Guard(known) => guard = guard.or(Some(*known)),
            Line::Network(value) => network = network.or(Some(*value)),
            Line::Prose | Line::Title => {}
        }
    }
    if guard == Some(false) { Err(()) } else { network.map_or(Ok(None), |v| v.map(Some).ok_or(())) }
}

fn headers(before: &str, blocks: &[(&str, Line)], most: usize) {
    let mut wrong = Vec::new();
    let all = sequences(blocks, most);
    for lines in &all {
        let texts: Vec<&str> = lines.iter().map(|(text, _)| *text).collect();
        let text = format!("{before}{}", texts.join("\n"));
        let got = Workflow::compile(&text).map(|w| w.network_default).map_err(|_| ());
        if got != header(lines) {
            wrong.push(format!("{text:?}: {got:?}"));
        }
    }
    report(all.len(), &wrong);
}

/// The first `[guard]` and the first `[network-default]` above the steps count, and a value nobody
/// knows is refused: all sequences of up to 4 out of 10 lines.
#[test]
fn the_first_header_of_a_kind_counts() {
    let more = [
        ("", Line::Prose),
        (" [GUARD] : 1", Line::Guard(true)),
        ("[guard]", Line::Guard(false)),
        ("[network-default]: 許可", Line::Network(None)),
    ];
    headers("", &[&[PROSE, V1, V2, ALLOW, DENY, STEP][..], &more].concat(), 4);
}

/// A title above the steps does not end the headers: all sequences of up to 4 out of 6 lines.
#[test]
fn a_title_does_not_end_the_headers() {
    headers("", &[("# My task", Line::Title), PROSE, V2, ALLOW, DENY, STEP], 4);
}

/// A header in a code block is an example, and a byte order mark hides nothing: all sequences of
/// up to 4 out of 6 lines.
#[test]
fn a_header_in_a_code_block_is_an_example() {
    headers("\u{feff}", &[("```", Line::Fence), PROSE, V2, ALLOW, DENY, STEP], 4);
}

/// A rule is empty, the star alone, or its words without blanks around them, and stays the same
/// when written and read again: up to 4 out of 8 words between commas.
#[test]
fn a_rule_is_the_words_between_its_commas() {
    let (mut wrong, none) = (Vec::new(), HashMap::new());
    let all = sequences(&["Read", "git commit -m é", "*", "", " ", " 日本\t", "a:b", "net-a"], 4);
    for words in &all {
        let raw = words.join(",");
        let named: Vec<&str> = words.iter().map(|w| w.trim()).filter(|w| !w.is_empty()).collect();
        let want = match words.as_slice() {
            [] | ["" | " "] => Rule::Unrestricted,
            ["*"] => Rule::Wildcard,
            _ => Rule::List(strings(&named)),
        };
        let rule = Rule::from_raw(&raw);
        let json = serde_json::to_string(&rule).unwrap();
        if rule != want
            || serde_json::from_str::<Rule>(&json).ok().as_ref() != Some(&rule)
            || Rule::from_raw(&rule.to_raw()).expand(&none) != rule.expand(&none)
        {
            wrong.push(format!("{raw:?}: {rule:?}"));
        }
    }
    report(all.len(), &wrong);
}

/// A set stands for every word that can be reached through it, and a circle ends: all 8192 ways
/// for three sets to name each other, `Read` and a word with a comma.
#[test]
fn a_set_gives_every_word_it_reaches() {
    const NAMES: [&str; 4] = ["a", "b", "c", "Read"];
    let mut wrong = Vec::new();
    for case in 0..8192_u32 {
        let members = |set: u32| (0..4_u32).filter(move |m| (case >> (4 * set + m)) & 1 == 1);
        let mut sets: HashMap<String, Vec<String>> = (0..3_u32)
            .zip(NAMES)
            .map(|(i, name)| {
                (name.to_owned(), members(i).map(|m| NAMES[m as usize].to_owned()).collect())
            })
            .collect();
        let comma = case >> 12 == 1;
        if comma {
            sets.entry("c".to_owned()).or_default().push("x, y".to_owned());
        }
        let mut reached = HashSet::from([0]);
        for _ in 0..3 {
            let next: Vec<u32> =
                reached.iter().filter(|set| **set < 3).flat_map(|set| members(*set)).collect();
            reached.extend(next);
        }
        let mut want = Vec::new();
        if reached.contains(&3) {
            want.push("Read");
        }
        if comma && reached.contains(&2) {
            want.push("x, y");
        }
        let got = Rule::List(strings(&[" a "])).expand(&sets);
        let mut words: Vec<&str> =
            got.iter().map(String::as_str).filter(|w| !sets.contains_key(*w)).collect();
        words.sort_unstable();
        words.dedup();
        if words != want {
            wrong.push(format!("{sets:?}: {got:?}"));
        }
    }
    report(8192, &wrong);
}

const TOOLS: [&str; 3] = ["Read", "Write", "mcp__a__b"];
const COMMANDS: [&str; 2] = ["git log", "rm x"];
const EVERYTHING: &[&str] = &["Read", "Write", "mcp__a__b", "git log", "rm x"];
/// What can be written in a rule, and the calls it names.
const NAMED: [(&str, &[&str]); 11] = [
    ("*", EVERYTHING),
    ("every", EVERYTHING),
    ("Read", &["Read"]),
    ("git log", &["git log"]),
    ("Bash", &COMMANDS),
    ("all-read", &["Read", "git log"]),
    ("mcp__a", &["mcp__a__b"]),
    ("none", &[]),
    ("deep", &[]),
    ("loop", &[]),
    ("typo", &[]),
];

fn runs(call: &str, allowed: &[String], disallowed: &[String]) -> bool {
    let (tool, input) = if COMMANDS.contains(&call) {
        ("Bash", json!({ "command": call }))
    } else {
        (call, json!({}))
    };
    check_rules(tool, &input, allowed, disallowed).0
}

/// `[disallowed]` wins, except that `*` there leaves what `[allowed]` names; an `[allowed]` that is
/// written never lets through a call it does not name.
fn decisions(calls: &[&str]) {
    let sets = parse_guard_rules_str(
        "[every]: *\n[all-read]: Read, git log\n[none]:\n[deep]: none\n[loop]: loop\n",
    );
    let rule = |words: &[(&str, &[&str])]| {
        let raw: Vec<&str> = words.iter().map(|(word, _)| *word).collect();
        Rule::from_raw(&raw.join(", "))
    };
    let star = |words: &[(&str, &[&str])]| words.iter().any(|(_, names)| *names == EVERYTHING);
    let mut wrong = Vec::new();
    let mut cases = 0;
    for allow in sequences(&NAMED, 2) {
        for deny in sequences(&NAMED, 1) {
            let (allowed, disallowed) =
                (rule(&allow).expand_allowed(&sets), rule(&deny).expand(&sets));
            for call in calls {
                // A step of tool names alone says nothing about the shell: lint warns.
                if COMMANDS.contains(call) && names_only_tools(&allowed) {
                    continue;
                }
                cases += 1;
                let named = allow.iter().any(|(_, names)| names.contains(call));
                let want = if star(&deny) {
                    named && !star(&allow)
                } else {
                    !deny.iter().any(|(_, names)| names.contains(call))
                        && (allow.is_empty() || named)
                };
                if runs(call, &allowed, &disallowed) != want {
                    let words = |list: &[(&str, &[&str])]| {
                        list.iter().map(|(word, _)| (*word).to_owned()).collect::<Vec<_>>()
                    };
                    wrong.push(format!("{call}: {:?} {:?}", words(&allow), words(&deny)));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// Tools against up to two allowed words and one disallowed, all out of 11.
#[test]
fn a_tool_runs_only_when_the_step_names_it() {
    decisions(&TOOLS);
}

/// The same for shell commands.
#[test]
fn a_command_runs_only_when_the_step_names_it() {
    decisions(&COMMANDS);
}

/// An empty set allows nothing and forbids nothing, not even a call that contains its name.
#[test]
fn an_empty_set_names_no_call() {
    let sets = parse_guard_rules_str("[none]:\n[deep]: none\n");
    for name in ["none", "deep"] {
        let rule = Rule::from_raw(name);
        for (tool, input) in [
            ("Bash", json!({ "command": "npm test > out.txt" })),
            ("Bash", json!({ "command": format!("{name} x") })),
            ("Read", json!({ "file_path": name })),
            ("mcp__a__b", json!({ "query": name })),
        ] {
            let runs = |allowed: &[String], disallowed: &[String]| {
                check_rules(tool, &input, allowed, disallowed).0
            };
            assert!(runs(&[], &rule.expand(&sets)), "[disallowed]: {name}: {tool} {input}");
            assert!(!runs(&rule.expand_allowed(&sets), &[]), "[allowed]: {name}: {tool} {input}");
        }
    }
}

/// The engine reads `[allowed]` that way too.
#[test]
fn an_empty_set_does_not_open_a_step() {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::engine::WorkflowEngine::new(
        Workflow::compile("# Step 1\n[allowed]: none\n").unwrap().into_steps(),
        parse_guard_rules_str("[none]:\n"),
        dir.path().join("state"),
        dir.path().join("policy.json"),
        Vec::new(),
        dir.path().to_path_buf(),
        None,
        false,
    );
    for (tool, input) in
        [("Write", json!({ "file_path": "x" })), ("Bash", json!({ "command": "rm x" }))]
    {
        assert!(!engine.check(tool, &input).is_allow(), "{tool}");
    }
}

/// An `[allowed]` that is written but names nothing is refused, and so is step 0, which the engine
/// does not guard; an empty line stays unrestricted.
#[test]
fn a_step_that_would_not_be_guarded_is_refused() {
    let mut wrong = Vec::new();
    let mut check = |text: &str, loads: bool, want: bool| {
        if loads != want {
            wrong.push(text.to_owned());
        }
    };
    let raws = [("", true), ("*", true), ("x", true), (",", false), (" , ,", false)];
    for (raw, want) in raws {
        for id in 0..3 {
            let text = format!("# Step {id}: A\n[allowed]: {raw}\n[transition]: Exit\n");
            check(&text, Workflow::compile(&text).is_ok(), want && id > 0);
        }
    }
    let lists =
        [("[\"x\"]", true), ("[\"\", \"x\"]", true), ("[]", false), ("[\"\", \" \"]", false)];
    for (list, want) in lists {
        for id in 0..3 {
            let first = r#"{"id": 7, "transition": {"exit": true}}"#;
            let text = format!(
                r#"{{"steps": [{first}, {{"id": {id}, "allowed": {{"list": {list}}}, "transition": {{}}}}]}}"#
            );
            check(&text, Workflow::from_json(&text).is_ok(), want && id > 0);
        }
    }
    report(27, &wrong);
}

/// The ways to write each part of a step, with what they mean.
const ALLOWED: [(&str, &str); 3] =
    [("", ""), ("[allowed]: *\n", "*"), (" [Allowed]: all-read,git log\n", "all-read|git log")];
const DISALLOWED: [(&str, &str); 3] =
    [("", ""), ("[disallowed]:\n", ""), ("[disallowed]: git push, , é\n", "git push|é")];
const NETWORK: [(&str, &[&str]); 3] =
    [("", &[]), ("[network]: *\n", &["*"]), ("[network]: net-a, h:1\n", &["net-a", "h:1"])];
const TRANSITION: [(&str, &[u32], bool); 4] = [
    ("", &[], false),
    ("[transition]: 2, Exit\n", &[2], true),
    ("[transition]: Step 4, Step 2\n", &[4, 2], false),
    ("[transition]: exit\n", &[], true),
];
const GATE: [(&str, Option<&str>); 2] =
    [("", None), ("[gate]: test -f a | tee é: x\n", Some("test -f a | tee é: x"))];
const COMPACT: [(&str, bool); 3] =
    [("", false), ("[compact]\n", true), ("[compact]: off\n", false)];
const JUDGE: [(&str, &[(&str, &str)]); 2] = [
    ("", &[]),
    ("[llmjudge]\n- Done? :: only é\n- Tested?\n", &[("Done?", "only é"), ("Tested?", "")]),
];
/// The second one adds two targets, the first of them with a gate, and the exit.
const GUARD: [(&str, Option<u32>); 3] = [
    ("", None),
    ("```guard\ntransitions: [{to: 4, gate: \"make é, x\"}, {to: 7}]\nexit: true\n```\n", None),
    ("```guard\nmax-visits: 3\n```\n", Some(3)),
];

fn rule(words: &str) -> Rule {
    match words {
        "" => Rule::Unrestricted,
        "*" => Rule::Wildcard,
        _ => Rule::List(words.split('|').map(str::to_owned).collect()),
    }
}

/// The step that takes from each part the way `case` stands for, as text and as it should arrive.
fn step(case: usize) -> (String, WorkflowStep) {
    let mut rest = case;
    let mut pick = |ways: usize| {
        let way = rest % ways;
        rest /= ways;
        way
    };
    let (allowed, allowed_is) = ALLOWED[pick(3)];
    let (disallowed, disallowed_is) = DISALLOWED[pick(3)];
    let (network, network_is) = NETWORK[pick(3)];
    let (transition, targets, mut exit) = TRANSITION[pick(4)];
    let (gate, gate_is) = GATE[pick(2)];
    let (compact, compact_is) = COMPACT[pick(3)];
    let (judge, questions) = JUDGE[pick(2)];
    let way = pick(3);
    let (guard, max_visits) = GUARD[way];
    let mut to = targets.to_vec();
    let mut gates = BTreeMap::new();
    if way == 1 {
        if !targets.contains(&4) {
            to.push(4);
        }
        to.push(7);
        gates.insert(4, "make é, x".to_owned());
        exit = true;
    }
    let text = format!(
        "# Step 1: Go: é\n\nFirst é.\n- a point\n\n{allowed}{disallowed}{network}{transition}\
         {gate}{compact}{judge}{guard}"
    );
    let step = WorkflowStep {
        id: 1,
        title: "Go: é".to_owned(),
        body: "First é.\n- a point".to_owned(),
        allowed: rule(allowed_is),
        disallowed: rule(disallowed_is),
        network: strings(network_is),
        transition: Transition { to, exit, gates },
        gate: gate_is.map(str::to_owned),
        compact: compact_is,
        judge: questions
            .iter()
            .map(|(question, violation)| JudgeQuestion {
                question: (*question).to_owned(),
                violation: (*violation).to_owned(),
            })
            .collect(),
        max_visits,
    };
    (text, step)
}

/// Every part of a step arrives as written, also through `workflow.json`: all 3888 ways to write
/// the eight of them.
#[test]
fn a_step_arrives_as_written() {
    let mut wrong = Vec::new();
    for case in 0..3888 {
        let (text, step) = step(case);
        let want = Workflow {
            schema: None,
            version: Version::V1,
            network_default: None,
            rules: Vec::new(),
            sets: Vec::new(),
            steps: vec![step],
        };
        let json = serde_json::to_string(&want).unwrap();
        if Workflow::compile(&text).ok().as_ref() != Some(&want)
            || Workflow::from_json(&json).ok().as_ref() != Some(&want)
        {
            wrong.push(text);
        }
    }
    report(3888, &wrong);
}

fn full_document() -> Value {
    json!({
        "version": "v1", "network_default": "deny", "rules": ["./a.md"],
        "sets": [{"name": "s", "members": ["Read"], "extend": true}],
        "steps": [{
            "id": 1, "title": "t", "body": "b", "allowed": {"list": ["Read"]},
            "disallowed": "wildcard", "network": ["h:1"], "gate": "true", "compact": true,
            "judge": [{"question": "q", "violation": "v"}], "max_visits": 2,
            "transition": {"to": [1], "exit": true, "gates": {"1": "true"}},
        }],
    })
}

/// A key nobody knows in `workflow.json` is refused: each of its keys misspelt in 4 ways.
#[test]
fn a_misspelt_key_is_refused() {
    let document = full_document();
    assert!(Workflow::from_json(&document.to_string()).is_ok());
    let (mut cases, mut wrong) = (0, Vec::new());
    for place in ["", "/sets/0", "/steps/0", "/steps/0/transition"] {
        for key in document.pointer(place).unwrap().as_object().unwrap().keys() {
            let kebab = if key.contains('_') { key.replace('_', "-") } else { format!("{key}-") };
            for misspelt in [kebab, key.to_uppercase(), format!("{key}s"), key[1..].to_owned()] {
                cases += 1;
                let mut changed = document.clone();
                let object = changed.pointer_mut(place).unwrap().as_object_mut().unwrap();
                let value = object.remove(key).unwrap();
                object.insert(misspelt.clone(), value);
                if Workflow::from_json(&changed.to_string()).is_ok() {
                    wrong.push(format!("{place}/{misspelt}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// `"$schema"` is how an editor finds the published schema, so that one key is known, at the top.
#[test]
fn a_document_may_name_its_schema() {
    let mut document = full_document();
    document["$schema"] = json!("./workflow.v1.json");
    let read = Workflow::from_json(&document.to_string()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap()["$schema"], "./workflow.v1.json");
    document["steps"][0]["$schema"] = json!("x");
    assert!(Workflow::from_json(&document.to_string()).is_err());
}

/// Steps are ordered by number, and of two with one number the later counts: up to 4 of 3 numbers.
#[test]
fn the_later_step_of_a_number_counts() {
    let mut wrong = Vec::new();
    let all = sequences(&[3_u32, 1, 2], 4);
    for ids in &all {
        let steps: Vec<Value> = ids
            .iter()
            .zip(0..)
            .map(|(id, n): (_, u32)| json!({"id": id, "title": n.to_string(), "transition": {}}))
            .collect();
        let steps =
            Workflow::from_json(&json!({ "steps": steps }).to_string()).unwrap().into_steps();
        let got: Vec<_> = steps.iter().map(|(id, s)| (*id, s.id, s.title.clone())).collect();
        let want: Vec<_> = (1..4)
            .filter_map(|id| Some((id, id, ids.iter().rposition(|i| *i == id)?.to_string())))
            .collect();
        if got != want {
            wrong.push(format!("{ids:?}: {got:?}"));
        }
    }
    report(all.len(), &wrong);
}
