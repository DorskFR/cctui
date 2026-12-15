//! v2 endpoints on the shared [`OpenCodeClient`] transport. Responses come
//! wrapped in `{ data: … }`, and a session's model and agent live on the
//! session rather than on each prompt.

use anyhow::Result;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::adapters::opencode::client::{OpenCodeClient, SessionModelRef, Tokens};

/// A server that keeps handing back a cursor must not loop the reader forever.
const MAX_MESSAGE_PAGES: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Info {
    pub version: String,
    #[serde(default)]
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Data<T> {
    pub data: T,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Session {
    pub id: String,
    #[serde(default, rename = "parentID")]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Location {
    pub directory: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CreateSession {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<SessionModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Steer,
    Queue,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptRequest {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Once,
    Always,
    Reject,
}

/// One transcript item; only the kinds the adapter reads are typed.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    User {
        id: String,
        #[serde(default)]
        text: String,
    },
    Assistant {
        id: String,
        #[serde(default)]
        tokens: Option<Tokens>,
        #[serde(default)]
        cost: Option<f64>,
        #[serde(default)]
        finish: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        content: Vec<Part>,
    },
    Idle {
        id: String,
        #[serde(default)]
        outcome: String,
    },
    #[serde(other)]
    Other,
}

/// One block of an assistant item, in the shapes the bus streams them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        #[serde(default)]
        ordinal: Option<u64>,
        #[serde(default)]
        text: String,
    },
    Reasoning {
        #[serde(default)]
        ordinal: Option<u64>,
        #[serde(default)]
        text: String,
    },
    Tool(Box<ToolPart>),
    #[serde(other)]
    Other,
}

/// A tool block. The transcript nests its progress under `state`
/// (`{ status, input, content?, error? }`); the flat form is read too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ToolPart {
    #[serde(default, alias = "callID")]
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    input: Option<Value>,
    #[serde(default)]
    state: Option<ToolState>,
    #[serde(default)]
    content: Vec<Value>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
enum ToolState {
    Status(String),
    Detail {
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        input: Option<Value>,
        #[serde(default)]
        content: Vec<Value>,
        #[serde(default)]
        error: Option<Value>,
    },
}

impl ToolPart {
    #[must_use]
    pub fn status(&self) -> Option<&str> {
        match self.state.as_ref()? {
            ToolState::Status(status) => Some(status),
            ToolState::Detail { status, .. } => status.as_deref(),
        }
    }

    /// The parsed call arguments; a block still streaming them carries text.
    #[must_use]
    pub fn input(&self) -> Option<&Value> {
        let nested = match &self.state {
            Some(ToolState::Detail { input, .. }) => input.as_ref(),
            _ => None,
        };
        nested.filter(|v| v.is_object()).or(self.input.as_ref())
    }

    #[must_use]
    pub fn content(&self) -> &[Value] {
        match &self.state {
            Some(ToolState::Detail { content, .. }) if !content.is_empty() => content,
            _ => &self.content,
        }
    }

    #[must_use]
    pub fn error(&self) -> Option<&Value> {
        let nested = match &self.state {
            Some(ToolState::Detail { error, .. }) => error.as_ref(),
            _ => None,
        };
        nested.or(self.error.as_ref())
    }
}

/// Items that fail to decode degrade to their `Other` variant instead of
/// failing the whole page.
fn lenient<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Lenient,
{
    let raw = Vec::<Value>::deserialize(deserializer)?;
    Ok(raw.into_iter().map(|v| serde_json::from_value(v).unwrap_or_else(|_| T::other())).collect())
}

trait Lenient {
    fn other() -> Self;
}

impl Lenient for Message {
    fn other() -> Self {
        Self::Other
    }
}

impl Lenient for Part {
    fn other() -> Self {
        Self::Other
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Cursor {
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessagePage {
    #[serde(deserialize_with = "lenient")]
    pub data: Vec<Message>,
    #[serde(default)]
    pub cursor: Cursor,
}

fn session_path(session_id: &str, tail: &str) -> String {
    format!("/api/session/{session_id}{tail}")
}

fn is_json(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("json"))
}

impl OpenCodeClient {
    /// `None` when the answer is not JSON, as from a v1 server.
    pub async fn v2_info(&self) -> Result<Option<Info>> {
        let resp = self.send(self.get("/api/info"), "GET", "/api/info", None).await?;
        if !is_json(&resp) {
            return Ok(None);
        }
        Ok(Some(resp.json().await?))
    }

    pub async fn v2_create_session(&self, body: &CreateSession) -> Result<Session> {
        let json = serde_json::to_string(body).unwrap_or_default();
        let resp = self
            .send(self.post("/api/session").json(body), "POST", "/api/session", Some(&json))
            .await?;
        Ok(resp.json::<Data<Session>>().await?.data)
    }

    pub async fn v2_session(&self, session_id: &str) -> Result<Session> {
        let path = session_path(session_id, "");
        let resp = self.send(self.get(&path), "GET", &path, None).await?;
        Ok(resp.json::<Data<Session>>().await?.data)
    }

    /// Returns once the prompt is queued; the turn is observed on the bus.
    pub async fn v2_prompt(&self, session_id: &str, body: &PromptRequest) -> Result<()> {
        let path = session_path(session_id, "/prompt");
        let json = serde_json::to_string(body).unwrap_or_default();
        self.send(self.post(&path).json(body), "POST", &path, Some(&json)).await?;
        Ok(())
    }

    pub async fn v2_set_model(&self, session_id: &str, model: &SessionModelRef) -> Result<()> {
        let path = session_path(session_id, "/model");
        let body = serde_json::json!({ "model": model });
        self.send(self.post(&path).json(&body), "POST", &path, Some(&body.to_string())).await?;
        Ok(())
    }

    pub async fn v2_set_agent(&self, session_id: &str, agent: &str) -> Result<()> {
        let path = session_path(session_id, "/agent");
        let body = serde_json::json!({ "agent": agent });
        self.send(self.post(&path).json(&body), "POST", &path, Some(&body.to_string())).await?;
        Ok(())
    }

    pub async fn v2_messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let path = session_path(session_id, "/message");
        let mut out = Vec::new();
        let mut request = self.get(&path).query(&[("order", "asc")]);
        for _ in 0..MAX_MESSAGE_PAGES {
            let page: MessagePage = self.send(request, "GET", &path, None).await?.json().await?;
            out.extend(page.data);
            let Some(next) = page.cursor.next.filter(|c| !c.is_empty()) else { break };
            request = self.get(&path).query(&[("cursor", next.as_str())]);
        }
        Ok(out)
    }

    pub async fn v2_interrupt(&self, session_id: &str) -> Result<()> {
        let path = session_path(session_id, "/interrupt");
        self.send(self.post(&path), "POST", &path, None).await?;
        Ok(())
    }

    pub async fn v2_fork(&self, session_id: &str) -> Result<Session> {
        let path = session_path(session_id, "/fork");
        let resp =
            self.send(self.post(&path).json(&serde_json::json!({})), "POST", &path, None).await?;
        Ok(resp.json::<Data<Session>>().await?.data)
    }

    pub async fn v2_reply_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: Decision,
    ) -> Result<()> {
        let path = session_path(session_id, &format!("/permission/{request_id}/reply"));
        let body = serde_json::json!({ "decision": decision });
        self.send(self.post(&path).json(&body), "POST", &path, Some(&body.to_string())).await?;
        Ok(())
    }

    /// `Last-Event-ID` is ignored: a reconnect resumes from now, not from
    /// where the stream dropped.
    pub async fn v2_events(&self) -> Result<reqwest::Response> {
        let request =
            self.stream_get("/api/event").header(reqwest::header::ACCEPT, "text/event-stream");
        self.send(request, "GET", "/api/event", None).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::opencode::fake_serve::{self, Reply};

    #[test]
    fn info_round_trips() {
        let raw = r#"{"version":"2.0.27","pid":4242,"urls":["http://127.0.0.1:4096"],
                      "paths":{"tmp":"/tmp/opencode"},"capabilities":null}"#;
        let info: Info = serde_json::from_str(raw).unwrap();
        assert_eq!(info, Info { version: "2.0.27".to_owned(), pid: Some(4242) });
    }

    #[test]
    fn a_2_5_info_answer_reads_its_version_past_the_new_fields() {
        let raw = r#"{"version":"2.5.1","pid":246642,"hostname":"worker-1",
            "urls":["http://127.0.0.1:14196"],"paths":{"tmp":"/tmp/opencode"},
            "capabilities":{"persistentPty":true}}"#;
        let info: Info = serde_json::from_str(raw).unwrap();
        assert_eq!(info, Info { version: "2.5.1".to_owned(), pid: Some(246_642) });
        let no_process: Info =
            serde_json::from_str(r#"{"version":"2.5.1","pid":0,"urls":[],"paths":{"tmp":"/t"}}"#)
                .unwrap();
        assert_eq!(no_process.pid, Some(0));
    }

    #[test]
    fn a_2_5_session_and_prompt_answer_unwrap_from_their_envelopes() {
        let created = r#"{"data":{"id":"ses_d890158c9ffeLxnNkiHdkeDvZO",
            "projectID":"9e5b239e29ba347fa48de0665ca17e24c867d567","agent":"cctui-reviewer",
            "model":{"id":"mock","providerID":"fireworks-ai","variant":"default"},"cost":0,
            "tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},
            "time":{"created":1797292730204,"updated":1797292730204},"title":"t",
            "location":{"directory":"/work"}}}"#;
        let s = serde_json::from_str::<Data<Session>>(created).unwrap().data;
        assert_eq!(s.id, "ses_d890158c9ffeLxnNkiHdkeDvZO");
        assert_eq!(s.parent_id, None);
        let forked = r#"{"data":{"id":"ses_d890107e1ffekoUREwSjiRjd7Q","parentID":"ses_d890158c9ffeLxnNkiHdkeDvZO",
            "fork":{"sessionID":"ses_d890158c9ffeLxnNkiHdkeDvZO",
            "boundary":{"type":"through","messageID":"msg_276fed691001BtGA5LbAF1dYXt"}},
            "projectID":"p","time":{"created":1,"updated":1},"location":{"directory":"/work"}}}"#;
        let fork = serde_json::from_str::<Data<Session>>(forked).unwrap().data;
        assert_eq!(fork.parent_id.as_deref(), Some("ses_d890158c9ffeLxnNkiHdkeDvZO"));
        let body = PromptRequest { text: "list the files".to_owned(), delivery: None };
        assert_eq!(
            serde_json::to_value(body).unwrap(),
            serde_json::json!({ "text": "list the files" })
        );
    }

    fn v2_5_page() -> MessagePage {
        serde_json::from_str(include_str!("../fixtures/v2_5_history.json")).unwrap()
    }

    #[test]
    fn the_2_5_transcript_reads_every_item_and_its_nested_tool_state() {
        let page = v2_5_page();
        let kinds: Vec<&str> = page
            .data
            .iter()
            .map(|m| match m {
                Message::User { .. } => "user",
                Message::Assistant { .. } => "assistant",
                Message::Idle { .. } => "idle",
                Message::Other => "other",
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "assistant",
                "assistant",
                "idle",
                "user",
                "assistant",
                "idle",
                "user",
                "assistant",
                "idle",
                "user",
                "assistant",
                "idle"
            ]
        );
        let Message::Assistant { content, tokens, finish, .. } = &page.data[1] else { panic!() };
        assert_eq!(finish.as_deref(), Some("tool-calls"));
        assert_eq!(tokens.unwrap().input, 90);
        let Part::Tool(tool) = &content[0] else { panic!("{:?}", content[0]) };
        assert_eq!(tool.id, "call_1");
        assert_eq!(tool.name.as_deref(), Some("shell"));
        assert_eq!(tool.status(), Some("completed"));
        assert_eq!(tool.input().unwrap()["command"], "ls -la");
        assert!(tool.content()[0]["text"].as_str().unwrap().starts_with(
            "total 8
"
        ));
        assert_eq!(tool.error(), None);
        let Message::Assistant { content, .. } = &page.data[2] else { panic!() };
        assert_eq!(
            content[0],
            Part::Reasoning { ordinal: None, text: "The listing is short.".to_owned() }
        );
        assert_eq!(content[1], Part::Text { ordinal: None, text: "All done.".to_owned() });
        assert!(matches!(&page.data[12], Message::Idle { outcome, .. } if outcome == "failed"));
        assert!(page.cursor.next.is_some(), "a full page still names the next one");
    }

    #[test]
    fn a_tool_error_state_carries_its_error_and_a_streaming_one_no_input() {
        let failed: Part = serde_json::from_value(serde_json::json!({
            "type": "tool", "id": "call_8", "name": "edit", "executed": true,
            "state": { "status": "error", "input": { "path": "a.rs" },
                       "error": { "type": "permission.rejected", "message": "no" } },
            "time": { "created": 1 }
        }))
        .unwrap();
        let Part::Tool(tool) = failed else { panic!() };
        assert_eq!(tool.status(), Some("error"));
        assert_eq!(tool.error().unwrap()["type"], "permission.rejected");
        assert_eq!(tool.input().unwrap()["path"], "a.rs");
        let streaming: Part = serde_json::from_value(serde_json::json!({
            "type": "tool", "id": "call_9", "name": "edit",
            "state": { "status": "streaming", "input": "{\"pa" }, "time": { "created": 1 }
        }))
        .unwrap();
        let Part::Tool(tool) = streaming else { panic!() };
        assert_eq!(tool.status(), Some("streaming"));
        assert_eq!(tool.input(), None);
        assert!(tool.content().is_empty());
    }

    #[test]
    fn an_item_that_no_longer_decodes_degrades_instead_of_failing_the_page() {
        let raw = serde_json::json!({
            "data": [
                { "id": "msg_0", "type": "user", "text": 42 },
                { "id": "msg_1", "type": "assistant", "content": [
                    { "type": "text", "text": ["not", "a", "string"] },
                    { "type": "hologram", "beams": 3 },
                    { "type": "text", "text": "kept" }
                ] },
                { "id": "msg_2", "type": "idle", "outcome": "succeeded" }
            ],
            "cursor": { "next": null }
        });
        let page: MessagePage = serde_json::from_value(raw).unwrap();
        assert_eq!(page.data[0], Message::Other);
        let Message::Assistant { content, .. } = &page.data[1] else { panic!() };
        assert_eq!(content[..2], [Part::Other, Part::Other]);
        assert_eq!(content[2], Part::Text { ordinal: None, text: "kept".to_owned() });
        assert!(matches!(&page.data[2], Message::Idle { .. }));
    }

    #[test]
    fn a_session_unwraps_from_its_data_envelope() {
        let raw = r#"{"data":{"id":"ses_ecd86c6adffeSeDX15STTLCF8s","projectID":"p","cost":0,
            "tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},
            "time":{"created":1,"updated":1},"location":{"directory":"/work"},"title":"t",
            "agent":"cctui-reviewer","model":{"id":"mock","providerID":"fireworks-ai"}}}"#;
        let s = serde_json::from_str::<Data<Session>>(raw).unwrap().data;
        assert_eq!(s.id, "ses_ecd86c6adffeSeDX15STTLCF8s");
        assert_eq!(s.title.as_deref(), Some("t"));
        assert_eq!(s.parent_id, None);
    }

    #[test]
    fn create_session_omits_unset_fields() {
        let v = serde_json::to_value(CreateSession {
            title: Some("PR review".to_owned()),
            location: Some(Location { directory: "/repo".to_owned() }),
            ..CreateSession::default()
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "title": "PR review", "location": { "directory": "/repo" } })
        );
    }

    #[test]
    fn prompt_and_decision_serialize_to_the_documented_shape() {
        let body = PromptRequest { text: "hi".to_owned(), delivery: Some(Delivery::Queue) };
        assert_eq!(
            serde_json::to_value(body).unwrap(),
            serde_json::json!({ "text": "hi", "delivery": "queue" })
        );
        assert_eq!(serde_json::to_value(Decision::Always).unwrap(), "always");
    }

    #[test]
    fn transcript_items_are_typed_by_kind() {
        let raw = serde_json::json!([
            { "id": "msg_0", "type": "user", "text": "list the files", "time": { "created": 1 } },
            { "id": "msg_1", "type": "assistant", "time": { "created": 2 }, "content": [],
              "finish": "stop", "cost": 0.5,
              "tokens": { "input": 90, "output": 10, "reasoning": 0, "cache": { "read": 0, "write": 0 } } },
            { "id": "msg_2", "type": "idle", "outcome": "succeeded", "time": { "created": 3 } },
            { "id": "msg_3", "type": "model-switched", "time": { "created": 4 } }
        ]);
        let items: Vec<Message> = serde_json::from_value(raw).unwrap();
        assert!(matches!(&items[0], Message::User { text, .. } if text == "list the files"));
        match &items[1] {
            Message::Assistant { tokens, finish, .. } => {
                assert_eq!(tokens.unwrap().input, 90);
                assert_eq!(finish.as_deref(), Some("stop"));
            }
            other => panic!("expected an assistant item, got {other:?}"),
        }
        assert!(matches!(&items[2], Message::Idle { outcome, .. } if outcome == "succeeded"));
        assert_eq!(items[3], Message::Other);
    }

    #[test]
    fn an_assistant_item_carries_its_text_reasoning_and_tool_blocks() {
        let page: MessagePage =
            serde_json::from_str(include_str!("../fixtures/v2_history.json")).unwrap();
        let Message::Assistant { content, .. } = &page.data[4] else {
            panic!("{:?}", page.data[4])
        };
        assert_eq!(
            content[0],
            Part::Text { ordinal: Some(0), text: "Listing the files.".to_owned() }
        );
        match &content[1] {
            Part::Tool(tool) => {
                assert_eq!(tool.id, "call_1");
                assert_eq!(tool.name.as_deref(), Some("shell"));
                assert_eq!(tool.input().unwrap()["command"], "ls -la");
                assert_eq!(tool.status(), Some("completed"));
                assert_eq!(tool.content()[0]["text"], "total 8\nREADME.md\n");
                assert_eq!(tool.error(), None);
            }
            other => panic!("expected a tool block, got {other:?}"),
        }
        let Message::Assistant { content, .. } = &page.data[5] else { panic!() };
        assert!(
            matches!(&content[0], Part::Reasoning { text, .. } if text == "The listing is short.")
        );
        let unknown: Part = serde_json::from_value(serde_json::json!({ "type": "file" })).unwrap();
        assert_eq!(unknown, Part::Other);
        let by_call_id: Part =
            serde_json::from_value(serde_json::json!({ "type": "tool", "callID": "call_2" }))
                .unwrap();
        assert!(matches!(by_call_id, Part::Tool(tool) if tool.id == "call_2"));
        let flat: Part = serde_json::from_value(serde_json::json!({
            "type": "tool", "id": "call_3", "state": "running", "input": { "path": "a.rs" }
        }))
        .unwrap();
        let Part::Tool(flat) = flat else { panic!() };
        assert_eq!(
            (flat.status(), flat.input().unwrap()["path"].as_str()),
            (Some("running"), Some("a.rs"))
        );
    }

    fn paged(_method: &str, path: &str) -> Reply {
        match path {
            "/api/session/ses_1/message?order=asc" => Reply::json(
                r#"{"data":[{"id":"msg_0","type":"user","text":"a","time":{"created":1}}],
                    "cursor":{"previous":null,"next":"c2"}}"#,
            ),
            "/api/session/ses_1/message?cursor=c2" => Reply::json(
                r#"{"data":[{"id":"msg_1","type":"idle","outcome":"succeeded","time":{"created":2}}],
                    "cursor":{"previous":"c1","next":null}}"#,
            ),
            _ => Reply::status(404),
        }
    }

    #[tokio::test]
    async fn the_transcript_is_read_page_by_page() {
        let (base, seen) = fake_serve::serve(paged).await;
        let items = OpenCodeClient::new(base, "pw").v2_messages("ses_1").await.unwrap();
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[1], Message::Idle { id, .. } if id == "msg_1"));
        let paths: Vec<String> = seen.lock().unwrap().iter().map(|s| s.path.clone()).collect();
        assert_eq!(
            paths,
            vec!["/api/session/ses_1/message?order=asc", "/api/session/ses_1/message?cursor=c2"]
        );
    }

    #[tokio::test]
    async fn a_v1_web_page_on_api_info_is_no_v2_answer() {
        let (base, _seen) = fake_serve::serve(|_, _| Reply::html()).await;
        assert_eq!(OpenCodeClient::new(base, "pw").v2_info().await.unwrap(), None);
    }

    #[tokio::test]
    async fn the_event_stream_is_read_from_the_v2_path() {
        let (base, seen) = fake_serve::serve(|_, _| Reply::status(200)).await;
        OpenCodeClient::new(base, "pw").v2_events().await.unwrap();
        assert_eq!(seen.lock().unwrap()[0].path, "/api/event");
    }
}
