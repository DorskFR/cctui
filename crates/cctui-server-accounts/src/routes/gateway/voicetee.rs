//! Live-voice text read off model responses: a claude-code background
//! session's transcript carries only finished blocks.

use axum::body::Bytes;
use futures_util::stream::BoxStream;
use futures_util::{Stream, StreamExt};
use serde_json::Value;

use super::toolguard::{SseEvent, event_end};
use cctui_crypto::redact::{UserLiterals, collect_user_literals};
use cctui_server_kernel::bus::{Bus, SoFar, VoiceEvent};

const MAX_USER_TEXT: usize = 16 * 1024;
/// How claude-code opens the instructions of a forked helper. They follow its
/// parent's whole conversation, beside a tool result.
const FORK: &str = "<fork-boilerplate>";

#[cfg(test)]
use crate::gateway::proxy::teeable_request;

#[must_use]
pub fn watched_session(bus: &Bus, session_id: Option<String>) -> Option<String> {
    session_id.filter(|s| bus.voice_watched(s))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceTee {
    session_id: String,
    request_id: String,
    user_text: String,
    literals: Vec<String>,
}

impl VoiceTee {
    pub fn from_request(session_id: String, body: &Value) -> Option<Self> {
        let streamed = body.get("stream").and_then(Value::as_bool) == Some(true);
        let tools = body.get("tools").and_then(Value::as_array).is_some_and(|t| !t.is_empty());
        if !(streamed && tools) {
            return None;
        }
        let user_text = latest_user_text(body)?;
        let request_id = uuid::Uuid::new_v4().simple().to_string();
        let mut hidden = UserLiterals::new();
        collect_user_literals(&body["messages"], &mut hidden);
        Some(Self { session_id, request_id, user_text, literals: hidden.values().to_vec() })
    }
}

enum UserContent {
    ToolResults,
    Text(String),
}

fn user_content(content: Option<&Value>) -> UserContent {
    match content {
        Some(Value::String(s)) => UserContent::Text(s.clone()),
        Some(Value::Array(blocks)) => {
            let is = |b: &Value, kind: &str| b.get("type").and_then(Value::as_str) == Some(kind);
            let texts: Vec<&str> = blocks
                .iter()
                .filter(|b| is(b, "text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect();
            if blocks.iter().any(|b| is(b, "tool_result")) {
                let fork = texts.iter().find(|t| t.is_empty() && t.starts_with(FORK));
                return fork.map_or(UserContent::ToolResults, |t| UserContent::Text((*t).into()));
            }
            UserContent::Text(texts.join("\n"))
        }
        _ => UserContent::Text(String::new()),
    }
}

/// The latest user message without a tool result, so every call of one agent
/// loop names the same prompt. A long one keeps its tail, past the reminders.
pub fn latest_user_text(body: &Value) -> Option<String> {
    let messages = body.get("messages")?.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    let mut found = false;
    for m in messages.iter().rev() {
        let content = (m.get("role").and_then(Value::as_str) == Some("user"))
            .then(|| user_content(m.get("content")));
        match content {
            Some(UserContent::Text(text)) => {
                found = true;
                parts.push(text);
            }
            _ if found => break,
            _ => {}
        }
    }
    parts.reverse();
    let joined = parts.join("\n");
    let text = tail(joined.trim(), MAX_USER_TEXT);
    (!text.is_empty()).then(|| text.to_owned())
}

fn tail(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

#[derive(Default)]
pub struct TextTee {
    pending: Vec<u8>,
    /// The text block under way.
    open: Option<u64>,
}

impl TextTee {
    /// Each piece of text with its block's index; an empty one is the block's end.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<(u64, String)> {
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = event_end(&self.pending) {
            let raw: Vec<u8> = self.pending.drain(..end).collect();
            let names = |word: &[u8]| raw.windows(word.len()).any(|w| w == word);
            if names(b"\"text_delta\"") {
                if let Some(delta) = text_delta(&SseEvent::parse(raw)) {
                    self.open = Some(delta.0);
                    out.push(delta);
                }
            } else if let Some(index) = self.open
                && names(b"\"content_block_stop\"")
                && stops(&SseEvent::parse(raw), index)
            {
                self.open = None;
                out.push((index, String::new()));
            }
        }
        out
    }
}

fn stops(ev: &SseEvent, index: u64) -> bool {
    ev.json().is_some_and(|v| {
        v.get("type").and_then(Value::as_str) == Some("content_block_stop")
            && v.get("index").and_then(Value::as_u64) == Some(index)
    })
}

fn text_delta(ev: &SseEvent) -> Option<(u64, String)> {
    let v = ev.json()?;
    if v.get("type").and_then(Value::as_str) != Some("content_block_delta") {
        return None;
    }
    let delta = v.get("delta")?;
    if delta.get("type").and_then(Value::as_str) != Some("text_delta") {
        return None;
    }
    let text = delta.get("text").and_then(Value::as_str).filter(|t| !t.is_empty())?;
    Some((v.get("index")?.as_u64()?, text.to_owned()))
}

pub fn tee_stream<S, E>(
    inner: S,
    bus: Bus,
    tee: VoiceTee,
) -> impl Stream<Item = Result<Bytes, E>> + Send + 'static
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Send + 'static,
{
    let mut told = Told::new(bus, tee);
    let mut reader = TextTee::default();
    inner.map(move |chunk| {
        if let Ok(bytes) = &chunk {
            told.newcomers();
            for (index, delta) in reader.push(bytes) {
                told.text(index, delta);
            }
        }
        chunk
    })
}

/// Who has heard what of one answer. Nothing is published while nobody reads.
struct Told {
    bus: Bus,
    tee: VoiceTee,
    /// The readers that know this answer.
    know: Vec<uuid::Uuid>,
    /// The open block and its text so far.
    open: Option<(String, String)>,
}

impl Told {
    fn new(bus: Bus, tee: VoiceTee) -> Self {
        let know = bus.voice_watchers(&tee.session_id);
        if !know.is_empty() {
            let VoiceTee { session_id, request_id, user_text, literals } = tee.clone();
            bus.publish_voice(VoiceEvent::Request { session_id, request_id, user_text, literals });
        }
        Self { bus, tee, know, open: None }
    }

    /// Tell a reader that came in the middle what it missed.
    fn newcomers(&mut self) {
        let now = self.bus.voice_watchers(&self.tee.session_id);
        for watcher in now.iter().filter(|w| !self.know.contains(w)) {
            let VoiceTee { session_id, request_id, user_text, literals } = self.tee.clone();
            self.bus.publish_voice(VoiceEvent::SoFar(Box::new(SoFar {
                watcher: *watcher,
                session_id,
                request_id,
                user_text,
                literals,
                open: self.open.clone(),
            })));
        }
        self.know = now;
    }

    fn text(&mut self, index: u64, delta: String) {
        let (session_id, item_id) =
            (self.tee.session_id.clone(), format!("gw:{}:{index}", self.tee.request_id));
        let over = delta.is_empty();
        if over {
            self.open = None;
        } else {
            let (open, said) = self.open.get_or_insert_with(|| (item_id.clone(), String::new()));
            if *open != item_id {
                (*open, *said) = (item_id.clone(), String::new());
            }
            said.push_str(&delta);
        }
        if self.know.is_empty() {
            return;
        }
        self.bus.publish_voice(if over {
            VoiceEvent::DeltaEnd { session_id, item_id }
        } else {
            VoiceEvent::Delta { session_id, item_id, delta }
        });
    }
}

#[must_use]
pub fn maybe_tee<E: Send + 'static>(
    stream: BoxStream<'static, Result<Bytes, E>>,
    bus: &Bus,
    tee: Option<VoiceTee>,
    readable_sse: bool,
) -> BoxStream<'static, Result<Bytes, E>> {
    match tee.filter(|_| readable_sse) {
        Some(tee) => tee_stream(stream, bus.clone(), tee).boxed(),
        None => stream,
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(v: &Value) -> String {
        format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap())
    }

    fn fixture() -> Vec<u8> {
        let events = [
            json!({"type":"message_start","message":{"id":"msg_1","role":"assistant","content":[]}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"x"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            json!({"type":"ping"}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hello, "}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"wörld."}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t","name":"Bash","input":{}}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"text_delta\":"}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"1}"}}),
            json!({"type":"content_block_stop","index":2}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}),
            json!({"type":"message_stop"}),
        ];
        events.iter().map(ev).collect::<String>().into_bytes()
    }

    fn bus() -> Bus {
        Bus::new(Box::new(cctui_server_kernel::bus::NoopTransport))
    }

    fn tee() -> VoiceTee {
        VoiceTee {
            session_id: "s".into(),
            request_id: "r1".into(),
            user_text: "go".into(),
            literals: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_teed_stream_forwards_bytes_unchanged_and_publishes_its_text() {
        let bus = bus();
        reads(&bus, uuid::Uuid::new_v4());
        let mut rx = bus.subscribe_voice();
        let body = fixture();
        let chunks: Vec<Result<Bytes, ()>> =
            body.chunks(5).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
        let out: Vec<Result<Bytes, ()>> =
            tee_stream(futures_util::stream::iter(chunks), bus.clone(), tee()).collect().await;
        let forwarded: Vec<u8> = out.into_iter().flat_map(|c| c.unwrap().to_vec()).collect();
        assert_eq!(forwarded, body);
        let request = VoiceEvent::Request {
            session_id: "s".into(),
            request_id: "r1".into(),
            user_text: "go".into(),
            literals: Vec::new(),
        };
        assert_eq!(rx.try_recv().unwrap(), request);
        let delta = |d: &str| VoiceEvent::Delta {
            session_id: "s".into(),
            item_id: "gw:r1:1".into(),
            delta: d.into(),
        };
        assert_eq!(rx.try_recv().unwrap(), delta("Hello, "));
        assert_eq!(rx.try_recv().unwrap(), delta("wörld."));
        let end = VoiceEvent::DeltaEnd { session_id: "s".into(), item_id: "gw:r1:1".into() };
        assert_eq!(rx.try_recv().unwrap(), end);
        assert!(rx.try_recv().is_err());
    }

    fn reads(bus: &Bus, watcher: uuid::Uuid) {
        let (session_id, on, lingers) = ("s".into(), true, false);
        let watch = VoiceEvent::Watch { session_id, watcher, on, lingers };
        bus.deliver_local(cctui_server_kernel::bus::BusEvent::Voice(watch));
    }

    #[tokio::test]
    async fn who_comes_in_the_middle_hears_what_was_said_of_the_open_block() {
        let bus = bus();
        let mut rx = bus.subscribe_voice();
        let body = String::from_utf8(fixture()).unwrap();
        let events: Vec<Result<Bytes, ()>> =
            body.split_inclusive("\n\n").map(|e| Ok(e.to_owned().into())).collect();
        let chunks = futures_util::stream::iter(events);
        let mut teed = std::pin::pin!(tee_stream(chunks, bus.clone(), tee()));
        // The first eight end with "Hello, ".
        for _ in 0..8 {
            teed.next().await;
        }
        assert!(rx.try_recv().is_err(), "nobody reads, nothing is published");
        let [first, second] = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()];
        reads(&bus, first);
        rx.try_recv().unwrap();
        let so_far = |watcher, open: Option<&str>| {
            VoiceEvent::SoFar(Box::new(SoFar {
                watcher,
                session_id: "s".into(),
                request_id: "r1".into(),
                user_text: "go".into(),
                literals: Vec::new(),
                open: open.map(|text| ("gw:r1:1".into(), text.into())),
            }))
        };
        teed.next().await;
        assert_eq!(rx.try_recv().unwrap(), so_far(first, Some("Hello, ")));
        let delta = "wörld.".into();
        let more = VoiceEvent::Delta { session_id: "s".into(), item_id: "gw:r1:1".into(), delta };
        assert_eq!(rx.try_recv().unwrap(), more);
        teed.next().await;
        assert!(matches!(rx.try_recv().unwrap(), VoiceEvent::DeltaEnd { .. }));
        reads(&bus, second);
        rx.try_recv().unwrap();
        while teed.next().await.is_some() {}
        assert_eq!(rx.try_recv().unwrap(), so_far(second, None), "the finished block is no news");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn an_unwatched_session_is_not_teed() {
        let bus = bus();
        let mut rx = bus.subscribe_voice();
        assert_eq!(watched_session(&bus, Some("s".into())), None);
        assert_eq!(watched_session(&bus, None), None);
        let body = Bytes::from(fixture());
        let inner = futures_util::stream::iter(vec![Ok::<_, ()>(body.clone())]).boxed();
        let out: Vec<Result<Bytes, ()>> = maybe_tee(inner, &bus, None, true).collect().await;
        assert_eq!(out, vec![Ok(body.clone())]);
        let inner = futures_util::stream::iter(vec![Ok::<_, ()>(body)]).boxed();
        let _: Vec<Result<Bytes, ()>> = maybe_tee(inner, &bus, Some(tee()), false).collect().await;
        assert!(rx.try_recv().is_err(), "nothing published");

        bus.deliver_local(cctui_server_kernel::bus::BusEvent::Voice(VoiceEvent::Watch {
            session_id: "s".into(),
            watcher: uuid::Uuid::new_v4(),
            on: true,
            lingers: false,
        }));
        assert_eq!(watched_session(&bus, Some("s".into())).as_deref(), Some("s"));
    }

    #[test]
    fn only_streamed_agent_calls_with_tools_are_teed() {
        let msgs = json!([{"role":"user","content":"hi"}]);
        let tools = json!([{"name":"Bash"}]);
        let req = |body: &Value| VoiceTee::from_request("s".into(), body);
        assert!(req(&json!({"stream":true,"tools":tools,"messages":msgs})).is_some());
        assert!(req(&json!({"stream":false,"tools":tools,"messages":msgs})).is_none());
        let untooled = json!({"stream":true,"tools":[],"messages":msgs});
        assert!(req(&untooled).is_none(), "title generation has no tools");
        assert!(req(&json!({"stream":true,"messages":msgs})).is_none());
        let post = axum::http::Method::POST;
        assert!(teeable_request(&post, "/v1/messages"));
        assert!(!teeable_request(&post, "/v1/messages/count_tokens"));
        assert!(!teeable_request(&axum::http::Method::GET, "/v1/messages"));
    }
}
