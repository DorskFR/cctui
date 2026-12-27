//! Compiled-in adapter registry.

pub mod acp;
pub mod agent_mcp;
pub mod claude_code;
pub mod codex;
#[cfg(test)]
mod conformance_tests;
pub mod degenerate;
mod diagnose;
pub mod gateway_env;
pub mod opencode;
pub mod payloads;
mod process_group;
pub(crate) mod pty_watch;
pub mod ring_view;
pub mod session_store;
pub mod traffic_rings;
pub mod turn_end;
pub mod uploads;
pub mod version_gate;

use std::time::{SystemTime, UNIX_EPOCH};

use cctui_proto::adapter::{AdapterEvent, EndReason, PermissionMode};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::adapter_runtime::AdapterFactory;

/// Send an event the server is waiting on (a command result, a session end).
///
/// A failure means the supervisor is gone, so it can only be logged — but a
/// silent drop leaves the server's waiter to time out with no trace here.
pub async fn emit(events: &mpsc::Sender<AdapterEvent>, event: AdapterEvent) {
    if let Err(err) = events.send(event).await {
        tracing::warn!(event = ?err.0, "adapter event dropped: the supervisor is gone");
    }
}

/// Answer `command_id`, when the command carried one: failed with `error`, or done.
pub async fn command_result(
    events: &mpsc::Sender<AdapterEvent>,
    command_id: Option<Uuid>,
    error: Option<String>,
) {
    if let Some(command_id) = command_id {
        emit(events, AdapterEvent::CommandResult { command_id, ok: error.is_none(), error }).await;
    }
}

pub async fn session_ended(
    events: &mpsc::Sender<AdapterEvent>,
    local_id: impl Into<String>,
    reason: EndReason,
) {
    emit(events, AdapterEvent::SessionEnded { local_id: local_id.into(), reason }).await;
}

/// A timeline payload that belongs to no composer turn.
#[must_use]
pub fn message(local_id: &str, payload: serde_json::Value) -> AdapterEvent {
    AdapterEvent::Message { local_id: local_id.to_owned(), payload, turn_id: None }
}

/// What one [`AdapterEvent::Status`] sets; a field left out keeps the value the
/// server has.
#[derive(Debug, Default)]
pub struct StatusFields {
    pub tempo: Option<String>,
    pub state: Option<String>,
    pub detail: Option<String>,
    pub activity: Option<String>,
    pub name: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    pub chosen_mode: Option<PermissionMode>,
}

impl StatusFields {
    #[must_use]
    pub fn event(self, local_id: impl Into<String>) -> AdapterEvent {
        AdapterEvent::Status {
            local_id: local_id.into(),
            tempo: self.tempo,
            state: self.state,
            detail: self.detail,
            activity: self.activity,
            name: self.name,
            intent: None,
            model: self.model,
            effort: self.effort,
            permission_mode: self.permission_mode,
            chosen_mode: self.chosen_mode,
            children: Vec::new(),
        }
    }
}

/// The `started_at_ms` an adapter stamps into `SessionMeta::extra` as it starts
/// a session, so a later re-announcement cannot re-date it to the present.
#[must_use]
pub fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis()))
        .unwrap_or(0)
}

/// The clock the diagnose report and the traffic rings stamp with.
#[must_use]
pub fn now_unix_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// A turn another agent sent through cctui (direct, room or cctuiverse). It must
/// never answer, decline or dismiss a form the human has open.
#[must_use]
pub fn is_peer_envelope(text: &str) -> bool {
    let trimmed = text.trim_start();
    let head = trimmed.get(..32).unwrap_or(trimmed).to_ascii_lowercase();
    ["<cctui-peer-message", "<cross-session-message", "<cctui-room", "<cctuiverse-"]
        .iter()
        .any(|t| head.starts_with(t))
}

#[must_use]
pub fn registry() -> Vec<Box<dyn AdapterFactory>> {
    let mut factories: Vec<Box<dyn AdapterFactory>> = vec![
        Box::new(claude_code::ClaudeCodeFactory),
        Box::new(codex::CodexFactory),
        Box::new(opencode::OpenCodeFactory),
    ];
    factories.extend(acp::factories());
    factories
}

#[cfg(test)]
mod peer_envelope_tests {
    use super::is_peer_envelope;

    #[test]
    fn peer_envelopes_are_recognised_and_human_text_is_not() {
        for t in [
            "<cctui-peer-message from=\"s1\" from-name=\"a\">\nhi\n</cctui-peer-message>",
            "<cross-session-message from=\"s1\" from-name=\"a\">\nhi\n</cross-session-message>",
            "  <CCTUI-ROOM name=\"ops\" from=\"a\">\nhi\n</cctui-room>",
            "<cctuiverse-linked peer=\"bob\" id=\"remote:x\">\n…\n</cctuiverse-linked>",
        ] {
            assert!(is_peer_envelope(t), "{t}");
        }
        for t in ["yes", "option 2", "see <cross-session-message> below", "", "<cctuiverse"] {
            assert!(!is_peer_envelope(t), "{t}");
        }
    }
}
