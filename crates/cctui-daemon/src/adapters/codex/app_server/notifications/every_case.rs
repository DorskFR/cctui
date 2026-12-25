//! Every notification the pinned schema describes, with every value it allows and some it doesn't.

use super::*;

fn schema() -> Value {
    let raw = include_str!("../../schema/codex_app_server_protocol.schemas.json");
    serde_json::from_str(raw).expect("schema parses")
}

/// The strings a schema enum allows.
fn allowed(schema: &Value, path: &str) -> Vec<String> {
    let values = schema.pointer(path).and_then(Value::as_array).expect("an enum in the schema");
    values.iter().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn report(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn mapped(method: &str, params: &Value) -> Incoming {
    map_notification("s", method, &json!({ "method": method, "params": params }))
}

/// Tempo, state, activity, detail and name of a status event.
fn status(got: &Incoming) -> Option<[Option<&str>; 5]> {
    let Incoming::Event(AdapterEvent::Status { tempo, state, activity, detail, name, .. }) = got
    else {
        return None;
    };
    Some([tempo, state, activity, detail, name].map(Option::as_deref))
}

/// An object of the fields that have a value.
fn object(fields: &[(&str, &Option<Value>)]) -> Value {
    let sent =
        fields.iter().filter_map(|(key, value)| Some(((*key).to_owned(), (*value).clone()?)));
    Value::Object(sent.collect())
}

/// A plan is a checklist with one row a step, in order, done, under way or open, below the
/// explanation if there is one: every plan of up to 4 steps of 6 kinds with 3 explanations.
#[test]
fn a_plan_shows_every_step_as_it_is() {
    let kinds = [
        (Some(json!("pending")), " "),
        (Some(json!("inProgress")), "~"),
        (Some(json!("completed")), "x"),
        (Some(json!("skipped")), " "),
        (Some(json!(3)), " "),
        (None, " "),
    ];
    let known = allowed(&schema(), "/definitions/v2/TurnPlanStepStatus/enum");
    let covered = |s: &String| kinds.iter().any(|(k, _)| k.as_ref().is_some_and(|k| k == s));
    assert!(known.iter().all(covered), "a new status: {known:?}");
    let texts = ["one", "é 日本 🙂", "- [x] tricky", ""];
    let mut plans: Vec<Vec<usize>> = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..4 {
        let to = plans.len();
        for i in from..to {
            for kind in 0..kinds.len() {
                let mut next = plans[i].clone();
                next.push(kind);
                plans.push(next);
            }
        }
        from = to;
    }
    let mut cases = 0;
    let mut wrong = Vec::new();
    for plan in &plans {
        let mut steps = Vec::new();
        let mut rows = Vec::new();
        for (&kind, text) in plan.iter().zip(texts) {
            let (sent, mark) = &kinds[kind];
            steps.push(object(&[("step", &Some(json!(text))), ("status", sent)]));
            rows.push(format!("- [{mark}] {text}"));
        }
        let rows = rows.join("\n");
        for (explanation, want) in [
            (Value::Null, rows.clone()),
            (json!(""), rows.clone()),
            (json!("why é"), format!("why é\n\n{rows}")),
        ] {
            cases += 1;
            let params = json!({ "explanation": explanation, "plan": steps });
            let got = mapped("turn/plan/updated", &params);
            let right = matches!(&got, Incoming::Event(AdapterEvent::Message { payload, .. })
                if payload["text"] == want.as_str()
                    && payload["type"] == "plan"
                    && payload["plan"] == params["plan"]);
            if !right {
                wrong.push(format!("{params}: {got:?}"));
            }
        }
    }
    report(cases, &wrong);
}

/// A thread waits for the user only while it is active with a waiting flag, and a status codex
/// doesn't act on says nothing: 7 types by every set of 4 flags, no flags, and flags of a wrong type.
#[test]
fn a_thread_status_says_who_is_waited_for() {
    type Read = Option<[Option<&'static str>; 3]>;
    let types: [(Option<Value>, Read); 7] = [
        (Some(json!("active")), Some([Some("active"), Some("working"), None])),
        (Some(json!("idle")), Some([None, Some("idle"), None])),
        (Some(json!("systemError")), Some([None, Some("failed"), Some("failure")])),
        (Some(json!("notLoaded")), None),
        (Some(json!("paused")), None),
        (Some(json!(3)), None),
        (None, None),
    ];
    let schema = schema();
    let variants = schema.pointer("/definitions/v2/ThreadStatus/oneOf").and_then(Value::as_array);
    for variant in variants.expect("thread statuses") {
        let name = &variant["properties"]["type"]["enum"][0];
        assert!(types.iter().any(|(t, _)| t.as_ref() == Some(name)), "a new status: {name}");
    }
    let known = allowed(&schema, "/definitions/v2/ThreadActiveFlag/enum");
    assert_eq!(known, ["waitingOnApproval", "waitingOnUserInput"]);
    let flags =
        [json!("waitingOnMars"), json!(3), json!("waitingOnApproval"), json!("waitingOnUserInput")];
    let mut sets = vec![(None, false), (Some(json!("waitingOnApproval")), false)];
    for set in 0..1_usize << flags.len() {
        let chosen: Vec<&Value> =
            (0..flags.len()).filter(|i| set & (1_usize << i) != 0).map(|i| &flags[i]).collect();
        sets.push((Some(json!(chosen)), set >= 4));
    }
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (kind, says) in &types {
        for (flags, waiting) in &sets {
            cases += 1;
            let sent = object(&[("type", kind), ("activeFlags", flags)]);
            let got = mapped("thread/status/changed", &json!({ "threadId": "t", "status": sent }));
            let want = says.map(|[tempo, state, activity]| {
                let blocked = *waiting && tempo.is_some();
                [if blocked { Some("blocked") } else { tempo }, state, activity, None, None]
            });
            if status(&got) != want {
                wrong.push(format!("{sent}: {got:?}"));
            }
        }
    }
    report(cases, &wrong);
}

/// A new thread name arrives under the field the schema gives it, and a cleared one says nothing.
#[test]
fn a_new_name_arrives() {
    let schema = schema();
    let known = "/definitions/v2/ThreadNameUpdatedNotification/properties/threadName";
    assert!(schema.pointer(known).is_some(), "the schema renamed the field");
    let mut wrong = Vec::new();
    for (name, want) in [
        (json!("my thread"), Some("my thread")),
        (json!("é 日本 🙂"), Some("é 日本 🙂")),
        (Value::Null, None),
        (json!(3), None),
    ] {
        let params = json!({ "threadId": "t", "threadName": name });
        let got = mapped("thread/name/updated", &params);
        if status(&got) != want.map(|name| [None, None, None, None, Some(name)]) {
            wrong.push(format!("{params}: {got:?}"));
        }
    }
    report(4, &wrong);
}

/// An error fails the session unless codex says it retries, a failed turn always does, and any
/// other turn is an end the server hears of only if it can: every mix of the fields.
#[test]
fn only_a_final_error_fails_the_session() {
    let messages = [(Some(json!("böom")), Some("böom")), (Some(json!(3)), None), (None, None)];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (message, text) in &messages {
        for retry in [Some(json!(true)), Some(json!(false)), Some(json!("true")), None] {
            cases += 1;
            let params =
                object(&[("error", &Some(object(&[("message", message)]))), ("willRetry", &retry)]);
            let got = mapped("error", &params);
            let want = text.map(|text| {
                let last = retry != Some(json!(true));
                [None, last.then_some("failed"), last.then_some("failure"), Some(text), None]
            });
            if status(&got) != want {
                wrong.push(format!("error {params}: {got:?}"));
            }
        }
        for kind in ["completed", "interrupted", "failed", "inProgress", "Failed", ""] {
            for supported in [false, true] {
                cases += 1;
                let turn = json!({ "status": kind, "error": object(&[("message", message)]) });
                let v = json!({ "method": "turn/completed", "params": { "turn": turn } });
                let got = turn_completion("s", &v, supported);
                let right = if kind == "failed" {
                    let detail = Some(text.unwrap_or("turn failed"));
                    status(&got) == Some([None, Some("failed"), Some("failure"), detail, None])
                } else if supported {
                    matches!(&got, Incoming::Event(AdapterEvent::TurnEnd { local_id, .. })
                        if local_id == "s")
                } else {
                    matches!(got, Incoming::Traced { .. })
                };
                if !right {
                    wrong.push(format!("{v}, {supported}: {got:?}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// A failed turn is tried again only for an overload or a lost connection, never for a limit, a
/// refusal or a reason nobody knows: every reason in the schema by every turn status.
#[test]
fn only_a_hiccup_is_retried() {
    let hiccups = [
        "serverOverloaded",
        "internalServerError",
        "httpConnectionFailed",
        "responseStreamConnectionFailed",
        "responseStreamDisconnected",
        "responseTooManyFailedAttempts",
    ];
    let schema = schema();
    let reasons = schema.pointer("/definitions/v2/CodexErrorInfo/anyOf").and_then(Value::as_array);
    let mut infos = vec![
        (Value::Null, false),
        (json!(3), false),
        (json!("newReason"), false),
        (json!({}), false),
        (json!({ "newReason": {} }), false),
    ];
    for reason in reasons.expect("the reasons of a failed turn") {
        for name in reason["enum"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            infos.push((json!(name), hiccups.contains(&name)));
        }
        if let Some(name) = reason["required"][0].as_str() {
            infos.push((json!({ name: { "httpStatusCode": 503 } }), hiccups.contains(&name)));
        }
    }
    let known = infos.iter().filter(|(_, hiccup)| *hiccup).count();
    assert_eq!(known, hiccups.len(), "the schema lost a reason");
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (info, hiccup) in &infos {
        for kind in ["completed", "interrupted", "failed", "inProgress", "Failed"] {
            for method in ["turn/completed", "turn/started", "error"] {
                cases += 1;
                let turn = json!({ "status": kind, "error": { "codexErrorInfo": info } });
                let v = json!({ "method": method, "params": { "turn": turn } });
                let want = *hiccup && kind == "failed" && method == "turn/completed";
                if transient_turn_failure(&v) != want {
                    wrong.push(v.to_string());
                }
            }
        }
    }
    report(cases, &wrong);
}

/// The input codex reports is split into fresh and cached with no token lost or doubled, a count
/// that can't be read is 0, and usage without a turn is dropped: 8 x 8 x 8 counts, 3 turn ids.
#[test]
fn no_token_is_lost_or_doubled() {
    let counts = [
        (None, 0),
        (Some(json!(0)), 0),
        (Some(json!(1)), 1),
        (Some(json!(9)), 9),
        (Some(json!(10)), 10),
        (Some(json!(u64::MAX)), u64::MAX),
        (Some(json!(-1)), 0),
        (Some(json!("7")), 0),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (input, all) in &counts {
        for (cached, old) in &counts {
            for (output, out) in &counts {
                for turn in ["turn-1", "", "-"] {
                    cases += 1;
                    let last = object(&[
                        ("inputTokens", input),
                        ("cachedInputTokens", cached),
                        ("outputTokens", output),
                        ("totalTokens", &Some(json!(5))),
                    ]);
                    let id = (turn != "-").then(|| json!(turn));
                    let usage = json!({ "total": { "inputTokens": 77 }, "last": last });
                    let params = object(&[("turnId", &id), ("tokenUsage", &Some(usage))]);
                    let got = mapped("thread/tokenUsage/updated", &params);
                    let right = match &got {
                        Incoming::Event(AdapterEvent::TokenUsage {
                            message_id,
                            input_tokens,
                            output_tokens,
                            cache_read_tokens,
                            ..
                        }) => {
                            message_id == "turn-1"
                                && input_tokens + old == *all.max(old)
                                && cache_read_tokens == old
                                && output_tokens == out
                        }
                        _ => turn != "turn-1",
                    };
                    if !right {
                        wrong.push(format!("{params}: {got:?}"));
                    }
                }
            }
        }
    }
    report(cases, &wrong);
}

/// A notice names its method, says what codex wrote for people, and carries its fields along; a
/// method nobody knows says so: every notice in the schema, with its message, its summary, none
/// of them, and no fields at all.
#[test]
fn a_notice_says_what_codex_wrote() {
    let schema = schema();
    let all = schema.pointer("/definitions/ServerNotification/oneOf").and_then(Value::as_array);
    let mut methods = vec![("future/thing".to_owned(), vec!["message"])];
    for variant in all.expect("the notifications") {
        let method = variant["properties"]["method"]["enum"][0].as_str().unwrap_or_default();
        if !matches!(disposition(method), Disposition::Notice(_)) {
            continue;
        }
        let link = variant["properties"]["params"]["$ref"].as_str().unwrap_or_default();
        let fields = schema.pointer(link.trim_start_matches('#')).map(|d| &d["properties"]);
        let said = ["message", "summary"].into_iter();
        let said = said.filter(|key| fields.is_some_and(|f| f[*key]["type"] == "string"));
        methods.push((method.to_owned(), said.collect()));
    }
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (method, said) in &methods {
        let mut sent = vec![(Value::Null, None), (json!({ "threadId": "t", "message": "" }), None)];
        sent.extend(said.iter().map(|key| (json!({ "a": 1, (*key): "read é this" }), Some(*key))));
        for (params, key) in sent {
            cases += 1;
            let got = mapped(method, &params);
            let (known, event) = match &got {
                Incoming::Event(event) => (true, event),
                Incoming::Unhandled { event, .. } => (false, event),
                _ => {
                    wrong.push(format!("{method}: {got:?}"));
                    continue;
                }
            };
            let text = key.map_or_else(|| method.clone(), |_| format!("{method}: read é this"));
            let loud = method.to_lowercase().contains("warning") || method == "deprecationNotice";
            let right = matches!(event, AdapterEvent::Message { payload, .. }
                if payload["text"] == text.as_str()
                    && payload["type"] == "codexNotice"
                    && payload["method"] == method.as_str()
                    && payload["params"] == params
                    && (!loud || payload["level"] == "warning")
                    && (payload["level"] == "unhandled") != known);
            if !right || known == (method == "future/thing") {
                wrong.push(format!("{method} {params}: {got:?}"));
            }
        }
    }
    report(cases, &wrong);
}

/// An item that used a tool is a tool use, any other a message, and both keep the item as it is:
/// every item type in the schema.
#[test]
fn every_item_keeps_its_content() {
    let tools = [
        "commandExecution",
        "fileChange",
        "mcpToolCall",
        "dynamicToolCall",
        "collabAgentToolCall",
        "webSearch",
        "imageView",
        "imageGeneration",
    ];
    let schema = schema();
    let items = schema.pointer("/definitions/v2/ThreadItem/oneOf").and_then(Value::as_array);
    let mut kinds: Vec<&str> = items
        .expect("the item types")
        .iter()
        .filter_map(|item| item["properties"]["type"]["enum"][0].as_str())
        .collect();
    let used = kinds.iter().filter(|kind| tools.contains(kind)).count();
    assert_eq!(used, tools.len(), "the schema lost a tool");
    kinds.extend(["", "newItem"]);
    let mut wrong = Vec::new();
    for kind in &kinds {
        let item = json!({ "type": kind, "id": "i", "text": "é", "nested": [{ "a": null }] });
        let got = mapped("item/completed", &json!({ "item": item }));
        let right = match &got {
            Incoming::Event(AdapterEvent::ToolUse { payload, .. }) => {
                tools.contains(kind) && *payload == item
            }
            Incoming::Event(AdapterEvent::Message { payload, .. }) => {
                !tools.contains(kind) && *payload == item
            }
            _ => false,
        };
        if !right {
            wrong.push(format!("{kind}: {got:?}"));
        }
    }
    report(kinds.len(), &wrong);
}
