//! Replays `fixtures/parity/*.json` against this crate.
//!
//! The webui replays the same files against its `TypeScript` originals, so a
//! changed case fails on both sides until both implementations agree.

use cctui_clientcore::history_nav::HistoryNav;
use cctui_clientcore::{format, git, labels, mention, search, uploads};
use cctui_proto::git::GitInfo;
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path =
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/parity/").to_string() + name + ".json";
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path}: {e}"))
}

fn cases<'a>(fx: &'a Value, key: &str) -> &'a Vec<Value> {
    fx[key].as_array().unwrap_or_else(|| panic!("missing case list {key}"))
}

fn s(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_string()
}

fn opt_s(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(ToString::to_string)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[test]
fn format_parity() {
    let fx = fixture("format");
    for c in cases(&fx, "compact") {
        assert_eq!(format::compact(c["n"].as_f64().unwrap()), s(c, "out"), "compact {c}");
    }
    for c in cases(&fx, "usd") {
        assert_eq!(format::usd(c["n"].as_f64().unwrap()), s(c, "out"), "usd {c}");
    }
    for c in cases(&fx, "hashHue") {
        assert_eq!(
            u64::from(format::hash_hue(&s(c, "s"))),
            c["out"].as_u64().unwrap(),
            "hashHue {c}"
        );
    }
}

#[test]
fn labels_parity() {
    let fx = fixture("labels");
    let hues: Vec<u32> =
        cases(&fx, "LABEL_HUES").iter().map(|v| v.as_u64().unwrap() as u32).collect();
    assert_eq!(hues, labels::LABEL_HUES.to_vec());
    for c in cases(&fx, "storedHue") {
        let expected = c["out"].as_u64().map(|v| v as u32);
        assert_eq!(labels::stored_hue(&s(c, "color")), expected, "storedHue {c}");
    }
    for c in cases(&fx, "labelHue") {
        assert_eq!(
            u64::from(labels::label_hue(&s(c, "name"), &s(c, "color"))),
            c["out"].as_u64().unwrap(),
            "labelHue {c}"
        );
    }
    for c in cases(&fx, "hueToColor") {
        let hue = c["hue"].as_u64().map(|v| v as u32);
        assert_eq!(labels::hue_to_color(hue), s(c, "out"), "hueToColor {c}");
    }
}

#[test]
fn search_parity() {
    let fx = fixture("search");
    for c in cases(&fx, "tokenizeQuery") {
        assert_eq!(search::tokenize_query(&s(c, "q")), strings(&c["out"]), "tokenize {c}");
    }
}

#[test]
fn mention_parity() {
    let fx = fixture("mention");
    for c in cases(&fx, "findTrigger") {
        let caret = c["caret"].as_u64().unwrap() as usize;
        let got = mention::find_trigger(&s(c, "text"), caret);
        match c["out"].as_object() {
            None => assert!(got.is_none(), "findTrigger {c}"),
            Some(o) => {
                let t = got.unwrap_or_else(|| panic!("findTrigger {c}"));
                assert_eq!(t.start as u64, o["start"].as_u64().unwrap(), "findTrigger {c}");
                assert_eq!(t.query, o["query"].as_str().unwrap(), "findTrigger {c}");
            }
        }
    }
    for c in cases(&fx, "mentionableSessions") {
        let sessions: Vec<mention::MentionSession> =
            serde_json::from_value(c["sessions"].clone()).unwrap();
        let exclude = opt_s(c, "exclude_id");
        let ids: Vec<String> = mention::mentionable_sessions(&sessions, exclude.as_deref())
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, expected_ids(c), "mentionable {c}");
    }
    for c in cases(&fx, "filterMentions") {
        let sessions: Vec<mention::MentionSession> =
            serde_json::from_value(c["sessions"].clone()).unwrap();
        let ids: Vec<String> =
            mention::filter_mentions(&sessions, &s(c, "query")).into_iter().map(|s| s.id).collect();
        assert_eq!(ids, expected_ids(c), "filterMentions {c}");
    }
    for c in cases(&fx, "mentionToken") {
        let name = opt_s(c, "name");
        assert_eq!(
            mention::mention_token(&s(c, "id"), name.as_deref()),
            s(c, "out"),
            "mentionToken {c}"
        );
    }
    for c in cases(&fx, "applyMention") {
        let text = s(c, "text");
        let caret = c["caret"].as_u64().unwrap() as usize;
        let trigger = mention::find_trigger(&text, caret).expect("trigger");
        let name = opt_s(c, "name");
        let got = mention::apply_mention(&text, caret, &trigger, &s(c, "id"), name.as_deref());
        assert_eq!(got.text, c["out"]["text"].as_str().unwrap(), "applyMention {c}");
        assert_eq!(got.caret as u64, c["out"]["caret"].as_u64().unwrap(), "applyMention {c}");
    }
    for c in cases(&fx, "moveSelection") {
        let index = c["index"].as_u64().unwrap() as usize;
        let delta = c["delta"].as_i64().unwrap() as i32;
        let length = c["length"].as_u64().unwrap() as usize;
        assert_eq!(
            mention::move_selection(index, delta, length) as u64,
            c["out"].as_u64().unwrap(),
            "moveSelection {c}"
        );
    }
}

fn expected_ids(c: &Value) -> Vec<String> {
    strings(&c["out"])
}

#[test]
fn history_nav_parity() {
    let fx = fixture("historyNav");
    for case in fx.as_array().unwrap() {
        let mut list: Vec<String> = strings(&case["list"]);
        let mut value = s(case, "initial");
        let mut caret = value.chars().count();
        let mut nav = HistoryNav::new();
        let name = s(case, "name");
        for step in case["steps"].as_array().unwrap() {
            match step["op"].as_str().unwrap() {
                "caret" => caret = step["at"].as_u64().unwrap() as usize,
                "setList" => list = strings(&step["list"]),
                "reset" => nav.reset(),
                "resetAll" => nav.reset_all(),
                "recall" => {
                    value = nav.recall(&list, &value, step["pick"].as_str().unwrap());
                    caret = value.chars().count();
                    assert_eq!(value, s(step, "value"), "{name}: recall");
                }
                "expectBrowsing" => {
                    assert_eq!(nav.browsing(), step["browsing"].as_bool().unwrap(), "{name}");
                }
                "key" => {
                    let out =
                        nav.handle_key(step["key"].as_str().unwrap(), &list, &value, caret, caret);
                    assert_eq!(out.handled, step["handled"].as_bool().unwrap(), "{name}: handled");
                    if let Some(next) = out.value {
                        value = next;
                        caret = value.chars().count();
                    }
                    assert_eq!(value, s(step, "value"), "{name}: value");
                }
                other => panic!("{name}: unknown op {other}"),
            }
        }
    }
}

#[test]
fn git_badge_parity() {
    let fx = fixture("gitBadge");
    for c in fx.as_array().unwrap() {
        let info: Option<GitInfo> = serde_json::from_value(c["info"].clone()).unwrap();
        let got = git::git_badge(info.as_ref());
        let expected: Option<git::GitBadge> = serde_json::from_value(c["out"].clone()).unwrap();
        assert_eq!(got, expected, "gitBadge {c}");
    }
}

#[test]
fn attachment_caps_parity() {
    let fx = fixture("attachments");
    assert_eq!(uploads::MAX_FILE_BYTES, fx["MAX_FILE_BYTES"].as_u64().unwrap());
    assert_eq!(uploads::MAX_TOTAL_BYTES, fx["MAX_TOTAL_BYTES"].as_u64().unwrap());
    assert_eq!(u64::from(uploads::MAX_FILES), fx["MAX_FILES"].as_u64().unwrap());
}

#[test]
fn usage_parity() {
    use cctui_clientcore::usage;

    fn f(v: &Value, key: &str) -> Option<f64> {
        v[key].as_f64()
    }
    fn ms(v: &Value, key: &str) -> Option<i64> {
        v[key].as_i64()
    }

    let fx = fixture("usage");
    for c in cases(&fx, "money") {
        assert_eq!(usage::money(f(c, "n").unwrap()), s(c, "out"), "money {c}");
    }
}

#[test]
fn account_switch_parity() {
    use cctui_clientcore::account_switch::{
        Binding, Credential, Window, recommended, switch_options,
    };

    let fx = fixture("account_switch");
    for c in cases(&fx, "switchOptions") {
        let name = s(c, "name");
        let b = &c["binding"];
        let binding = Binding {
            family: s(b, "family"),
            account_id: s(b, "accountId"),
            account_name: s(b, "accountName"),
        };
        let credentials: Vec<Credential> = c["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| Credential {
                account_id: s(v, "accountId"),
                account_name: s(v, "accountName"),
                provider: s(v, "provider"),
                windows: v["windows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|w| Window {
                        pct: w["pct"].as_f64().unwrap(),
                        resets_in_secs: w["resetsInSecs"].as_i64(),
                    })
                    .collect(),
            })
            .collect();

        let rows =
            switch_options(&binding, &credentials, cctui_clientcore::account_switch::LIMITED_PCT);
        let expected = c["out"].as_array().unwrap();
        assert_eq!(rows.len(), expected.len(), "{name}: row count");
        for (row, want) in rows.iter().zip(expected) {
            assert_eq!(row.account_name, s(want, "accountName"), "{name}: order");
            assert_eq!(row.pct, want["pct"].as_f64(), "{name}: {} pct", row.account_name);
            assert_eq!(
                row.resets_in_secs,
                want["resetsInSecs"].as_i64(),
                "{name}: {} reset",
                row.account_name
            );
            assert_eq!(row.current, want["current"].as_bool().unwrap(), "{name}: current");
            assert_eq!(row.limited, want["limited"].as_bool().unwrap(), "{name}: limited");
        }
        assert_eq!(
            recommended(&rows).and_then(|i| i64::try_from(i).ok()),
            c["recommended"].as_i64(),
            "{name}: recommended"
        );
    }
}

fn indices(v: &Value) -> Vec<usize> {
    v.as_array()
        .expect("a list")
        .iter()
        .map(|i| usize::try_from(i.as_u64().expect("an index")).expect("fits"))
        .collect()
}

#[test]
fn images_parity() {
    use cctui_clientcore::images;
    let fx = fixture("images");
    for c in cases(&fx, "scan") {
        let found: Vec<(String, String)> =
            images::scan(&s(c, "text")).into_iter().map(|m| (m.alt, m.id)).collect();
        let want: Vec<(String, String)> = c["out"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|m| (s(m, "alt"), s(m, "id")))
            .collect();
        assert_eq!(found, want, "scan {c}");
    }
    for c in cases(&fx, "placeholderLabel") {
        let dims = c["dimensions"]
            .as_array()
            .map(|d| (d[0].as_u64().expect("w") as u32, d[1].as_u64().expect("h") as u32));
        assert_eq!(
            images::placeholder_label(&s(c, "name"), dims, c["bytes"].as_u64()),
            s(c, "out"),
            "placeholderLabel {c}"
        );
    }
    for c in cases(&fx, "substitute") {
        assert_eq!(images::substitute(&s(c, "text")), s(c, "out"), "substitute {c}");
    }
    for c in cases(&fx, "isOnlyImages") {
        assert_eq!(
            images::is_only_images(&s(c, "text")),
            c["out"].as_bool().expect("a bool"),
            "isOnlyImages {c}"
        );
    }
}

/// `fixtures/parity/spawnBody.json`, replayed by the web UI's own test against
/// `buildSpawnBody`. Only the keys a case names are asserted, so a field a
/// later lane adds cannot invalidate the file.
#[test]
fn spawn_body_parity() {
    use cctui_clientcore::spawn::{SpawnFields, build_spawn_body};

    let fx = fixture("spawnBody");
    for case in cases(&fx, "cases") {
        let name = s(case, "name");
        let f = &case["fields"];
        let text = |key: &str| f[key].as_str().unwrap_or_default().to_string();
        let list = |key: &str| {
            f[key]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                .unwrap_or_default()
        };
        let fields = SpawnFields {
            machine_id: text("machine_id"),
            working_dir: text("working_dir"),
            name: text("name"),
            prompt: text("prompt"),
            adapter_id: text("adapter_id"),
            permission_mode: text("permission_mode"),
            model_claude: text("model_claude"),
            model_codex: text("model_codex"),
            model_account: text("model_account"),
            effort_claude: text("effort_claude"),
            effort_codex: text("effort_codex"),
            service_tier: text("service_tier"),
            account: text("account"),
            account_provider: text("account_provider"),
            labels: list("labels"),
            context_items: list("context_items"),
            context_auto: f["context_auto"].as_bool().unwrap_or(false),
        };
        let provider = case["provider"].as_str();
        let got =
            build_spawn_body(&fields, provider, std::collections::BTreeMap::new(), None, None);
        let got = serde_json::to_value(&got).unwrap_or_else(|e| panic!("{name}: {e}"));

        let expect = case["expect"].as_object().unwrap_or_else(|| panic!("{name}: no expect"));
        for (key, want) in expect {
            // The wire omits a `false` flag and an empty list; the TypeScript
            // object spells both out. Same meaning, so an absent key is read as
            // whatever empty the expectation is shaped like.
            let actual = got.get(key).cloned().unwrap_or_else(|| match want {
                Value::Bool(_) => Value::Bool(false),
                Value::Array(_) => Value::Array(Vec::new()),
                _ => Value::Null,
            });
            assert_eq!(&actual, want, "{name}: {key}");
        }
    }
}

/// `fixtures/parity/age.json`, replayed by the web UI's `age.parity.test.ts`.
#[test]
fn age_parity() {
    use cctui_clientcore::age::{age, age_ago, age_bare};

    let fx = fixture("age");
    for c in cases(&fx, "cases") {
        let ms = c["ms"].as_i64().expect("ms");
        let got = age(ms);
        let unit = serde_json::to_value(got.unit).expect("a unit");
        assert_eq!(unit.as_str().unwrap_or_default(), s(c, "unit"), "unit of {ms}");
        assert_eq!(got.value, c["value"].as_i64().expect("value"), "value of {ms}");
        assert_eq!(age_bare(ms), s(c, "bare"), "bare of {ms}");
        assert_eq!(age_ago(ms), s(c, "ago"), "ago of {ms}");
    }
}
