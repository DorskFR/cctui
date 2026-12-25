//! Timeline payloads in both dialects at once: the canonical client shape
//! (`type`/`content`) and the claude-daemon shape (`role`/`text`).

use serde_json::{Value, json};

pub const TOOL_OUTPUT_CAP: usize = 4000;

/// The payload of a text part.
///
/// A user turn carries no id of its own, and the server dedupes on
/// `digest(payload)` — without the part id the same prose sent twice in one
/// session is silently dropped. The id comes from the part so a replay of the
/// same part still hashes identically.
#[must_use]
pub fn text_payload(role: &str, text: &str, message_id: Option<&str>, part_id: &str) -> Value {
    if role == "user" {
        return json!({
            "type": "text",
            "content": format!("▷ User: {text}"),
            "role": "user",
            "text": text,
            "meta": false,
            "line_id": part_id,
        });
    }
    if let Some(elided) = super::degenerate::elide(text) {
        return json!({
            "type": "text",
            "content": elided.text,
            "role": "assistant",
            "text": elided.text,
            "message_id": message_id,
            "degraded": true,
        });
    }
    json!({
        "type": "text",
        "content": text,
        "role": "assistant",
        "text": text,
        "message_id": message_id,
    })
}

#[must_use]
pub fn reasoning_payload(text: &str, message_id: Option<&str>) -> Value {
    json!({
        "type": "text",
        "content": text,
        "role": "assistant_thinking",
        "text": text,
        "message_id": message_id,
    })
}

#[must_use]
pub fn tool_call_payload(tool: &str, input: &Value, call_id: &str) -> Value {
    json!({ "type": "tool_call", "tool": tool, "input": input, "id": call_id, "tool_use_id": call_id })
}

#[must_use]
pub fn tool_result_payload(output: &str, error: bool, call_id: &str) -> Value {
    let capped: String = output.chars().take(TOOL_OUTPUT_CAP).collect();
    json!({
        "type": "tool_result",
        "output_summary": capped,
        "kind": "tool_result",
        "content": capped,
        "is_error": error,
        "error": error,
        "tool_use_id": call_id,
    })
}
