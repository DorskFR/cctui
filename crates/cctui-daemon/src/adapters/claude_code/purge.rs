//! Deletes for good what one session left on this machine.
//!
//! Every path is built here from a root of this daemon and exactly the
//! session's id. Nothing is searched for, no link is followed and none is
//! tolerated below a root: whatever is not as expected keeps the session.

use std::fs::Metadata;
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cctui_proto::adapter::{PurgeKept, PurgeOutcome};

use super::control::DriverConfig;
use super::transcript;
use crate::adapter_runtime::PurgeOrder;

/// Lines the CLI adds around a conversation, also after its last turn. Any
/// other kind the server has not read keeps the session.
const NO_TURN: [&str; 18] = [
    "mode",
    "permission-mode",
    "last-prompt",
    "custom-title",
    "ai-title",
    "agent-name",
    "agent-setting",
    "atis-latch",
    "file-history-snapshot",
    "system",
    "cost-state",
    "tools-used",
    "api-request",
    "api-request-route",
    "api-request-shape",
    "api-request-blob",
    "call-started",
    "pr-link",
];

pub(super) struct Roots {
    projects: PathBuf,
    uploads: PathBuf,
    ledger: PathBuf,
}

impl Roots {
    pub(super) fn of(cfg: &DriverConfig) -> Self {
        Self {
            projects: cfg.projects_root.clone(),
            uploads: crate::adapters::uploads::staging_root().to_path_buf(),
            ledger: cfg.purge_ledger.clone(),
        }
    }
}

/// One line per deletion begun: `<id> <files> <bytes>`. Without it a repeat
/// could not tell a deleted transcript from one that is somewhere else.
pub(super) fn default_ledger() -> PathBuf {
    let base = if cfg!(test) { None } else { dirs::config_dir() };
    base.unwrap_or_else(std::env::temp_dir).join("cctui").join("purged")
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Look {
    There,
    /// Deleted already; the answer it had.
    Gone(PurgeOutcome),
}

struct Paths {
    transcript: PathBuf,
    folder: PathBuf,
    uploads: PathBuf,
}

/// What is there of a session.
#[derive(Default)]
struct Found {
    transcript: bool,
    folder: bool,
    uploads: bool,
    files: u64,
    bytes: u64,
    touched: Option<SystemTime>,
}

impl Found {
    fn add(&mut self, meta: &Metadata) -> Result<(), PurgeKept> {
        let modified = meta.modified().map_err(|_| PurgeKept::Failed)?;
        self.touched = self.touched.max(Some(modified));
        if !meta.is_dir() {
            self.files += 1;
            self.bytes += meta.len();
        }
        Ok(())
    }
}

/// `path`, unless it is a link. `None`: nothing there.
fn plain(path: &Path) -> Result<Option<Metadata>, PurgeKept> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(PurgeKept::Link),
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(PurgeKept::Failed),
    }
}

/// An id as the server mints them: nothing else may name a file.
fn is_session_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.hyphenated().to_string() == id)
}

fn paths(roots: &Roots, order: &PurgeOrder) -> Result<Paths, PurgeKept> {
    let id = order.local_id.as_str();
    let project = transcript::encode_cwd(&order.working_dir);
    let one_folder =
        project.len() > 1 && project.starts_with('-') && !project.contains(['/', '\0']);
    if !is_session_id(id) || !order.working_dir.starts_with('/') || !one_folder {
        return Err(PurgeKept::BadId);
    }
    let project = roots.projects.join(project);
    plain(&project)?;
    Ok(Paths {
        transcript: project.join(format!("{id}.jsonl")),
        folder: project.join(id),
        uploads: roots.uploads.join(id),
    })
}

/// Counts what is in the session's own folder.
fn count(dir: &Path, found: &mut Found) -> Result<(), PurgeKept> {
    for entry in std::fs::read_dir(dir).map_err(|_| PurgeKept::Failed)? {
        let path = entry.map_err(|_| PurgeKept::Failed)?.path();
        let Some(meta) = plain(&path)? else { continue };
        found.add(&meta)?;
        if meta.is_dir() {
            count(&path, found)?;
        }
    }
    Ok(())
}

fn find_dir(dir: &Path, found: &mut Found) -> Result<bool, PurgeKept> {
    let Some(meta) = plain(dir)? else { return Ok(false) };
    if !meta.is_dir() {
        return Err(PurgeKept::Failed);
    }
    found.add(&meta)?;
    count(dir, found)?;
    Ok(true)
}

fn find(paths: &Paths) -> Result<Found, PurgeKept> {
    let mut found = Found::default();
    if let Some(meta) = plain(&paths.transcript)? {
        if !meta.is_file() {
            return Err(PurgeKept::Failed);
        }
        found.add(&meta)?;
        found.transcript = true;
    }
    found.folder = find_dir(&paths.folder, &mut found)?;
    found.uploads = find_dir(&paths.uploads, &mut found)?;
    Ok(found)
}

/// Whether the transcript goes on behind what the server has of it.
fn unread(path: &Path, seen: u64) -> std::io::Result<bool> {
    let mut file = std::fs::File::open(path)?;
    if file.metadata()?.len() < seen {
        return Ok(true);
    }
    file.seek(SeekFrom::Start(seen))?;
    let mut rest = Vec::new();
    file.read_to_end(&mut rest)?;
    let known = |line: &[u8]| {
        serde_json::from_slice::<serde_json::Value>(line).is_ok_and(|line| {
            line.get("type")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|t| NO_TURN.contains(&t))
        })
    };
    Ok(rest.split(|b| *b == b'\n').any(|line| !line.trim_ascii().is_empty() && !known(line)))
}

fn recorded(ledger: &Path, id: &str) -> Option<(u64, u64)> {
    let lines = std::fs::read_to_string(ledger).ok()?;
    lines.lines().find_map(|line| {
        let mut words = line.split(' ');
        let (name, files, bytes) = (words.next()?, words.next()?, words.next()?);
        (name == id).then_some((files.parse().ok()?, bytes.parse().ok()?))
    })
}

fn record(ledger: &Path, id: &str, found: &Found) -> std::io::Result<()> {
    if let Some(dir) = ledger.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(ledger)?;
    writeln!(file, "{id} {} {}", found.files, found.bytes)?;
    file.sync_all()
}

/// Whether the session may go, looking only.
pub(super) fn look(roots: &Roots, order: &PurgeOrder, now: SystemTime) -> Result<Look, PurgeKept> {
    let paths = paths(roots, order)?;
    let found = find(&paths)?;
    let before = recorded(&roots.ledger, &order.local_id);
    if !found.transcript && !found.folder && !found.uploads {
        let (files, bytes) = before.ok_or(PurgeKept::NotFound)?;
        return Ok(Look::Gone(PurgeOutcome::Done { files, bytes }));
    }
    if !found.transcript && before.is_none() {
        return Err(PurgeKept::NotFound);
    }
    let idle =
        found.touched.map_or(Duration::ZERO, |at| now.duration_since(at).unwrap_or_default());
    if idle < order.quiet {
        return Err(PurgeKept::Busy);
    }
    if found.transcript
        && unread(&paths.transcript, order.seen_bytes).map_err(|_| PurgeKept::Failed)?
    {
        return Err(PurgeKept::Unread);
    }
    Ok(Look::There)
}

/// Whether the job at `short`, if there is one, is of exactly this conversation.
pub(super) fn own_job(jobs_root: &Path, short: &str, id: &str) -> Result<(), PurgeKept> {
    let Some(state) = plain(&jobs_root.join(short))?
        .and_then(|_| super::state::StateJson::read(jobs_root, short))
    else {
        return Ok(());
    };
    if state.session_id.is_some_and(|other| other != id) {
        return Err(PurgeKept::ForeignJob);
    }
    if state.resume_session_id.is_some_and(|other| other != id) {
        return Err(PurgeKept::OtherId);
    }
    Ok(())
}

/// Deletes what [`look`] let go, the transcript last: while it is there, a
/// deletion that was cut short is begun again.
pub(super) fn delete(roots: &Roots, order: &PurgeOrder) -> PurgeOutcome {
    let gone = || -> Result<(u64, u64), PurgeKept> {
        let paths = paths(roots, order)?;
        let found = find(&paths)?;
        let before = recorded(&roots.ledger, &order.local_id);
        if before.is_none() {
            record(&roots.ledger, &order.local_id, &found).map_err(|_| PurgeKept::Failed)?;
        }
        let failed = |err: std::io::Error| {
            tracing::warn!(local_id = %order.local_id, %err, "purge: a file could not be deleted");
            PurgeKept::Failed
        };
        if found.uploads {
            std::fs::remove_dir_all(&paths.uploads).map_err(failed)?;
        }
        if found.folder {
            std::fs::remove_dir_all(&paths.folder).map_err(failed)?;
        }
        if found.transcript {
            std::fs::remove_file(&paths.transcript).map_err(failed)?;
        }
        let left = find(&paths)?;
        if left.transcript || left.folder || left.uploads {
            return Err(PurgeKept::Failed);
        }
        Ok(before.unwrap_or((found.files, found.bytes)))
    };
    match gone() {
        Ok((files, bytes)) => PurgeOutcome::Done { files, bytes },
        Err(why) => PurgeOutcome::Kept { why },
    }
}

#[cfg(test)]
mod tests;
