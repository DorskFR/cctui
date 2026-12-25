//! Every short stream of what an agent says and does, against the transcript it has to give.

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Who a row is by, the message it belongs to, its words.
type Row = (String, Option<String>, String);

const BLOCKS: [(&str, Option<&str>, &str); 12] = [
    ("assistant", None, "é "),
    ("assistant", Some("m1"), "日本"),
    ("assistant", Some("m2"), "Done."),
    ("assistant", None, ""),
    ("assistant_thinking", None, "hm"),
    ("assistant_thinking", Some("m1"), "\n"),
    ("user", None, "go"),
    ("user", Some("u1"), "go"),
    ("image", None, ""),
    ("read", None, ""),
    ("update_plan", None, ""),
    ("usage", None, ""),
];

fn said(side: &str, id: Option<&str>, text: &str) -> Value {
    let kind = match side {
        "user" => "user_message_chunk",
        "assistant_thinking" => "agent_thought_chunk",
        _ => "agent_message_chunk",
    };
    json!({ "sessionUpdate": kind, "messageId": id, "content": { "type": "text", "text": text } })
}

fn update_of((side, id, text): (&str, Option<&str>, &str), at: usize) -> Value {
    match side {
        "image" => json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "image", "data": "eA==", "mimeType": "image/png" },
        }),
        "read" => {
            json!({ "sessionUpdate": "tool_call", "toolCallId": format!("t{at}"), "name": "read" })
        }
        "update_plan" => json!({ "sessionUpdate": "plan", "entries": [] }),
        "usage" => json!({ "sessionUpdate": "usage_update", "used": 1, "size": 2 }),
        _ => said(side, id, text),
    }
}

fn row(out: &Out) -> Option<Row> {
    let words = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    match out {
        Out::Message(p) => {
            let (side, text) = (words(&p["role"]), words(&p["text"]));
            let prefix = if side == "user" { "▷ User: " } else { "" };
            assert_eq!(p["content"], format!("{prefix}{text}"));
            let id = p[if side == "user" { "line_id" } else { "message_id" }].as_str();
            let id = id.filter(|i| !i.starts_with("acp-")).and_then(|i| i.split(':').next());
            Some((side, id.map(str::to_owned), text))
        }
        Out::ToolUse(p) => Some((words(&p["tool"]), None, String::new())),
        _ => None,
    }
}

/// The pieces of one message are one row, and rows stand in the order things were said and done: a
/// row ends with the next message, the other side, a tool or a plan, never with an empty piece, a
/// picture or a usage count. Blank rows are left out. Every stream of up to 4 of the 12 blocks.
/// Assumed: an agent sends its pieces in the order it says them.
#[test]
fn a_stream_is_told_once_and_in_order() {
    let sent: Vec<Vec<Value>> =
        (0..4).map(|at| BLOCKS.iter().map(|b| update_of(*b, at)).collect()).collect();
    let n = BLOCKS.len();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for length in 1..=4 {
        for code in 0..n.pow(length) {
            cases += 1;
            let mut stream = Coalescer::default();
            let mut got = Vec::new();
            let mut want: Vec<Row> = Vec::new();
            let mut open = false;
            for at in 0..length {
                let block = code / n.pow(at) % n;
                got.extend(stream.update(&sent[at as usize][block]).iter().filter_map(row));
                let (side, id, text) = BLOCKS[block];
                match side {
                    "image" | "usage" => {}
                    "read" | "update_plan" => {
                        want.push((side.to_owned(), None, String::new()));
                        open = false;
                    }
                    _ if text.is_empty() => {}
                    _ => match want.last_mut() {
                        Some(last) if open && last.0 == side && last.1.as_deref() == id => {
                            last.2.push_str(text);
                        }
                        _ => {
                            want.push((side.to_owned(), id.map(str::to_owned), text.to_owned()));
                            open = true;
                        }
                    },
                }
            }
            got.extend(stream.flush().iter().filter_map(row));
            want.retain(|(_, _, text)| text.is_empty() || !text.trim().is_empty());
            if got != want || !stream.flush().is_empty() {
                wrong.push((got, want));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    searched(cases);
}

/// The server stores equal rows of a session once, so words said twice have to be two different
/// rows: with a tool between them, in two turns, and before and after a restart. Assumed: a message
/// id, where an agent sends one, belongs to one message, of which a tool cuts off a piece.
#[test]
fn the_same_words_twice_are_two_rows() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for side in ["assistant", "assistant_thinking", "user"] {
        for (id, between) in
            [(None, "tool"), (None, "turn"), (None, "restart"), (Some("m1"), "tool")]
        {
            cases += 1;
            let mut stream = Coalescer::default();
            let mut rows = Vec::new();
            for call in ["a", "b"] {
                if between == "restart" {
                    stream = Coalescer::default();
                }
                rows.extend(stream.update(&said(side, id, "Done.")));
                rows.extend(if between == "tool" {
                    stream.update(&json!({ "sessionUpdate": "tool_call", "toolCallId": call }))
                } else {
                    stream.flush()
                });
            }
            rows.retain(|out| matches!(out, Out::Message(_)));
            assert_eq!(rows.len(), 2, "{side} {between}");
            if rows[0] == rows[1] {
                wrong.push((side, id, between));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}: {wrong:?}", wrong.len());
    searched(cases);
}

/// The live copy of an agent's row reaches a client without its `line_id`, so the two copies are
/// one only if they share a `message_id`, and two rows of an agent without ids only if they do not.
#[test]
fn an_agents_row_is_known_by_its_message_id_alone() {
    let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "t" });
    for side in ["assistant", "assistant_thinking"] {
        for id in [None, Some("m1")] {
            let mut stream = Coalescer::default();
            let mut ids = Vec::new();
            for text in ["Done.", "Done."] {
                stream.update(&said(side, id, text));
                let out = stream.update(&call);
                let Out::Message(p) = &out[0] else { panic!("{out:?}") };
                assert!(p.get("line_id").is_none(), "{p}");
                ids.push(p["message_id"].as_str().expect("an id").to_owned());
            }
            assert_eq!(ids[0] == ids[1], id.is_some(), "{ids:?}");
        }
    }
}

/// A long session must not keep the outputs of the calls it is done with, and an output that an
/// update empties is empty.
#[test]
fn an_output_is_held_only_until_its_result() {
    let mut stream = Coalescer::default();
    let step = |status: &str, content: Value| {
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t", "status": status,
                "content": content })
    };
    let long = "é".repeat(TOOL_OUTPUT_CAP + 9);
    let text = json!([{ "type": "content", "content": { "type": "text", "text": long } }]);
    stream.update(&step("in_progress", text.clone()));
    assert_eq!(stream.tools["t"].output.chars().count(), TOOL_OUTPUT_CAP);
    let out = stream.update(&step("completed", json!([])));
    let Some(Out::ToolUse(result)) = out.last() else { panic!("{out:?}") };
    assert_eq!(result["content"], "");
    stream.update(&step("completed", text));
    assert!(stream.tools["t"].output.is_empty());
}

/// What an agent can send about one tool call, and the output that update carries.
fn steps(id: &str) -> [(Value, &'static str); 10] {
    let text = |t: &str| json!([{ "type": "content", "content": { "type": "text", "text": t } }]);
    let title = "Read é";
    [
        (json!({ "status": "pending", "title": title, "rawInput": { "path": "a" } }), ""),
        (json!({ "status": "pending", "title": title, "rawInput": {} }), ""),
        (json!({ "status": "completed", "title": title, "content": text("all é") }), "all é"),
        (json!({ "status": "in_progress" }), ""),
        (json!({ "status": "in_progress", "rawInput": { "path": "b" } }), ""),
        (json!({ "status": "in_progress", "content": text("half") }), "half"),
        (json!({ "status": "completed" }), ""),
        (json!({ "status": "completed", "content": text("all é") }), "all é"),
        (json!({ "status": "failed", "rawOutput": "denied" }), "denied"),
        (json!({ "status": "completed", "rawOutput": { "exit": 0 } }), "{\"exit\":0}"),
    ]
    .map(|(mut step, output)| {
        let new = step.get("title").is_some();
        step["sessionUpdate"] = json!(if new { "tool_call" } else { "tool_call_update" });
        step["toolCallId"] = json!(id);
        step["kind"] = json!("read");
        (step, output)
    })
}

/// The rows of one call: the call with its input and title, then the result with its output.
fn told(history: &[&(Value, &str)]) -> Vec<Value> {
    let mut rows = Vec::new();
    let (mut title, mut output) = (None, "");
    for (i, (step, now)) in history.iter().enumerate() {
        title = step["title"].as_str().or(title);
        if !now.is_empty() {
            output = now;
        }
        let path = &step["rawInput"]["path"];
        let done = step["status"] == "completed" || step["status"] == "failed";
        let waits = path.is_null() && (i > 0 || step["rawInput"].is_object());
        if rows.is_empty() && (done || !waits) {
            rows.push(json!({ "tool": "read", "path": path, "title": title }));
        }
        if done {
            rows.push(json!({ "output": output, "error": step["status"] == "failed" }));
            break;
        }
    }
    rows
}

/// A call is one row, once its input is known or it is over; its end is one more, with the last
/// output any update gave and the title any update gave. Every history of up to 4 of the 10
/// updates, for two calls at once.
#[test]
fn a_tool_call_is_told_once_with_its_output() {
    let (a, b) = (steps("a"), steps("b"));
    let n = a.len();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for length in 1..=4 {
        for code in 0..n.pow(length) {
            cases += 1;
            let mut stream = Coalescer::default();
            let mut got = [Vec::new(), Vec::new()];
            let mut history = Vec::new();
            for at in 0..length {
                let step = code / n.pow(at) % n;
                history.push(&a[step]);
                for out in [&a[step].0, &b[step].0].map(|update| stream.update(update)).concat() {
                    let Out::ToolUse(p) = &out else { panic!("{out:?}") };
                    got[usize::from(p["tool_use_id"] == "b")].push(if p["type"] == "tool_call" {
                        json!({ "tool": p["tool"], "path": p["input"]["path"], "title": p["title"] })
                    } else {
                        json!({ "output": p["content"], "error": p["is_error"] })
                    });
                }
            }
            let want = told(&history);
            if got[0] != want || got[1] != want {
                let [got, _] = got;
                wrong.push((history, got, want));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    searched(cases);
}

/// A result names every block that can be shown, one below the other, and the raw output when
/// there is none. Every 3 of 6 blocks with 4 raw outputs; every mix of a call's three names.
#[test]
fn an_output_and_a_name_are_read_from_whatever_is_there() {
    let blocks = [
        (json!({ "type": "content", "content": { "type": "text", "text": "é\nb" } }), Some("é\nb")),
        (
            json!({ "type": "diff", "path": "/w/a.rs", "newText": "日\n本" }),
            Some("diff /w/a.rs (2 line(s))"),
        ),
        (json!({ "type": "diff" }), Some("diff ? (0 line(s))")),
        (json!({ "type": "terminal", "terminalId": "t1" }), Some("terminal t1")),
        (json!({ "type": "content", "content": { "type": "image", "data": "eA==" } }), None),
        (json!({}), None),
    ];
    let raws =
        [(Value::Null, ""), (json!("é\n"), "é\n"), (json!([1]), "[1]"), (json!(false), "false")];
    let n = blocks.len();
    let mut cases = 0;
    for length in 0..=3 {
        for code in 0..n.pow(length) {
            let picked: Vec<_> = (0..length).map(|at| &blocks[code / n.pow(at) % n]).collect();
            let shown: Vec<&str> = picked.iter().filter_map(|(_, shown)| *shown).collect();
            let content: Vec<&Value> = picked.iter().map(|(block, _)| block).collect();
            for (raw, printed) in &raws {
                cases += 1;
                let want = if shown.is_empty() { (*printed).to_owned() } else { shown.join("\n") };
                assert_eq!(tool_output(&json!({ "content": content, "rawOutput": raw })), want);
            }
        }
    }
    for (name, first) in [(json!("run"), Some("run")), (json!(""), None), (Value::Null, None)] {
        for (kind, second) in
            [(json!("read"), Some("read")), (json!("other"), None), (Value::Null, None)]
        {
            for title in [Some("Read é"), None] {
                cases += 1;
                let want = first.or(second).or(title).unwrap_or("tool");
                let update = json!({ "name": name, "kind": kind, "title": title });
                assert_eq!(tool_name(&update), want, "{update}");
            }
        }
    }
    searched(cases);
}
