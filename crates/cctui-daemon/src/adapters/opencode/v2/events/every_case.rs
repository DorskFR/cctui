//! Every event with every set of its fields.

use super::*;

/// A field of an event: its key, a value as JSON, what of it is found in the event read, and
/// whether an event without it is refused.
type Field = (&'static str, &'static str, &'static str, bool);

const SESSION: Field = ("sessionID", "\"ses_é1\"", "ses_é1", true);
const MESSAGE: Field = ("assistantMessageID", "\"msg_2\"", "msg_2", false);
const ORDINAL: Field = ("ordinal", "70317", "70317", false);
const ERROR: Field = ("error", r#"{"type":"err_3"}"#, "err_3", false);

const BARE: &[Field] = &[SESSION];
const FAILURE: &[Field] = &[SESSION, ERROR];
const STEP: &[Field] = &[
    SESSION,
    MESSAGE,
    ("tokens", r#"{"input":41017}"#, "41017", false),
    ("cost", "0.5173", "0.5173", false),
];
const TEXT: &[Field] = &[SESSION, MESSAGE, ORDINAL, ("text", "\"日本🙂\"", "日本🙂", false)];
const DELTA: &[Field] = &[SESSION, MESSAGE, ORDINAL, ("delta", "\" 日本\"", " 日本", false)];
const TOOL: &[Field] = &[
    SESSION,
    ERROR,
    ("id", "\"call_4\"", "call_4", false),
    ("name", "\"shell_5\"", "shell_5", false),
    ("input", r#"{"command":"cmd_6"}"#, "cmd_6", false),
    ("content", r#"[{"type":"text","text":"out_7"}]"#, "out_7", false),
];
const INBOX: &[Field] = &[
    SESSION,
    ("inboxID", "\"box_8\"", "box_8", true),
    ("item", r#"{"type":"user_9","payload":{"text":"é"}}"#, "user_9", false),
];

/// What opencode sends, what it is read as, and its fields.
const EVENTS: &[(&str, &str, &[Field])] = &[
    ("session.execution.started", "ExecutionStarted", BARE),
    ("session.execution.succeeded", "ExecutionSucceeded", BARE),
    (
        "session.execution.interrupted",
        "ExecutionInterrupted",
        &[SESSION, ("reason", "\"why_1\"", "why_1", false)],
    ),
    ("session.execution.failed", "ExecutionFailed", FAILURE),
    ("session.step.started", "StepStarted", STEP),
    ("session.step.ended", "StepEnded", STEP),
    ("session.step.failed", "StepFailed", FAILURE),
    ("session.text.delta", "TextDelta", DELTA),
    ("session.text.ended", "TextEnded", TEXT),
    ("session.reasoning.ended", "ReasoningEnded", TEXT),
    ("session.tool.input.started", "ToolInputStarted", TOOL),
    ("session.tool.called", "ToolCalled", TOOL),
    ("session.tool.success", "ToolSucceeded", TOOL),
    ("session.tool.failed", "ToolFailed", TOOL),
    (
        "session.retry.scheduled",
        "RetryScheduled",
        &[SESSION, ERROR, ("attempt", "-70318", "-70318", false)],
    ),
    ("session.inbox.enqueued", "InboxEnqueued", INBOX),
    ("session.inbox.delivered", "InboxDelivered", INBOX),
    ("session.deleted", "SessionDeleted", BARE),
    (
        "permission.asked",
        "PermissionAsked",
        &[
            SESSION,
            ("id", "\"per_1\"", "per_1", true),
            ("action", "\"shell_2\"", "shell_2", false),
            ("resources", r#"["rm -rf /tmp/é"]"#, "rm -rf /tmp/é", false),
            ("save", r#"["rm *"]"#, "rm *", false),
        ],
    ),
    (
        "permission.replied",
        "PermissionReplied",
        &[
            SESSION,
            ("requestID", "\"per_1\"", "per_1", true),
            ("reply", "\"once_2\"", "once_2", false),
        ],
    ),
    ("session.created", "Other", &[]),
    ("session.text.started", "Other", &[]),
    ("session.tool", "Other", &[]),
    ("Session.deleted", "Other", &[]),
    ("", "Other", &[]),
];

fn report(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The event `kind` with the fields whose bit is set, with its type first and with it last.
fn raw(kind: &str, fields: &[Field], sent: usize) -> [String; 2] {
    let mut parts = vec!["\"unknown\":[1,null]".to_owned()];
    for (i, (key, value, ..)) in fields.iter().enumerate() {
        if sent & (1 << i) != 0 {
            parts.push(format!("\"{key}\":{value}"));
        }
    }
    let kind = format!("\"type\":\"{kind}\"");
    let data = format!("\"data\":{{{}}}", parts.join(","));
    [
        format!("{{{kind},{data}}}"),
        format!("{{\"id\":\"evt_0\",\"created\":1,{data},\"durable\":{{\"seq\":0}},{kind}}}"),
    ]
}

/// Every event is read as its own kind with each field it carries and none it doesn't, and is
/// refused only without a field it can't do without: every set of the fields of 25 events.
#[test]
fn every_event_keeps_its_fields() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (kind, name, fields) in EVENTS {
        for sent in 0..1_usize << fields.len() {
            let has = |i: usize| sent & (1 << i) != 0;
            let refused = fields.iter().enumerate().any(|(i, field)| field.3 && !has(i));
            for raw in raw(kind, fields, sent) {
                cases += 1;
                let right = Event::decode(&raw).map_or(refused, |event| {
                    let shown = format!("{event:?}");
                    let session = fields.first().map(|field| field.2);
                    !refused
                        && shown.split('(').next() == Some(*name)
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

/// An event cut short is refused, never read as something smaller: every event with all its
/// fields, cut at every character; and a known event without data is refused.
#[test]
fn an_event_cut_short_is_refused() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (kind, name, fields) in EVENTS {
        for raw in raw(kind, fields, usize::MAX) {
            for (cut, _) in raw.char_indices() {
                cases += 1;
                if Event::decode(&raw[..cut]).is_ok() {
                    wrong.push(raw[..cut].to_owned());
                }
            }
        }
        cases += 1;
        let bare = format!("{{\"type\":\"{kind}\"}}");
        if Event::decode(&bare).is_ok() != (*name == "Other") {
            wrong.push(bare);
        }
    }
    report(cases, &wrong);
}
