//! Small JSON state files. Best-effort: an unreadable one counts as empty.

use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

pub(crate) fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Replace `path` in one step, so a reader never sees half a file.
pub(crate) fn replace(path: &Path, json: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(tmp, path)
}

/// Write `value` in place; `what` names it in the warning of a failed write.
pub(crate) fn flush<T: Serialize>(path: &Path, value: &T, what: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_vec_pretty(value) {
        Ok(bytes) => {
            if let Err(err) = std::fs::write(path, bytes) {
                tracing::warn!(%err, ?path, "failed to persist {what}");
            }
        }
        Err(err) => tracing::warn!(%err, "failed to serialise {what}"),
    }
}
