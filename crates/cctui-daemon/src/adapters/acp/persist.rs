//! ACP sessions to re-attach after a daemon re-exec, keyed by the agent's
//! `sessionId` (which is also the cctui local id). The gateway credential is
//! never stored: a restore re-pulls it.

use std::sync::{Arc, LazyLock};

use cctui_proto::adapter::PermissionMode;
use serde::{Deserialize, Serialize};

use crate::adapters::session_store::{self, StoredRecord};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub adapter: String,
    pub key: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_local_id: Option<String>,
    pub started_at_ms: u64,
    /// The launch declared the `CctuiAgent` relay, so a re-attach declares it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spawn_relay: bool,
}

impl StoredRecord for Record {
    const ADAPTER: &'static str = "acp";
    const FILE: &'static str = "acp-sessions.json";
}

pub type Records = session_store::Records<Record>;
pub type SessionStore = session_store::SessionStore<Record>;

impl SessionStore {
    #[must_use]
    pub fn for_adapter(&self, adapter: &str) -> Vec<(String, Record)> {
        self.snapshot().into_iter().filter(|(_, r)| r.adapter == adapter).collect()
    }
}

/// The daemon-wide store, shared by every agent row.
#[must_use]
pub fn global() -> Arc<SessionStore> {
    static STORE: LazyLock<Arc<SessionStore>> = LazyLock::new(SessionStore::open_default);
    Arc::clone(&STORE)
}

#[cfg(test)]
fn load_from(path: &std::path::Path) -> Records {
    session_store::load_from(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(adapter: &str) -> Record {
        Record {
            adapter: adapter.to_owned(),
            key: "spawn-key".to_owned(),
            cwd: "/repo".to_owned(),
            model: Some("gemini-2.5-pro".to_owned()),
            effort: Some("high".to_owned()),
            permission_mode: Some(PermissionMode::Auto),
            parent_local_id: Some("parent".to_owned()),
            started_at_ms: 1_784_143_530_428,
            spawn_relay: true,
        }
    }

    #[test]
    fn a_saved_registry_reloads_identically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("acp-sessions.json");
        let store = SessionStore::at(path.clone());
        store.upsert("s1", record("gemini"));
        store.upsert("s2", record("qwen"));
        let back = SessionStore::at(path.clone()).snapshot();
        assert_eq!(back.len(), 2);
        assert_eq!(back["s1"], record("gemini"));
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec!["acp-sessions.json".to_owned()], "no temp file left");
    }

    #[test]
    fn each_row_restores_only_its_own_sessions() {
        let store = SessionStore::default();
        store.upsert("s1", record("gemini"));
        store.upsert("s2", record("qwen"));
        let mine = store.for_adapter("gemini");
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].0, "s1");
    }

    #[test]
    fn an_ended_session_is_removed_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acp-sessions.json");
        let store = SessionStore::at(path.clone());
        store.upsert("s1", record("gemini"));
        store.upsert("s2", record("gemini"));
        store.remove("s1");
        let back = load_from(&path);
        assert!(!back.contains_key("s1"));
        assert!(back.contains_key("s2"));
    }

    #[test]
    fn a_record_without_optional_fields_restores() {
        let back: Records = serde_json::from_str(
            r#"{"s":{"adapter":"gemini","key":"","cwd":"/w","started_at_ms":7}}"#,
        )
        .unwrap();
        assert_eq!(back["s"].permission_mode, None);
        assert_eq!(back["s"].started_at_ms, 7);
    }

    #[test]
    fn a_corrupt_registry_is_set_aside_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acp-sessions.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(load_from(&path).is_empty());
        assert!(path.with_extension("json.corrupt").exists());
    }
}
