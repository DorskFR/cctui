//! ACP `session/update` JSON → [`AdapterEvent`] payloads, in both dialects.
//!
//! Payloads carry the canonical client shape (`type`/`content`) and the
//! claude-daemon shape (`role`/`text`) at once, see `adapters/payloads.rs`, so the server passes them through and needs no `acp` arm.
//!
//! The input is the wire JSON of one update (`{"sessionUpdate": "…", …}`),
//! not an SDK type: the SDK stays inside `connection.rs`, and a normalizer
//! test is a JSON literal.

use std::collections::HashMap;

use cctui_proto::adapter::{AdapterEvent, PermissionMode};
use serde_json::{Value, json};

use super::modes::ModeTable;
use super::protocol::TurnUsage;
use crate::adapters::degenerate::elide;
use crate::adapters::payloads::{
    TOOL_OUTPUT_CAP, reasoning_payload, text_payload, tool_result_payload,
};
use crate::adapters::{StatusFields, message};

/// What one update turned into, before it is addressed to a session.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    Message(Value),
    ToolUse(Value),
    /// The agent switched mode; `posture` is the cctui reading when known.
    Mode {
        agent_mode: String,
        posture: Option<PermissionMode>,
    },
    /// The agent renamed the session.
    Title(String),
    /// Cumulative context usage; `cost_usd` only when the agent priced it.
    Usage {
        used: u64,
        size: u64,
        cost_usd: Option<f64>,
    },
    /// The config options changed (model, effort, mode, …).
    ConfigOptions(Vec<Value>),
}

#[derive(Debug, Default)]
struct Chunk {
    message_id: Option<String>,
    text: String,
}

#[derive(Debug, Default)]
struct ToolState {
    name: String,
    title: Option<String>,
    output: String,
    call_emitted: bool,
    result_emitted: bool,
}

impl ToolState {
    /// An update carries only what changed since the one before it; `content`
    /// replaces the earlier one, also with nothing. Held until the result.
    fn learn(&mut self, update: &Value) {
        if self.result_emitted {
            return;
        }
        if let Some(title) = update.get("title").and_then(Value::as_str) {
            self.title = Some(title.to_owned());
        }
        let output = tool_output(update);
        if !output.is_empty() || update.get("content").is_some_and(Value::is_array) {
            self.output = output.chars().take(TOOL_OUTPUT_CAP).collect();
        }
    }
}

/// Per-session streaming state.
///
/// Open message/thought chunks and the tool calls seen so far. A chunk is
/// emitted as one row when its `messageId` changes, when a non-chunk update
/// arrives, or at [`Self::flush`].
#[derive(Debug, Default)]
pub struct Coalescer {
    message: Option<Chunk>,
    thought: Option<Chunk>,
    user: Option<Chunk>,
    tools: HashMap<String, ToolState>,
    /// How many rows each message with an id has given.
    pieces: HashMap<(Slot, String), u32>,
    /// Counts updates, for the ids of plans.
    seq: u64,
}

impl Coalescer {
    /// Map one update. Returns in emission order.
    pub fn update(&mut self, update: &Value) -> Vec<Out> {
        self.seq += 1;
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "agent_message_chunk" => self.chunk(Slot::Message, update),
            "agent_thought_chunk" => self.chunk(Slot::Thought, update),
            "user_message_chunk" => self.chunk(Slot::User, update),
            "tool_call" => {
                let mut out = self.flush();
                out.extend(self.tool_call(update));
                out
            }
            "tool_call_update" => {
                let mut out = self.flush();
                out.extend(self.tool_call_update(update));
                out
            }
            "plan" => {
                let mut out = self.flush();
                out.extend(plan(update, self.seq));
                out
            }
            "current_mode_update" => {
                let agent_mode =
                    update.get("currentModeId").and_then(Value::as_str).unwrap_or_default();
                vec![Out::Mode { agent_mode: agent_mode.to_owned(), posture: None }]
            }
            "session_info_update" => update
                .get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.trim().is_empty())
                .map(|t| vec![Out::Title(t.to_owned())])
                .unwrap_or_default(),
            "usage_update" => vec![Out::Usage {
                used: update.get("used").and_then(Value::as_u64).unwrap_or_default(),
                size: update.get("size").and_then(Value::as_u64).unwrap_or_default(),
                cost_usd: update.get("cost").and_then(cost_usd),
            }],
            "config_option_update" => vec![Out::ConfigOptions(
                update.get("configOptions").and_then(Value::as_array).cloned().unwrap_or_default(),
            )],
            _ => Vec::new(),
        }
    }

    /// Emit whatever is still streaming. Call at turn end.
    pub fn flush(&mut self) -> Vec<Out> {
        let mut out = Vec::new();
        for slot in [Slot::User, Slot::Thought, Slot::Message] {
            out.extend(self.close(slot));
        }
        out
    }

    /// The server stores equal rows once, so a row that is no replay of an
    /// earlier one has to differ from it: by a message id of its own, or by
    /// which piece of its message it is.
    fn close(&mut self, slot: Slot) -> Vec<Out> {
        let Some(mut chunk) = self.slot(slot).take() else { return Vec::new() };
        let Some(id) = chunk.message_id.clone() else {
            let side = if slot == Slot::User { "user" } else { "agent" };
            chunk.message_id = Some(format!("acp-{side}-{}", uuid::Uuid::new_v4()));
            return emit_chunk(slot, &chunk, 1);
        };
        let piece = self.pieces.entry((slot, id)).or_default();
        *piece += 1;
        emit_chunk(slot, &chunk, *piece)
    }

    const fn slot(&mut self, slot: Slot) -> &mut Option<Chunk> {
        match slot {
            Slot::Message => &mut self.message,
            Slot::Thought => &mut self.thought,
            Slot::User => &mut self.user,
        }
    }

    fn chunk(&mut self, slot: Slot, update: &Value) -> Vec<Out> {
        let Some(text) = update.pointer("/content/text").and_then(Value::as_str) else {
            return Vec::new();
        };
        if text.is_empty() {
            return Vec::new();
        }
        let message_id = update.get("messageId").and_then(Value::as_str).map(str::to_owned);
        let mut out = Vec::new();
        for other in [Slot::User, Slot::Thought, Slot::Message] {
            if other != slot {
                out.extend(self.close(other));
            }
        }
        if let Some(current) = self.slot(slot).as_ref()
            && current.message_id != message_id
        {
            out.extend(self.close(slot));
        }
        let chunk =
            self.slot(slot).get_or_insert_with(|| Chunk { message_id, text: String::new() });
        chunk.text.push_str(text);
        out
    }

    fn tool_call(&mut self, update: &Value) -> Vec<Out> {
        let id = tool_id(update);
        let name = tool_name(update);
        let state = self.tools.entry(id.clone()).or_default();
        state.name.clone_from(&name);
        state.learn(update);
        let mut out = Vec::new();
        if !state.call_emitted && (!awaits_input(update) || is_final(update)) {
            state.call_emitted = true;
            out.push(Out::ToolUse(tool_call_payload(&name, state.title.as_deref(), update, &id)));
        }
        out.extend(self.result_if_final(&id, update));
        out
    }

    fn tool_call_update(&mut self, update: &Value) -> Vec<Out> {
        let id = tool_id(update);
        let mut out = Vec::new();
        let known = self.tools.contains_key(&id);
        let state = self.tools.entry(id.clone()).or_default();
        state.learn(update);
        if !state.call_emitted && (!known || has_input(update) || is_final(update)) {
            if !known || state.name.is_empty() {
                state.name = tool_name(update);
            }
            state.call_emitted = true;
            out.push(Out::ToolUse(tool_call_payload(
                &state.name,
                state.title.as_deref(),
                update,
                &id,
            )));
        }
        out.extend(self.result_if_final(&id, update));
        out
    }

    fn result_if_final(&mut self, id: &str, update: &Value) -> Vec<Out> {
        let status = update.get("status").and_then(Value::as_str).unwrap_or_default();
        let error = match status {
            "completed" => false,
            "failed" => true,
            _ => return Vec::new(),
        };
        let Some(state) = self.tools.get_mut(id) else { return Vec::new() };
        if state.result_emitted {
            return Vec::new();
        }
        state.result_emitted = true;
        state.title = None;
        let output = std::mem::take(&mut state.output);
        vec![Out::ToolUse(tool_result_payload(&output, error, id))]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Slot {
    Message,
    Thought,
    User,
}

/// Clients tell the live copy of a row from its stored one by `message_id`,
/// and a `line_id` reaches only the stored copy: an agent row must have none.
fn emit_chunk(slot: Slot, chunk: &Chunk, piece: u32) -> Vec<Out> {
    let text = chunk.text.as_str();
    if text.trim().is_empty() {
        return Vec::new();
    }
    let message_id = chunk.message_id.as_deref();
    let mut payload = match slot {
        Slot::Message => text_payload("assistant", text, message_id, ""),
        Slot::Thought => reasoning_payload(text, message_id),
        Slot::User => {
            let id = message_id.unwrap_or_default();
            let line_id = if piece > 1 { format!("{id}:{piece}") } else { id.to_owned() };
            return vec![user_message(text, &line_id)];
        }
    };
    if piece > 1 {
        payload["piece"] = json!(piece);
    }
    let elided = (slot == Slot::Message).then(|| elide(text)).flatten();
    let notice = elided.map(|e| Out::Message(e.notice_payload(message_id)));
    std::iter::once(Out::Message(payload)).chain(notice).collect()
}

pub(super) fn user_message(text: &str, line_id: &str) -> Out {
    Out::Message(text_payload("user", text, None, line_id))
}

/// Some agents announce a call with `rawInput: {}` and fill it in later.
fn awaits_input(update: &Value) -> bool {
    update.get("rawInput").and_then(Value::as_object).is_some_and(serde_json::Map::is_empty)
}

fn has_input(update: &Value) -> bool {
    match update.get("rawInput") {
        None | Some(Value::Null) => false,
        Some(Value::Object(m)) => !m.is_empty(),
        Some(_) => true,
    }
}

fn is_final(update: &Value) -> bool {
    matches!(update.get("status").and_then(Value::as_str), Some("completed" | "failed"))
}

fn tool_id(update: &Value) -> String {
    update.get("toolCallId").and_then(Value::as_str).unwrap_or("tool").to_owned()
}

/// `name` when the agent sends one, else `kind`, else the title.
fn tool_name(update: &Value) -> String {
    update
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .or_else(|| update.get("kind").and_then(Value::as_str).filter(|k| *k != "other"))
        .or_else(|| update.get("title").and_then(Value::as_str))
        .unwrap_or("tool")
        .to_owned()
}

fn tool_call_payload(name: &str, title: Option<&str>, update: &Value, call_id: &str) -> Value {
    let input = match update.get("rawInput") {
        Some(raw) if !raw.is_null() => raw.clone(),
        _ => {
            let mut input = serde_json::Map::new();
            if let Some(title) = title {
                input.insert("title".to_owned(), Value::String(title.to_owned()));
            }
            if let Some(kind) = update.get("kind").and_then(Value::as_str) {
                input.insert("kind".to_owned(), Value::String(kind.to_owned()));
            }
            Value::Object(input)
        }
    };
    json!({
        "type": "tool_call",
        "tool": name,
        "input": input,
        "id": call_id,
        "tool_use_id": call_id,
        "title": title,
    })
}

/// The result text: content blocks first, then a diff summary, then the raw
/// output dumped as JSON.
fn tool_output(update: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for block in update.get("content").and_then(Value::as_array).into_iter().flatten() {
        match block.get("type").and_then(Value::as_str) {
            Some("content") => {
                if let Some(text) = block.pointer("/content/text").and_then(Value::as_str) {
                    parts.push(text.to_owned());
                }
            }
            Some("diff") => {
                let path = block.get("path").and_then(Value::as_str).unwrap_or("?");
                let new_text = block.get("newText").and_then(Value::as_str).unwrap_or_default();
                parts.push(format!("diff {path} ({} line(s))", new_text.lines().count()));
            }
            Some("terminal") => {
                if let Some(id) = block.get("terminalId").and_then(Value::as_str) {
                    parts.push(format!("terminal {id}"));
                }
            }
            _ => {}
        }
    }
    if parts.is_empty()
        && let Some(raw) = update.get("rawOutput").filter(|v| !v.is_null())
    {
        parts.push(match raw {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
    }
    parts.join("\n")
}

/// The agent plan as the `update_plan` tool call every client already
/// renders for codex and claude: `{step, status}` per entry.
fn plan(update: &Value, seq: u64) -> Option<Out> {
    let entries = update.get("entries").and_then(Value::as_array)?;
    let steps: Vec<Value> = entries
        .iter()
        .map(|e| {
            json!({
                "step": e.get("content").and_then(Value::as_str).unwrap_or_default(),
                "status": e.get("status").and_then(Value::as_str).unwrap_or("pending"),
                "priority": e.get("priority").and_then(Value::as_str),
            })
        })
        .collect();
    let id = format!("acp-plan-{seq}");
    Some(Out::ToolUse(json!({
        "type": "tool_call",
        "tool": "update_plan",
        "input": { "plan": steps },
        "id": id,
        "tool_use_id": id,
    })))
}

fn cost_usd(cost: &Value) -> Option<f64> {
    let currency = cost.get("currency").and_then(Value::as_str).unwrap_or("USD");
    if !currency.eq_ignore_ascii_case("usd") {
        return None;
    }
    cost.get("amount").and_then(Value::as_f64)
}

/// Read a `current_mode_update` back into a cctui posture through the row's
/// table.
#[must_use]
pub fn posture(table: &ModeTable, agent_mode: &str) -> Option<PermissionMode> {
    table.posture_of(agent_mode)
}

/// `session/request_permission` → the prompt the clients render. The request
/// id is the tool call id, which is what the agent correlates on too.
#[must_use]
pub fn permission_request(
    local_id: &str,
    request_id: &str,
    tool_call: &Value,
    options: &[super::protocol::PermissionOption],
) -> AdapterEvent {
    AdapterEvent::PermissionRequest {
        local_id: local_id.to_owned(),
        request_id: request_id.to_owned(),
        tool: tool_name(tool_call),
        input: match tool_call.get("rawInput") {
            Some(raw) if !raw.is_null() => raw.clone(),
            _ => json!({ "title": tool_call.get("title").and_then(Value::as_str) }),
        },
        options: options
            .iter()
            .map(|o| cctui_proto::adapter::PermissionChoice {
                option_id: o.id.clone(),
                name: o.name.clone(),
                kind: o.kind.clone(),
            })
            .collect(),
    }
}

/// The `stopReason` line shown when a turn ended for a reason other than the
/// model finishing.
#[must_use]
pub fn stop_detail(stop_reason: &str) -> Option<String> {
    match stop_reason {
        "end_turn" => None,
        "cancelled" => Some("turn interrupted".to_owned()),
        "max_tokens" => Some("turn stopped: token limit reached".to_owned()),
        "max_turn_requests" => Some("turn stopped: request limit reached".to_owned()),
        "refusal" => Some("turn stopped: the model refused".to_owned()),
        other => Some(format!("turn stopped: {other}")),
    }
}

/// Address pure outputs to a session.
#[must_use]
pub fn address(local_id: &str, out: Out) -> Option<AdapterEvent> {
    match out {
        Out::Message(payload) => Some(message(local_id, payload)),
        Out::ToolUse(payload) => {
            Some(AdapterEvent::ToolUse { local_id: local_id.to_owned(), payload })
        }
        Out::Mode { agent_mode, posture } => {
            let detail = Some(format!("mode: {agent_mode}"));
            let fields =
                StatusFields { detail, permission_mode: posture, ..StatusFields::default() };
            Some(fields.event(local_id))
        }
        Out::Title(name) => {
            Some(StatusFields { name: Some(name), ..StatusFields::default() }.event(local_id))
        }
        Out::Usage { .. } | Out::ConfigOptions(_) => None,
    }
}

/// One turn's token counts. ACP carries no per-turn price, so no cost.
#[must_use]
pub fn token_usage(local_id: &str, message_id: String, usage: &TurnUsage) -> AdapterEvent {
    AdapterEvent::TokenUsage {
        local_id: local_id.to_owned(),
        message_id,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cached_read_tokens,
        cache_creation_tokens: usage.cached_write_tokens,
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_quota_meta_yields_token_usage_without_cost() {
        let meta = json!({
            "quota": {
                "token_count": { "input_tokens": 1200, "output_tokens": 80 },
                "model_usage": [{ "model": "gemini-2.5-pro", "token_count": { "input_tokens": 1200, "output_tokens": 80 } }],
            }
        });
        let from_response = super::super::protocol::parse_prompt(
            &json!({ "stopReason": "end_turn", "_meta": meta }),
        )
        .usage
        .expect("a quota-only response still carries tokens");
        let (input_tokens, output_tokens) =
            super::super::protocol::quota_tokens(&meta).expect("notification _meta");
        let from_notification = TurnUsage { input_tokens, output_tokens, ..TurnUsage::default() };
        assert_eq!(from_response, from_notification);

        let event = token_usage("s1", "s1-turn-1".to_owned(), &from_response);
        let AdapterEvent::TokenUsage { input_tokens, output_tokens, cache_read_tokens, .. } =
            &event
        else {
            panic!("expected TokenUsage, got {event:?}")
        };
        assert_eq!((*input_tokens, *output_tokens, *cache_read_tokens), (1200, 80, 0));
        let wire = serde_json::to_value(&event).unwrap();
        assert!(!wire.to_string().contains("cost"), "quota tokens must not carry a price: {wire}");

        let mut c = Coalescer::default();
        let update = json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "hi" }, "_meta": meta });
        assert!(c.update(&update).iter().all(|o| !matches!(o, Out::Usage { .. })));
    }

    fn chunk(kind: &str, text: &str, message_id: Option<&str>) -> Value {
        json!({
            "sessionUpdate": kind,
            "content": { "type": "text", "text": text },
            "messageId": message_id,
        })
    }

    #[test]
    fn message_chunks_coalesce_by_message_id_into_one_dual_dialect_row() {
        let mut c = Coalescer::default();
        assert!(c.update(&chunk("agent_message_chunk", "Hel", Some("m1"))).is_empty());
        assert!(c.update(&chunk("agent_message_chunk", "lo", Some("m1"))).is_empty());
        let out = c.update(&chunk("agent_message_chunk", "Next", Some("m2")));
        assert_eq!(out.len(), 1);
        let Out::Message(p) = &out[0] else { panic!("{out:?}") };
        assert_eq!(p["type"], "text");
        assert_eq!(p["content"], "Hello");
        assert_eq!(p["role"], "assistant");
        assert_eq!(p["text"], "Hello");
        assert_eq!(p["message_id"], "m1");
        let tail = c.flush();
        assert_eq!(tail.len(), 1);
        let Out::Message(p) = &tail[0] else { panic!("{tail:?}") };
        assert_eq!(p["content"], "Next");
        assert!(c.flush().is_empty());
    }

    #[test]
    fn chunks_without_a_message_id_coalesce_until_something_else_arrives() {
        let mut c = Coalescer::default();
        c.update(&chunk("agent_message_chunk", "a", None));
        c.update(&chunk("agent_message_chunk", "b", None));
        let out = c.update(&json!({
            "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "ls", "kind": "execute"
        }));
        assert_eq!(out.len(), 2, "{out:?}");
        let Out::Message(p) = &out[0] else { panic!("{out:?}") };
        assert_eq!(p["content"], "ab");
        assert!(p["message_id"].as_str().unwrap().starts_with("acp-agent-"));
        let Out::ToolUse(t) = &out[1] else { panic!("{out:?}") };
        assert_eq!(t["type"], "tool_call");
    }

    #[test]
    fn thought_chunks_become_assistant_thinking() {
        let mut c = Coalescer::default();
        c.update(&chunk("agent_thought_chunk", "hmm", Some("m1")));
        let out = c.flush();
        let Out::Message(p) = &out[0] else { panic!("{out:?}") };
        assert_eq!(p["role"], "assistant_thinking");
        assert_eq!(p["content"], "hmm");
    }

    #[test]
    fn user_chunks_are_prefixed_in_the_canonical_field_only() {
        let mut c = Coalescer::default();
        c.update(&chunk("user_message_chunk", "do it", None));
        let out = c.flush();
        let Out::Message(p) = &out[0] else { panic!("{out:?}") };
        assert_eq!(p["content"], "▷ User: do it");
        assert_eq!(p["text"], "do it");
        assert_eq!(p["role"], "user");
        assert!(p["line_id"].as_str().unwrap().starts_with("acp-user-"));
    }

    #[test]
    fn a_looping_tag_message_is_elided_and_flagged_degraded() {
        let mut c = Coalescer::default();
        c.update(&chunk("agent_message_chunk", "Fixed it.\n", Some("m1")));
        for _ in 0..200 {
            c.update(&chunk("agent_message_chunk", "</invoke>\n", Some("m1")));
        }
        let out = c.flush();
        let [Out::Message(row), Out::Message(notice)] = out.as_slice() else {
            panic!("expected the elided row and a notice: {out:?}");
        };
        assert_eq!(row["text"], "Fixed it.\n\n… 200 repeated lines elided");
        assert_eq!(row["degraded"], true);
        assert_eq!(notice["meta"], true);
        assert_eq!(notice["degraded"], true);
        assert_eq!(notice["message_id"], "m1");
    }

    #[test]
    fn a_normal_message_with_a_few_tags_is_untouched() {
        let text = "Wrap it in <function_calls>:\n<invoke name=\"x\">\n</invoke>\ndone";
        let mut c = Coalescer::default();
        c.update(&chunk("agent_message_chunk", text, Some("m1")));
        let out = c.flush();
        let [Out::Message(row)] = out.as_slice() else { panic!("one row: {out:?}") };
        assert_eq!(row["text"], text);
        assert!(row.get("degraded").is_none());
    }

    #[test]
    fn blank_chunks_emit_nothing() {
        let mut c = Coalescer::default();
        c.update(&chunk("agent_message_chunk", "  \n", Some("m1")));
        assert!(c.flush().is_empty());
    }

    #[test]
    fn a_tool_call_then_its_completion_yield_call_and_result_once() {
        let mut c = Coalescer::default();
        let call = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "title": "Read a.rs",
            "name": "read_file",
            "kind": "read",
            "status": "pending",
            "rawInput": { "path": "a.rs" },
        });
        let out = c.update(&call);
        assert_eq!(out.len(), 1);
        let Out::ToolUse(t) = &out[0] else { panic!("{out:?}") };
        assert_eq!(t["tool"], "read_file");
        assert_eq!(t["input"]["path"], "a.rs");
        assert_eq!(t["tool_use_id"], "call_1");
        assert_eq!(t["id"], "call_1");
        assert_eq!(t["title"], "Read a.rs");

        let running = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "in_progress"
        });
        assert!(c.update(&running).is_empty());

        let done = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_1",
            "status": "completed",
            "content": [{ "type": "content", "content": { "type": "text", "text": "fn main() {}" } }],
        });
        let out = c.update(&done);
        assert_eq!(out.len(), 1);
        let Out::ToolUse(r) = &out[0] else { panic!("{out:?}") };
        assert_eq!(r["type"], "tool_result");
        assert_eq!(r["output_summary"], "fn main() {}");
        assert_eq!(r["content"], "fn main() {}");
        assert_eq!(r["kind"], "tool_result");
        assert_eq!(r["is_error"], false);
        assert_eq!(r["tool_use_id"], "call_1");
        assert!(c.update(&done).is_empty(), "a repeated completion is not a second result");
    }

    fn tool(o: &Out) -> &Value {
        let Out::ToolUse(v) = o else { panic!("{o:?}") };
        v
    }

    #[test]
    fn a_call_announced_with_empty_input_waits_for_the_update_that_carries_it() {
        let mut c = Coalescer::default();
        let call = json!({
            "sessionUpdate": "tool_call", "toolCallId": "call_1", "title": "read",
            "kind": "read", "status": "pending", "rawInput": {},
        });
        assert!(c.update(&call).is_empty());
        let running = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "title": "secret.txt",
            "kind": "read", "status": "in_progress", "rawInput": { "filePath": "/w/secret.txt" },
        });
        let out = c.update(&running);
        assert_eq!(out.len(), 1);
        let Out::ToolUse(t) = &out[0] else { panic!("{out:?}") };
        assert_eq!(t["tool"], "read");
        assert_eq!(t["input"]["filePath"], "/w/secret.txt");
        let done = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "completed",
            "rawInput": { "filePath": "/w/secret.txt" },
        });
        let out = c.update(&done);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(tool(&out[0])["type"], "tool_result");
    }

    #[test]
    fn a_call_that_never_gets_input_is_still_emitted_before_its_result() {
        let mut c = Coalescer::default();
        c.update(&json!({
            "sessionUpdate": "tool_call", "toolCallId": "c", "title": "ls", "status": "pending",
            "rawInput": {},
        }));
        let out = c.update(&json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "completed",
        }));
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(tool(&out[0])["type"], "tool_call");
        assert_eq!(tool(&out[0])["tool"], "ls");
        assert_eq!(tool(&out[1])["type"], "tool_result");
    }

    #[test]
    fn a_failed_update_without_a_prior_call_synthesizes_the_call() {
        let mut c = Coalescer::default();
        let out = c.update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_9",
            "kind": "execute",
            "status": "failed",
            "rawOutput": { "exit": 1, "stderr": "denied" },
        }));
        assert_eq!(out.len(), 2, "{out:?}");
        let Out::ToolUse(call) = &out[0] else { panic!("{out:?}") };
        assert_eq!(call["tool"], "execute");
        let Out::ToolUse(res) = &out[1] else { panic!("{out:?}") };
        assert_eq!(res["is_error"], true);
        assert!(res["output_summary"].as_str().unwrap().contains("denied"));
    }

    #[test]
    fn unknown_input_is_dumped_from_the_title_and_kind() {
        let mut c = Coalescer::default();
        let out = c.update(&json!({
            "sessionUpdate": "tool_call", "toolCallId": "t", "title": "Search", "kind": "search"
        }));
        let Out::ToolUse(t) = &out[0] else { panic!("{out:?}") };
        assert_eq!(t["tool"], "search");
        assert_eq!(t["input"]["title"], "Search");
    }

    #[test]
    fn a_diff_result_is_summarised_and_output_is_capped() {
        let mut c = Coalescer::default();
        c.update(&json!({ "sessionUpdate": "tool_call", "toolCallId": "d", "title": "Edit" }));
        let out = c.update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "d",
            "status": "completed",
            "content": [{ "type": "diff", "path": "/w/a.rs", "oldText": "a", "newText": "b\nc" }],
        }));
        let Out::ToolUse(r) = &out[0] else { panic!("{out:?}") };
        assert_eq!(r["output_summary"], "diff /w/a.rs (2 line(s))");

        c.update(&json!({ "sessionUpdate": "tool_call", "toolCallId": "big", "title": "Run" }));
        let out = c.update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "big",
            "status": "completed",
            "rawOutput": "x".repeat(TOOL_OUTPUT_CAP + 10),
        }));
        let Out::ToolUse(r) = &out[0] else { panic!("{out:?}") };
        assert_eq!(r["output_summary"].as_str().unwrap().len(), TOOL_OUTPUT_CAP);
    }

    #[test]
    fn a_plan_is_the_update_plan_tool_call_with_step_and_status() {
        let mut c = Coalescer::default();
        let out = c.update(&json!({
            "sessionUpdate": "plan",
            "entries": [
                { "content": "Read the code", "priority": "high", "status": "completed" },
                { "content": "Write the fix", "priority": "medium", "status": "in_progress" },
            ],
        }));
        assert_eq!(out.len(), 1);
        let Out::ToolUse(t) = &out[0] else { panic!("{out:?}") };
        assert_eq!(t["tool"], "update_plan");
        assert_eq!(t["input"]["plan"][0]["step"], "Read the code");
        assert_eq!(t["input"]["plan"][0]["status"], "completed");
        assert_eq!(t["input"]["plan"][1]["status"], "in_progress");
        assert!(t["tool_use_id"].as_str().unwrap().starts_with("acp-plan-"));
    }

    #[test]
    fn a_plan_flushes_the_open_message_first() {
        let mut c = Coalescer::default();
        c.update(&chunk("agent_message_chunk", "Plan:", Some("m1")));
        let out = c.update(&json!({ "sessionUpdate": "plan", "entries": [] }));
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], Out::Message(_)));
        assert!(matches!(&out[1], Out::ToolUse(_)));
    }

    #[test]
    fn mode_title_usage_and_config_updates_map_to_their_outputs() {
        let mut c = Coalescer::default();
        assert_eq!(
            c.update(&json!({ "sessionUpdate": "current_mode_update", "currentModeId": "yolo" })),
            [Out::Mode { agent_mode: "yolo".to_owned(), posture: None }]
        );
        assert_eq!(
            c.update(&json!({ "sessionUpdate": "session_info_update", "title": "Fix the bug" })),
            [Out::Title("Fix the bug".to_owned())]
        );
        assert!(
            c.update(&json!({ "sessionUpdate": "session_info_update", "title": " " })).is_empty()
        );
        assert_eq!(
            c.update(&json!({
                "sessionUpdate": "usage_update", "used": 1200, "size": 200_000,
                "cost": { "amount": 0.0042, "currency": "USD" }
            })),
            [Out::Usage { used: 1200, size: 200_000, cost_usd: Some(0.0042) }]
        );
        assert_eq!(
            c.update(&json!({
                "sessionUpdate": "usage_update", "used": 1, "size": 2,
                "cost": { "amount": 3.0, "currency": "EUR" }
            })),
            [Out::Usage { used: 1, size: 2, cost_usd: None }]
        );
        let out = c.update(&json!({
            "sessionUpdate": "config_option_update",
            "configOptions": [{ "id": "model", "category": "model" }],
        }));
        assert!(matches!(&out[0], Out::ConfigOptions(v) if v.len() == 1));
        assert!(c.update(&json!({ "sessionUpdate": "available_commands_update" })).is_empty());
    }

    #[test]
    fn a_mode_update_is_read_back_through_the_row_table() {
        use super::super::modes::GEMINI_STYLE;
        assert_eq!(posture(&GEMINI_STYLE, "autoEdit"), Some(PermissionMode::Auto));
        assert_eq!(posture(&GEMINI_STYLE, "mystery"), None);
        let evt = address(
            "s1",
            Out::Mode { agent_mode: "autoEdit".to_owned(), posture: Some(PermissionMode::Auto) },
        )
        .unwrap();
        let AdapterEvent::Status { detail, permission_mode, .. } = evt else { panic!() };
        assert_eq!(detail.as_deref(), Some("mode: autoEdit"));
        assert_eq!(permission_mode, Some(PermissionMode::Auto));
    }

    #[test]
    fn a_permission_request_names_the_tool_and_carries_its_input() {
        let evt = permission_request(
            "s1",
            "call_3",
            &json!({ "toolCallId": "call_3", "title": "Run `rm -rf dist`", "kind": "execute",
                     "rawInput": { "command": "rm -rf dist" } }),
            &[super::super::protocol::PermissionOption {
                id: "a1".into(),
                name: "Always".into(),
                kind: "allow_always".into(),
            }],
        );
        let AdapterEvent::PermissionRequest { local_id, request_id, tool, input, options } = evt
        else {
            panic!()
        };
        assert_eq!(options[0].option_id, "a1");
        assert_eq!(options[0].name, "Always");
        assert_eq!(options[0].kind, "allow_always");
        assert_eq!(local_id, "s1");
        assert_eq!(request_id, "call_3");
        assert_eq!(tool, "execute");
        assert_eq!(input["command"], "rm -rf dist");
    }

    #[test]
    fn stop_reasons_other_than_end_turn_get_a_detail_line() {
        assert_eq!(stop_detail("end_turn"), None);
        assert_eq!(stop_detail("cancelled").as_deref(), Some("turn interrupted"));
        assert!(stop_detail("refusal").unwrap().contains("refused"));
        assert!(stop_detail("weird").unwrap().contains("weird"));
    }

    #[test]
    fn usage_and_config_outputs_are_not_wire_events() {
        assert!(address("s1", Out::Usage { used: 1, size: 2, cost_usd: None }).is_none());
        assert!(address("s1", Out::ConfigOptions(vec![])).is_none());
        let evt = address("s1", Out::Title("t".to_owned())).unwrap();
        assert!(matches!(evt, AdapterEvent::Status { name: Some(n), .. } if n == "t"));
    }
}
