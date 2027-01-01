//! Every short conversation, and every way a stream can be cut into chunks.

use std::fmt::Write as _;

use super::*;
use serde_json::json;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The prompt is the last unbroken run of user messages without a tool result, their texts one
/// a line; no text, no prompt. Every conversation of up to 4 of these messages.
#[test]
fn the_prompt_is_what_the_user_said_last() {
    let text = |t: &str| json!({"type": "text", "text": t});
    let result = json!({"type": "tool_result", "content": "r"});
    // A message, and what the user says in it; `None` breaks a run.
    let messages = [
        (json!({"role": "user", "content": "a"}), Some("a")),
        (
            json!({"role": "user", "content": [text("b "), {"type": "image"}, text(" c")]}),
            Some("b \n c"),
        ),
        (json!({"role": "user", "content": [{"type": "image", "text": "x"}]}), Some("")),
        (json!({"role": "user"}), Some("")),
        (json!({"role": "user", "content": [text("todo"), result]}), None),
        (
            json!({"role": "user", "content": [result, text("\n<fork-boilerplate>f")]}),
            Some("\n<fork-boilerplate>f"),
        ),
        (json!({"role": "assistant", "content": "d"}), None),
        (json!({"content": "e"}), None),
    ];
    let mut cases = 0;
    for length in 0..=4 {
        for code in 0..messages.len().pow(length) {
            cases += 1;
            let said: Vec<_> = (0..length)
                .map(|i| &messages[code / messages.len().pow(i) % messages.len()])
                .collect();
            let body = json!({"messages": said.iter().map(|m| &m.0).collect::<Vec<_>>()});
            let runs = said.split(|m| m.1.is_none()).rfind(|run| !run.is_empty());
            let lines: Vec<&str> = runs.unwrap_or_default().iter().filter_map(|m| m.1).collect();
            let want = Some(lines.join("\n").trim().to_owned()).filter(|t| !t.is_empty());
            assert_eq!(latest_user_text(&body), want, "{body}");
        }
    }
    for none in [json!({}), json!({"messages": "a"}), json!(null)] {
        assert_eq!(latest_user_text(&none), None);
    }
    searched(cases + 3);
}

/// Live voice follows only a streamed call that has tools and a prompt.
#[test]
fn only_an_agents_streamed_call_is_followed() {
    let mut cases = 0;
    for (stream, streamed) in
        [(json!(true), true), (json!(false), false), (json!("true"), false), (json!(null), false)]
    {
        for (tools, some) in [
            (json!([{"name": "Bash"}]), true),
            (json!([]), false),
            (json!({"a": 1}), false),
            (json!(null), false),
        ] {
            for (said, prompt) in [("hi", true), (" ", false)] {
                cases += 1;
                let messages = json!([{"role": "user", "content": said}]);
                let body = json!({"stream": stream, "tools": tools, "messages": messages});
                let got = VoiceTee::from_request("s".to_owned(), &body);
                assert_eq!(got.is_some(), streamed && some && prompt, "{body}");
                if let Some(tee) = got {
                    assert_eq!((tee.session_id.as_str(), tee.user_text.as_str()), ("s", "hi"));
                    assert!(!tee.request_id.is_empty());
                }
            }
        }
    }
    searched(cases);
}

/// Of a long prompt the last 16 KiB stay, less what would cut a character: every offset of a
/// character of 1 to 4 bytes against the limit.
#[test]
fn a_long_prompt_keeps_its_end() {
    const LIMIT: usize = 16 * 1024;
    let mut cases = 0;
    for wide in ["a", "é", "語", "🦀"] {
        for after in LIMIT - 5..=LIMIT + 1 {
            for before in ["", "b", "bbbbb"] {
                cases += 1;
                let text = format!("{before}{wide}{}", "z".repeat(after));
                let messages = json!([{"role": "user", "content": text}]);
                let got = latest_user_text(&json!({"messages": messages})).unwrap();
                let fits = |t: &str| t.len() <= LIMIT;
                let want = text.char_indices().map(|(i, _)| &text[i..]).find(|t| fits(t));
                assert!(Some(got.as_str()) == want, "{} of {} bytes", got.len(), text.len());
            }
        }
    }
    searched(cases);
}

/// The spoken text is every non-empty `text_delta` with its block's index, in order, and nothing
/// else, wherever the bytes are cut: whole, at every place in two, and in pieces of every size.
#[test]
fn text_is_read_wherever_the_stream_is_cut() {
    let delta = |index: Value, kind: &str, text: &str| json!({"type": "content_block_delta", "index": index, "delta": {"type": kind, "text": text}});
    let events = [
        json!({"type": "message_start"}),
        delta(json!(0), "text_delta", "Hi \"text_delta\" 語"),
        json!({"type": "content_block_delta", "index": 0, "of": "text_delta",
            "delta": {"type": "thinking_delta", "text": "hm"}}),
        delta(json!(1), "text_delta", ""),
        delta(json!(null), "text_delta", "no index"),
        json!({"type": "ping", "index": 1, "delta": {"type": "text_delta", "text": "x"}}),
        json!({"type": "content_block_delta", "index": 1, "note": "text_delta"}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta"}}),
        delta(json!(2), "text_delta", "\n\nbye"),
    ];
    let want = [(0, "Hi \"text_delta\" 語".to_owned()), (2, "\n\nbye".to_owned())];
    let mut cases = 0;
    for end in ["\n\n", "\r\n\r\n"] {
        let mut body = String::new();
        for event in &events {
            write!(body, "event: x\ndata: {event}{end}").unwrap();
        }
        body.push_str("data: {\"text_delta\"");
        body.push_str(end);
        // The last event never ends, so it is never read.
        write!(body, "data: {}", events[1]).unwrap();
        let body = body.as_bytes();
        let read = |chunks: &mut dyn Iterator<Item = &[u8]>| {
            let mut tee = TextTee::default();
            chunks.flat_map(|c| tee.push(c)).collect::<Vec<_>>()
        };
        for at in 0..=body.len() {
            cases += 1;
            assert_eq!(read(&mut [&body[..at], &body[at..]].into_iter()), want, "cut at {at}");
        }
        for size in (1..40).chain([body.len()]) {
            cases += 1;
            assert_eq!(read(&mut body.chunks(size)), want, "pieces of {size}");
        }
    }
    searched(cases);
}
