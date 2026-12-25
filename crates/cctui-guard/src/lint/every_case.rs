//! Every small workflow: the linter finds each mistake planted in it, says nothing about a sound
//! one, and shows the policy the engine enforces.

use super::*;
use crate::ir::{Rule, Transition, Version, WorkflowStep};
use crate::parser::parse_guard_rules_str;
use crate::rules::check_rules;
use serde_json::json;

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

fn step(id: u32, to: Vec<u32>, exit: bool) -> WorkflowStep {
    WorkflowStep {
        id,
        title: String::new(),
        body: String::new(),
        allowed: Rule::Unrestricted,
        disallowed: Rule::Unrestricted,
        network: Vec::new(),
        transition: Transition { to, exit, ..Transition::default() },
        gate: None,
        compact: false,
        judge: Vec::new(),
        max_visits: None,
    }
}

fn lint_steps(steps: Vec<WorkflowStep>, sets: &str, default: Option<NetworkDefault>) -> LintReport {
    let ids: Vec<u32> = steps.iter().map(|s| s.id).collect();
    let workflow = Workflow {
        schema: None,
        version: Version::V1,
        network_default: default,
        rules: Vec::new(),
        sets: Vec::new(),
        steps,
    };
    lint(&workflow, &parse_guard_rules_str(sets), &ids)
}

/// How many findings of this step say `text`.
fn said(report: &LintReport, id: u32, text: &str) -> usize {
    report.diagnostics.iter().filter(|d| d.step == Some(id) && d.message.contains(text)).count()
}

/// Exactly the steps nobody can reach from the lowest number, or that cannot reach a step with
/// `Exit`, are named, and each target that does not exist: all graphs of 3 steps, in 3 orders.
#[test]
fn every_step_is_reachable_and_ends() {
    const IDS: [u32; 3] = [2, 5, 7];
    let mut wrong = Vec::new();
    for case in 0..4096_u32 {
        let next = |i: u32| (case >> (4 * i)) & 7;
        let ends = |i: u32| (case >> (4 * i + 3)) & 1 == 1;
        let reached = |from: u32| {
            let mut seen = 1_u32 << from;
            for _ in 0..3 {
                seen |= (0..3).filter(|i| (seen >> i) & 1 == 1).fold(0, |all, i| all | next(i));
            }
            seen
        };
        for turn in 0..3_u32 {
            let mut steps: Vec<WorkflowStep> = (0..3_u32)
                .zip(IDS)
                .map(|(i, id)| {
                    let mut to: Vec<u32> = (0..3_u32)
                        .zip(IDS)
                        .filter(|(t, _)| (next(i) >> t) & 1 == 1)
                        .map(|t| t.1)
                        .collect();
                    if turn > 0 && i == turn {
                        to.insert(0, 9);
                    }
                    step(id, to, ends(i))
                })
                .collect();
            steps.rotate_left(turn as usize);
            let got = lint_steps(steps, "", None);
            let mut total = 0;
            let mut right = true;
            for (i, id) in (0..3_u32).zip(IDS) {
                let lost = (reached(0) >> i) & 1 == 0;
                let endless = !(0..3).any(|end| (reached(i) >> end) & 1 == 1 && ends(end));
                let missing = turn > 0 && i == turn;
                for (is, text) in [
                    (lost, "from entry Step 2"),
                    (endless, "no path to Exit"),
                    (missing, "undefined Step 9"),
                ] {
                    total += usize::from(is);
                    right &= said(&got, id, text) == usize::from(is);
                }
            }
            if !right || got.diagnostics.len() != total || got.has_errors() != (total > 0) {
                wrong.push(format!("{case:012b} {turn}: {:?}", got.diagnostics));
            }
        }
    }
    report(3 * 4096, &wrong);
}

const HOSTS: &str = "[net-a]: h:1, h:2\n[net-b]: net-a, é.fr:443\n[all-read]: Read, git log\n";

fn networks(words: &[(&str, &[&str])], most: usize) {
    let (mut cases, mut wrong) = (0, Vec::new());
    for list in sequences(words, most) {
        for default in [None, Some(NetworkDefault::Allow), Some(NetworkDefault::Deny)] {
            cases += 1;
            let names: Vec<&str> = list.iter().map(|(name, _)| *name).collect();
            let hosts: Vec<&str> =
                list.iter().flat_map(|(_, hosts)| hosts.iter().copied()).collect();
            let open = names.len() == 1 && names[0].trim() == "*";
            let useless = list.iter().filter(|(_, hosts)| hosts.is_empty() && !open).count();
            let silent = list.is_empty() && default == Some(NetworkDefault::Allow);
            let only = WorkflowStep { network: strings(&names), ..step(1, Vec::new(), true) };
            let got = lint_steps(vec![only], HOSTS, default);
            if got.resolved[0].network != strings(&hosts)
                || got.resolved[0].network_open != open
                || said(&got, 1, "unknown network set") != useless
                || said(&got, 1, "silently open") != usize::from(silent)
                || got.diagnostics.len() != useless + usize::from(silent)
            {
                wrong.push(format!("{names:?} {default:?}: {got:?}"));
            }
        }
    }
    report(cases, &wrong);
}

/// The shown hosts are those of the named sets, and a word that grants nothing is an error: up to
/// 4 out of 5 words, under each default.
#[test]
fn a_network_word_grants_its_hosts() {
    networks(
        &[
            ("net-a", &["h:1", "h:2"]),
            ("net-b", &["h:1", "h:2", "é.fr:443"]),
            ("hôte:443", &["hôte:443"]),
            ("net-tpyo", &[]),
            ("Read", &[]),
        ],
        4,
    );
}

/// `*` opens the network when it stands alone and grants nothing beside other words; blanks around
/// a word do not count, as in the engine: up to 3 out of 5 words.
#[test]
fn a_star_alone_opens_the_network() {
    networks(
        &[
            ("*", &[]),
            (" * ", &[]),
            ("net-a", &["h:1", "h:2"]),
            (" net-a ", &["h:1", "h:2"]),
            ("net-tpyo", &[]),
        ],
        3,
    );
}

const TOOLS: &str = "[all-read]: Read, git log\n[every]: *\n";

fn rule(words: &[&str]) -> Rule {
    match words {
        [] => Rule::Unrestricted,
        ["*"] => Rule::Wildcard,
        _ => Rule::List(strings(words)),
    }
}

/// Whether the engine lets the call through that a keyword names.
fn runs(keyword: &str, allowed: &[String], disallowed: &[String]) -> bool {
    if keyword.starts_with("git ") {
        check_rules("Bash", &json!({ "command": keyword }), allowed, disallowed).0
    } else {
        check_rules(keyword, &json!({}), allowed, disallowed).0
    }
}

/// Every step with up to 2 allowed and 2 disallowed words, given to `sound` with what the linter
/// says and the expanded lists.
fn tool_rules(words: &[&str], sound: impl Fn(&LintReport, &[String], &[String]) -> bool) {
    let sets = parse_guard_rules_str(TOOLS);
    let (mut cases, mut wrong) = (0, Vec::new());
    let lists = sequences(words, 2);
    for allow in &lists {
        for deny in &lists {
            cases += 1;
            let (allowed, disallowed) = (rule(allow), rule(deny));
            let (all, none) = (allowed.expand(&sets), disallowed.expand(&sets));
            let only = WorkflowStep { allowed, disallowed, ..step(1, Vec::new(), true) };
            let got = lint_steps(vec![only], TOOLS, None);
            let shown = got.resolved[0].allowed == all && got.resolved[0].disallowed == none;
            if !shown || !sound(&got, &all, &none) {
                wrong.push(format!("{allow:?} {deny:?}: {:?}", got.diagnostics));
            }
        }
    }
    report(cases, &wrong);
}

/// A misspelt set is named each time it is written, and a word that is none is left alone.
#[test]
fn a_misspelt_set_is_named() {
    let words = ["Read", "git log", "all-read", "all-raed", " all-raed ", "mcp__my-srv__go", "*"];
    tool_rules(&words, |got, all, none| {
        let misspelt = all.iter().chain(none).filter(|w| *w == "all-raed").count();
        said(got, 1, "unknown set 'all-raed'") == misspelt
            && said(got, 1, "unknown set") == misspelt
    });
}

/// "Blocks every tool" is said exactly when a star is disallowed and the engine lets no call
/// through.
#[test]
fn a_step_without_any_tool_is_named() {
    let words = ["Read", "git log", "all-read", "*", "every"];
    tool_rules(&words, |got, all, none| {
        let blocked = none.iter().any(|w| w == "*")
            && !["Read", "Write", "git log", "git push"].iter().any(|call| runs(call, all, none));
        said(got, 1, "blocks every tool") == usize::from(blocked)
    });
}

/// A word on both sides is named, and "disallow wins" is said only when the engine refuses it.
#[test]
fn a_word_on_both_sides_is_named_with_the_side_that_wins() {
    let words = ["Read", "git log", "all-read", "*", "every"];
    tool_rules(&words, |got, all, none| {
        ["Read", "git log"].iter().all(|word| {
            let both = [all, none].iter().all(|list| list.iter().any(|w| w == word));
            let refused = both && !runs(word, all, none);
            said(got, 1, &format!("'{word}' is in both")) == usize::from(both)
                && said(
                    got,
                    1,
                    &format!("'{word}' is in both [allowed] and [disallowed] — disallow"),
                ) == usize::from(refused)
        })
    });
}

/// A misspelt set inside a set is named wherever the step reaches it, a sound or circular one is
/// not: 3 places, 1 to 4 sets deep.
#[test]
fn a_misspelt_set_inside_a_set_is_named() {
    let mut wrong = Vec::new();
    for depth in 1..=4 {
        for (last, misspelt) in [("all-raed", 1), ("s-1", 0), ("h:1", 0)] {
            for place in 0..3 {
                let mut lines: Vec<String> =
                    (1..depth).map(|n| format!("[s-{n}]: h:2, s-{}", n + 1)).collect();
                lines.push(format!("[s-{depth}]: {last}, h:3"));
                let sets = lines.join("\n");
                let mut only = step(1, Vec::new(), true);
                match place {
                    0 => only.allowed = rule(&["s-1"]),
                    1 => only.disallowed = rule(&["s-1"]),
                    _ => only.network = strings(&["s-1"]),
                }
                let got = lint_steps(vec![only], &sets, None);
                if said(&got, 1, "'all-raed'") != misspelt || got.diagnostics.len() != misspelt {
                    wrong.push(format!("{place} {sets:?}: {:?}", got.diagnostics));
                }
            }
        }
    }
    report(36, &wrong);
}

/// Only a word of the step itself fails the lint: inside a set, which other steps and packs share,
/// `net-tpyo` may be a set not everybody defines, and `apt-get` beside `make` is a command.
#[test]
fn an_unknown_word_in_a_set_is_a_warning() {
    let sets = "[build]: make, apt-get, slack-read\n[net-any]: *, net-tpyo\n";
    let cases: [(&[&str], &[&str], usize, bool); 4] = [
        (&["build"], &["net-any"], 2, false),
        (&["apt-get"], &[], 1, true),
        (&["build", "apt-get"], &[], 2, true),
        (&["make"], &["net-tpyo"], 1, true),
    ];
    for (allowed, network, findings, fails) in cases {
        let only = WorkflowStep {
            allowed: rule(allowed),
            network: strings(network),
            ..step(1, Vec::new(), true)
        };
        let got = lint_steps(vec![only], sets, None);
        assert_eq!((got.diagnostics.len(), got.has_errors()), (findings, fails), "{got:?}");
    }
}

/// Inside a set an unknown word is named unless it is an option or stands beside text, and beside
/// text too when it is nearly the name of a set. Each word with every choice of neighbours.
#[test]
fn a_command_in_a_set_is_no_misspelt_set() {
    let words = [
        ("--force", false, false),
        ("--in-place", false, false),
        ("sentry-cli", true, false),
        ("apt-get", true, false),
        ("code-raed", true, true),
        ("code-rea", true, true),
        ("code-reads", true, true),
        ("code-write", true, false),
        ("code-read", false, false),
        ("mcp__my-srv__go", false, false),
    ];
    let beside = [
        ("sentry.io/api", true),
        ("git log", true),
        ("make", true),
        ("Grep", false),
        ("code-read", false),
        ("host:443", false),
        ("mcp__x", false),
        ("-x-y", true),
    ];
    let mut wrong = Vec::new();
    for (word, alone, always) in words {
        for picked in 0_u32..1 << beside.len() {
            let next: Vec<_> =
                (0..).zip(beside).filter(|(i, _)| (picked >> i) & 1 == 1).map(|(_, b)| b).collect();
            let names: Vec<&str> = next.iter().map(|b| b.0).collect();
            let sets = format!(
                "[code-read]: Read\n[mine]: {}\n",
                [&[word], &names[..]].concat().join(", ")
            );
            let warned = always || (alone && !next.iter().any(|b| b.1));
            for allowed in [true, false] {
                let mut only = step(1, Vec::new(), true);
                if allowed {
                    only.allowed = rule(&["mine", "Bash"]);
                } else {
                    only.disallowed = rule(&["mine"]);
                }
                let got = lint_steps(vec![only], &sets, None);
                if said(&got, 1, "unknown set") != usize::from(warned) || got.has_errors() {
                    wrong.push(format!("{allowed} {sets:?}: {:?}", got.diagnostics));
                }
            }
        }
    }
    // Beside a command in one set, but beside a set in the one the step uses.
    let sets = "[code-read]: Read\n[tools]: make, apt-get\n[mine]: apt-get, code-read\n";
    let only = WorkflowStep { allowed: rule(&["mine", "Bash"]), ..step(1, Vec::new(), true) };
    let got = lint_steps(vec![only], sets, None);
    assert_eq!(said(&got, 1, "unknown set"), 1, "{got:?}");
    report((words.len() << (beside.len() + 1)) + 1, &wrong);
}

/// A step in which no command, or nothing at all, can run says so, and never fails for it.
#[test]
fn a_step_without_a_shell_is_named() {
    let sets = "[code-read]: Read, Grep\n[none]:\n";
    let cases: [(&[&str], &[&str], &str); 6] = [
        (&["code-read", "Write"], &["git push"], "every shell command runs"),
        (&["none"], &[], "no tool runs"),
        (&["code-read", "Bash"], &[], ""),
        (&["code-read", "git log"], &[], ""),
        (&["code-read"], &["*"], ""),
        (&[], &[], ""),
    ];
    for (allowed, disallowed, text) in cases {
        let only = WorkflowStep {
            allowed: rule(allowed),
            disallowed: rule(disallowed),
            ..step(1, Vec::new(), true)
        };
        let got = lint_steps(vec![only], sets, None);
        assert_eq!(got.diagnostics.len(), usize::from(!text.is_empty()), "{got:?}");
        assert!(got.diagnostics.iter().all(|d| d.message.contains(text)), "{got:?}");
        assert!(!got.has_errors(), "{got:?}");
    }
}

/// Each number written more than once is named once, also when no step was compiled: up to 5 of 3
/// numbers.
#[test]
fn a_repeated_number_is_named_once() {
    let mut wrong = Vec::new();
    let all = sequences(&[1_u32, 2, 3], 5);
    let empty = Workflow::compile("").unwrap();
    for ids in &all {
        let got = lint(&empty, &HashMap::new(), ids);
        let mut want = 1;
        let mut right =
            got.diagnostics.iter().filter(|d| d.message.contains("unguarded")).count() == 1;
        for id in 1..=3 {
            let twice = usize::from(ids.iter().filter(|i| **i == id).count() > 1);
            want += twice;
            right &= said(&got, id, &format!("duplicate step number {id} ")) == twice;
        }
        if !right || got.diagnostics.len() != want || got.has_errors() != (want > 1) {
            wrong.push(format!("{ids:?}: {:?}", got.diagnostics));
        }
    }
    report(all.len(), &wrong);
}

/// The other findings of a step, and its values as shown: every target, gate and bound of step 1
/// beside a step 2. Findings are ordered by step, errors first.
#[test]
fn gates_and_bounds_are_checked_and_shown() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for to in [&[][..], &[2], &[1, 2]] {
        for gates in [&[][..], &[1], &[2], &[1, 2], &[9]] {
            for max_visits in [None, Some(0), Some(1)] {
                for gate in [None, Some("true".to_owned())] {
                    cases += 1;
                    let mut first = step(1, to.to_vec(), true);
                    first.title = "é".to_owned();
                    first.max_visits = max_visits;
                    first.gate = gate;
                    first.transition.gates = gates.iter().map(|g| (*g, "x".to_owned())).collect();
                    let shown = ResolvedStep {
                        id: 1,
                        title: "é".to_owned(),
                        allowed: Vec::new(),
                        disallowed: Vec::new(),
                        network: Vec::new(),
                        network_open: false,
                        transitions: to.to_vec(),
                        exit: true,
                        gate: first.gate.is_some(),
                        judge: 0,
                        max_visits,
                        transition_gates: gates.to_vec(),
                    };
                    let mut want: Vec<String> = gates
                        .iter()
                        .filter(|g| !to.contains(g))
                        .map(|g| {
                            format!(
                                "error: Step 1: guard block declares a transition gate to Step {g},"
                            )
                        })
                        .collect();
                    if max_visits == Some(0) {
                        want.push("warning: Step 1: max-visits: 0".to_owned());
                    }
                    if to.is_empty() {
                        want.push("error: Step 2: unreachable".to_owned());
                    }
                    let got = lint_steps(vec![step(2, Vec::new(), true), first], "", None);
                    let texts: Vec<String> =
                        got.diagnostics.iter().map(ToString::to_string).collect();
                    let same = texts.len() == want.len()
                        && texts.iter().zip(&want).all(|(text, start)| text.starts_with(start));
                    if !same || got.resolved[1] != shown {
                        wrong.push(format!("{want:?}: {got:?}"));
                    }
                }
            }
        }
    }
    report(cases, &wrong);
}
