use serde_json::{Value, json};

use super::*;
use crate::app::transcript_filter::category_of;

/// Prints the count and shows the first mismatches.
fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every sequence of up to `longest` numbers below `of`.
fn sequences(of: usize, longest: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..longest {
        let to = all.len();
        for at in from..to {
            for next in 0..of {
                let mut longer: Vec<usize> = all[at].clone();
                longer.push(next);
                all.push(longer);
            }
        }
        from = to;
    }
    all
}

/// The line an event, as the server sends it, becomes.
fn line(event: Value) -> Option<ConversationLine> {
    agent_event_to_line(&serde_json::from_value(event).expect("an event"))
}

/// A message shows as it was written: only a reminder of the harness and the escapes of a terminal
/// go. Bound: every sequence of up to 3 of 17 pieces. Assumed: the harness starts its own turns
/// with its marker, and an escape sequence is finished before the next text.
#[test]
fn a_message_shows_as_it_was_written() {
    let pieces = [
        ("fix ", "fix "),
        ("é日本🦀 ", "é日本🦀 "),
        ("\nthen ", "\nthen "),
        ("items[0]", "items[0]"),
        ("[2026-12-25] ", "[2026-12-25] "),
        ("rate(x[5m]) ", "rate(x[5m]) "),
        ("a < b ", "a < b "),
        ("c > d ", "c > d "),
        ("Vec<String> ", "Vec<String> "),
        ("<command-name>/x</command-name>", "<command-name>/x</command-name>"),
        ("<system-reminder>no\n</system-reminder>", ""),
        ("<local-command-caveat>é</local-command-caveat>", ""),
        ("\x1b[31;1m", ""),
        ("\x1b[0m", ""),
        ("\x1b[?25l", ""),
        ("\x1b]0;a title\x07", ""),
        ("\x1b(B", ""),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    for sequence in sequences(pieces.len(), 3) {
        cases += 1;
        let typed: String = sequence.iter().map(|at| pieces[*at].0).collect();
        let want: String = sequence.iter().map(|at| pieces[*at].1).collect();
        let want = format!("so {want}").trim().to_owned();
        let got = line(json!({"type": "text", "content": format!("▷ User: so {typed}"), "ts": 1}));
        let got = got.map(|line| (line.kind, line.text));
        if got != Some((LineKind::User, want)) {
            wrong.push(format!("{typed:?}: {got:?}"));
        }
    }
    // Unfinished sequences: what was written before them stays, and nothing breaks.
    for end in ["\x1b", "\x1b[", "\x1b[3", "\x1b]", "\x1b(", "\x1b日", "\x1b[日", "\x1b]日"] {
        cases += 1;
        let got = clean_user_message(&format!("é {end}")).unwrap_or_default();
        let letter = end.ends_with('日');
        if !got.starts_with('é') || got.contains('\x1b') || got.ends_with('日') != letter {
            wrong.push(format!("{end:?}: {got:?}"));
        }
    }
    settle(cases, &wrong);
}

/// Every picture of a message becomes its chip, its id is kept in order, and the words around it
/// stay; an agent's message of nothing but pictures is a picture. What the webui does not read as a
/// picture stays text. Bound: every sequence of up to 4 of 8 pieces, from the agent and the user.
#[test]
fn a_picture_becomes_its_chip() {
    let pieces = [
        ("é 日本 ", "é 日本 ", None),
        (" ", " ", None),
        ("![a.png](cctui-img://ab-1)", "[image: a.png]", Some("ab-1")),
        ("![](cctui-img://2)", "[image]", Some("2")),
        ("![é](cctui-img://s_1-b/ab-3)", "[image: é]", Some("s_1-b/ab-3")),
        ("![x](https://x.y/z.png)", "![x](https://x.y/z.png)", None),
        ("![x](cctui-img://a/b/c)", "![x](cctui-img://a/b/c)", None),
        ("![x](cctui-img://a b)", "![x](cctui-img://a b)", None),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    for sequence in sequences(pieces.len(), 4) {
        let body: String = sequence.iter().map(|at| pieces[*at].0).collect();
        if body.trim().is_empty() {
            continue;
        }
        let shown: String = sequence.iter().map(|at| pieces[*at].1).collect();
        let ids: Vec<&str> = sequence.iter().filter_map(|at| pieces[*at].2).collect();
        let only = sequence.iter().all(|at| *at == 1 || pieces[*at].2.is_some());
        for (prefix, kind) in [("", LineKind::Assistant), ("▷ User: ", LineKind::User)] {
            cases += 1;
            let agent = prefix.is_empty();
            let kind = if agent && only { LineKind::Image } else { kind };
            let want = if agent { shown.as_str() } else { shown.trim() };
            let got = line(json!({"type": "text", "content": format!("{prefix}{body}"), "ts": 1}));
            let fine = got.as_ref().is_some_and(|line| {
                line.kind == kind && line.text == want && line.image_ids == ids
            });
            if !fine {
                wrong.push(format!("{prefix}{body}: {:?}", got.map(|l| (l.text, l.image_ids))));
            }
        }
    }
    settle(cases, &wrong);
}

const HARNESS: [&str; 4] =
    ["<task-notification>", "<command-name>x", "Stop hook feedback:", "# Autonomous loop"];

/// Every event is filed where the webui files it, a harness marker counts in the first four lines
/// with something on them, and an event with nothing to show makes no line. Bound: the shapes
/// below, and each marker on each of the first six lines.
#[test]
fn an_event_is_filed_as_in_the_webui() {
    let text = |kind: Value, content: &str| json!({"type": "text", "kind": kind, "content": content, "ts": 1});
    let none = Value::Null;
    let user = |content: &str| text(Value::Null, &format!("▷ User: {content}"));
    let call = |tool: &str| json!({"type": "tool_call", "tool": tool, "input": {}, "ts": 1});
    let result = |error: bool| json!({"type": "tool_result", "output_summary": "x", "error": error, "ts": 1});
    let table = [
        (text(none.clone(), "hi"), "assistant"),
        (text(none.clone(), "⛔ cctui blocked a Bash call: x. Rewrite it"), "marker"),
        (text(none, " \n"), ""),
        (text(json!("thinking"), "hm"), "thinking"),
        (text(json!("redacted_thinking"), "hm"), "redacted"),
        (text(json!("system_marker"), "· x"), "marker"),
        (text(json!("queue_op"), "later"), "user"),
        (text(json!("turn_annotation"), "turn_duration:5"), "summary"),
        (text(json!("turn_annotation"), "turn_duration:é"), ""),
        (text(json!("turn_annotation"), "stop_hook_summary: "), ""),
        (user("hi"), "user"),
        (user("<system-reminder>x</system-reminder>"), "system"),
        (user("<cctui-peer-message from=\"a\">\nhi\n</cctui-peer-message>"), "peer"),
        (user("look: <cctui-peer-message from=\"a\">hi</cctui-peer-message>"), "user"),
        (user("<cctui-room name=\"r\" from=\"a\">hi</cctui-room>"), "peer"),
        (user("<cctui-room-joined name=\"r\">hi</cctui-room-joined>"), "marker"),
        (user("[cctui keep-alive 1/2]"), "marker"),
        (user("<cctui-session-context>\nx\n</cctui-session-context>"), "context"),
        (user("<cctui-session-context>\nx\n</cctui-session-context>\nhi"), "user"),
        (user(" "), ""),
        (call("Read"), "tool"),
        (call("mcp__a__b"), "mcp"),
        (
            json!({"type": "tool_call", "tool": "x", "kind": "server_tool_use", "input": {}, "ts": 1}),
            "server-tool",
        ),
        (result(false), "result"),
        (result(true), "error"),
        (json!({"type": "context_reset", "ts": 1}), "reset"),
        (json!({"type": "compact_summary", "content": "x", "ts": 1}), "compact"),
        (json!({"type": "turn_summary", "detail": "x", "ts": 1}), "summary"),
        (json!({"type": "turn_summary", "detail": " ", "ts": 1}), ""),
        (json!({"type": "turn_end", "ts": 1}), ""),
        (json!({"type": "reply", "content": "x", "ts": 1}), "user"),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    let mut check = |event: Value, want: &str| {
        cases += 1;
        let got = line(event.clone()).map_or("", |line| category_of(&line).as_str());
        if got != want {
            wrong.push(format!("{event}: {got:?}, not {want:?}"));
        }
    };
    for (event, want) in table {
        check(event, want);
    }
    for marker in HARNESS {
        for at in 0..6 {
            let content = format!("{}{marker}", "words\n\n".repeat(at));
            check(user(&content), if at < 4 { "system" } else { "user" });
        }
    }
    settle(cases, &wrong);
}
