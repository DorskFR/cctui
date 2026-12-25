use serde_json::{Value, json};

use super::super::test_support::driver;
use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn message(role: &str, text: &str, meta: &Value, turn_id: Option<uuid::Uuid>) -> AdapterEvent {
    let payload = json!({ "role": role, "text": text, "meta": meta });
    AdapterEvent::Message { local_id: "s".into(), payload, turn_id }
}

fn meta(event: &AdapterEvent) -> &Value {
    let AdapterEvent::Message { payload, .. } = event else { panic!("{event:?}") };
    &payload["meta"]
}

/// Two texts are the same when they are equal but for line endings and the blanks around them, or
/// when both are longer than 256 characters and agree in the first 256. A blank text is never
/// one. Bound: every pair of the texts below, delivered to the same session and to another.
#[test]
fn a_text_is_known_by_its_content_or_its_long_beginning() {
    let long = |n: usize, end: &str| "é".repeat(n) + end;
    // Texts with one number are the same.
    let texts = [
        (0, "a\nb".to_owned()),
        (0, " \r\na\r\nb\r\n".into()),
        (0, "a\rb".into()),
        (1, "a b".into()),
        (2, "a".into()),
        (3, long(255, "")),
        (4, long(255, "x")),
        (5, long(256, "")),
        (6, long(256, "x")),
        (6, long(256, "y and more")),
        (6, format!("\r{}", long(300, "\r\nz"))),
        (7, format!("x{}", long(300, ""))),
        (8, String::new()),
        (9, " \r\n\t".into()),
    ];
    for (a, sent) in &texts {
        for (b, read) in &texts {
            for session in ["s", "other"] {
                let (d, _rx) = driver();
                d.note_delivered(session, sent);
                let known = a == b && *a < 8 && session == "s";
                let event = d.unmask_delivered(message("user", read, &json!(true), None));
                assert_eq!(meta(&event), !known, "{sent:?} {read:?} {session}");
            }
        }
    }
    searched(texts.len().pow(2) * 2);
}

/// Only a marked message of the user is changed, and only when it carries a turn id or a text
/// that was delivered; everything else about an event stays. Bound: every combination of three
/// roles, four marks, with and without a turn id, a known and an unknown text; other events.
#[test]
fn only_a_marked_user_message_of_ours_is_cleared() {
    let (d, _rx) = driver();
    d.note_delivered("s", "known");
    let mut cases = 0;
    for role in ["user", "assistant", "system_marker"] {
        for mark in [json!(true), json!(false), json!(null), json!("true")] {
            for turn_id in [None, Some(uuid::Uuid::nil())] {
                for text in ["known", "unknown"] {
                    cases += 1;
                    let ours = turn_id.is_some() || text == "known";
                    let cleared = role == "user" && mark == json!(true) && ours;
                    let want = if cleared { json!(false) } else { mark.clone() };
                    let got = d.unmask_delivered(message(role, text, &mark, turn_id));
                    let want = message(role, text, &want, turn_id);
                    assert_eq!(json!(got), json!(want));
                }
            }
        }
    }
    let ended = json!({ "kind": "ask_resolved", "local_id": "s" });
    let event: AdapterEvent = serde_json::from_value(ended.clone()).unwrap();
    assert_eq!(json!(d.unmask_delivered(event)), ended);
    searched(cases + 1);
}

/// A session remembers its last eight texts, whatever other sessions are sent. Bound: every order
/// of three texts out of the first one sent, one more and a new one, behind one to nine others. A
/// text sent again counts from its last time.
#[test]
fn the_last_eight_texts_are_remembered() {
    let mut cases = 0;
    for before in 1..10 {
        for code in 0..27 {
            let picks = [code / 9, code / 3 % 3, code % 3];
            let mut sent: Vec<String> = (0..before).map(|n| format!("before {n}")).collect();
            sent.extend(picks.iter().enumerate().map(|(at, pick)| match pick {
                0 => "before 0".to_owned(),
                1 => "b".to_owned(),
                _ => format!("new {at}"),
            }));
            cases += 1;
            let (d, _rx) = driver();
            for text in &sent {
                d.note_delivered("s", text);
                d.note_delivered("other", &format!("{text} for the other"));
            }
            for text in &sent {
                let last = sent.iter().rposition(|s| s == text).unwrap();
                let since: std::collections::HashSet<_> = sent[last + 1..].iter().collect();
                let event = d.unmask_delivered(message("user", text, &json!(true), None));
                assert_eq!(meta(&event), since.len() > 7, "{text} of {sent:?}");
            }
        }
    }
    searched(cases);
}
