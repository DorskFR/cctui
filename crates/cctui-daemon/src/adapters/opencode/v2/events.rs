//! `GET /api/event` payloads: event-sourced deltas in a `{ id, type, data }`
//! envelope, where v1 sent message and part snapshots.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::adapters::opencode::client::Tokens;

#[derive(Debug, Clone, Deserialize)]
pub struct SessionRef {
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Failure {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Interrupted {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Step {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default, rename = "assistantMessageID")]
    pub message_id: String,
    #[serde(default)]
    pub tokens: Option<Tokens>,
    #[serde(default)]
    pub cost: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Text {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default, rename = "assistantMessageID")]
    pub message_id: String,
    #[serde(default)]
    pub ordinal: u64,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TextDelta {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default, rename = "assistantMessageID")]
    pub message_id: String,
    #[serde(default)]
    pub ordinal: u64,
    #[serde(default)]
    pub delta: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Tool {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub input: Option<Value>,
    #[serde(default)]
    pub content: Vec<Value>,
    #[serde(default)]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Retry {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub attempt: i64,
    #[serde(default)]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PermissionAsked {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default)]
    pub save: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PermissionReplied {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "requestID")]
    pub request_id: String,
    #[serde(default)]
    pub reply: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Inbox {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "inboxID")]
    pub inbox_id: String,
    #[serde(default)]
    pub item: Option<InboxItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InboxItem {
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub payload: Value,
}

/// The subset of the bus the adapter acts on; everything else is `Other`.
#[derive(Debug, Clone)]
pub enum Event {
    ExecutionStarted(SessionRef),
    ExecutionSucceeded(SessionRef),
    ExecutionInterrupted(Interrupted),
    ExecutionFailed(Failure),
    StepStarted(Step),
    StepEnded(Step),
    StepFailed(Failure),
    TextDelta(TextDelta),
    TextEnded(Text),
    ReasoningEnded(Text),
    ToolInputStarted(Tool),
    ToolCalled(Tool),
    ToolSucceeded(Tool),
    ToolFailed(Tool),
    RetryScheduled(Retry),
    InboxEnqueued(Inbox),
    InboxDelivered(Inbox),
    SessionDeleted(SessionRef),
    PermissionAsked(PermissionAsked),
    PermissionReplied(PermissionReplied),
    Other,
}

#[derive(Debug, Deserialize)]
struct Envelope {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    data: Value,
}

fn de<T: DeserializeOwned>(data: Value) -> serde_json::Result<T> {
    serde_json::from_value(data)
}

impl Event {
    pub fn decode(raw: &str) -> serde_json::Result<Self> {
        let Envelope { kind, data } = serde_json::from_str(raw)?;
        Ok(match kind.as_str() {
            "session.execution.started" => Self::ExecutionStarted(de(data)?),
            "session.execution.succeeded" => Self::ExecutionSucceeded(de(data)?),
            "session.execution.interrupted" => Self::ExecutionInterrupted(de(data)?),
            "session.execution.failed" => Self::ExecutionFailed(de(data)?),
            "session.step.started" => Self::StepStarted(de(data)?),
            "session.step.ended" => Self::StepEnded(de(data)?),
            "session.step.failed" => Self::StepFailed(de(data)?),
            "session.text.delta" => Self::TextDelta(de(data)?),
            "session.text.ended" => Self::TextEnded(de(data)?),
            "session.reasoning.ended" => Self::ReasoningEnded(de(data)?),
            "session.tool.input.started" => Self::ToolInputStarted(de(data)?),
            "session.tool.called" => Self::ToolCalled(de(data)?),
            "session.tool.success" => Self::ToolSucceeded(de(data)?),
            "session.tool.failed" => Self::ToolFailed(de(data)?),
            "session.retry.scheduled" => Self::RetryScheduled(de(data)?),
            "session.inbox.enqueued" => Self::InboxEnqueued(de(data)?),
            "session.inbox.delivered" => Self::InboxDelivered(de(data)?),
            "session.deleted" => Self::SessionDeleted(de(data)?),
            "permission.asked" => Self::PermissionAsked(de(data)?),
            "permission.replied" => Self::PermissionReplied(de(data)?),
            _ => Self::Other,
        })
    }

    #[must_use]
    pub const fn session_id(&self) -> Option<&str> {
        let id = match self {
            Self::ExecutionStarted(e) | Self::ExecutionSucceeded(e) | Self::SessionDeleted(e) => {
                &e.session_id
            }
            Self::ExecutionInterrupted(e) => &e.session_id,
            Self::ExecutionFailed(e) | Self::StepFailed(e) => &e.session_id,
            Self::StepStarted(e) | Self::StepEnded(e) => &e.session_id,
            Self::TextDelta(e) => &e.session_id,
            Self::TextEnded(e) | Self::ReasoningEnded(e) => &e.session_id,
            Self::ToolInputStarted(e)
            | Self::ToolCalled(e)
            | Self::ToolSucceeded(e)
            | Self::ToolFailed(e) => &e.session_id,
            Self::RetryScheduled(e) => &e.session_id,
            Self::InboxEnqueued(e) | Self::InboxDelivered(e) => &e.session_id,
            Self::PermissionAsked(e) => &e.session_id,
            Self::PermissionReplied(e) => &e.session_id,
            Self::Other => return None,
        };
        Some(id.as_str())
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::opencode::events::SseDecoder;

    const FIXTURE: &str = include_str!("../fixtures/v2_events.sse");

    fn frames() -> Vec<String> {
        SseDecoder::new().push(FIXTURE)
    }

    #[test]
    fn every_recorded_frame_decodes_and_heartbeats_are_dropped() {
        assert_eq!(FIXTURE.matches("\n: heartbeat\n").count(), 2);
        let frames = frames();
        assert_eq!(frames.len(), 42, "42 data frames; the two heartbeat comments carry no data");
        assert!(frames.iter().all(|f| !f.contains("heartbeat")));
        for raw in &frames {
            assert!(Event::decode(raw).is_ok(), "undecodable frame: {raw}");
        }
    }

    #[test]
    fn noise_degrades_to_other_with_no_session() {
        for raw in frames() {
            let kind =
                serde_json::from_str::<Value>(&raw).unwrap()["type"].as_str().unwrap().to_owned();
            let ignored = kind.starts_with("shell.")
                || kind.starts_with("server.")
                || kind == "session.created"
                || kind == "session.forked"
                || kind == "session.usage.updated"
                || kind == "session.step.streamed";
            if ignored {
                let evt = Event::decode(&raw).unwrap();
                assert!(matches!(evt, Event::Other), "{kind} must be ignored");
                assert_eq!(evt.session_id(), None);
            }
        }
    }

    #[test]
    fn a_text_delta_carries_its_session_message_and_text() {
        let raw = frames().into_iter().find(|f| f.contains("\"session.text.delta\"")).unwrap();
        let evt = Event::decode(&raw).unwrap();
        assert_eq!(evt.session_id(), Some("ses_ecd86c6adffeSeDX15STTLCF8s"));
        let Event::TextDelta(delta) = evt else { panic!("{raw}") };
        assert_eq!(delta.message_id, "msg_132796bc1001lR434V766SMvS9");
        assert_eq!(delta.ordinal, 0);
        assert_eq!(delta.delta, "All done.");
    }

    #[test]
    fn a_step_end_carries_its_usage() {
        let raw = frames().into_iter().find(|f| f.contains("\"session.step.ended\"")).unwrap();
        let Event::StepEnded(step) = Event::decode(&raw).unwrap() else { panic!("{raw}") };
        assert_eq!(step.message_id, "msg_1327939a1001VPs7Lc4UOaAGM6");
        let tokens = step.tokens.unwrap();
        assert_eq!((tokens.input, tokens.output), (90, 10));
    }

    #[test]
    fn a_permission_ask_names_its_action_and_resources() {
        let raw = frames().into_iter().find(|f| f.contains("\"permission.asked\"")).unwrap();
        let evt = Event::decode(&raw).unwrap();
        assert_eq!(evt.session_id(), Some("ses_ecd86c6adffeSeDX15STTLCF8s"));
        let Event::PermissionAsked(ask) = evt else { panic!("{raw}") };
        assert_eq!(ask.id, "per_1327939e900126M5lPXw3N2VfG");
        assert_eq!(ask.action, "shell");
        assert_eq!(ask.resources, vec!["ls -la".to_owned()]);
    }

    #[test]
    fn a_tool_failure_is_read() {
        let raw = serde_json::json!({
            "type": "session.tool.failed",
            "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1", "id": "call_1",
                      "error": { "type": "tool.denied", "message": "no" }, "executed": true }
        })
        .to_string();
        let Event::ToolFailed(tool) = Event::decode(&raw).unwrap() else { panic!("{raw}") };
        assert_eq!(tool.error.unwrap()["type"], "tool.denied");
    }

    const FIXTURE_2_5: &str = include_str!("../fixtures/v2_5_events.sse");

    #[test]
    fn every_recorded_2_5_frame_decodes() {
        assert_eq!(FIXTURE_2_5.matches("\n: heartbeat\n").count(), 5);
        let frames = SseDecoder::new().push(FIXTURE_2_5);
        assert_eq!(frames.len(), 77);
        for raw in &frames {
            assert!(Event::decode(raw).is_ok(), "undecodable frame: {raw}");
        }
    }

    #[test]
    fn the_2_5_additions_are_read_without_acting_on_them() {
        let frames = SseDecoder::new().push(FIXTURE_2_5);
        let connected = frames.iter().find(|f| f.contains("\"server.connected\"")).unwrap();
        assert!(connected.contains("\"stream\""), "{connected}");
        for kind in [
            "server.connected",
            "session.step.first-token",
            "session.archived",
            "session.unarchived",
            "session.instructions.updated",
            "experimental.job.updated",
        ] {
            let raw = frames.iter().find(|f| f.contains(&format!("\"type\":\"{kind}\""))).unwrap();
            let evt = Event::decode(raw).unwrap();
            assert!(matches!(evt, Event::Other), "{kind} must be ignored");
            assert_eq!(evt.session_id(), None, "{kind}");
        }
        let durable = serde_json::json!({
            "type": "session.tool.durable",
            "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1", "id": "call_1",
                      "data": { "job": "j_1" } }
        });
        assert!(matches!(Event::decode(&durable.to_string()).unwrap(), Event::Other));
    }

    #[test]
    fn an_interrupt_fails_its_step_as_aborted_before_the_execution_ends() {
        let frames = SseDecoder::new().push(FIXTURE_2_5);
        let kinds: Vec<String> = frames
            .iter()
            .map(|f| serde_json::from_str::<Value>(f).unwrap()["type"].as_str().unwrap().to_owned())
            .collect();
        let interrupted = kinds.iter().position(|k| k == "session.execution.interrupted").unwrap();
        assert_eq!(kinds[interrupted - 1], "session.step.failed");
        let Event::StepFailed(failure) = Event::decode(&frames[interrupted - 1]).unwrap() else {
            panic!()
        };
        assert_eq!(failure.error.unwrap()["type"], "aborted");
    }

    #[test]
    fn an_unknown_event_or_field_does_not_break_the_stream() {
        let unknown = r#"{"id":"evt_9","type":"session.hologram.projected",
            "data":{"sessionID":"ses_1","beams":3},"durable":{"seq":99}}"#;
        let evt = Event::decode(unknown).unwrap();
        assert!(matches!(evt, Event::Other));
        assert_eq!(evt.session_id(), None);
        let no_data = r#"{"type":"server.heartbeat.v3"}"#;
        assert!(matches!(Event::decode(no_data).unwrap(), Event::Other));
        let grown = r#"{"id":"evt_10","type":"session.text.ended","created":1,
            "location":{"directory":"/work"},"durable":{"aggregateID":"ses_1","seq":1,"version":9},
            "data":{"sessionID":"ses_1","assistantMessageID":"msg_1","ordinal":0,"text":"hi",
                    "native":{"x":1},"language":"en"}}"#;
        let Event::TextEnded(text) = Event::decode(grown).unwrap() else { panic!() };
        assert_eq!((text.message_id.as_str(), text.text.as_str()), ("msg_1", "hi"));
    }

    #[test]
    fn a_known_event_with_a_broken_payload_is_an_error() {
        let raw = r#"{"type":"session.execution.succeeded","data":{}}"#;
        assert!(Event::decode(raw).is_err());
    }
}
