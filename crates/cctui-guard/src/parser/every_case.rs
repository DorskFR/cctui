//! Prompts and rule files put together from parts whose meaning is known: the parser reads what
//! was written, or refuses it and names the step.

// The texts hold `{to: 3}` and `${X}`.
#![allow(clippy::literal_string_with_formatting_args)]

use super::*;
use std::collections::BTreeSet;

fn finish(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every sequence of at most `longest` numbers below `of`.
fn sequences(of: usize, longest: u32) -> impl Iterator<Item = Vec<usize>> {
    (0..=longest).flat_map(move |length| {
        (0..of.pow(length))
            .map(move |code| (0..length).map(|at| (code / of.pow(at)) % of).collect())
    })
}

fn question(question: &str, violation: &str) -> JudgeQuestion {
    JudgeQuestion { question: question.to_owned(), violation: violation.to_owned() }
}

#[derive(Clone, Copy)]
enum Says {
    Step(u32, &'static str),
    Rule(fn(&mut Step)),
    Prose,
}

const BLOCKS: [(&str, Says); 12] = [
    ("## Step 22: Zwei", Says::Step(22, "Zwei")),
    ("  ###### sTeP 7 日本", Says::Step(7, "日本")),
    ("[allowed]: Read, git log", Says::Rule(|step| step.allowed.push_str("Read, git log"))),
    ("  [DISALLOWED] : git push: é", Says::Rule(|step| step.disallowed.push_str("git push: é"))),
    ("[transition]: Step 3, Exit", Says::Rule(|step| step.transition.push_str("Step 3, Exit"))),
    ("[network]:net-é:443, *", Says::Rule(|step| step.network.push_str("net-é:443, *"))),
    ("[gate]: a: [allowed]: b", Says::Rule(|step| step.gate.push_str("a: [allowed]: b"))),
    (
        "```guard yaml\ntransitions:\n  - to: 4\n    gate: \"a, b\"\n  - to: 3\nmax-visits: 5\n```",
        Says::Rule(|step| {
            step.max_visits = Some(5);
            step.transition.push_str(" 4 3 ");
            step.transition_gates.insert(4, "a, b".to_owned());
        }),
    ),
    (
        "[llmjudge]\n- Is it é? :: no\n- Done?",
        Says::Rule(|step| step.llmjudge = vec![question("Is it é?", "no"), question("Done?", "")]),
    ),
    ("~~~~ sh\n[gate]: x\n# Step 1\n~~~\n```guard\n~~~~~", Says::Prose),
    ("Look: [allowed]: *\n####### Step 5\n#tag\n* [gate]: x", Says::Prose),
    ("", Says::Prose),
];

/// What the blocks say below `# Step 1: One`; `None` when something is said twice, which has a
/// test of its own.
fn meant(picks: &[usize]) -> Option<BTreeMap<u32, Step>> {
    let mut steps = BTreeMap::from([(1, Step { title: "One".to_owned(), ..Step::default() })]);
    let mut said = HashSet::new();
    let mut number = 1;
    for &pick in picks {
        let (text, says) = BLOCKS[pick];
        match says {
            Says::Step(next, title) => {
                number = next;
                said.clear();
                let step = Step { title: title.to_owned(), ..Step::default() };
                if steps.insert(next, step).is_some() {
                    return None;
                }
            }
            Says::Rule(_) if !said.insert(pick) => return None,
            Says::Rule(apply) => apply(steps.get_mut(&number)?),
            Says::Prose => {
                let step = steps.get_mut(&number)?;
                step.body.push_str(text);
                step.body.push('\n');
            }
        }
    }
    for step in steps.values_mut() {
        step.body = step.body.trim().to_owned();
    }
    Some(steps)
}

/// The steps with each transition as its targets, and without the line that closes a
/// code block, which has a test of its own.
fn spread(steps: BTreeMap<u32, Step>) -> Vec<(u32, Step, BTreeSet<u32>, bool)> {
    let spread_one = |(number, mut step): (u32, Step)| {
        let (to, exit) = parse_transitions(&std::mem::take(&mut step.transition));
        step.body = step.body.replace("\n~~~~~", "");
        (number, step, to.into_iter().collect(), exit)
    };
    steps.into_iter().map(spread_one).collect()
}

/// Each step gets exactly what its own lines say. Every sequence of up to four blocks after the
/// first heading, and of up to three with Windows line ends.
#[test]
fn a_step_says_what_its_lines_say() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for picks in sequences(BLOCKS.len(), 4) {
        let Some(steps) = meant(&picks) else { continue };
        let want = Ok(spread(steps));
        let lines: Vec<&str> = picks.iter().map(|&pick| BLOCKS[pick].0).collect();
        let text = format!("Intro é\n\n# Step 1: One\n{}", lines.join("\n"));
        cases += 1;
        if parse_steps(&text).map(spread) != want {
            wrong.push(text.clone());
        }
        if picks.len() < 4 {
            cases += 1;
            let text = text.replace('\n', "\r\n");
            if parse_steps(&text).map(spread) != want {
                wrong.push(text);
            }
        }
    }
    finish(cases, &wrong);
}

/// A heading opens a step only with one to six `#`, the word `step` and a number, each apart.
/// Every combination of the parts.
#[test]
fn only_a_step_heading_opens_a_step() {
    let words = [("step", true), ("STEP", true), ("Steps", false), ("étape", false)];
    let numbers =
        [("1", Some(1)), ("007", Some(7)), ("4294967295", Some(u32::MAX)), ("", None::<u32>)];
    let tails = [("", ""), (": é t", "é t"), (" :: x :", "x :"), (". Go", ". Go")];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for shape in 0..8 * 4 * 4 * 2 {
        let (hashes, gap) = (shape % 8, ["", " ", "\t", "\u{a0} "][shape / 8 % 4]);
        let ((word, is_step), indent) = (words[shape / 32 % 4], ["", "\t "][shape / 128]);
        for (number, value) in numbers {
            for (tail, title) in tails {
                cases += 1;
                let line = format!("{indent}{}{gap}{word}{gap}{number}{tail}", "#".repeat(hashes));
                let opens = is_step && (1..=6).contains(&hashes) && !gap.is_empty();
                let want = value.filter(|_| opens);
                let steps = parse_steps(&line).map(|steps| {
                    steps.into_iter().map(|(n, step)| (n, step.title)).collect::<Vec<_>>()
                });
                let titled: Vec<_> = want.iter().map(|&n| (n, title.to_owned())).collect();
                let listed: Vec<_> = want.into_iter().collect();
                if steps != Ok(titled) || step_heading_numbers(&line) != listed {
                    wrong.push(line);
                }
            }
        }
    }
    finish(cases, &wrong);
}

/// Nothing inside a code block is a rule or a heading, and the first line after it is one again.
/// Every fence of three to five signs, around every two lines that look like an end.
#[test]
fn a_code_block_is_prose_up_to_its_own_end() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (sign, other) in [("`", "~"), ("~", "`")] {
        for length in 3..=5 {
            let fence = sign.repeat(length);
            let inner = [
                other.repeat(5),
                sign.repeat(length - 1),
                format!("{fence} x"),
                "# Step 2".to_owned(),
                "[gate]: no".to_owned(),
                "- é".to_owned(),
            ];
            for info in ["", " sh", "guardian x"] {
                for (picks, longer) in
                    sequences(inner.len(), 2).flat_map(|p| [(p.clone(), 0), (p, 2)])
                {
                    cases += 1;
                    let mut prose = format!("{fence}{info}");
                    for pick in picks {
                        prose.push('\n');
                        prose.push_str(&inner[pick]);
                    }
                    let end = sign.repeat(length + longer);
                    let text = format!("# Step 1\n{prose}\n  {end} \n[gate]: yes\n# Step 3");
                    let right = parse_steps(&text).is_ok_and(|steps| {
                        steps.keys().eq(&[1, 3])
                            && steps[&1].gate == "yes"
                            && steps[&1].body.starts_with(&prose)
                    });
                    if !right || step_heading_numbers(&text) != [1, 3] {
                        wrong.push(text);
                    }
                }
            }
        }
    }
    finish(cases, &wrong);
}

const TARGETS: [u32; 3] = [3, 40, 5];

/// The transitions in one of six ways of writing them; an empty gate is left out.
fn laid_out(style: usize, gates: &[&str]) -> String {
    let items: Vec<String> = std::iter::zip(TARGETS, gates)
        .map(|(to, gate)| {
            let mut fields = vec![format!("to: {to}")];
            if !gate.is_empty() {
                fields.push(format!("gate: {gate}"));
            }
            if style % 2 == 1 {
                fields.reverse();
            }
            match style / 2 {
                0 => format!("{{{}}}", fields.join(", ")),
                1 => format!("  - {{ {} }}", fields.join(" , ")),
                _ => format!("  - {}", fields.join("\n    ")),
            }
        })
        .collect();
    if style < 2 {
        format!("transitions: [{}]", items.join(", "))
    } else {
        format!("transitions:\n{}", items.join("\n"))
    }
}

/// A guard block means the same in every way of writing it, and each gate stays with its target,
/// whole. Up to three targets with every gate each, in six layouts, indented or not, with the
/// other keys before or after.
#[test]
fn a_guard_block_keeps_every_gate_with_its_target() {
    const GATES: [(&str, Option<&str>); 7] = [
        ("", None),
        ("make test", Some("make test")),
        ("\"a, b\"", Some("a, b")),
        ("'x: {y}'", Some("x: {y}")),
        ("\"é 日本 [z\"", Some("é 日本 [z")),
        ("a \"b, c\" d", Some("a \"b, c\" d")),
        ("test -n \"${X}\"", Some("test -n \"${X}\"")),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for picks in sequences(GATES.len(), 3) {
        let written: Vec<&str> = picks.iter().map(|&pick| GATES[pick].0).collect();
        let transitions = std::iter::zip(TARGETS, &picks)
            .map(|(to, &pick)| GuardTransition { to, gate: GATES[pick].1.map(str::to_owned) })
            .collect();
        let want = Ok(GuardBlock { max_visits: Some(2), transitions, exit: true });
        for style in 0..6 {
            let list = laid_out(style, &written);
            for text in [
                format!("max-visits: 2\n# to: 9\nexit: Yes\n{list}"),
                format!("{list}\n\n# to: 9\nexit: true\nmax_visits: 2\n"),
            ] {
                for text in [format!("  {}", text.replace('\n', "\n  ")), text] {
                    cases += 1;
                    if parse_guard_block(&text, 1) != want {
                        wrong.push(text);
                    }
                }
            }
        }
    }
    finish(cases, &wrong);
}

/// Contents of a guard block that can't be read, each with a word the refusal has to name.
const BAD_GUARDS: [(&str, &str); 19] = [
    ("max-visits: soon", "soon"),
    ("max-visits:", "max-visits"),
    ("max-visits: -1", "-1"),
    ("max-visits: 4294967296", "4294967296"),
    ("max-vists: 3", "max-vists"),
    ("max-visits 3", "max-visits 3"),
    ("[gate]: x", "[gate]"),
    ("transitions: 3", "transitions"),
    ("transitions: [{to: 3}", "list"),
    ("transitions: [{gate: x}]", "`to`"),
    ("transitions: [{to: é}]", "é"),
    ("transitions: [{to: 3, gat: x}]", "gat"),
    ("transitions: [{to: 3},, {to: 4}]", "`to`"),
    ("transitions: [{3}]", "3"),
    ("transitions:\n  gate: x", "gate: x"),
    ("transitions:\n  - gate: x", "`to`"),
    ("transitions:\n  - to: 3\n    max-visits: 1", "max-visits"),
    ("transitions:\n- to: 3", "- to"),
    ("exit: true\n  gate: x", "gate: x"),
];
const BAD_QUESTIONS: [(&str, &str); 6] = [
    ("[llmjudge]", "at least one"),
    ("[llmjudge]: q", "inline"),
    ("[llmjudge]\n-", "empty"),
    ("[llmjudge]\n- :: v", "empty"),
    ("[llmjudge]\n- q\n[llmjudge]\n- r", "duplicate"),
    ("[llmjudge]\n\n- q", "at least one"),
];

/// One broken block refuses the whole prompt and the refusal names its step and what is wrong.
/// Every kind of break, in each of three steps, above and below another rule.
#[test]
fn a_broken_block_is_refused_with_its_step() {
    let mut bad: Vec<(String, &str)> =
        BAD_QUESTIONS.iter().map(|&(text, word)| (text.to_owned(), word)).collect();
    for (text, word) in BAD_GUARDS {
        bad.push((format!("```guard\n{text}\n```"), word));
        bad.push((format!("~~~ guard yaml\n{text}\n~~~"), word));
    }
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (block, word) in &bad {
        for broken in [1, 22, 7] {
            for above in [true, false] {
                cases += 1;
                let step = |number: u32| match (number == broken, above) {
                    (false, _) => format!("# Step {number}\n[allowed]: Read\n"),
                    (true, true) => format!("# Step {number}\n{block}\n[allowed]: Read\n"),
                    (true, false) => format!("# Step {number}\n[allowed]: Read\n{block}\n"),
                };
                let text = [1, 22, 7].map(step).concat();
                let named =
                    |error: ParseError| error.step == broken && error.message.contains(word);
                if !parse_steps(&text).is_err_and(named) {
                    wrong.push(text);
                }
            }
        }
    }
    finish(cases, &wrong);
}

/// The judge is asked every question, in order, and a thirteenth is refused. Every sequence of up
/// to five forms, and every length to fourteen.
#[test]
fn every_question_is_asked() {
    const FORMS: [(&str, &str, &str); 4] = [
        ("- Is it é?", "Is it é?", ""),
        ("-Done :: no: x", "Done", "no: x"),
        ("  -  日本  ::  a :: b  ", "日本", "a :: b"),
        ("- - [allowed]: *", "- [allowed]: *", ""),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for picks in sequences(FORMS.len(), 5).skip(1).chain((1..=14).map(|n| vec![0; n])) {
        cases += 1;
        let lines: Vec<&str> = picks.iter().map(|&pick| FORMS[pick].0).collect();
        let text = format!("# Step 1\n[llmjudge]\n{}\n[gate]: g", lines.join("\n"));
        let want: Vec<_> = picks.iter().map(|&p| question(FORMS[p].1, FORMS[p].2)).collect();
        let right = match parse_steps(&text) {
            Ok(steps) => want.len() <= 12 && steps[&1].llmjudge == want && steps[&1].gate == "g",
            Err(error) => want.len() > 12 && error.step == 1,
        };
        if !right {
            wrong.push(text);
        }
    }
    finish(cases, &wrong);
}

/// A transition leads to the numbers written and no other; one too large leads nowhere. Every
/// sequence of up to four parts, with three separators.
#[test]
fn a_transition_leads_only_where_it_says() {
    const PARTS: [(&str, Option<u32>, bool); 8] = [
        ("2", Some(2), false),
        ("Step 11", Some(11), false),
        ("007", Some(7), false),
        ("4294967296", None, false),
        ("Exit", None, true),
        ("eXIT", None, true),
        ("日本 é", None, false),
        ("", None, false),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for picks in sequences(PARTS.len(), 4) {
        let words: Vec<&str> = picks.iter().map(|&pick| PARTS[pick].0).collect();
        let to: Vec<u32> = picks.iter().filter_map(|&pick| PARTS[pick].1).collect();
        let want = (to, picks.iter().any(|&pick| PARTS[pick].2));
        for separator in [", ", ",", " → "] {
            cases += 1;
            let text = words.join(separator);
            if parse_transitions(&text) != want {
                wrong.push(text);
            }
        }
    }
    finish(cases, &wrong);
}

type Definition = (String, Vec<String>, bool);
type Written = (&'static str, &'static [&'static str], bool);

/// A rule file gives the sets written in it, a later line replaces or adds, and it is the same in
/// one piece or line by line; a prompt gives those above its first `#`. Every sequence of up to
/// four lines.
#[test]
fn a_rule_file_gives_the_sets_written_in_it() {
    const COMMENT: usize = 6;
    const LINES: [(&str, Option<Written>); 8] = [
        ("[a]: x, é", Some(("a", &["x", "é"], false))),
        ("\t[a]+: y z,, ", Some(("a", &["y z"], true))),
        ("[b] + : a", Some(("b", &["a"], true))),
        ("[b]:", Some(("b", &[], false))),
        ("[A-_9]:q:1,日本", Some(("A-_9", &["q:1", "日本"], false))),
        ("[rules]: ./é:x.md", Some(("rules", &["./é:x.md"], false))),
        ("  # [a]: no", None),
        ("\n[]: no\n[a b]: no\n[a] x: no\ntext [a]: no\n[a]\n[a", None),
    ];
    let defined = |picks: &[usize]| -> Vec<Definition> {
        let own = |member: &&str| (*member).to_owned();
        let of = |&pick: &usize| LINES[pick].1;
        let owned = |(name, members, extend): Written| {
            (name.to_owned(), members.iter().map(own).collect(), extend)
        };
        picks.iter().filter_map(of).map(owned).collect()
    };
    let mut cases = 0;
    let mut wrong = Vec::new();
    for picks in sequences(LINES.len(), 4) {
        cases += 1;
        let lines: Vec<&str> = picks.iter().map(|&pick| LINES[pick].0).collect();
        let text = lines.join("\n");
        let want = defined(&picks);
        let mut sets: HashMap<String, Vec<String>> = HashMap::new();
        for (name, members, extend) in &want {
            let set = sets.entry(name.clone()).or_default();
            if !extend {
                set.clear();
            }
            set.extend(members.iter().cloned());
        }
        let mut by_line = HashMap::new();
        for line in &lines {
            parse_guard_rules_into(line, &mut by_line);
        }
        let above = picks.iter().position(|&pick| pick == COMMENT).unwrap_or(picks.len());
        let (imports, inline): (Vec<_>, Vec<_>) =
            defined(&picks[..above]).into_iter().partition(|(name, ..)| name == "rules");
        let imports: Vec<String> = imports.into_iter().flat_map(|(_, path, _)| path).collect();
        let right = rules_definitions(&text) == want
            && parse_guard_rules_str(&text) == sets
            && by_line == sets
            && parse_prompt_sets(&text) == inline
            && parse_rules_imports(&text) == imports;
        if !right {
            wrong.push(text);
        }
    }
    finish(cases, &wrong);
}

/// Three sets, each with one word of its own and the sets whose bit is set in `code`; what a rule
/// naming the `granted` ones becomes, which sets it reaches, and whether they go in a circle.
fn expanded(code: usize, granted: usize) -> (Vec<String>, usize, bool) {
    let some_of = |bits: usize| (0..3_usize).filter(move |i| (bits >> i) & 1 == 1);
    let edges = [code % 8, (code / 8) % 8, code / 64];
    let sets = std::iter::zip(0.., edges)
        .map(|(i, to)| {
            let members = some_of(to).map(|other| format!("set{other}"));
            (format!("set{i}"), std::iter::once(format!("é {i}")).chain(members).collect())
        })
        .collect();
    let step = |from: usize| some_of(from).fold(0, |to, i| to | edges[i]);
    let beyond = |from: usize| (0..3).fold(step(from), |to, _| to | step(to));
    let reached = granted | beyond(granted);
    let circle = some_of(reached).any(|i| (beyond(1 << i) >> i) & 1 == 1);
    let rule: Vec<String> = some_of(granted).map(|i| format!("set{i}")).collect();
    (parse_keywords(&rule.join(" ,"), &sets), reached, circle)
}

/// A rule gives the words of every set it reaches and of no other. Every way three sets can hold
/// each other, circles too, under every rule.
#[test]
fn a_set_gives_the_words_it_reaches() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for code in 0..512 {
        for granted in 0..8 {
            cases += 1;
            let (got, reached, _) = expanded(code, granted);
            let words: BTreeSet<_> = got.iter().filter(|word| !word.starts_with("set")).collect();
            let want: Vec<_> = (0..3_usize)
                .filter(|i| (reached >> i) & 1 == 1)
                .map(|i| format!("é {i}"))
                .collect();
            if !words.into_iter().eq(&want) {
                wrong.push(format!("{granted:03b} of {code:09b}: {got:?}"));
            }
        }
    }
    finish(cases, &wrong);
}

/// The engine takes step 0 for "no guard", so a step written with that number is refused, unless
/// the prompt has no rule at all.
#[test]
fn a_step_zero_is_refused() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for heading in ["# Step 0", "## step 000: Setup"] {
        for rest in ["", "\n[allowed]: Read", "\n[disallowed]: *\n# Step 1\n[allowed]: Read"] {
            cases += 1;
            let text = format!("{heading}{rest}");
            if parse_steps(&text).is_ok() != rest.is_empty() {
                wrong.push(text);
            }
        }
    }
    finish(cases, &wrong);
}

type Read = fn(&Step) -> &str;
const FIELDS: [(&str, Read); 5] = [
    ("[allowed]", |step| step.allowed.as_str()),
    ("[disallowed]", |step| step.disallowed.as_str()),
    ("[transition]", |step| step.transition.as_str()),
    ("[network]", |step| step.network.as_str()),
    ("[gate]", |step| step.gate.as_str()),
];

/// A rule whose colon is missing or misplaced is refused or read whole, never read as empty or
/// from a later colon. Every rule with four joints and three values.
#[test]
fn a_rule_without_its_colon_is_not_an_empty_rule() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (tag, field) in FIELDS {
        for joint in [" ", "", " = ", "+: "] {
            for value in ["Read", "git push: x", "*"] {
                cases += 1;
                let text = format!("# Step 1\n{tag}{joint}{value}\n");
                let right = parse_steps(&text)
                    .map_or_else(|error| error.step == 1, |steps| field(&steps[&1]) == value);
                if !right {
                    wrong.push(text);
                }
            }
        }
    }
    finish(cases, &wrong);
}

/// A heading with a number that isn't a whole step number never takes a step's rules away. Four
/// headings, with nothing or a rule below.
#[test]
fn a_heading_like_step_1_1_keeps_the_rules_of_step_1() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for heading in ["### Step 1.1: Look", "## Step 1a", "# Step 1.10", "# Step 4294967297"] {
        for below in ["", "\n[allowed]: *", "\n[disallowed]:"] {
            cases += 1;
            let text =
                format!("# Step 1\n[allowed]: Read\n[disallowed]: git push\n{heading}{below}");
            let right = parse_steps(&text).map_or_else(
                |error| error.step == 1,
                |steps| steps[&1].allowed == "Read" && steps[&1].disallowed == "git push",
            );
            if !right {
                wrong.push(text);
            }
        }
    }
    finish(cases, &wrong);
}

/// What is said twice in a step is refused or kept both times; the first is never dropped. Every
/// rule with three pairs of values, and seven guard blocks.
#[test]
fn a_rule_said_twice_never_loses_the_first() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (tag, field) in FIELDS {
        for (first, second) in [("ab", "cd"), ("ab", ""), ("ab, cd", "ab")] {
            for between in ["\n", "\nprose\n\n"] {
                cases += 1;
                let text = format!("# Step 1\n{tag}: {first}{between}{tag}: {second}\n");
                let right = parse_steps(&text).map_or_else(
                    |error| error.step == 1,
                    |steps| [first, second].iter().all(|v| field(&steps[&1]).contains(v)),
                );
                if !right {
                    wrong.push(text);
                }
            }
        }
    }
    for block in [
        "max-visits: 1\nmax-visits: 9",
        "max-visits: 1\n```\n```guard\nmax-visits: 9",
        "transitions: [{to: 3, gate: a}]\ntransitions: [{to: 3}]",
        "transitions: [{to: 3, gate: a}, {to: 3, gate: b}]",
        "transitions: [{to: 3, gate: a, gate: b}]",
        "transitions: [{to: 3, gate: a, gate: }]",
        "transitions:\n  - to: 3\n    gate: a\n    to: 4",
    ] {
        cases += 1;
        let text = format!("# Step 1\n```guard\n{block}\n```\n");
        if !parse_steps(&text).is_err_and(|error| error.step == 1) {
            wrong.push(text);
        }
    }
    finish(cases, &wrong);
}

/// A gate runs as it was written or is refused; another command never runs in its place. Six
/// gates with quotes and braces, in six layouts.
#[test]
fn a_gate_is_the_command_written() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (written, command) in [
        (r#""test -n \"$(git diff)\"""#, r#"test -n "$(git diff)""#),
        (r#""a" && "b""#, r#""a" && "b""#),
        ("'a' || 'b'", "'a' || 'b'"),
        ("'it''s'", "it's"),
        ("test -f ${X}", "test -f ${X}"),
        ("{ a; b; }", "{ a; b; }"),
    ] {
        for style in 0..6 {
            cases += 1;
            let text = laid_out(style, &[written, ""]);
            let right = parse_guard_block(&text, 1).map_or_else(
                |error| error.step == 1,
                |block| {
                    block.transitions.len() == 2
                        && block.transitions[0].gate.as_deref() == Some(command)
                },
            );
            if !right {
                wrong.push(text);
            }
        }
    }
    finish(cases, &wrong);
}

/// A question that goes on in the next line, or has `::` in a name, is asked whole or refused,
/// and so is the one after it.
#[test]
fn a_long_question_does_not_hide_the_next() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (first, asked) in [
        ("Is it done\n  and tested?", "Is it done and tested?"),
        ("Is it done\nand tested\nand é?", "Is it done and tested and é?"),
        ("Is `a::b` tested?", "Is `a::b` tested?"),
        ("Is std::fs out? :: x", "Is std::fs out?"),
    ] {
        cases += 1;
        let text = format!("# Step 1\n[llmjudge]\n- {first}\n- Next?\n[gate]: g");
        let right = parse_steps(&text).map_or_else(
            |error| error.step == 1,
            |steps| steps[&1].llmjudge.iter().map(|q| q.question.as_str()).eq([asked, "Next?"]),
        );
        if !right {
            wrong.push(text);
        }
    }
    finish(cases, &wrong);
}

/// The invisible mark some editors put at the start of a file changes nothing. Four texts through
/// every reader.
#[test]
fn a_byte_order_mark_changes_nothing() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for text in [
        "# Step 1\n[allowed]: Read",
        "# Step 1\n[allowed]: Read\n# Step 2\n[allowed]: *",
        "[a]: x\n[b]: y\n# Step 1\n[disallowed]: a",
        "[rules]: ./x.md\n[a]: x",
    ] {
        cases += 1;
        let marked = format!("\u{feff}{text}");
        let right = parse_steps(&marked) == parse_steps(text)
            && step_heading_numbers(&marked) == step_heading_numbers(text)
            && rules_definitions(&marked) == rules_definitions(text)
            && parse_guard_rules_str(&marked) == parse_guard_rules_str(text)
            && parse_prompt_sets(&marked) == parse_prompt_sets(text)
            && parse_rules_imports(&marked) == parse_rules_imports(text);
        if !right {
            wrong.push(text.to_owned());
        }
    }
    finish(cases, &wrong);
}

/// A code block above the first step is an example: it defines no set, imports nothing and hides
/// nothing below it. Every sequence of up to three lines in two kinds of block.
#[test]
fn a_code_block_above_the_steps_defines_nothing() {
    const INNER: [&str; 4] = ["[a]: Bash", "[b]+: Write", "[rules]: ./no.md", "# no"];
    let set = |name: &str, member: &str| (name.to_owned(), vec![member.to_owned()], false);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for picks in sequences(INNER.len(), 3) {
        let inner: Vec<&str> = picks.iter().map(|&pick| INNER[pick]).collect();
        let inner = inner.join("\n");
        for (open, close) in [("```", "```"), ("~~~~ md", "~~~~~")] {
            cases += 1;
            let text = format!(
                "[a]: x\n{open}\n{inner}\n{close}\n[rules]: ./x.md\n[b]: y\n# Step 1\n[c]: z"
            );
            let right = parse_prompt_sets(&text) == [set("a", "x"), set("b", "y")]
                && parse_rules_imports(&text) == ["./x.md"];
            if !right {
                wrong.push(text);
            }
        }
    }
    finish(cases, &wrong);
}

/// When a step is written again the later one stands alone, or the prompt is refused; nothing of
/// the earlier one is mixed in. Every two of four contents.
#[test]
fn a_step_written_again_starts_empty() {
    const PARTS: [&str; 4] = [
        "[allowed]: Read",
        "[llmjudge]\n- q",
        "```guard\nmax-visits: 2\ntransitions: [{to: 9}]\n```",
        "text",
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for first in PARTS {
        for second in PARTS {
            cases += 1;
            let alone = format!("# Step 1\n{second}\n");
            let text = format!("# Step 1\n{first}\n{alone}");
            let got = parse_steps(&text);
            if got.is_ok() && got != parse_steps(&alone) {
                wrong.push(text);
            }
        }
    }
    finish(cases, &wrong);
}

/// The name of a set is not a word it grants: a set called `gh` that is reached twice must not
/// allow every `gh` command. Every way three sets can hold each other without a circle.
#[test]
fn a_set_reached_twice_does_not_grant_its_name() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for code in 0..512 {
        for granted in 0..8 {
            let (got, _, circle) = expanded(code, granted);
            if circle {
                continue;
            }
            cases += 1;
            if got.iter().any(|word| word.starts_with("set")) {
                wrong.push(format!("{granted:03b} of {code:09b}: {got:?}"));
            }
        }
    }
    finish(cases, &wrong);
}

/// A step's text keeps the line that closes a code block, or all that follows reads as code.
#[test]
fn a_code_block_in_the_text_stays_closed() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for body in ["```\nx\n```\nAfter", "~~~ sh\n~~~~", "é\n````\n```\n````\n\n```\n```"] {
        cases += 1;
        if !parse_steps(&format!("# Step 1\n{body}")).is_ok_and(|steps| steps[&1].body == body) {
            wrong.push(body.to_owned());
        }
    }
    finish(cases, &wrong);
}

/// A question behind a blank line is asked or the prompt is refused; a list below other text
/// is no question.
#[test]
fn a_blank_line_hides_no_question() {
    for gap in ["\n\n", "\n \n\n", "\n  and tested?\n\n", "\n\r\n"] {
        let text = format!("# Step 1\n[llmjudge]\n- Done?{gap}- Next?\n");
        let asked = parse_steps(&text).map(|steps| steps[&1].llmjudge.len());
        assert!(asked.as_ref().map_or_else(|e| e.step == 1, |n| *n == 2), "{text:?}: {asked:?}");
    }
    let text = "# Step 1\n[llmjudge]\n- Done?\n\nThen:\n- a\n- b\n";
    assert_eq!(parse_steps(text).unwrap()[&1].llmjudge.len(), 1);
}

/// A set or an import in a code block above the steps never vanishes without a word, whatever way a
/// rule would reach it: itself, through a set of the prompt or of a rules file, by extending a set
/// that stands outside, or in an imported file. The same line outside too keeps the prompt.
#[test]
fn nothing_in_a_code_block_above_the_steps_is_lost_silently() {
    for tag in ["[allowed]", "[disallowed]", "[network]"] {
        for (outside, inside, rule) in [
            ("", "[no-push]: git push", "no-push"),
            ("[deny-all]: no-push\n", "[no-push]: git push", "deny-all"),
            ("", "[no-push]: git push", "set-of-the-rules-file"),
            ("[no-push]: git push\n", "[no-push]+: git commit", "no-push"),
            ("[no-push]: git push\n", "[no-push]+: git push", "no-push"),
            ("[no-push]: git push\n", "[no-push]: git commit", "no-push"),
            ("", "[rules]: ./team.md", "team-deny"),
        ] {
            let text = format!("{outside}```\n{inside}\n```\n# Step 1\n{tag}: x, {rule}\n");
            assert!(parse_steps(&text).is_err_and(|error| error.step == 1), "{text}");
            let moved =
                format!("{outside}{inside}\n# Step 1\n```\n{inside}\n```\n{tag}: x, {rule}\n");
            assert!(parse_steps(&moved).is_ok(), "{moved}");
        }
        for line in ["[no-push]: git push", "[rules]: ./team.md"] {
            let twice = format!("{line}\n```\n{line}\n```\n# Step 1\n{tag}: x\n");
            assert!(parse_steps(&twice).is_ok(), "{twice}");
        }
        for harmless in ["[network-default]: allow", "make test", "[link](x)", "[x] done"] {
            let text = format!("```\n{harmless}\n```\n# Step 1\n{tag}: x\n");
            assert!(parse_steps(&text).is_ok(), "{text}");
        }
    }
}

/// `---` is a line across the page, not a lost question or the words of a rule.
#[test]
fn a_line_across_the_page_is_no_list_item() {
    for before in ["[llmjudge]\n- Done?\n", "[llmjudge]\n- Done?\n\n", "[disallowed]:\n"] {
        for line in ["---", "-----"] {
            let text = format!("# Step 1\n{before}{line}\n\n# Step 2\n");
            let steps = parse_steps(&text).unwrap_or_else(|error| panic!("{text}: {error}"));
            assert_eq!(steps[&1].llmjudge.len(), usize::from(before.contains("Done")), "{text}");
        }
    }
}

/// A rule whose words stand in a list below it is refused, not read as empty.
#[test]
fn a_rule_with_its_words_below_is_not_an_empty_rule() {
    for (tag, _) in FIELDS {
        for colon in ["", ":"] {
            let text = format!("# Step 1\n{tag}{colon}\n- Read\n- git push\n");
            assert!(parse_steps(&text).is_err_and(|error| error.step == 1), "{text}");
        }
        assert!(parse_steps(&format!("# Step 1\n{tag}:\n\n- text\n")).is_ok(), "{tag}");
    }
}

/// A part or range of steps never opens step 1 again; a title close behind the number may.
#[test]
fn a_heading_like_step_1_2_keeps_the_rules_of_step_1() {
    for number in ["1-2", "1\u{2013}3", "1/2", "1,2", "1_2", "1.a"] {
        let text = format!("# Step 1\n[disallowed]: git push\n### Step {number}: Look\n");
        assert!(parse_steps(&text).is_err_and(|error| error.step == 1), "{text}");
    }
    for title in [":2 parts", ") Look", "\u{2014}Look", " - 2 parts", ". 2 parts"] {
        assert!(parse_steps(&format!("# Step 1{title}\n")).is_ok(), "{title}");
    }
}
