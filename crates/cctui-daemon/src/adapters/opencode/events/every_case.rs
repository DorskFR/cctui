//! Every short event stream however it is cut, and every event with every set of its fields.

use super::*;
use serde_json::{Value, json};

/// The lines of a frame and the payload it carries, if any.
const FRAMES: &[(&[&str], Option<&str>)] = &[
    (&["data: {\"t\":\"é日本🙂\"}"], Some("{\"t\":\"é日本🙂\"}")),
    (&["data:close"], Some("close")),
    (&["data: one: data: two "], Some("one: data: two ")),
    (&["data: {", "data: }"], Some("{\n}")),
    (&["event: message", "id: 7", "data: named", "retry: 3"], Some("named")),
    (&[": heartbeat"], None),
    (&["event: ping", "database: no"], None),
    (&["data:"], None),
];

fn report(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn sequences(pieces: usize, max: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..max {
        let to = all.len();
        for i in from..to {
            for piece in 0..pieces {
                let mut next = all[i].clone();
                next.push(piece);
                all.push(next);
            }
        }
        from = to;
    }
    all
}

/// Each payload comes out once, in order, as soon as its frame ends and not before: every stream
/// of up to 3 of 8 frames with LF or CRLF ends; up to 2 frames also cut at every byte.
#[test]
fn a_stream_reads_the_same_however_it_is_cut() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for sequence in sequences(FRAMES.len() * 2, 3) {
        let mut stream = String::new();
        let mut want = Vec::new();
        for &i in &sequence {
            let end = if i % 2 == 0 { "\n" } else { "\r\n" };
            let (lines, payload) = FRAMES[i / 2];
            for line in lines {
                stream.push_str(line);
                stream.push_str(end);
            }
            stream.push_str(end);
            want.extend(payload.map(str::to_owned));
        }
        stream.push_str("data: tail");
        let bytes = stream.as_bytes();
        let cuts = if sequence.len() < 3 { 0..bytes.len() } else { 0..1 };
        for cut in cuts {
            cases += 1;
            let mut decoder = SseDecoder::new();
            let mut got = decoder.push(&bytes[..cut]);
            got.extend(decoder.push(&bytes[cut..]));
            if got != want || decoder.push("\n\n") != ["tail"] {
                wrong.push(format!("{stream:?} cut at {cut}: {got:?}"));
            }
        }
        if sequence.len() < 3 {
            cases += 1;
            let mut decoder = SseDecoder::new();
            let got: Vec<String> = bytes.chunks(1).flat_map(|byte| decoder.push(byte)).collect();
            if got != want {
                wrong.push(format!("{stream:?} byte by byte: {got:?}"));
            }
        }
    }
    report(cases, &wrong);
}

/// A field of an event: its key, a value as JSON, what of it is found in the event read, and
/// whether an event without it is refused.
type Field = (&'static str, &'static str, &'static str, bool);
const SESSION: Field = ("sessionID", "\"ses_é1\"", "ses_é1", true);

const EVENTS: &[(&str, &str, &[Field])] = &[
    (
        "message.updated",
        "MessageUpdated",
        &[SESSION, ("info", r#"{"id":"msg_2","role":"user"}"#, "msg_2", true)],
    ),
    (
        "message.part.updated",
        "PartUpdated",
        &[SESSION, ("part", r#"{"type":"text","id":"prt_3","text":"hi"}"#, "prt_3", true)],
    ),
    ("session.idle", "SessionIdle", &[SESSION]),
    (
        "session.status",
        "SessionStatus",
        &[SESSION, ("status", r#"{"type":"busy_4"}"#, "busy_4", false)],
    ),
    (
        "session.error",
        "SessionError",
        &[
            ("sessionID", "\"ses_é1\"", "ses_é1", false),
            ("error", r#"{"name":"err_5"}"#, "err_5", false),
        ],
    ),
    ("session.deleted", "SessionDeleted", &[SESSION]),
    (
        "permission.asked",
        "PermissionAsked",
        &[
            SESSION,
            ("id", "\"per_6\"", "per_6", true),
            ("permission", "\"bash_7\"", "bash_7", false),
            ("metadata", r#"{"command":"cmd_8"}"#, "cmd_8", false),
        ],
    ),
    (
        "permission.replied",
        "PermissionReplied",
        &[SESSION, ("requestID", "\"per_9\"", "per_9", true)],
    ),
    ("plugin.added", "Other", &[]),
    ("session.idle.x", "Other", &[]),
    ("", "Other", &[]),
];

/// Every event is read as its own kind with each field it carries, and refused only without a
/// field it can't do without: every set of fields, with the type before or after them and with
/// unknown fields around.
#[test]
fn every_event_keeps_its_fields() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (kind, name, fields) in EVENTS {
        for sent in 0..1_usize << fields.len() {
            let has = |i: usize| sent & (1 << i) != 0;
            let mut parts: Vec<String> = vec!["\"unknown\":[1,null]".to_owned()];
            for (i, (key, value, ..)) in fields.iter().enumerate() {
                if has(i) {
                    parts.push(format!("\"{key}\":{value}"));
                }
            }
            let kind = format!("\"type\":\"{kind}\"");
            let properties = format!("\"properties\":{{{}}}", parts.join(","));
            let refused = fields.iter().enumerate().any(|(i, field)| field.3 && !has(i));
            for raw in [
                format!("{{{kind},{properties}}}"),
                format!("{{\"id\":\"evt_1\",{properties},{kind},\"time\":3}}"),
            ] {
                cases += 1;
                let right = serde_json::from_str::<OcEvent>(&raw).map_or(refused, |event| {
                    let shown = format!("{event:?}");
                    let session = fields.first().filter(|_| has(0)).map(|field| field.2);
                    !refused
                        && shown.split(' ').next() == Some(*name)
                        && event.session_id() == session
                        && fields.iter().enumerate().all(|(i, f)| shown.contains(f.2) == has(i))
                });
                if !right {
                    wrong.push(raw);
                }
            }
        }
    }
    report(cases, &wrong);
}

/// The answered request is read under each of the names opencode has given it, `requestID` first,
/// and an answer that names none is refused: every set of the 3 names.
#[test]
fn an_answer_names_its_request() {
    let names = ["requestID", "permissionID", "id"];
    let mut wrong = Vec::new();
    for sent in 0..1_usize << names.len() {
        let mut properties = json!({ "sessionID": "ses_1", "reply": "once" });
        let mut want = None;
        for (i, name) in names.iter().enumerate().filter(|(i, _)| sent & (1_usize << i) != 0) {
            properties[*name] = json!(format!("per_{i}"));
            want = want.or_else(|| Some(format!("per_{i}")));
        }
        let event = json!({ "type": "permission.replied", "properties": properties });
        let got = match serde_json::from_value::<OcEvent>(event) {
            Ok(OcEvent::PermissionReplied { properties }) => Some(properties.id),
            _ => None,
        };
        if got != want {
            wrong.push(format!("{properties}: {got:?}"));
        }
    }
    report(8, &wrong);
}

/// A status without a type is no status; a retry always has an attempt and a message, 0 and
/// empty when opencode sends none that can be read: 8 types by 4 attempts by 4 messages.
#[test]
fn a_status_is_read_or_left_alone() {
    let kinds = [
        None,
        Some(Value::Null),
        Some(json!(3)),
        Some(json!("busy")),
        Some(json!("retry")),
        Some(json!("idle")),
        Some(json!("Busy")),
        Some(json!("")),
    ];
    let attempts = [(None, 0), (Some(json!(2)), 2), (Some(json!(-1)), -1), (Some(json!("2")), 0)];
    let messages =
        [(None, ""), (Some(json!("böom")), "böom"), (Some(json!(3)), ""), (Some(json!("")), "")];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for kind in &kinds {
        for (attempt, number) in &attempts {
            for (message, text) in &messages {
                cases += 1;
                let mut status = serde_json::Map::new();
                for (key, value) in [("type", kind), ("attempt", attempt), ("message", message)] {
                    status.extend(value.clone().map(|value| (key.to_owned(), value)));
                }
                let status = Value::Object(status);
                let want = kind.as_ref().and_then(Value::as_str).map(|kind| match kind {
                    "busy" => StatusKind::Busy,
                    "retry" => StatusKind::Retry { attempt: *number, message: (*text).to_owned() },
                    other => StatusKind::Other(other.to_owned()),
                });
                if status_kind(&status) != want {
                    wrong.push(status.to_string());
                }
            }
        }
    }
    report(cases, &wrong);
}
