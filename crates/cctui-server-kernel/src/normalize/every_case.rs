//! A message looks the same when it arrives and when it is read back after a reload.

use super::*;

/// Every combination of the values given for each key; `None` leaves the key out.
fn payloads(keys: &[(&str, Vec<Option<Value>>)]) -> Vec<Value> {
    keys.iter().fold(vec![json!({})], |all, (key, values)| {
        let with = |p: &Value, v: &Option<Value>| {
            let mut p = p.clone();
            if let Some(v) = v {
                p[key] = v.clone();
            }
            p
        };
        all.iter().flat_map(|p| values.iter().map(move |v| with(p, v))).collect()
    })
}

fn some(values: &[Value]) -> Vec<Option<Value>> {
    std::iter::once(None).chain(values.iter().cloned().map(Some)).collect()
}

/// What a client shows of a live event, as the stored form of the same thing.
fn as_stored(event: &AgentEvent) -> Value {
    let mut v = serde_json::to_value(event).unwrap();
    v.as_object_mut().unwrap().remove("ts");
    v
}

/// The stored form reduced to what a live event can carry: no nulls, no `false`, no line id and no
/// author, which the prefix already tells.
fn shown(v: &Value) -> Value {
    let absent = |v: &Value| v.is_null() || *v == json!(false) || *v == json!("");
    let fields = v.as_object().unwrap().iter();
    let kept = fields.filter(|(k, v)| !absent(v) && *k != "line_id" && *k != "role");
    Value::Object(kept.map(|(k, v)| (k.clone(), v.clone())).collect())
}

fn check(adapter: &str, event_type: &str, payload: &Value) {
    let live = to_agent_event(adapter, event_type, payload).map(|e| shown(&as_stored(&e)));
    let read = for_client(adapter, event_type, payload.clone()).map(|v| shown(&v));
    assert_eq!(live, read, "{adapter} {event_type} {payload}");
}

#[test]
fn a_message_is_the_same_live_and_after_a_reload() {
    let roles = [
        "user",
        "assistant",
        "assistant_thinking",
        "assistant_redacted_thinking",
        "assistant_attachment",
        "assistant_voice",
        "turn_annotation",
        "system_marker",
        "context_reset",
        "compact_summary",
        "new-role",
    ]
    .map(|r| json!(r));
    let messages = payloads(&[
        ("role", some(&roles)),
        ("text", some(&[json!("hi"), json!("queued: hi "), json!(7)])),
        ("meta", some(&[json!(true), json!(false)])),
        ("message_id", some(&[json!("m1")])),
        ("marker", some(&[json!("queue-operation"), json!("clear")])),
        ("operation", some(&[json!("removed")])),
        ("queue_text", some(&[json!(" "), json!(" body ")])),
    ]);
    let summaries = payloads(&[
        ("role", vec![Some(json!("summary"))]),
        ("status_detail", some(&[json!(" "), json!(" done ")])),
        ("status_category", some(&[json!(""), json!("ok")])),
        ("needs_action", some(&[json!(true), json!(false)])),
    ]);
    let tools = payloads(&[
        ("kind", some(&["tool_result", "server_tool_result", "server_tool_use"].map(|k| json!(k)))),
        ("tool", some(&[json!("Bash"), json!("mcp__a__b")])),
        ("input", some(&[json!({ "command": "ls" })])),
        ("content", some(&[json!("out"), json!([{ "text": "a" }])])),
        ("is_error", some(&[json!(true), json!(false)])),
        ("id", some(&[json!(""), json!("t1")])),
        ("tool_use_id", some(&[json!(""), json!("t1")])),
    ]);
    let ends = payloads(&[(
        "reason",
        some(&[json!({ "kind": "completed" }), json!({ "kind": "x", "detail": " why " })]),
    )]);
    let mut cases = 0;
    for (event_type, list) in [
        ("message", &messages),
        ("message", &summaries),
        ("tool_use", &tools),
        ("session_ended", &ends),
        ("heartbeat", &messages),
    ] {
        for payload in list {
            cases += 1;
            check("claude-code", event_type, payload);
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
