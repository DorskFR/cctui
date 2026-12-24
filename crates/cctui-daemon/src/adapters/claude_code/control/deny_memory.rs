//! The user's own deny rules as the last launch pull had them, for a launch
//! while the server cannot be asked. The file is there only while there are
//! rules, so one that cannot be read still says that some exist.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::settings::config_root;

fn path() -> Option<PathBuf> {
    config_root().map(|root| root.join("deny-rules.json"))
}

fn write(path: &Path, rules: &[String]) -> std::io::Result<()> {
    if rules.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let bytes = serde_json::to_vec(rules)?;
    if std::fs::read(path).is_ok_and(|kept| kept == bytes) {
        return Ok(());
    }
    cctui_proto::util::write_private(path, &bytes)
}

pub(super) fn keep(rules: &[String]) {
    let Some(path) = path() else { return };
    if let Err(e) = write(&path, rules) {
        tracing::warn!(path = %path.display(), "the user's deny rules were not kept: {e}");
    }
}

/// Empty: no pull has brought any. `Err`: there are some, but not which.
pub(super) fn kept() -> anyhow::Result<Vec<String>> {
    let Some(path) = path() else { return Ok(Vec::new()) };
    match std::fs::read(&path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(Vec::new())
        }
        Err(e) => Err(e.into()),
    }
}
