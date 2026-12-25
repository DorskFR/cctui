//! What a session says it ended on is taken word for word, from its last line outside code, a
//! tool call or the result file.

use super::*;
use serde_json::json;

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

/// Every way to put one to three of `parts` in a row.
fn rows<T: Copy>(parts: &[T]) -> Vec<Vec<T>> {
    let mut all: Vec<Vec<T>> = parts.iter().map(|p| vec![*p]).collect();
    let mut from = 0;
    for _ in 1..3 {
        let to = all.len();
        for at in from..to {
            for part in parts {
                let mut row = all[at].clone();
                row.push(*part);
                all.push(row);
            }
        }
        from = to;
    }
    all
}

/// Statuses with their callback name, and sources with whether they were declared. The web test
/// `outcome.every.test.ts` holds the same two lists.
const STATUSES: [(OutcomeStatus, &str, &str); 4] = [
    (OutcomeStatus::Result, "result", "success"),
    (OutcomeStatus::NeedsInput, "needs_input", "needs_input"),
    (OutcomeStatus::Failed, "failed", "failed"),
    (OutcomeStatus::EndedWithoutOutcome, "ended_without_outcome", "failed"),
];
const SOURCES: [(OutcomeSource, &str, bool); 4] = [
    (OutcomeSource::Tool, "tool", true),
    (OutcomeSource::ResultFile, "result_file", true),
    (OutcomeSource::Text, "text", true),
    (OutcomeSource::Inferred, "inferred", false),
];

/// A name is read exactly as it is written, by hand and by serde. Every status and source, each in
/// five spellings.
#[test]
fn names_are_read_as_written() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    let spellings = |name: &str| {
        [
            name.to_owned(),
            name.to_uppercase(),
            format!(" {name}"),
            format!("{name}s"),
            name[1..].to_owned(),
        ]
    };
    for (status, name, callback) in STATUSES {
        for (spelling, exact) in spellings(name).iter().zip([true, false, false, false, false]) {
            cases += 1;
            let want = exact.then_some(status);
            let wire = serde_json::from_value(json!(spelling)).ok();
            if OutcomeStatus::parse(spelling) != want || wire != want {
                wrong.push(format!("status {spelling:?}"));
            }
        }
        if (status.as_str(), status.callback_status()) != (name, callback) {
            wrong.push(format!("{status:?}"));
        }
    }
    for (source, name, declared) in SOURCES {
        for (spelling, exact) in spellings(name).iter().zip([true, false, false, false, false]) {
            cases += 1;
            let want = exact.then_some(source);
            let wire = serde_json::from_value(json!(spelling)).ok();
            if OutcomeSource::parse(spelling) != want || wire != want {
                wrong.push(format!("source {spelling:?}"));
            }
        }
        if (source.as_str(), source.is_declared()) != (name, declared) {
            wrong.push(format!("{source:?}"));
        }
    }
    searched(cases, &wrong);
}

type Said = Option<(OutcomeStatus, &'static str)>;

/// Pieces of a final text and what each declares; the last one leaves a code block open.
const PIECES: [(&str, Said); 18] = [
    ("result: one", Some((OutcomeStatus::Result, "one"))),
    ("  **Needs input:** who, é?", Some((OutcomeStatus::NeedsInput, "who, é?"))),
    ("needs_input: x", Some((OutcomeStatus::NeedsInput, "x"))),
    ("**FAILED: 日本 🎉**", Some((OutcomeStatus::Failed, "日本 🎉"))),
    ("result:  ", None),
    ("**failed:**", None),
    ("", None),
    ("The result: was fine", None),
    ("results: 3", None),
    ("> failed: a quote", None),
    ("```\nfailed: in\n```", None),
    ("  ```rust\n  result: in\n  ```", None),
    ("```\n~~~\nfailed: in\n```", None),
    ("~~~\nfailed: in\n~~~", None),
    ("````\n```\nfailed: in\n```\n````", None),
    ("```\n```rust\nfailed: in\n```", None),
    ("```cargo test``` passes", None),
    ("```\nresult: open", None),
];

/// The last declaring line outside code counts. Every row of one to three pieces, with both line
/// ends; after a block left open nothing is judged.
#[test]
fn the_last_declaration_outside_code_counts() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    let open = PIECES[PIECES.len() - 1].0;
    for row in rows(&PIECES) {
        if row[..row.len() - 1].iter().any(|(text, _)| *text == open) {
            continue;
        }
        let want = row.iter().rev().find_map(|(_, said)| *said);
        let text = row.iter().map(|(text, _)| *text).collect::<Vec<_>>().join("\n");
        for text in [text.replace('\n', "\r\n"), text] {
            cases += 1;
            let got = parse_text_outcome(&text);
            let bare = |o: &DeclareOutcomeRequest| {
                o.source == OutcomeSource::Text && o.body.is_none() && o.evidence.is_empty()
            };
            let said = got.as_ref().map(|o| (o.status, o.headline.as_str()));
            if said != want || !got.as_ref().is_none_or(bare) {
                wrong.push(format!("{text:?}: {said:?}, not {want:?}"));
            }
        }
    }
    searched(cases, &wrong);
}

/// The headline is what follows the prefix, letter for letter: only the stars around the
/// declaration go. Every headline of one to three pieces in five dresses; one that is bold as a
/// whole is left out, it may keep its stars or not.
#[test]
fn a_headline_keeps_its_own_stars() {
    let parts = ["PR", "**bold**", "*.rs", "é🎉", "a*b", "`x`", "src/*"];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for row in rows(&parts) {
        let headline = row.join(" ");
        if headline.starts_with("**") && headline.ends_with("**") {
            continue;
        }
        for dress in ["result: @", "**result:** @", "**result: @**", "*Result:* @", "  RESULT:@ "] {
            cases += 1;
            let text = dress.replace('@', &headline);
            let got = parse_text_outcome(&text).map(|o| o.headline);
            if got.as_ref() != Some(&headline) {
                wrong.push(format!("{text:?}: {got:?}"));
            }
        }
    }
    searched(cases, &wrong);
}

/// The star of a list is no emphasis, and one that closes right behind the prefix is known by
/// having no space before it.
#[test]
fn only_the_stars_of_the_declaration_go() {
    let mut wrong = Vec::new();
    for (text, want) in [
        ("* result: **done**", "done"),
        ("* result: fixed src/*", "fixed src/*"),
        ("**result:**opened **x**", "opened **x**"),
        ("**result:** **a** and **b**", "**a** and **b**"),
        ("**result: ** x", "x"),
    ] {
        let got = parse_text_outcome(text).map(|o| o.headline);
        if got.as_deref() != Some(want) {
            wrong.push(format!("{text:?}: {got:?}"));
        }
    }
    searched(5, &wrong);
}

/// A headline of up to 200 characters stays; a longer one keeps its beginning, ends on "…", cuts
/// no word it need not cut, drops no word that fits, and uses at least half of its room. Every row
/// of one to three words of nine lengths, in three scripts and three separators.
#[test]
fn a_long_headline_keeps_as_much_as_fits() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for row in rows(&[1, 5, 60, 98, 120, 198, 199, 200, 300]) {
        for letter in ["a", "é", "日"] {
            for space in [" ", ", ", "\u{3000}"] {
                cases += 1;
                let words: Vec<String> = row.iter().map(|n| letter.repeat(*n)).collect();
                let line = words.join(space);
                let got = cap_headline(&line);
                if chars(&line) <= 200 {
                    if got != line {
                        wrong.push(format!("{row:?} {letter}{space:?} was changed"));
                    }
                    continue;
                }
                let kept = got.strip_suffix('…').unwrap_or("");
                let rest = line.strip_prefix(kept).unwrap_or("");
                let whole = rest.starts_with(|c: char| c == ',' || c.is_whitespace());
                let last_word = kept.rfind(char::is_whitespace).map_or(0, |i| chars(&kept[..i]));
                let next = rest.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
                let next_end = line.len() - next.len()
                    + next.find(|c: char| c == ',' || c.is_whitespace()).unwrap_or(next.len());
                let right = chars(&got) <= 200
                    && !rest.is_empty()
                    && chars(kept) >= 98
                    && if whole { chars(&line[..next_end]) > 198 } else { last_word < 100 };
                if !right {
                    wrong.push(format!("{row:?} {letter}{space:?}: kept {}", chars(kept)));
                }
            }
        }
    }
    searched(cases, &wrong);
}

fn request(headline: &str) -> DeclareOutcomeRequest {
    DeclareOutcomeRequest {
        status: OutcomeStatus::Result,
        headline: headline.to_owned(),
        body: None,
        evidence: Vec::new(),
        source: OutcomeSource::Tool,
    }
}

/// An outcome needs a headline, and only the server may say that there was none; the first line
/// with a word on it is the headline. Every status, source and headline of the lists.
#[test]
fn what_may_be_declared() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (status, ..) in STATUSES {
        for (source, ..) in SOURCES {
            for (raw, headline) in [
                ("", None),
                (" \n\t\r\n", None),
                ("\u{3000}", None),
                ("one", Some("one")),
                ("\n  é 🎉  \nsecond", Some("é 🎉")),
                ("one\r\ntwo", Some("one")),
            ] {
                cases += 1;
                let silent = status == OutcomeStatus::EndedWithoutOutcome;
                let want = headline.filter(|_| !silent || source == OutcomeSource::Inferred);
                let got = DeclareOutcomeRequest { status, source, ..request(raw) }.normalized();
                let same = match (&got, want) {
                    (Ok(got), Some(want)) => {
                        (got.status, got.source, got.headline.as_str()) == (status, source, want)
                    }
                    (Err(why), None) => !why.is_empty(),
                    _ => false,
                };
                if !same {
                    wrong.push(format!("{status:?} {source:?} {raw:?}: {got:?}"));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// Evidence keeps its order, once each and never blank, up to 20 items of 2048 characters; a body
/// keeps up to 16,384 characters. Every row of one to three items, and both sides of each bound.
#[test]
fn evidence_and_body_are_kept_up_to_their_bounds() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for row in rows(&["a", " a ", "b", "", " \n", "é🎉", "A"]) {
        cases += 1;
        let evidence = row.iter().map(|item| (*item).to_owned()).collect();
        let got = DeclareOutcomeRequest { evidence, ..request("x") }.normalized().unwrap();
        let first = |item: &str| row.iter().position(|other| other.trim() == item);
        let order: Vec<_> = got.evidence.iter().map(|item| first(item)).collect();
        let all = row.iter().all(|item| {
            item.trim().is_empty() || got.evidence.iter().any(|kept| kept == item.trim())
        });
        let named = order.iter().all(Option::is_some) && !got.evidence.contains(&String::new());
        if !all || !named || !order.windows(2).all(|two| two[0] < two[1]) {
            wrong.push(format!("{row:?}: {:?}", got.evidence));
        }
    }
    for count in [0, 1, 19, 20, 21, 40] {
        cases += 1;
        let evidence: Vec<String> = (0..count).map(|n| format!("e{n}")).collect();
        let kept = evidence[..count.min(20)].to_vec();
        let got = DeclareOutcomeRequest { evidence, ..request("x") }.normalized().unwrap();
        if got.evidence != kept {
            wrong.push(format!("{count} items: {}", got.evidence.len()));
        }
    }
    for letter in ["a", "é", "🎉"] {
        for (over, more) in [("", 0), ("", 1), ("!", 0), ("!!", 0)] {
            cases += 1;
            let sized = |max: usize| letter.repeat(max - more) + over;
            let cut = |text: &str, max| text.chars().take(max).collect::<String>();
            let (body, item) = (sized(16_384), sized(2048));
            let got = DeclareOutcomeRequest {
                body: Some(format!(" {body}\n")),
                evidence: vec![item.clone()],
                ..request("x")
            }
            .normalized()
            .unwrap();
            let whole = got.body == Some(cut(&body, 16_384));
            if !whole || got.evidence != [cut(&item, 2048)] || got.clone().normalized() != Ok(got) {
                wrong.push(format!("{letter} {over:?} -{more}"));
            }
        }
    }
    searched(cases, &wrong);
}

fn numbered(word: &str) -> String {
    (0..90).map(|n| format!("{word}{n}")).collect::<Vec<_>>().join(" ")
}

/// A worker's verdict keeps every word: its message, and the error of a failure, are in the
/// headline or the body. Every pair of a status, a message and an error of the lists.
#[test]
fn a_result_file_loses_no_word() {
    let statuses = [
        (json!("success"), OutcomeStatus::Result),
        (json!(" result "), OutcomeStatus::Result),
        (json!("needs_input"), OutcomeStatus::NeedsInput),
        (json!("needs-input"), OutcomeStatus::NeedsInput),
        (json!("needs_human"), OutcomeStatus::NeedsInput),
        (json!("failed"), OutcomeStatus::Failed),
        (json!("Success"), OutcomeStatus::Failed),
        (json!("successful"), OutcomeStatus::Failed),
        (json!(""), OutcomeStatus::Failed),
        (json!(true), OutcomeStatus::Failed),
        (json!(null), OutcomeStatus::Failed),
    ];
    let texts = |word: &str| {
        [
            json!(null),
            json!(3),
            json!(" \n "),
            json!(word),
            json!(format!(" {word} é\r\n\r\n日本 🎉\nthird\n")),
            json!(numbered(word)),
            json!(format!("{}\n{word}-last", numbered(word))),
        ]
    };
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (raw, status) in &statuses {
        for message in texts("done") {
            for error in texts("boom") {
                cases += 1;
                let verdict = json!({ "status": raw, "message": message, "error": error });
                let got = DeclareOutcomeRequest::from_result_file(&verdict).normalized().unwrap();
                let failed = *status == OutcomeStatus::Failed;
                let told = |text: &Value| text.as_str().unwrap_or("").trim().to_owned();
                let (message, error) = (told(&message), told(&error));
                let error = if failed { error } else { String::new() };
                let shown =
                    format!("{} {}", got.headline.replace('…', " "), got.body.unwrap_or_default());
                let shown: Vec<&str> = shown.split_whitespace().collect();
                let lead = [&error, &message].into_iter().find(|t| !t.is_empty());
                let starts = lead.is_none_or(|text| got.headline.starts_with(&text[..4]));
                let kept = [&error, &message]
                    .into_iter()
                    .all(|t| t.split_whitespace().all(|word| shown.contains(&word)));
                if got.status != *status || !starts || !kept {
                    wrong.push(format!("{raw} {message:.20?} {error:.20?}: {:.40}", got.headline));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// Whoever declares it, a headline that is shortened stands whole in the body, once, also when it
/// is normalized again on the way. Every source with two headlines and three bodies.
#[test]
fn a_shortened_headline_is_whole_in_the_body() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (source, ..) in SOURCES {
        for said in [numbered("w"), "one\ntwo".to_owned()] {
            let whole = format!("{said}\n\nmore");
            for (body, want) in
                [(None, &said), (Some("more".to_owned()), &whole), (Some(whole.clone()), &whole)]
            {
                cases += 1;
                let once = DeclareOutcomeRequest { body, source, ..request(&said) };
                let once = once.normalized().unwrap();
                let twice = once.clone().normalized().unwrap();
                if once.body.as_ref() != Some(want) || twice != once {
                    wrong.push(format!("{source:?} {said:.9?}: {:?}", once.body));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// A long error log takes the room the message leaves, not the message's. Errors on both sides of
/// the bound, and a message that fills the body alone.
#[test]
fn a_long_error_does_not_push_out_the_message() {
    let mut wrong = Vec::new();
    for length in [300, 16_376, 16_377, 20_000] {
        let error = "x".repeat(length);
        let verdict = json!({ "status": "failed", "error": error, "message": "pushed" });
        let got = DeclareOutcomeRequest::from_result_file(&verdict).normalized().unwrap();
        let body = got.body.unwrap_or_default();
        if !body.ends_with("x\n\npushed") || chars(&body) != (length + 8).min(16_384) {
            wrong.push(format!("{length}: {} characters", chars(&body)));
        }
    }
    let message = "m".repeat(16_384);
    let verdict = json!({ "status": "failed", "error": "a\nb", "message": message });
    let got = DeclareOutcomeRequest::from_result_file(&verdict).normalized().unwrap();
    if got.body != Some(message) {
        wrong.push("a full body changed".to_owned());
    }
    searched(5, &wrong);
}

/// A verdict's evidence is a text or an object with a summary, else the object itself; anything
/// else is no evidence. One list with every kind.
#[test]
fn evidence_of_a_result_file() {
    let items = json!(["a", { "summary": "é" }, { "kind": "x" }, { "summary": 1 }, 3, null, ["b"]]);
    let got = DeclareOutcomeRequest::from_result_file(&json!({ "evidence": items })).evidence;
    assert_eq!(got, ["a", "é", r#"{"kind":"x"}"#, r#"{"summary":1}"#]);
    for none in [json!(null), json!("a"), json!({ "a": "b" }), json!([])] {
        let got = DeclareOutcomeRequest::from_result_file(&json!({ "evidence": none }));
        assert!(got.evidence.is_empty(), "{none}");
    }
    searched(11, &[]);
}
