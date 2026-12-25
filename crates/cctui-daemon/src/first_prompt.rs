//! Tells the server which sessions were launched with a first prompt. One that
//! was, and then stays silent, may wait at a question no adapter recognises;
//! one launched without a prompt is silent by right.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use cctui_proto::adapter::{AdapterCommand, AdapterEvent};
use serde_json::{Value, json};

const METADATA_KEY: &str = "first_prompt";

/// Launch keys, oldest first. They stay after the first announcement: one lost
/// with the connection is sent again.
static LAUNCHED: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
const MAX_LAUNCHED: usize = 256;

fn launched() -> MutexGuard<'static, VecDeque<String>> {
    LAUNCHED.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn note_command(command: &AdapterCommand) {
    let AdapterCommand::Spawn { spec, session_id: Some(key), .. } = command else { return };
    if spec.prompt.as_deref().is_none_or(|p| p.trim().is_empty()) {
        return;
    }
    let mut keys = launched();
    if keys.len() >= MAX_LAUNCHED {
        keys.pop_front();
    }
    keys.push_back(key.to_string());
}

/// Claude Code registers under its launch key, the other harnesses name it as
/// `spawn_key`.
#[must_use]
pub fn mark(mut event: AdapterEvent) -> AdapterEvent {
    if let AdapterEvent::SessionStarted { local_id, meta } = &mut event {
        let key = meta.extra.get("spawn_key").and_then(Value::as_str).unwrap_or(local_id.as_str());
        let prompted = launched().iter().any(|k| k == key);
        if prompted {
            if meta.extra.is_null() {
                meta.extra = json!({});
            }
            if let Some(extra) = meta.extra.as_object_mut() {
                extra.insert(METADATA_KEY.to_owned(), Value::Bool(true));
            }
        }
    }
    event
}

#[cfg(test)]
mod tests {
    use cctui_crypto::redact::compile;
    use cctui_proto::adapter::SessionMeta;
    use uuid::Uuid;

    use super::*;
    use crate::supervisor::scrub_event;

    fn launch(prompt: Option<&str>) -> String {
        let key = Uuid::new_v4();
        let command: AdapterCommand = serde_json::from_value(json!({
            "kind": "spawn",
            "spec": { "adapter_id": "claude-code", "working_dir": "/w", "prompt": prompt },
            "session_id": key,
        }))
        .unwrap();
        note_command(&command);
        key.to_string()
    }

    /// The metadata as it leaves for the server.
    fn announced(local_id: &str, extra: Value) -> Value {
        let meta = SessionMeta { extra, ..SessionMeta::default() };
        let event = AdapterEvent::SessionStarted { local_id: local_id.to_owned(), meta };
        match scrub_event(event, &compile(false, &[], b"")) {
            AdapterEvent::SessionStarted { meta, .. } => meta.extra,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_launch_with_a_prompt_is_marked_each_time_it_is_announced() {
        let key = launch(Some("fix the login bug"));
        for _ in 0..2 {
            let extra = announced(&key, json!({ "relation": "root" }));
            assert_eq!(extra, json!({ "relation": "root", "first_prompt": true }));
        }
        assert_eq!(announced(&key, Value::Null), json!({ "first_prompt": true }));
    }

    #[test]
    fn a_harness_with_ids_of_its_own_is_found_by_its_spawn_key() {
        let key = launch(Some("go"));
        let extra = announced("thread-1", json!({ "spawn_key": key }));
        assert_eq!(extra["first_prompt"], true);
    }

    #[test]
    fn a_launch_without_a_prompt_and_an_adopted_session_are_not_marked() {
        for key in [launch(None), launch(Some("  \n")), "found-on-the-machine".to_owned()] {
            assert_eq!(announced(&key, json!({})), json!({}));
            assert_eq!(announced(&key, Value::Null), Value::Null);
        }
    }
}
