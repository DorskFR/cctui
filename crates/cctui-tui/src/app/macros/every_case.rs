//! Which stored macros the terminal reads, and where a chosen one lands in the composer.

use super::*;
use crate::app::drafts::caret_offset;
use crate::app::{Action, reduce};
use crate::testsupport::session;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

fn settle(cases: usize, wrong: &[String]) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
    let shown: Vec<&str> = wrong.iter().take(10).map(String::as_str).collect();
    assert!(shown.is_empty(), "{} wrong:\n{}", wrong.len(), shown.join("\n"));
}

/// A stored value as JSON ("" is a missing one) and the text it stands for; the same table as the
/// web's test (macros.logic.every.test.ts).
const TEXTS: [(&str, &str); 8] = [
    ("", ""),
    ("null", ""),
    ("7", ""),
    ("\"\"", ""),
    ("\" \\n \"", ""),
    ("\"é 日本\"", "é 日本"),
    ("\"  a\\n b \"", "a\n b"),
    ("\"😀\"", "😀"),
];

fn entry(id: &str, title: &str, prompt: &str) -> Value {
    let fields: Vec<String> = [("id", id), ("title", title), ("prompt", prompt)]
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("\"{key}\":{value}"))
        .collect();
    serde_json::from_str(&format!("{{{}}}", fields.join(","))).expect("an entry")
}

fn read(items: &Value) -> Vec<Macro> {
    from_settings(&json!({ "macros": { "enabled": true, "items": items } })).items
}

/// A stored macro is read when it has an id, a title and a prompt; the title loses the spaces around
/// it, the prompt nothing, the order stays, and the list is on only when it says true. Every
/// combination of eight values for title and prompt and four ids, every list of three of five entries.
#[test]
fn reads_the_stored_macros_like_the_web_does() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for id in ["", "\"\"", "7", "\"m\""] {
        for (title, shown) in TEXTS {
            for (prompt, text) in TEXTS {
                let whole = id == "\"m\"" && !shown.is_empty() && !text.is_empty();
                let want: Vec<Macro> = whole
                    .then(|| Macro {
                        title: shown.to_owned(),
                        prompt: serde_json::from_str(prompt).expect("a text"),
                    })
                    .into_iter()
                    .collect();
                let got = read(&json!([entry(id, title, prompt)]));
                cases += 1;
                if got != want {
                    wrong.push(format!("{id} {title} {prompt}: {got:?}"));
                }
            }
        }
    }
    let entries = [
        (json!({ "id": "1", "title": "A", "prompt": "a" }), "A"),
        (json!({ "id": "2", "title": "B", "prompt": "b" }), "B"),
        (json!({ "id": "3", "title": "C" }), ""),
        (json!("x"), ""),
        (Value::Null, ""),
    ];
    for nth in 0..125 {
        let list = [&entries[nth / 25], &entries[nth / 5 % 5], &entries[nth % 5]];
        let got: String =
            read(&json!(list.map(|(raw, _)| raw))).into_iter().map(|mac| mac.title).collect();
        cases += 1;
        if got != list.map(|(_, title)| *title).concat() {
            wrong.push(format!("{list:?}: {got}"));
        }
    }
    for (raw, on) in [
        (json!({ "enabled": true }), true),
        (json!({ "enabled": false }), false),
        (json!({ "enabled": "true" }), false),
        (json!({ "enabled": 1 }), false),
        (json!({ "enabled": null }), false),
        (json!({ "items": {} }), false),
        (json!([]), false),
        (json!("x"), false),
        (Value::Null, false),
    ] {
        let got = from_settings(&json!({ "macros": raw }));
        cases += 1;
        if got.enabled != on || !got.items.is_empty() {
            wrong.push(format!("{raw}: {got:?}"));
        }
    }
    settle(cases, &wrong);
}

fn opened() -> App {
    let mut app = App::new();
    app.sessions = vec![session("s-a", "alpha", "active", "working")];
    app.update_aggregates();
    reduce(&mut app, Action::OpenSelectedConversation);
    app.macros.enabled = true;
    app
}

fn composer(app: &App) -> String {
    app.message_input.lines().join("\n")
}

fn act(app: &mut App, action: MacroAction) {
    reduce(app, Action::Macros(action));
}

/// Every sequence of up to `upto` blocks.
fn sequences(blocks: &[&str], upto: usize) -> Vec<String> {
    let mut all = vec![String::new()];
    let mut last = all.clone();
    for _ in 0..upto {
        last = last.iter().flat_map(|s| blocks.iter().map(move |b| format!("{s}{b}"))).collect();
        all.extend_from_slice(&last);
    }
    all
}

/// The prompt lands at the caret, the text around it stays, the caret ends behind the prompt, and the
/// composer takes the keys. Every
/// text of up to three of five characters, at every place, with six prompts.
#[test]
fn the_prompt_lands_at_the_caret() {
    let mut app = opened();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for prompt in ["x", "é 日本", "a\nb", "\n", " 😀 ", "one\n\ntwo\n"] {
        app.macros.items = vec![Macro { title: "T".to_owned(), prompt: prompt.to_owned() }];
        for text in sequences(&["a", "é", "日", "😀", "\n"], 3) {
            for caret in 0..=text.chars().count() {
                app.set_input_text_at(&text, caret);
                act(&mut app, MacroAction::Open);
                app.input_active = false;
                act(&mut app, MacroAction::Insert);
                let head: String = text.chars().take(caret).collect();
                let tail: String = text.chars().skip(caret).collect();
                let want = (format!("{head}{prompt}{tail}"), caret + prompt.chars().count());
                let got = (composer(&app), caret_offset(&app));
                cases += 1;
                let left = app.macros.picker.is_none() && app.view() != View::Macros;
                if got != want || !left || !app.input_active {
                    wrong.push(format!("{prompt:?} at {caret} in {text:?}: {got:?}"));
                }
            }
        }
    }
    settle(cases, &wrong);
}

/// The filter finds title and prompt in any case, typing goes back to the first row, and next and
/// previous go round. Nine filters with every sequence of up to five steps.
#[test]
fn the_picker_takes_the_row_it_shows() {
    let items = [("Alpha", "one É"), ("beta", "ALPHA two"), ("日本", "x")];
    let mut app = opened();
    app.macros.items = items
        .iter()
        .map(|(title, prompt)| Macro { title: (*title).to_owned(), prompt: (*prompt).to_owned() })
        .collect();
    let filters: [(&str, &[usize]); 9] = [
        ("", &[0, 1, 2]),
        (" ", &[0, 1, 2]),
        ("a", &[0, 1]),
        ("AL", &[0, 1]),
        (" two ", &[1]),
        ("é", &[0]),
        ("日", &[2]),
        ("X", &[2]),
        ("zz", &[]),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    let key = |code| MacroAction::FilterKey(KeyEvent::new(code, KeyModifiers::NONE));
    for (filter, found) in filters {
        for steps in sequences(&["+", "-"], 5) {
            app.set_input_text("w");
            act(&mut app, MacroAction::Open);
            act(&mut app, MacroAction::SelectNext);
            for c in filter.chars().chain(['z']) {
                act(&mut app, key(KeyCode::Char(c)));
            }
            act(&mut app, key(KeyCode::Backspace));
            let mut at = 0;
            for step in steps.chars() {
                let ahead = if step == '+' { 1 } else { found.len().max(1) - 1 };
                at = (at + ahead) % found.len().max(1);
                let action =
                    if step == '+' { MacroAction::SelectNext } else { MacroAction::SelectPrev };
                act(&mut app, action);
            }
            let want = found.get(at).map(|nth| items[*nth]);
            let got = app.macros.selected().map(|mac| (mac.title.clone(), mac.prompt.clone()));
            act(&mut app, MacroAction::Insert);
            let text = want.map_or_else(|| "w".to_owned(), |(_, prompt)| format!("w{prompt}"));
            cases += 1;
            if got.as_ref().map(|(title, prompt)| (title.as_str(), prompt.as_str())) != want
                || composer(&app) != text
            {
                wrong.push(format!("{filter:?} {steps}: {got:?}, composer {:?}", composer(&app)));
            }
        }
    }
    settle(cases, &wrong);
}

/// The list opens when macros are on and there is one, like the web's menu; else a notice says why and
/// the view stays. Both switches, none to two macros.
#[test]
fn opens_only_when_switched_on() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for enabled in [true, false] {
        for count in 0..3 {
            let mut app = opened();
            app.macros.enabled = enabled;
            app.macros.items = vec![Macro { title: "T".to_owned(), prompt: "p".to_owned() }; count];
            act(&mut app, MacroAction::Open);
            let open = app.view() == View::Macros && app.macros.picker.is_some();
            let want = enabled && count > 0;
            cases += 1;
            if open != want || app.toasts.latest().is_some() == want {
                wrong.push(format!("on: {enabled}, {count} macros: open: {open}"));
            }
        }
    }
    settle(cases, &wrong);
}
