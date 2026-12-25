//! Account settings reach codex as the value that was stored or not at all, and never as anything
//! else.

use super::*;
use serde_json::json;

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The keys an account may set, and what kind of value each takes.
const BOOLS: [&str; 3] =
    ["check_for_update_on_startup", "hide_agent_reasoning", "show_raw_agent_reasoning"];
const INTS: [&str; 2] = ["model_auto_compact_token_limit", "model_context_window"];
const TEXTS: [&str; 6] = [
    "history.persistence",
    "model_reasoning_summary",
    "model_verbosity",
    "personality",
    "plan_mode_reasoning_effort",
    "web_search",
];
/// Keys of others in the same settings, and look-alikes.
const FOREIGN: [&str; 7] = [
    "service_tier",
    "model_provider",
    "approval_policy",
    "disableBundledSkills",
    "Personality",
    "history",
    "features.web_search",
];

fn keys() -> Vec<&'static str> {
    let mut keys = [&BOOLS[..], &INTS, &TEXTS].concat();
    keys.sort_unstable();
    keys
}

/// What codex must read for `value` stored under `key`; `None` when it may not get it.
fn meant(key: &str, value: &Value) -> Option<toml::Value> {
    if BOOLS.contains(&key) {
        return value.as_bool().map(Into::into);
    }
    if INTS.contains(&key) {
        return value.as_i64().map(Into::into);
    }
    let text = match value {
        Value::Bool(true) if key == "web_search" => "live",
        Value::Bool(false) if key == "web_search" => "disabled",
        Value::String(text) if TEXTS.contains(&key) => text.as_str(),
        _ => return None,
    };
    let unsafe_in_toml = |c: char| c.is_control() || matches!(c, '"' | '\\');
    (!text.is_empty() && !text.contains(unsafe_in_toml)).then(|| text.into())
}

/// The value at a dotted key of the parsed block.
fn found(block: &toml::Table, key: &str) -> Option<toml::Value> {
    let (table, last) = key.rsplit_once('.').map_or((Some(block), key), |(table, last)| {
        (block.get(table).and_then(toml::Value::as_table), last)
    });
    table?.get(last).cloned()
}

/// Compares what codex reads from the block, from the worker's whole file and from the command
/// line with what was stored.
fn check(settings: &Value) -> Result<(), String> {
    let stored = settings.as_object().unwrap();
    let want: Vec<(&str, toml::Value)> =
        keys().into_iter().filter_map(|key| Some((key, meant(key, stored.get(key)?)?))).collect();
    let Some(block) = render_block(settings) else {
        return if want.is_empty() { Ok(()) } else { Err(format!("{settings}: nothing")) };
    };
    let file =
        format!("{block}\nmodel_provider = \"cctui\"\n[model_providers.cctui]\nname = \"g\"\n");
    let read =
        |text: &str| toml::from_str::<toml::Table>(text).map_err(|e| format!("{block:?}: {e}"));
    let (alone, spliced) = (read(&block)?, read(&file)?);
    let args = overrides_from_block(&block);
    let own = |(key, value): &(&str, toml::Value)| {
        found(&alone, key).as_ref() == Some(value) && found(&spliced, key).as_ref() == Some(value)
    };
    let given = |((key, value), (name, literal)): (&(&str, toml::Value), &(String, String))| {
        key == name
            && read(&format!("x = {literal}")).is_ok_and(|t| t.len() == 1 && t["x"] == *value)
    };
    let right = want.iter().all(own)
        && block.lines().count() == want.len()
        && args.len() == want.len()
        && want.iter().zip(&args).all(given)
        && spliced["model_provider"].as_str() == Some("cctui")
        && spliced["model_providers"]["cctui"].as_table().is_some_and(|t| t.len() == 1);
    if right { Ok(()) } else { Err(format!("{settings}: {block:?}")) }
}

fn values() -> Vec<Value> {
    let texts = [
        "low",
        "é 日本 🎉",
        "a = b",
        "#x",
        "'q'",
        "[t]",
        "true",
        "1",
        " ",
        "",
        "a\"b",
        "\"",
        "a\\",
        "a\nb = 1",
        "a\rb",
        "\tb",
        "\u{0}",
        "\u{1f}",
        "\u{7f}",
        "\u{85}",
        "\u{2028}",
    ];
    let mut all: Vec<Value> = texts.map(Value::from).to_vec();
    all.extend([
        json!(true),
        json!(false),
        json!(null),
        json!(0),
        json!(-1),
        json!(272_000),
        json!(i64::MAX),
        json!(i64::MIN),
        json!(u64::MAX),
        json!(1.5),
        json!(272_000.0),
        json!(["low"]),
        json!({ "persistence": "none" }),
    ]);
    all
}

/// A stored value arrives as itself or, when it has the wrong kind or could break out of its
/// quotes, not at all; other keys never do. Every key, own and foreign, with 34 values.
#[test]
fn a_value_arrives_as_itself_or_not_at_all() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for key in keys().into_iter().chain(FOREIGN) {
        for value in values() {
            cases += 1;
            wrong.extend(check(&json!({ key: value })).err());
        }
    }
    for blob in values().into_iter().filter(|v| !v.is_object()) {
        cases += 1;
        if !render_lines(&blob).is_empty() || render_block(&blob).is_some() {
            wrong.push(format!("{blob}"));
        }
    }
    searched(cases, &wrong);
}

/// One setting never changes or hides another. Every two keys, own and foreign, with every two out
/// of seven values.
#[test]
fn two_settings_do_not_touch() {
    let some = [
        json!("low"),
        json!("a\nb = 1"),
        json!("\""),
        json!(true),
        json!(false),
        json!(7),
        json!(1.5),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    let all: Vec<&str> = keys().into_iter().chain(FOREIGN).collect();
    for (at, a) in all.iter().enumerate() {
        for b in &all[at + 1..] {
            for x in &some {
                for y in &some {
                    cases += 1;
                    wrong.extend(check(&json!({ (*a): x, (*b): y })).err());
                }
            }
        }
    }
    let full = |value: &Value| {
        Value::Object(all.iter().map(|k| ((*k).to_owned(), value.clone())).collect())
    };
    for value in values() {
        cases += 1;
        wrong.extend(check(&full(&value)).err());
    }
    searched(cases, &wrong);
}

/// From the environment only known keys reach the command line, each with its literal as written;
/// a line in any other form is dropped alone. Every row of up to three out of thirteen lines, with
/// both line ends.
#[test]
fn only_known_keys_reach_the_command_line() {
    let lines = [
        ("web_search = \"live\"", Some(("web_search", "\"live\""))),
        ("  personality = \"a = b\" ", Some(("personality", "\"a = b\""))),
        ("history.persistence = \"none\"", Some(("history.persistence", "\"none\""))),
        ("", None),
        ("[table]", None),
        ("model_provider = \"evil\"", None),
        ("service_tier = \"fast\"", None),
        ("sandbox_mode = \"x\" # web_search = \"live\"", None),
        ("web_search=\"live\"", None),
        ("Web_search = \"live\"", None),
        ("x.web_search = \"live\"", None),
        ("\"web_search\" = \"live\"", None),
        ("# web_search = \"live\"", None),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut texts: Vec<(String, Vec<(&str, &str)>)> = vec![(String::new(), Vec::new())];
    let mut from = 0;
    for _ in 0..3 {
        let to = texts.len();
        for at in from..to {
            for (line, gives) in lines {
                let (text, want) = &texts[at];
                let want = want.iter().copied().chain(gives).collect();
                let next = (format!("{text}{line}\n"), want);
                texts.push(next);
            }
        }
        from = to;
    }
    for (text, want) in &texts {
        for text in [text.clone(), text.replace('\n', "\r\n")] {
            cases += 1;
            let got = overrides_from_block(&text);
            if !got.iter().map(|(k, v)| (k.as_str(), v.as_str())).eq(want.iter().copied()) {
                wrong.push(format!("{text:?}: {got:?}"));
            }
        }
    }
    searched(cases, &wrong);
}
