//! Every small form filled in as the clients fill it, against the typed content the agent gets.

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// One field and one answer to it.
struct Case {
    prop: Value,
    /// The heading and the question the clients show; an empty one stands for the key.
    asked: (&'static str, &'static str),
    options: &'static [&'static str],
    multi: bool,
    picks: &'static [usize],
    typed: &'static str,
    want: Value,
}

/// Every answer to one field: the picked options or the typed text, and the typed value.
fn answers(
    prop: &Value,
    asked: (&'static str, &'static str),
    options: &'static [&'static str],
    given: &[(&'static [usize], &'static str, Value)],
) -> Vec<Case> {
    let multi = prop["type"] == "array";
    given
        .iter()
        .map(|(picks, typed, want)| Case {
            prop: prop.clone(),
            asked,
            options,
            multi,
            picks,
            typed,
            want: want.clone(),
        })
        .collect()
}

fn cases() -> Vec<Case> {
    let dropped = Value::Null;
    let text = json!({ "type": "string", "title": "Name é", "description": "Who?\n→ you" });
    let whole = json!({ "type": "integer", "title": "Count" });
    let number = json!({ "type": "number" });
    let yes_no = json!({ "type": "boolean", "description": "Go?" });
    let one = json!({ "oneOf":
        [{ "const": "d", "title": "Red, dark" }, { "const": "r", "title": "Red" }] });
    let plain = json!({ "type": "string", "enum": ["日本", "é"] });
    let many = json!({ "type": "array", "title": "Tags",
        "items": { "anyOf": [{ "const": "a", "title": "A" }, { "const": "bc", "title": "B, c" }] } });
    [
        answers(
            &text,
            ("Name é", "Who?\n→ you"),
            &[],
            &[(&[], "Ada, 日本", json!("Ada, 日本")), (&[], "", dropped.clone())],
        ),
        answers(
            &whole,
            ("Count", "Count"),
            &[],
            &[(&[], "-3", json!(-3)), (&[], "many", dropped.clone())],
        ),
        answers(&number, ("", ""), &[], &[(&[], "0.5", json!(0.5)), (&[], "inf", dropped.clone())]),
        answers(
            &yes_no,
            ("", "Go?"),
            &["Yes", "No"],
            &[
                (&[0], "", json!(true)),
                (&[1], "", json!(false)),
                (&[], "TRUE", json!(true)),
                (&[], "maybe", dropped),
            ],
        ),
        answers(
            &one,
            ("", ""),
            &["Red, dark", "Red"],
            &[(&[0], "", json!("d")), (&[1], "", json!("r"))],
        ),
        answers(&plain, ("", ""), &["日本", "é"], &[(&[1], "", json!("é"))]),
        answers(
            &many,
            ("Tags", "Tags"),
            &["A", "B, c"],
            &[
                (&[0], "", json!(["a"])),
                (&[1], "", json!(["bc"])),
                (&[0, 1], "", json!(["a", "bc"])),
                (&[], "a, bc", json!(["a", "bc"])),
            ],
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The form of these fields, the text the clients send for it, and the content it stands for.
fn filled(picked: &[&Case]) -> (Value, Value, String, Value) {
    let (mut props, mut want) = (Map::new(), Map::new());
    let (mut questions, mut blocks) = (Vec::new(), Vec::new());
    for (i, case) in picked.iter().enumerate() {
        let key = format!("k{i}");
        let shown = |s: &str| if s.is_empty() { key.clone() } else { s.to_owned() };
        let (header, question) = (shown(case.asked.0), shown(case.asked.1));
        let mut said: Vec<&str> = case.picks.iter().map(|&o| case.options[o]).collect();
        if !case.typed.is_empty() {
            said.push(case.typed);
        }
        blocks.push(format!("**{header}** — {question}\n→ {}", said.join(", ")));
        questions.push(json!({
            "header": header,
            "question": question,
            "multiSelect": case.multi,
            "options": case.options.iter().map(|o| json!({ "label": o })).collect::<Vec<_>>(),
        }));
        props.insert(key.clone(), case.prop.clone());
        if !case.want.is_null() {
            want.insert(key, case.want.clone());
        }
    }
    let params = json!({ "message": "é", "requestedSchema": { "properties": props } });
    (params, Value::Array(questions), blocks.join("\n\n"), Value::Object(want))
}

/// Every field is asked as the schema words it, and its answer comes back under its own key, as
/// the type the schema asks for: an option as its value, a number that is none left out. The
/// clients send the picks beside the text unless anything was typed. Every form of up to 3 of 17
/// answered fields. Assumed: a typed answer is one line, as both clients have it.
#[test]
fn an_answer_reaches_its_field_as_its_type() {
    let all = cases();
    let n = all.len();
    let mut count = 0;
    let mut wrong = Vec::new();
    for length in 0..=3 {
        for code in 0..n.pow(length) {
            count += 1;
            let picked: Vec<&Case> = (0..length).map(|at| &all[code / n.pow(at) % n]).collect();
            let (params, questions, text, want) = filled(&picked);
            let form = Form::parse(&params).expect("a form");
            assert_eq!((form.message.as_str(), form.questions(&params)), ("é", questions));
            let picks: Vec<Vec<usize>> = picked.iter().map(|case| case.picks.to_vec()).collect();
            let typed = picked.iter().any(|case| !case.typed.is_empty());
            let got = form.content(&text, (!typed).then_some(&picks[..]));
            if got != want {
                wrong.push((text, got, want));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {count}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    searched(count);
}

/// Only a form is shown, and only picks or a line with an arrow answer it; any other message goes
/// on as a prompt. Every mode with and without a schema, every pair of 5 lines.
#[test]
fn only_an_answer_answers_and_only_a_form_asks() {
    let mut count = 0;
    for (mode, known) in
        [(Value::Null, true), (json!("form"), true), (json!("url"), false), (json!("new"), false)]
    {
        for schema in [true, false] {
            count += 1;
            let mut params = json!({ "mode": mode });
            if schema {
                params["requestedSchema"] = json!({});
            }
            assert_eq!(Form::parse(&params).is_some(), known && schema, "{params}");
        }
    }
    let lines = [("", false), ("no", false), ("a → b", false), ("→ x", true), ("→ ", true)];
    for (first, one) in lines {
        for (second, two) in lines {
            count += 1;
            let text = format!("{first}\n{second}");
            assert_eq!(is_answer(&text, None), one || two, "{text:?}");
            assert!(is_answer(&text, Some(&[])), "{text:?}");
        }
    }
    searched(count);
}
