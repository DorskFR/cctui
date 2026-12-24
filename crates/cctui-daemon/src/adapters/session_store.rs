//! Sessions to re-attach after a daemon re-exec, one JSON file per adapter.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// What an adapter keeps of one session. The gateway credential is never part
/// of it: a restore re-pulls it.
pub trait StoredRecord: Clone + PartialEq + Serialize + DeserializeOwned {
    /// Names the adapter in the log.
    const ADAPTER: &'static str;
    /// File name under the daemon's config dir.
    const FILE: &'static str;
}

pub type Records<R> = BTreeMap<String, R>;

/// Every mutation snapshots and writes under the same lock, so two sessions
/// ending together can never land an older snapshot over a newer one.
#[derive(Debug)]
pub struct SessionStore<R> {
    path: Option<PathBuf>,
    records: Mutex<Records<R>>,
}

impl<R> Default for SessionStore<R> {
    fn default() -> Self {
        Self { path: None, records: Mutex::default() }
    }
}

impl<R: StoredRecord> SessionStore<R> {
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        let records = Mutex::new(load_from(&path));
        Self { path: Some(path), records }
    }

    /// The store behind the daemon-wide one. Unit tests get a pathless one so
    /// they never touch the developer's real state file.
    #[must_use]
    pub fn open_default() -> Arc<Self> {
        let path = dirs::config_dir().map(|d| d.join("cctui").join(R::FILE));
        Arc::new(match path {
            Some(path) if !cfg!(test) => Self::at(path),
            _ => Self::default(),
        })
    }

    #[must_use]
    pub fn snapshot(&self) -> Records<R> {
        self.lock().clone()
    }

    #[must_use]
    pub fn get(&self, local_id: &str) -> Option<R> {
        self.lock().get(local_id).cloned()
    }

    pub fn upsert(&self, local_id: &str, record: R) {
        self.mutate(|records| {
            if records.get(local_id) == Some(&record) {
                return false;
            }
            records.insert(local_id.to_owned(), record);
            true
        });
    }

    pub fn remove(&self, local_id: &str) {
        self.mutate(|records| records.remove(local_id).is_some());
    }

    fn lock(&self) -> MutexGuard<'_, Records<R>> {
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mutate(&self, change: impl FnOnce(&mut Records<R>) -> bool) {
        let mut records = self.lock();
        if !change(&mut records) {
            return;
        }
        let Some(path) = &self.path else { return };
        let Err(err) = save_to(path, &records) else { return };
        drop(records);
        let adapter = R::ADAPTER;
        tracing::warn!(%err, path = %path.display(), "{adapter}: session registry persist failed");
    }
}

fn save_to<R: Serialize>(path: &Path, records: &Records<R>) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(records).map_err(std::io::Error::other)?;
    cctui_proto::util::write_private(path, &json)?;
    // The rename is only durable once the directory entry is.
    #[cfg(unix)]
    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// A missing file is an empty registry. A corrupt one is set aside, not
/// silently overwritten by the next save, so its sessions can still be found.
#[must_use]
pub fn load_from<R: StoredRecord>(path: &Path) -> Records<R> {
    let adapter = R::ADAPTER;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Records::new(),
        Err(err) => {
            tracing::warn!(%err, path = %path.display(), "{adapter}: session registry unreadable");
            return Records::new();
        }
    };
    match serde_json::from_str(&text) {
        Ok(records) => records,
        Err(err) => {
            let aside = path.with_extension("json.corrupt");
            tracing::warn!(
                %err,
                path = %path.display(),
                aside = %aside.display(),
                "{adapter}: session registry corrupt, starting empty"
            );
            let _ = std::fs::rename(path, &aside);
            Records::new()
        }
    }
}
