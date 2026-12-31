//! Files a frame only names: fetched with the machine key and written to disk
//! while they arrive, before the command that needs them goes on.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use cctui_proto::adapter::{AdapterCommand, BlobRef, BootstrapFile, BootstrapUploads};
use cctui_proto::ws::DaemonFrameDown;

use crate::client::ServerClient;

/// Stays free on the disk whatever is sent here.
const RESERVE: u64 = 512 * 1024 * 1024;
const ATTEMPTS: u32 = 3;
const INCOMING: &str = ".incoming-";

/// Root of fetched files. `/tmp` is memory on many machines, and a few hundred
/// megabytes there are taken from what runs.
pub fn bulk_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let shared = super::staging_root();
        if !in_memory(shared) {
            return shared.to_path_buf();
        }
        dirs::cache_dir()
            .map(|dir| dir.join("cctui").join("uploads"))
            .filter(|root| super::usable_root(root))
            .unwrap_or_else(|| shared.to_path_buf())
    })
}

/// The path itself may not exist yet; what holds it does.
fn existing(path: &Path) -> &Path {
    path.ancestors().find(|p| p.exists()).unwrap_or(path)
}

#[cfg(target_os = "linux")]
fn in_memory(path: &Path) -> bool {
    const TMPFS_MAGIC: i128 = 0x0102_1994;
    rustix::fs::statfs(existing(path)).is_ok_and(|fs| i128::from(fs.f_type) == TMPFS_MAGIC)
}

#[cfg(not(target_os = "linux"))]
const fn in_memory(_: &Path) -> bool {
    false
}

fn free_bytes(path: &Path) -> Option<u64> {
    let fs = rustix::fs::statvfs(existing(path)).ok()?;
    Some(fs.f_bavail.saturating_mul(fs.f_frsize))
}

/// Where the content of `blob` waits until it is staged. Swept like the
/// directory of a session nobody knows.
pub fn incoming(blob: &BlobRef) -> Result<PathBuf> {
    let plain = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    anyhow::ensure!(plain(&blob.session) && plain(&blob.hash), "unsafe name of a stored file");
    Ok(bulk_root().join(format!("{INCOMING}{}", blob.session)).join(&blob.hash))
}

fn is_here(blob: &BlobRef) -> bool {
    incoming(blob)
        .and_then(|path| Ok(std::fs::metadata(path)?))
        .is_ok_and(|meta| meta.is_file() && meta.len() == blob.size)
}

/// The contents `frame` names that are not on this machine yet, each once.
#[must_use]
pub fn missing(frame: &DaemonFrameDown) -> Vec<BlobRef> {
    let of = |uploads: &[BootstrapFile]| {
        let mut out: Vec<BlobRef> = Vec::new();
        for blob in uploads.iter().filter_map(|u| u.blob.as_ref()) {
            if !out.iter().any(|b| b.hash == blob.hash) && !is_here(blob) {
                out.push(blob.clone());
            }
        }
        out
    };
    match frame {
        DaemonFrameDown::StageFiles { uploads, .. } => of(uploads),
        DaemonFrameDown::Command { command, .. } => match command.as_ref() {
            AdapterCommand::Spawn { spec, .. } if !spec.bootstrap.is_null() => {
                serde_json::from_value::<BootstrapUploads>(spec.bootstrap.clone())
                    .map(|b| of(&b.uploads))
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

const fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

fn check_room(needed: u64, free: Option<u64>) -> Result<()> {
    let Some(free) = free else { return Ok(()) };
    anyhow::ensure!(
        needed.saturating_add(RESERVE) <= free,
        "no room on this machine's disk: the files need {} MB, {} MB are free and {} MB of them \
         stay free",
        mb(needed),
        free / 1024 / 1024,
        mb(RESERVE),
    );
    Ok(())
}

/// Brings all of `blobs` here, or says why not and leaves nothing behind.
pub async fn fetch(client: &ServerClient, machine_key: &str, blobs: &[BlobRef]) -> Result<()> {
    let fetched = fetch_all(client, machine_key, blobs).await;
    if fetched.is_err() {
        for path in blobs.iter().filter_map(|blob| incoming(blob).ok()) {
            let _ = std::fs::remove_file(&path);
            if let Some(dir) = path.parent() {
                let _ = std::fs::remove_dir(dir);
            }
        }
    }
    fetched
}

/// Removes what a daemon that ended in the middle of a file left. Only before
/// the first connection: nothing is being fetched then.
pub fn clear_incoming() {
    let Ok(entries) = std::fs::read_dir(bulk_root()) else { return };
    for entry in entries.flatten() {
        let left = entry.file_name().to_string_lossy().starts_with(INCOMING);
        if left && let Err(err) = std::fs::remove_dir_all(entry.path()) {
            tracing::warn!(%err, path = %entry.path().display(), "half fetched files stay");
        }
    }
}

async fn fetch_all(client: &ServerClient, machine_key: &str, blobs: &[BlobRef]) -> Result<()> {
    check_room(blobs.iter().map(|b| b.size).sum(), free_bytes(bulk_root()))?;
    for blob in blobs {
        let path = incoming(blob)?;
        let dir = path.parent().context("a stored file without a directory")?;
        super::create_private_dir(dir)?;
        let part = dir.join(format!("{}.{}.part", blob.hash, uuid::Uuid::new_v4().simple()));
        let fetched = with_attempts(client, machine_key, blob, &part).await;
        let kept = fetched.and_then(|()| Ok(std::fs::rename(&part, &path)?));
        if let Err(err) = kept {
            let _ = std::fs::remove_file(&part);
            return Err(worded(err));
        }
    }
    Ok(())
}

fn worded(err: anyhow::Error) -> anyhow::Error {
    let full = err
        .chain()
        .filter_map(|e| e.downcast_ref::<std::io::Error>())
        .any(|e| e.kind() == std::io::ErrorKind::StorageFull);
    if full { anyhow::anyhow!("this machine's disk is full") } else { err }
}

async fn with_attempts(
    client: &ServerClient,
    machine_key: &str,
    blob: &BlobRef,
    part: &Path,
) -> Result<()> {
    let mut attempt = 1;
    loop {
        let err = match client.fetch_file(machine_key, blob, part).await {
            Ok(()) => return Ok(()),
            Err(err) => err,
        };
        let lasting = err.downcast_ref::<crate::client::FileRefused>().is_some()
            || err.downcast_ref::<std::io::Error>().is_some();
        if lasting || attempt >= ATTEMPTS {
            return Err(err.context("fetching an attached file from the server"));
        }
        tracing::warn!(%err, attempt, "attached file broke off; fetching it again");
        tokio::time::sleep(std::time::Duration::from_secs(u64::from(attempt) * 2)).await;
        attempt += 1;
    }
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
