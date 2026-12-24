//! Sessions to re-attach after a daemon re-exec. The gateway credential is
//! never stored: a restore re-pulls it.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use cctui_proto::adapter::PermissionMode;
use serde::{Deserialize, Serialize};

use crate::adapters::session_store::{self, StoredRecord};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub key: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_local_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account_bound: bool,
    pub started_at_ms: u64,
}

impl StoredRecord for Record {
    const ADAPTER: &'static str = "opencode";
    const FILE: &'static str = "opencode-sessions.json";
}

pub type Records = session_store::Records<Record>;
pub type SessionStore = session_store::SessionStore<Record>;

/// The daemon-wide store.
#[must_use]
pub fn global() -> Arc<SessionStore> {
    static STORE: LazyLock<Arc<SessionStore>> = LazyLock::new(SessionStore::open_default);
    Arc::clone(&STORE)
}

#[cfg(test)]
pub(super) fn load_from(path: &std::path::Path) -> Records {
    session_store::load_from(path)
}

/// Group records by launch key: each key gets its own `opencode serve`, and a
/// fork lives on its parent's server.
#[must_use]
pub fn by_key(records: Records) -> BTreeMap<String, Vec<(String, Record)>> {
    let mut groups: BTreeMap<String, Vec<(String, Record)>> = BTreeMap::new();
    for (local_id, record) in records {
        groups.entry(record.key.clone()).or_default().push((local_id, record));
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(key: &str, parent: Option<&str>) -> Record {
        Record {
            key: key.to_owned(),
            cwd: "/repo".to_owned(),
            agent: Some("cctui-builder".to_owned()),
            model: Some("fireworks-ai/kimi".to_owned()),
            permission_mode: Some(PermissionMode::Yolo),
            parent_local_id: parent.map(str::to_owned),
            account_bound: true,
            started_at_ms: 1_784_143_530_428,
        }
    }

    #[test]
    fn a_saved_registry_reloads_identically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("opencode-sessions.json");
        let store = SessionStore::at(path.clone());
        store.upsert("ses_a", record("k1", None));
        store.upsert("ses_b", record("k1", Some("ses_a")));

        let back = SessionStore::at(path.clone()).snapshot();
        assert_eq!(back.len(), 2);
        assert_eq!(back["ses_a"], record("k1", None));
        assert_eq!(back["ses_b"].parent_local_id.as_deref(), Some("ses_a"));
        assert_eq!(back["ses_a"].permission_mode, Some(PermissionMode::Yolo));
        assert_eq!(back["ses_a"].started_at_ms, 1_784_143_530_428);
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec!["opencode-sessions.json".to_owned()], "no temp file left");
    }

    #[test]
    fn an_ended_session_is_removed_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode-sessions.json");
        let store = SessionStore::at(path.clone());
        store.upsert("ses_a", record("k1", None));
        store.upsert("ses_b", record("k2", None));
        store.remove("ses_a");

        let back = load_from(&path);
        assert!(!back.contains_key("ses_a"), "a stale record would be resurrected on restart");
        assert!(back.contains_key("ses_b"));
    }

    #[test]
    fn a_corrupt_file_starts_empty_and_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode-sessions.json");
        std::fs::write(&path, "{not json").unwrap();

        let store = SessionStore::at(path.clone());
        assert!(store.snapshot().is_empty());
        assert_eq!(
            std::fs::read_to_string(path.with_extension("json.corrupt")).unwrap(),
            "{not json",
            "the unreadable registry must survive for inspection"
        );
        store.upsert("ses_a", record("k1", None));
        assert!(load_from(&path).contains_key("ses_a"));
    }

    #[test]
    fn a_missing_file_is_an_empty_registry() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_from(&dir.path().join("missing.json")).is_empty());
    }

    #[test]
    fn a_pathless_store_keeps_records_in_memory_only() {
        let store = SessionStore::default();
        store.upsert("ses_a", record("k1", None));
        assert_eq!(store.snapshot().len(), 1);
    }

    #[test]
    fn records_are_grouped_by_launch_key() {
        let mut records = Records::new();
        records.insert("ses_a".to_owned(), record("k1", None));
        records.insert("ses_b".to_owned(), record("k1", Some("ses_a")));
        records.insert("ses_c".to_owned(), record("k2", None));
        let groups = by_key(records);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups["k1"].len(), 2);
        assert_eq!(groups["k2"][0].0, "ses_c");
    }
}
