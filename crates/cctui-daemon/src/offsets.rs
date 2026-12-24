//! Persistent (key → byte offset) store shared by the transcript tailers.
//! Best-effort: load/write failures degrade to a one-time replay, which the
//! server dedupes by content hash — never an error.

use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Default)]
pub struct OffsetStore {
    path: Option<PathBuf>,
    map: HashMap<String, u64>,
}

impl OffsetStore {
    #[must_use]
    pub fn open(path: Option<PathBuf>) -> Self {
        let map = path.as_deref().map(crate::jsonfile::load).unwrap_or_default();
        Self { path, map }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> u64 {
        self.map.get(key).copied().unwrap_or(0)
    }

    pub fn set(&mut self, key: String, offset: u64) {
        self.map.insert(key, offset);
    }

    /// Returns true if anything was removed.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        let before = self.map.len();
        self.map.retain(|k, _| keep(k));
        self.map.len() != before
    }

    pub fn flush(&self) {
        if let Some(path) = &self.path {
            crate::jsonfile::flush(path, &self.map, "offsets");
        }
    }
}
