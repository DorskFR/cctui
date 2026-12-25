//! v2 bus events → [`Signal`]s, with rows in the same dialects as v1.
//!
//! User prompts reach the bus only as inbox items, so a prompt's row is
//! emitted when its item is delivered.

use std::collections::{HashMap, HashSet};

use cctui_proto::adapter::AdapterEvent;
use serde_json::{Value, json};

use super::client::{Message, Part};
use super::events::{Event, Inbox, Step, TextDelta, Tool};
use crate::adapters::opencode::backend::Signal;
use crate::adapters::opencode::normalize::Kind;
use crate::adapters::payloads;

/// A tool's name and input arrive ahead of its result, and a prompt's text
/// ahead of its delivery.
///
/// `seen` holds the assistant items the stream showed,
/// which bound how far back a catch-up replays; `settled` the sessions whose
/// turn a catch-up already closed, so the stream's own end for it is dropped.
#[derive(Debug, Default)]
pub struct Tracker {
    tools: HashMap<String, (String, Value)>,
    inbox: HashMap<String, String>,
    emitted: HashSet<String>,
    emitted_usage: HashSet<String>,
    seen: HashSet<String>,
    settled: HashSet<String>,
}

/// Whether a `GET /api/session/{id}/message` snapshot ends on an idle marker.
#[must_use]
pub fn turn_settled(messages: &[Message]) -> bool {
    matches!(
        messages.iter().rev().find(|m| !matches!(m, Message::Other)),
        Some(Message::Idle { .. })
    )
}

impl Tracker {
    pub fn signals(&mut self, session_id: &str, evt: Event) -> Vec<Signal> {
        self.note_seen(&evt);
        match evt {
            Event::ExecutionStarted(_) => {
                self.settled.remove(session_id);
                vec![working(None)]
            }
            Event::ExecutionSucceeded(_) | Event::ExecutionInterrupted(_) => {
                self.turn_end(session_id).into_iter().collect()
            }
            Event::ExecutionFailed(failure) => {
                let failed = Signal::Failed(failure_text(failure.error.as_ref()));
                std::iter::once(failed).chain(self.turn_end(session_id)).collect()
            }
            Event::StepStarted(_) => vec![Signal::AssistantActive],
            Event::StepEnded(step) => self.usage(session_id, step).into_iter().collect(),
            Event::StepFailed(failure) if is_abort(failure.error.as_ref()) => Vec::new(),
            Event::StepFailed(failure) => {
                let text = failure_text(failure.error.as_ref());
                vec![working(Some(format!("step failed: {text}")))]
            }
            Event::RetryScheduled(retry) => {
                let text = failure_text(retry.error.as_ref());
                vec![working(Some(format!("provider retry {}: {text}", retry.attempt)))]
            }
            // A snapshot can hold the whole text while its pieces are still queued.
            Event::TextDelta(delta)
                if self.emitted.contains(&text_id("text", &delta.message_id, delta.ordinal)) =>
            {
                Vec::new()
            }
            Event::TextDelta(delta) => delta_signal(session_id, &delta).into_iter().collect(),
            Event::TextEnded(text) => {
                self.text(&text.message_id, text.ordinal, &text.text, false).into_iter().collect()
            }
            Event::ReasoningEnded(text) => {
                self.text(&text.message_id, text.ordinal, &text.text, true).into_iter().collect()
            }
            Event::ToolInputStarted(tool) | Event::ToolCalled(tool) => {
                self.remember(tool.id, tool.name, tool.input);
                Vec::new()
            }
            Event::ToolSucceeded(tool) => self.tool_event_done(tool, false).into_iter().collect(),
            Event::ToolFailed(tool) => self.tool_event_done(tool, true).into_iter().collect(),
            Event::InboxEnqueued(inbox) => {
                self.enqueue(inbox);
                Vec::new()
            }
            Event::InboxDelivered(inbox) => self.deliver(&inbox).into_iter().collect(),
            Event::SessionDeleted(_) => vec![Signal::Deleted],
            Event::PermissionAsked(ask) => vec![Signal::PermissionAsked {
                request_id: ask.id,
                tool: ask.action,
                input: json!({ "resources": ask.resources, "save": ask.save }),
            }],
            Event::PermissionReplied(reply) => {
                vec![Signal::PermissionReplied { request_id: reply.request_id }]
            }
            Event::Other => Vec::new(),
        }
    }

    /// Rows for what a `GET /api/session/{id}/message` snapshot holds that the
    /// stream did not deliver: prompts, text, reasoning, tool output and usage from the
    /// last assistant item the stream showed onward, or from the snapshot's
    /// last turn when it showed none.
    pub fn catch_up(&mut self, session_id: &str, messages: &[Message]) -> Vec<Signal> {
        let mut out = Vec::new();
        let start = self.replay_start(messages);
        // Without a seen item the prompts are those of an earlier process.
        let resumed = matches!(
            messages.get(start), Some(Message::Assistant { id, .. }) if self.seen.contains(id)
        );
        for message in &messages[start..] {
            if let Message::User { id, text } = message
                && (resumed || self.inbox.contains_key(id))
            {
                out.extend(self.prompt(id, text));
            }
            let Message::Assistant { id, tokens, cost, content, .. } = message else { continue };
            let rows = self.assistant_rows(id, content);
            if !rows.is_empty() {
                out.push(Signal::AssistantActive);
                out.extend(rows);
            }
            let step = Step {
                session_id: session_id.to_owned(),
                message_id: id.clone(),
                tokens: *tokens,
                cost: *cost,
            };
            out.extend(self.usage(session_id, step));
        }
        out
    }

    /// The stream's end of a turn a catch-up already closed is dropped.
    pub fn settled_by_catch_up(&mut self, session_id: &str) {
        self.settled.insert(session_id.to_owned());
    }

    fn turn_end(&mut self, session_id: &str) -> Option<Signal> {
        (!self.settled.remove(session_id)).then_some(Signal::TurnEnded)
    }

    fn note_seen(&mut self, evt: &Event) {
        let id = match evt {
            Event::StepStarted(step) | Event::StepEnded(step) => &step.message_id,
            Event::TextEnded(text) | Event::ReasoningEnded(text) => &text.message_id,
            Event::TextDelta(delta) => &delta.message_id,
            _ => return,
        };
        if !id.is_empty() && !self.seen.contains(id) {
            self.seen.insert(id.clone());
        }
    }

    fn replay_start(&self, messages: &[Message]) -> usize {
        let seen = messages
            .iter()
            .rposition(|m| matches!(m, Message::Assistant { id, .. } if self.seen.contains(id)));
        if let Some(index) = seen {
            return index;
        }
        let last = messages.iter().rposition(|m| !matches!(m, Message::Other)).unwrap_or(0);
        messages[..last]
            .iter()
            .rposition(|m| matches!(m, Message::Idle { .. }))
            .map_or(0, |index| index + 1)
    }

    fn assistant_rows(&mut self, message_id: &str, content: &[Part]) -> Vec<Signal> {
        let (mut texts, mut thoughts) = (0u64, 0u64);
        let mut out = Vec::new();
        for part in content {
            match part {
                Part::Text { ordinal, text } => {
                    let ordinal = ordinal.unwrap_or(texts);
                    texts = ordinal + 1;
                    out.extend(self.text(message_id, ordinal, text, false));
                }
                Part::Reasoning { ordinal, text } => {
                    let ordinal = ordinal.unwrap_or(thoughts);
                    thoughts = ordinal + 1;
                    out.extend(self.text(message_id, ordinal, text, true));
                }
                Part::Tool(tool) => {
                    let status = tool.status();
                    let failed =
                        tool.error().is_some() || matches!(status, Some("failed" | "error"));
                    let done = failed
                        || matches!(status, Some("success" | "completed"))
                        || (status.is_none() && !tool.content().is_empty());
                    if done {
                        out.extend(self.tool_done(ToolEnd {
                            id: &tool.id,
                            name: tool.name.clone(),
                            input: tool.input().cloned(),
                            content: tool.content(),
                            error: tool.error(),
                            failed,
                        }));
                    } else {
                        self.remember(tool.id.clone(), tool.name.clone(), tool.input().cloned());
                    }
                }
                Part::Other => {}
            }
        }
        out
    }

    fn usage(&mut self, session_id: &str, step: Step) -> Option<Signal> {
        let tokens = step.tokens.filter(|t| !t.is_empty())?;
        if !self.emitted_usage.insert(step.message_id.clone()) {
            return None;
        }
        Some(Signal::Usage(Box::new(AdapterEvent::TokenUsage {
            local_id: session_id.to_owned(),
            message_id: step.message_id,
            input_tokens: tokens.input,
            output_tokens: tokens.output,
            cache_read_tokens: tokens.cache.read,
            cache_creation_tokens: tokens.cache.write,
        })))
    }

    fn text(
        &mut self,
        message_id: &str,
        ordinal: u64,
        text: &str,
        reasoning: bool,
    ) -> Option<Signal> {
        let kind = if reasoning { "reasoning" } else { "text" };
        let id = text_id(kind, message_id, ordinal);
        if text.trim().is_empty() || !self.emitted.insert(id.clone()) {
            return None;
        }
        if reasoning {
            let payload = payloads::reasoning_payload(text, Some(message_id));
            return Some(Signal::Rows(vec![(Kind::Message, payload)]));
        }
        let payload = payloads::text_payload("assistant", text, Some(message_id), &id);
        let notice = crate::adapters::degenerate::elide(text)
            .map(|elided| (Kind::Message, elided.notice_payload(Some(message_id))));
        Some(Signal::Rows(std::iter::once((Kind::Message, payload)).chain(notice).collect()))
    }

    fn remember(&mut self, id: String, name: Option<String>, input: Option<Value>) {
        let entry = self.tools.entry(id).or_default();
        if let Some(name) = name {
            entry.0 = name;
        }
        if let Some(input) = input {
            entry.1 = input;
        }
    }

    fn tool_event_done(&mut self, tool: Tool, failed: bool) -> Option<Signal> {
        self.tool_done(ToolEnd {
            id: &tool.id,
            name: tool.name,
            input: tool.input,
            content: &tool.content,
            error: tool.error.as_ref(),
            failed,
        })
    }

    fn tool_done(&mut self, tool: ToolEnd<'_>) -> Option<Signal> {
        if !self.emitted.insert(format!("tool:{}", tool.id)) {
            return None;
        }
        let (name, input) = self.tools.remove(tool.id).unwrap_or_default();
        let name =
            if name.is_empty() { tool.name.unwrap_or_else(|| "tool".to_owned()) } else { name };
        let input = tool.input.unwrap_or(input);
        let output = content_text(tool.content);
        let output = if tool.failed { tool.error.map_or(output, error_text) } else { output };
        Some(Signal::Rows(vec![
            (Kind::ToolUse, payloads::tool_call_payload(&name, &input, tool.id)),
            (Kind::ToolUse, payloads::tool_result_payload(&output, tool.failed, tool.id)),
        ]))
    }

    fn enqueue(&mut self, inbox: Inbox) {
        let Some(item) = inbox.item.filter(|item| item.kind == "user") else { return };
        if let Some(text) = item.payload.get("text").and_then(Value::as_str) {
            self.inbox.insert(inbox.inbox_id, text.to_owned());
        }
    }

    fn deliver(&mut self, inbox: &Inbox) -> Option<Signal> {
        let text = self.inbox.remove(&inbox.inbox_id)?;
        self.prompt(&inbox.inbox_id, &text)
    }

    /// The snapshot names a prompt by its inbox id.
    fn prompt(&mut self, id: &str, text: &str) -> Option<Signal> {
        self.inbox.remove(id);
        if text.trim().is_empty() || !self.emitted.insert(format!("prompt:{id}")) {
            return None;
        }
        let payload = payloads::text_payload("user", text, None, id);
        Some(Signal::Rows(vec![(Kind::Message, payload)]))
    }
}

struct ToolEnd<'a> {
    id: &'a str,
    name: Option<String>,
    input: Option<Value>,
    content: &'a [Value],
    error: Option<&'a Value>,
    failed: bool,
}

fn working(detail: Option<String>) -> Signal {
    Signal::Tempo { tempo: "working".to_owned(), detail }
}

fn text_id(kind: &str, message_id: &str, ordinal: u64) -> String {
    format!("{kind}:{message_id}:{ordinal}")
}

/// A delta for a watched session, named like the row its `text.ended` makes.
fn delta_signal(session_id: &str, delta: &TextDelta) -> Option<Signal> {
    if delta.delta.is_empty() || !crate::text_deltas::wanted(session_id) {
        return None;
    }
    Some(Signal::TextDelta {
        item_id: text_id("text", &delta.message_id, delta.ordinal),
        delta: delta.delta.clone(),
    })
}

fn content_text(content: &[Value]) -> String {
    content
        .iter()
        .filter_map(|c| c.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// An interrupt's own step failure; `session.execution.interrupted` follows.
fn is_abort(error: Option<&Value>) -> bool {
    error.and_then(|e| e.get("type")).and_then(Value::as_str) == Some("aborted")
}

fn failure_text(error: Option<&Value>) -> String {
    error.map_or_else(|| "session error".to_owned(), error_text)
}

/// Render a v2 error (`{ type, message, status, response }`) as a line.
#[must_use]
pub fn error_text(error: &Value) -> String {
    let kind = error.get("type").and_then(Value::as_str).unwrap_or("error");
    let message = error.get("message").and_then(Value::as_str).unwrap_or_default();
    if message.is_empty() { kind.to_owned() } else { format!("{kind}: {message}") }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::opencode::events::SseDecoder;

    const FIXTURE: &str = include_str!("../fixtures/v2_events.sse");
    const SESSION: &str = "ses_ecd86c6adffeSeDX15STTLCF8s";

    #[test]
    fn a_v2_snapshot_is_settled_on_a_trailing_idle_marker() {
        let user = Message::User { id: "u".to_owned(), text: "go".to_owned() };
        let assistant = Message::Assistant {
            id: "a".to_owned(),
            tokens: None,
            cost: None,
            finish: None,
            content: Vec::new(),
        };
        let idle = Message::Idle { id: "i".to_owned(), outcome: "succeeded".to_owned() };
        assert!(!turn_settled(&[]));
        assert!(!turn_settled(&[user.clone(), assistant.clone()]));
        assert!(turn_settled(&[user.clone(), assistant.clone(), idle.clone(), Message::Other]));
        assert!(!turn_settled(&[idle, user, assistant]));
    }

    fn replay() -> Vec<Signal> {
        let mut tracker = Tracker::default();
        let mut out = Vec::new();
        for raw in SseDecoder::new().push(FIXTURE) {
            let evt = Event::decode(&raw).unwrap();
            if let Some(session_id) = evt.session_id().map(str::to_owned) {
                assert_eq!(session_id, SESSION);
                out.extend(tracker.signals(&session_id, evt));
            }
        }
        out
    }

    const fn label(signal: &Signal) -> &'static str {
        match signal {
            Signal::Rows(_) => "rows",
            Signal::TextDelta { .. } => "delta",
            Signal::AssistantActive => "assistant",
            Signal::Usage(_) => "usage",
            Signal::Tempo { .. } => "tempo",
            Signal::TurnEnded => "turn-end",
            Signal::Failed(_) => "failed",
            Signal::Deleted => "deleted",
            Signal::PermissionAsked { .. } => "ask",
            Signal::PermissionReplied { .. } => "replied",
        }
    }

    fn rows(signals: &[Signal]) -> Vec<(Kind, Value)> {
        signals
            .iter()
            .filter_map(|s| if let Signal::Rows(rows) = s { Some(rows.clone()) } else { None })
            .flatten()
            .collect()
    }

    #[test]
    fn a_text_delta_is_a_signal_only_for_a_text_watcher() {
        const VOICE: &str = "ses_v2_voice";
        let raw = |session: &str| {
            format!(
                r#"{{"type":"session.text.delta","data":{{"sessionID":"{session}","assistantMessageID":"msg_1","ordinal":0,"delta":"All "}}}}"#
            )
        };
        let mut tracker = Tracker::default();
        let silent =
            tracker.signals("ses_v2_silent", Event::decode(&raw("ses_v2_silent")).unwrap());
        assert!(silent.is_empty(), "no watcher, no delta: {silent:?}");

        crate::text_deltas::set(VOICE, true);
        let got = tracker.signals(VOICE, Event::decode(&raw(VOICE)).unwrap());
        crate::text_deltas::set(VOICE, false);
        match got.as_slice() {
            [Signal::TextDelta { item_id, delta }] => {
                assert_eq!(item_id, "text:msg_1:0", "named like the final row");
                assert_eq!(delta, "All ");
            }
            other => panic!("expected one delta, got {other:?}"),
        }
    }

    /// Three turns: a tool call behind a permission then a text answer, a
    /// retried turn the user interrupted, and a turn the provider rejected.
    #[test]
    fn the_recorded_stream_maps_turn_by_turn() {
        let got: Vec<&str> = replay().iter().map(label).collect();
        assert_eq!(
            got,
            vec![
                "tempo",
                "rows",
                "assistant",
                "ask",
                "replied",
                "rows",
                "usage",
                "assistant",
                "rows",
                "usage",
                "turn-end",
                "tempo",
                "rows",
                "assistant",
                "tempo",
                "assistant",
                "tempo",
                "assistant",
                "turn-end",
                "tempo",
                "rows",
                "assistant",
                "tempo",
                "failed",
                "turn-end",
            ]
        );
    }

    #[test]
    fn user_prompts_and_the_answer_reach_the_transcript() {
        let rows = rows(&replay());
        let users: Vec<&str> = rows
            .iter()
            .filter(|(_, p)| p["role"] == "user")
            .map(|(_, p)| p["text"].as_str().unwrap())
            .collect();
        assert_eq!(users, vec!["list the files", "again", "third"]);
        let first = rows.iter().find(|(_, p)| p["role"] == "user").unwrap();
        assert_eq!(first.1["content"], "▷ User: list the files");
        assert_eq!(first.1["line_id"], "msg_132793980001K2PDSR5bLL6pME");

        let answer = rows.iter().find(|(_, p)| p["role"] == "assistant").unwrap();
        assert_eq!(answer.0, Kind::Message);
        assert_eq!(answer.1["text"], "All done.");
        assert_eq!(answer.1["content"], "All done.");
        assert_eq!(answer.1["message_id"], "msg_132796bc1001lR434V766SMvS9");
    }

    #[test]
    fn a_tool_call_pairs_its_name_input_and_output() {
        let rows = rows(&replay());
        let tools: Vec<&Value> =
            rows.iter().filter(|(k, _)| *k == Kind::ToolUse).map(|(_, p)| p).collect();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["type"], "tool_call");
        assert_eq!(tools[0]["tool"], "shell");
        assert_eq!(tools[0]["input"]["command"], "ls -la");
        assert_eq!(tools[0]["tool_use_id"], "call_1");
        assert_eq!(tools[1]["type"], "tool_result");
        assert_eq!(tools[1]["is_error"], false);
        assert_eq!(tools[1]["tool_use_id"], "call_1");
        assert!(tools[1]["output_summary"].as_str().unwrap().starts_with("total 8\n"));
    }

    #[test]
    fn the_permission_ask_and_reply_share_a_request_id() {
        let signals = replay();
        let ask = signals.iter().find_map(|s| match s {
            Signal::PermissionAsked { request_id, tool, input } => Some((request_id, tool, input)),
            _ => None,
        });
        let (request_id, tool, input) = ask.expect("no permission ask");
        assert_eq!(request_id, "per_1327939e900126M5lPXw3N2VfG");
        assert_eq!(tool, "shell");
        assert_eq!(input["resources"][0], "ls -la");
        assert_eq!(input["save"][0], "ls *");
        assert!(signals.iter().any(|s| matches!(
            s,
            Signal::PermissionReplied { request_id } if request_id == "per_1327939e900126M5lPXw3N2VfG"
        )));
    }

    #[test]
    fn each_step_reports_its_own_usage() {
        let usage: Vec<(String, u64, u64)> = replay()
            .into_iter()
            .filter_map(|s| match s {
                Signal::Usage(evt) => match *evt {
                    AdapterEvent::TokenUsage {
                        message_id, input_tokens, output_tokens, ..
                    } => Some((message_id, input_tokens, output_tokens)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            usage,
            vec![
                ("msg_1327939a1001VPs7Lc4UOaAGM6".to_owned(), 90, 10),
                ("msg_132796bc1001lR434V766SMvS9".to_owned(), 100, 5),
            ]
        );
    }

    #[test]
    fn a_looping_tag_text_is_elided_and_followed_by_a_degraded_warning_row() {
        let looping = format!("Done.\n{}", "</function>\n".repeat(300));
        let got = rows(&[Tracker::default().text("msg_1", 0, &looping, false).unwrap()]);
        assert_eq!(got.len(), 2, "the elided row and its warning: {got:?}");
        let (_, row) = &got[0];
        assert_eq!(row["text"], "Done.\n\n… 300 repeated lines elided");
        assert_eq!(row["degraded"], true);
        let (kind, notice) = &got[1];
        assert_eq!(*kind, Kind::Message);
        assert_eq!(notice["level"], "warning");
        assert_eq!(notice["meta"], true);
        assert_eq!(notice["degraded"], true);
        assert_eq!(notice["message_id"], "msg_1");
        assert_eq!(notice["text"], "· degenerate model output: 300 repeated lines elided");
    }

    #[test]
    fn plain_text_with_a_few_tags_gets_no_warning_row() {
        let text = "Use `</function>` to close it.\nThen </invoke> once.";
        let got = rows(&[Tracker::default().text("msg_1", 0, text, false).unwrap()]);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].1.get("degraded").is_none());
    }

    #[test]
    fn a_retry_and_a_provider_error_say_what_failed() {
        let signals = replay();
        let details: Vec<&str> = signals
            .iter()
            .filter_map(|s| match s {
                Signal::Tempo { detail: Some(d), .. } => Some(d.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            details[0].starts_with("provider retry 2: provider.transport: ConnectionRefused"),
            "{details:?}"
        );
        assert!(details[1].starts_with("provider retry 3: "), "{details:?}");
        assert_eq!(details[2], "step failed: provider.invalid-request: model not found: mock");
        let failed = signals.iter().find_map(|s| match s {
            Signal::Failed(text) => Some(text.as_str()),
            _ => None,
        });
        assert_eq!(failed, Some("provider.invalid-request: model not found: mock"));
    }

    #[test]
    fn a_replayed_event_is_not_emitted_twice() {
        let raw = r#"{"type":"session.text.ended","data":{"sessionID":"ses_1",
            "assistantMessageID":"msg_1","ordinal":0,"text":"hi"}}"#;
        let mut tracker = Tracker::default();
        assert_eq!(tracker.signals("ses_1", Event::decode(raw).unwrap()).len(), 1);
        assert!(tracker.signals("ses_1", Event::decode(raw).unwrap()).is_empty());
    }

    #[test]
    fn a_failed_tool_reports_its_error_against_its_call() {
        let mut tracker = Tracker::default();
        let started = r#"{"type":"session.tool.input.started","data":{"sessionID":"ses_1",
            "id":"call_9","name":"edit"}}"#;
        let failed = r#"{"type":"session.tool.failed","data":{"sessionID":"ses_1","id":"call_9",
            "error":{"type":"permission.rejected","message":"user said no"}}}"#;
        assert!(tracker.signals("ses_1", Event::decode(started).unwrap()).is_empty());
        let got = rows(&tracker.signals("ses_1", Event::decode(failed).unwrap()));
        assert_eq!(got[0].1["tool"], "edit");
        assert_eq!(got[1].1["is_error"], true);
        assert_eq!(got[1].1["output_summary"], "permission.rejected: user said no");
    }

    fn history() -> Vec<Message> {
        let page: super::super::client::MessagePage =
            serde_json::from_str(include_str!("../fixtures/v2_history.json")).unwrap();
        page.data
    }

    fn texts(signals: &[Signal]) -> Vec<String> {
        rows(signals)
            .iter()
            .map(|(_, p)| match p["type"].as_str() {
                Some("tool_call") => format!("call {}", p["tool_use_id"].as_str().unwrap()),
                Some("tool_result") => format!("result {}", p["content"].as_str().unwrap()),
                _ => p["text"].as_str().unwrap().to_owned(),
            })
            .collect()
    }

    fn decode(raw: &str) -> Event {
        Event::decode(raw).unwrap()
    }

    #[test]
    fn a_catch_up_with_nothing_streamed_replays_only_the_last_turn() {
        let mut tracker = Tracker::default();
        let got = tracker.catch_up("ses_1", &history());
        assert_eq!(
            texts(&got),
            vec![
                "Listing the files.",
                "call call_1",
                "result total 8\nREADME.md\n",
                "The listing is short.",
                "All done.",
            ]
        );
        assert!(matches!(got[0], Signal::AssistantActive));
        assert!(tracker.catch_up("ses_1", &history()).is_empty(), "a replay is a no-op");
    }

    #[test]
    fn a_catch_up_skips_what_the_stream_delivered_and_starts_at_its_last_item() {
        let mut tracker = Tracker::default();
        let step = r#"{"type":"session.step.started","data":{"sessionID":"ses_1",
            "assistantMessageID":"msg_h1a"}}"#;
        let text = r#"{"type":"session.text.ended","data":{"sessionID":"ses_1",
            "assistantMessageID":"msg_h1a","ordinal":0,"text":"Listing the files."}}"#;
        assert_eq!(tracker.signals("ses_1", decode(step)).len(), 1);
        assert_eq!(texts(&tracker.signals("ses_1", decode(text))), vec!["Listing the files."]);

        let got = tracker.catch_up("ses_1", &history());
        assert_eq!(
            texts(&got),
            vec![
                "call call_1",
                "result total 8\nREADME.md\n",
                "The listing is short.",
                "All done."
            ]
        );
        let usage: Vec<String> = got
            .iter()
            .filter_map(|s| match s {
                Signal::Usage(evt) => match evt.as_ref() {
                    AdapterEvent::TokenUsage { message_id, .. } => Some(message_id.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(usage, vec!["msg_h1a", "msg_h1b"], "the earlier turn's usage is not replayed");
    }

    #[test]
    fn a_tool_still_running_in_the_snapshot_pairs_with_its_later_result() {
        let mut tracker = Tracker::default();
        let pending: Vec<Message> = serde_json::from_value(json!([
            { "id": "msg_u", "type": "user", "text": "go" },
            { "id": "msg_a", "type": "assistant", "content": [
                { "type": "tool", "id": "call_7", "name": "read", "time": { "created": 1 },
                  "state": { "status": "running", "input": { "path": "a.rs" }, "metadata": {} } } ] }
        ]))
        .unwrap();
        assert!(texts(&tracker.catch_up("ses_1", &pending)).is_empty());
        let done = r#"{"type":"session.tool.success","data":{"sessionID":"ses_1","id":"call_7",
            "content":[{"type":"text","text":"fn main() {}"}]}}"#;
        let got = rows(&tracker.signals("ses_1", decode(done)));
        assert_eq!(got[0].1["tool"], "read");
        assert_eq!(got[0].1["input"]["path"], "a.rs");
        assert_eq!(got[1].1["content"], "fn main() {}");
    }

    #[test]
    fn a_failed_tool_in_the_snapshot_reports_its_error() {
        let mut tracker = Tracker::default();
        let failed: Vec<Message> = serde_json::from_value(json!([
            { "id": "msg_a", "type": "assistant", "content": [
                { "type": "tool", "id": "call_8", "name": "edit", "time": { "created": 1 },
                  "state": { "status": "error", "input": {},
                    "error": { "type": "permission.rejected", "message": "user said no" } } } ] }
        ]))
        .unwrap();
        let got = rows(&tracker.catch_up("ses_1", &failed));
        assert_eq!(got[1].1["is_error"], true);
        assert_eq!(got[1].1["content"], "permission.rejected: user said no");
    }

    #[test]
    fn the_streams_end_of_a_turn_a_catch_up_settled_is_dropped_once() {
        let mut tracker = Tracker::default();
        let succeeded = r#"{"type":"session.execution.succeeded","data":{"sessionID":"ses_1"}}"#;
        let failed = r#"{"type":"session.execution.failed","data":{"sessionID":"ses_1",
            "error":{"type":"provider.auth"}}}"#;
        let started = r#"{"type":"session.execution.started","data":{"sessionID":"ses_1"}}"#;
        tracker.settled_by_catch_up("ses_1");
        assert!(tracker.signals("ses_1", decode(succeeded)).is_empty());
        let got: Vec<&str> =
            tracker.signals("ses_1", decode(succeeded)).iter().map(label).collect();
        assert_eq!(got, vec!["turn-end"], "only the settled turn's end is dropped");

        tracker.settled_by_catch_up("ses_1");
        let got: Vec<&str> = tracker.signals("ses_1", decode(failed)).iter().map(label).collect();
        assert_eq!(got, vec!["failed"], "the failure still reaches the transcript");

        tracker.settled_by_catch_up("ses_1");
        tracker.signals("ses_1", decode(started));
        let got: Vec<&str> =
            tracker.signals("ses_1", decode(succeeded)).iter().map(label).collect();
        assert_eq!(got, vec!["turn-end"], "a new turn ends normally");
    }

    const FIXTURE_2_5: &str = include_str!("../fixtures/v2_5_events.sse");
    const SESSION_2_5: &str = "ses_d890158c9ffeLxnNkiHdkeDvZO";
    const FORK_2_5: &str = "ses_d890107e1ffekoUREwSjiRjd7Q";

    fn replay_2_5() -> Vec<Signal> {
        let mut tracker = Tracker::default();
        let mut out = Vec::new();
        for raw in SseDecoder::new().push(FIXTURE_2_5) {
            let evt = Event::decode(&raw).unwrap();
            match evt.session_id().map(str::to_owned) {
                Some(id) if id == SESSION_2_5 => out.extend(tracker.signals(&id, evt)),
                Some(id) => assert_eq!(id, FORK_2_5),
                None => {}
            }
        }
        out
    }

    /// Four turns: a tool call behind a permission then reasoning and an
    /// answer, two retried turns the user interrupted, and a turn the provider
    /// rejected.
    #[test]
    fn the_recorded_2_5_stream_maps_turn_by_turn() {
        let got: Vec<&str> = replay_2_5().iter().map(label).collect();
        assert_eq!(
            got,
            vec![
                "tempo",
                "rows",
                "assistant",
                "ask",
                "replied",
                "rows",
                "usage",
                "assistant",
                "rows",
                "rows",
                "usage",
                "turn-end",
                "tempo",
                "rows",
                "assistant",
                "tempo",
                "assistant",
                "tempo",
                "turn-end",
                "tempo",
                "rows",
                "assistant",
                "tempo",
                "assistant",
                "tempo",
                "assistant",
                "tempo",
                "turn-end",
                "tempo",
                "rows",
                "assistant",
                "tempo",
                "failed",
                "turn-end",
            ]
        );
    }

    #[test]
    fn the_2_5_stream_reaches_the_transcript_with_tool_reasoning_and_usage() {
        let signals = replay_2_5();
        assert_eq!(
            texts(&signals),
            vec![
                "list the files",
                "call call_1",
                "result total 8\ndrwxrwxr-x 2 worker worker 4096 Dec 15 08:58 .\ndrwxrwxr-x 4 \
                 worker worker 4096 Dec 15 08:58 ..\n",
                "The listing is short.",
                "All done.",
                "again",
                "third",
                "fourth",
            ]
        );
        let usage: Vec<(String, u64, u64)> = signals
            .into_iter()
            .filter_map(|s| match s {
                Signal::Usage(evt) => match *evt {
                    AdapterEvent::TokenUsage {
                        message_id, input_tokens, output_tokens, ..
                    } => Some((message_id, input_tokens, output_tokens)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            usage,
            vec![
                ("msg_276feb9f4001M56WczZAOCoiCK".to_owned(), 90, 10),
                ("msg_276fed5b5001saLVcpglZeJ1Yq".to_owned(), 100, 5),
            ]
        );
    }

    #[test]
    fn an_interrupts_aborted_step_says_nothing_but_a_provider_rejection_does() {
        let signals = replay_2_5();
        let details: Vec<&str> = signals
            .iter()
            .filter_map(|s| match s {
                Signal::Tempo { detail: Some(d), .. } => Some(d.as_str()),
                _ => None,
            })
            .collect();
        assert!(details.iter().all(|d| !d.contains("aborted")), "{details:?}");
        assert_eq!(details.len(), 6, "five retries and one rejected step: {details:?}");
        assert_eq!(details[5], "step failed: provider.invalid-request: model not found: mock");

        let aborted = r#"{"type":"session.step.failed","data":{"sessionID":"ses_1",
            "assistantMessageID":"msg_1","error":{"type":"aborted","message":"Step interrupted"}}}"#;
        assert!(Tracker::default().signals("ses_1", decode(aborted)).is_empty());
    }

    #[test]
    fn a_2_5_catch_up_after_a_drop_recovers_the_tool_reasoning_answer_and_prompts_once() {
        let page: super::super::client::MessagePage =
            serde_json::from_str(include_str!("../fixtures/v2_5_history.json")).unwrap();
        let mut tracker = Tracker::default();
        let step = r#"{"type":"session.step.started","data":{"sessionID":"ses_1",
            "assistantMessageID":"msg_276feb9f4001M56WczZAOCoiCK"}}"#;
        assert_eq!(tracker.signals("ses_1", decode(step)).len(), 1);

        let got = tracker.catch_up("ses_1", &page.data);
        let got = texts(&got);
        assert_eq!(got.len(), 7, "{got:?}");
        assert_eq!(got[0], "call call_1");
        assert!(got[1].starts_with("result total 8\n"), "{got:?}");
        assert_eq!(got[2..], ["The listing is short.", "All done.", "again", "third", "fourth"]);
        assert!(tracker.catch_up("ses_1", &page.data).is_empty(), "a second read adds nothing");
    }

    #[test]
    fn a_2_5_catch_up_with_nothing_streamed_replays_the_failed_last_turn_as_nothing() {
        let page: super::super::client::MessagePage =
            serde_json::from_str(include_str!("../fixtures/v2_5_history.json")).unwrap();
        assert!(turn_settled(&page.data));
        assert!(texts(&Tracker::default().catch_up("ses_1", &page.data)).is_empty());
    }

    #[test]
    fn error_text_falls_back_to_the_type() {
        assert_eq!(error_text(&json!({ "type": "provider.auth" })), "provider.auth");
        assert_eq!(error_text(&json!({})), "error");
        assert_eq!(failure_text(None), "session error");
    }
}
