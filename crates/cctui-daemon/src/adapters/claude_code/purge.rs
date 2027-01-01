//! Deletes for good what one session left on this machine.
//!
//! Every path is built here from a root of this daemon and exactly the
//! session's id. Nothing is searched for, no link is followed and none is
//! tolerated below a root: whatever is not as expected keeps the session. Only
//! the task outputs hold links by design; there the link goes, not its target.
//!
//! The CLI's prompt history is one file of all sessions, written to at any
//! time. Its lines of this session lose their words where they stand.

use std::fs::Metadata;
use std::io::{BufRead as _, ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::{FileExt as _, MetadataExt as _};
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

/// Folders of the CLI's own with one entry per session, named by its id.
const BY_ID: [&str; 3] = ["file-history", "tasks", "session-env"];

pub(super) struct Roots {
    /// Holds [`BY_ID`] and the prompt history.
    claude: PathBuf,
    /// Task outputs: `<project>/<id>` below it.
    outputs: PathBuf,
    projects: PathBuf,
    uploads: PathBuf,
    fetched: PathBuf,
    ledger: PathBuf,
}

impl Roots {
    pub(super) fn of(cfg: &DriverConfig) -> Self {
        let uid = rustix::process::getuid().as_raw();
        let claude = cfg.projects_root.parent().unwrap_or(&cfg.projects_root);
        Self {
            claude: claude.to_path_buf(),
            outputs: outputs_root(uid),
            projects: cfg.projects_root.clone(),
            uploads: crate::adapters::uploads::staging_root().to_path_buf(),
            fetched: crate::adapters::uploads::fetch::bulk_root().to_path_buf(),
            ledger: cfg.purge_ledger.clone(),
        }
    }
}

/// Where the CLI keeps the outputs of background tasks.
fn outputs_root(uid: u32) -> PathBuf {
    let base = if cfg!(test) { std::env::temp_dir().join("cctui-none") } else { "/tmp".into() };
    base.join(format!("claude-{uid}"))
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
    dirs: Vec<Dir>,
    history: PathBuf,
}

struct Dir {
    path: PathBuf,
    /// Whether links in it are its own content.
    links: bool,
}

/// What is there of a session.
#[derive(Default)]
struct Found {
    transcript: bool,
    dirs: Vec<PathBuf>,
    files: u64,
    bytes: u64,
    touched: Option<SystemTime>,
}

impl Found {
    fn add(&mut self, meta: &Metadata) -> Result<(), PurgeKept> {
        let modified = meta.modified().map_err(|_| PurgeKept::Failed)?;
        self.add_as_of(meta, modified);
        Ok(())
    }

    fn add_as_of(&mut self, meta: &Metadata, touched: SystemTime) {
        self.touched = self.touched.max(Some(touched));
        if !meta.is_dir() {
            self.files += 1;
            self.bytes += meta.len();
        }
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
    let outputs = roots.outputs.join(&project);
    let project = roots.projects.join(project);
    plain(&project)?;
    let mut dirs = vec![
        Dir { path: roots.uploads.join(id), links: false },
        Dir { path: roots.fetched.join(id), links: false },
        Dir { path: project.join(id), links: false },
    ];
    for name in BY_ID {
        let root = roots.claude.join(name);
        plain(&root)?;
        dirs.push(Dir { path: root.join(id), links: false });
    }
    // Anybody may write to the folder above it.
    if let Some(root) = plain(&roots.outputs)?
        && root.uid() == rustix::process::getuid().as_raw()
    {
        plain(&outputs)?;
        dirs.push(Dir { path: outputs.join(id), links: true });
    }
    Ok(Paths {
        transcript: project.join(format!("{id}.jsonl")),
        dirs,
        history: roots.claude.join("history.jsonl"),
    })
}

/// Counts what is in a folder of the session's own.
fn count(dir: &Path, links: bool, found: &mut Found) -> Result<(), PurgeKept> {
    for entry in std::fs::read_dir(dir).map_err(|_| PurgeKept::Failed)? {
        let path = entry.map_err(|_| PurgeKept::Failed)?.path();
        if links && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            found.files += 1;
            continue;
        }
        let Some(meta) = plain(&path)? else { continue };
        found.add(&meta)?;
        if meta.is_dir() {
            count(&path, links, found)?;
        }
    }
    Ok(())
}

fn find_dir(dir: &Dir, found: &mut Found) -> Result<(), PurgeKept> {
    let Some(meta) = plain(&dir.path)? else { return Ok(()) };
    if !meta.is_dir() {
        return Err(PurgeKept::Failed);
    }
    found.add(&meta)?;
    count(&dir.path, dir.links, found)?;
    found.dirs.push(dir.path.clone());
    Ok(())
}

fn find(paths: &Paths) -> Result<Found, PurgeKept> {
    let mut found = Found::default();
    if let Some(meta) = plain(&paths.transcript)? {
        if !meta.is_file() {
            return Err(PurgeKept::Failed);
        }
        let modified = meta.modified().map_err(|_| PurgeKept::Failed)?;
        let written = last_written(&paths.transcript).map_err(|_| PurgeKept::Failed)?;
        found.add_as_of(&meta, written.unwrap_or(modified));
        found.transcript = true;
    }
    for dir in &paths.dirs {
        find_dir(dir, &mut found)?;
    }
    Ok(found)
}

/// How much of a transcript's end is read for its last date.
const TAIL: u64 = 4 << 20;

/// When the transcript was last added to, by its own lines. The CLI sets the
/// file's time anew every hour while the session is open, and writes nothing.
/// `None`: the lines do not say, so the file's time counts.
fn last_written(path: &Path) -> std::io::Result<Option<SystemTime>> {
    let mut file = std::fs::File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(TAIL);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    if tail.pop() != Some(b'\n') {
        return Ok(None);
    }
    for line in tail.rsplit(|b| *b == b'\n') {
        let Ok(line) = serde_json::from_slice::<serde_json::Value>(line) else { return Ok(None) };
        let word = |key: &str| line.get(key).and_then(serde_json::Value::as_str);
        if let Some(date) = word("timestamp") {
            let date = chrono::DateTime::parse_from_rfc3339(date).ok();
            return Ok(date.map(SystemTime::from));
        }
        if !word("type").is_some_and(|t| NO_TURN.contains(&t)) {
            return Ok(None);
        }
    }
    Ok(None)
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
    if !found.transcript && found.dirs.is_empty() {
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

/// [`look`] once more, after the deletion waited for its turn.
pub(super) fn look_again(
    roots: &Roots,
    order: &PurgeOrder,
    now: SystemTime,
) -> Result<Look, PurgeKept> {
    if chrono::DateTime::<chrono::Utc>::from(now) > order.expires_at {
        return Err(PurgeKept::Late);
    }
    look(roots, order, now)
}

/// Takes the words out of the history's lines of session `id`. Each keeps its
/// place and its length: the file belongs to every session, and another one may
/// be adding to it right now.
fn blank_history(path: &Path, id: &str) -> std::io::Result<u64> {
    let mut options = std::fs::OpenOptions::new();
    let file = match options.read(true).write(true).open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    let mut lines = std::io::BufReader::with_capacity(1 << 20, &file);
    let (mut at, mut blanked, mut line) = (0_u64, 0, Vec::new());
    loop {
        line.clear();
        let read = lines.read_until(b'\n', &mut line)?;
        // The last one may still be being written.
        if read == 0 || line.last() != Some(&b'\n') {
            return Ok(blanked);
        }
        if let Some(blank) = without_words(&line[..read - 1], id) {
            overwrite(&file, at, &line[..read - 1], &blank)?;
            blanked += 1;
        }
        at += read as u64;
    }
}

/// Puts `blank` over `line`, unless something else stands there by now: the CLI
/// may have cut or rewritten the file since it was read.
fn overwrite(file: &std::fs::File, at: u64, line: &[u8], blank: &[u8]) -> std::io::Result<()> {
    let mut there = vec![0; line.len()];
    file.read_exact_at(&mut there, at)?;
    if there != line {
        return Err(std::io::Error::other("the prompt history changed while it was read"));
    }
    file.write_all_at(blank, at)
}

/// `line` with no words and just as long, when it is of session `id` and has some.
fn without_words(line: &[u8], id: &str) -> Option<Vec<u8>> {
    if !line.windows(id.len()).any(|w| w == id.as_bytes()) {
        return None;
    }
    let mut entry: serde_json::Value = serde_json::from_slice(line).ok()?;
    if entry.get("sessionId").and_then(serde_json::Value::as_str) != Some(id) {
        return None;
    }
    let entry = entry.as_object_mut()?;
    let said = entry.get("display").is_some_and(|d| d != "");
    let pasted = entry.get("pastedContents").is_some_and(|p| *p != serde_json::json!({}));
    if !said && !pasted {
        return None;
    }
    entry.insert("display".to_owned(), "".into());
    entry.insert("pastedContents".to_owned(), serde_json::json!({}));
    let mut blank = serde_json::to_vec(entry).ok()?;
    if blank.len() > line.len() {
        blank = b"{}".to_vec();
    }
    blank.resize(line.len(), b' ');
    Some(blank)
}

/// Whether the job at `short`, if there is one, is of exactly this conversation.
pub(super) fn own_job(jobs_root: &Path, short: &str, id: &str) -> Result<(), PurgeKept> {
    if plain(&jobs_root.join(short))?.is_none() {
        return Ok(());
    }
    let state = super::state::StateJson::read(jobs_root, short).ok_or(PurgeKept::ForeignJob)?;
    if state.session_id.as_deref() != Some(id) {
        return Err(PurgeKept::ForeignJob);
    }
    if state.resume_session_id.is_some_and(|other| other != id) {
        return Err(PurgeKept::OtherId);
    }
    Ok(())
}

/// Deletes what [`look`] let go, the transcript last: while it is there, a
/// deletion that was cut short is begun again. The worker is over by now, so
/// what it still wrote on its way out is seen here.
pub(super) fn delete(roots: &Roots, order: &PurgeOrder) -> PurgeOutcome {
    let gone = || -> Result<(u64, u64), PurgeKept> {
        let paths = paths(roots, order)?;
        let found = find(&paths)?;
        let before = recorded(&roots.ledger, &order.local_id);
        if found.transcript
            && unread(&paths.transcript, order.seen_bytes).map_err(|_| PurgeKept::Failed)?
        {
            return Err(PurgeKept::Unread);
        }
        if before.is_none() {
            record(&roots.ledger, &order.local_id, &found).map_err(|_| PurgeKept::Failed)?;
        }
        let failed = |err: std::io::Error| {
            tracing::warn!(local_id = %order.local_id, %err, "purge: a file could not be deleted");
            PurgeKept::Failed
        };
        plain(&paths.history)?;
        blank_history(&paths.history, &order.local_id).map_err(failed)?;
        for dir in &found.dirs {
            std::fs::remove_dir_all(dir).map_err(failed)?;
        }
        if found.transcript {
            std::fs::remove_file(&paths.transcript).map_err(failed)?;
        }
        let left = find(&paths)?;
        if left.transcript || !left.dirs.is_empty() {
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
