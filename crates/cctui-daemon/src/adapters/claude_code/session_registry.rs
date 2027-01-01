//! Claude Code's own per-process session registry (`~/.claude/sessions/*.json`).
//!
//! The CLI writes one file per live session and consults it — not the daemon —
//! when it decides whether a job's worktree is occupied. cctui reads it to find
//! a worker the connected `claude daemon` disowns: `kill` answers `ENOJOB` and
//! `has` answers `alive:false` for a job hosted by nobody, yet the process is
//! still running and `claude rm` then refuses.

use std::path::{Path, PathBuf};

/// One registry entry. Every field is optional: shapes differ between CLI
/// versions and an interactive session records neither `jobId` nor `cwd`.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub pid: Option<i32>,
    pub job_id: Option<String>,
    pub proc_start: Option<String>,
    pub session_id: Option<String>,
    /// `busy`, `waiting`, `idle`, or `shell` while a background command
    /// outlives the turn.
    pub status: Option<String>,
    /// Milliseconds since the epoch.
    pub status_updated_at: Option<i64>,
}

/// What a worker's own entry says of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub session: String,
    /// Since when it has nothing to do, in milliseconds since the epoch.
    pub idle_since: Option<i64>,
}

impl Entry {
    /// The pid, taken from the entry or from the `<pid>.json` file name.
    fn pid_of(&self, path: &Path) -> Option<i32> {
        self.pid.or_else(|| path.file_stem()?.to_str()?.parse().ok())
    }
}

/// `~/.claude/sessions`, or `$CLAUDE_CONFIG_DIR/sessions` when set.
pub fn default_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(dir).join("sessions"));
    }
    Some(dirs::home_dir()?.join(".claude").join("sessions"))
}

/// The pid of a live process registered for `job_id`, verified against
/// `/proc/<pid>/stat`'s start time so a recycled pid is never signalled.
///
/// `None` on any doubt — including every platform without `/proc`, where the
/// start time cannot be confirmed.
pub fn live_pid_for_job(dir: &Path, job_id: &str) -> Option<i32> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(std::ffi::OsStr::to_str) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else { continue };
        let Ok(parsed) = serde_json::from_str::<Entry>(&raw) else { continue };
        if parsed.job_id.as_deref() != Some(job_id) {
            continue;
        }
        let Some(pid) = parsed.pid_of(&path) else { continue };
        let Some(expected) = parsed.proc_start.as_deref() else { continue };
        if proc_start_of(pid).is_some_and(|actual| actual == expected) {
            return Some(pid);
        }
    }
    None
}

/// The conversation each of `workers` (job id and process of its terminal) is in: `/clear`
/// changes it, and here it is written for every worker.
///
/// Any process can claim a job here. Only the one the worker's terminal runs counts; where its
/// parent cannot be read (no `/proc`), only a job claimed by one living process.
pub fn conversations<'a>(
    dir: &Path,
    workers: impl Iterator<Item = (&'a str, i32)>,
) -> std::collections::HashMap<String, Registered> {
    let mut claims: std::collections::HashMap<String, Vec<(i32, Registered)>> =
        std::collections::HashMap::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let Ok(raw) = std::fs::read(&path) else { continue };
        let Ok(parsed) = serde_json::from_slice::<Entry>(&raw) else { continue };
        let Some(pid) = parsed.pid_of(&path) else { continue };
        let idle_since =
            parsed.status_updated_at.filter(|_| parsed.status.as_deref() == Some("idle"));
        let (Some(job), Some(session)) = (parsed.job_id, parsed.session_id) else { continue };
        if uuid::Uuid::parse_str(&session).is_ok()
            && !(Worker { pid, start: parsed.proc_start }).is_gone()
        {
            claims.entry(job).or_default().push((pid, Registered { session, idle_since }));
        }
    }
    workers
        .filter_map(|(job, terminal)| {
            let claims = claims.get(job)?;
            let own = |pid: i32| [Some(pid), parent_of(pid)].contains(&Some(terminal));
            let session = match claims.as_slice() {
                [(pid, session)] if parent_of(*pid).is_none() || own(*pid) => session,
                many => &many.iter().find(|(pid, _)| own(*pid))?.1,
            };
            Some((job.to_owned(), session.clone()))
        })
        .collect()
}

fn parent_of(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok()
}

/// A process the CLI registered for a job.
#[derive(Debug, PartialEq, Eq)]
pub struct Worker {
    pid: i32,
    start: Option<String>,
}

impl Worker {
    /// Without `/proc` a recycled pid counts as the worker.
    fn is_gone(&self) -> bool {
        !is_alive(self.pid)
            || proc_start_of(self.pid)
                .is_some_and(|now| self.start.as_ref().is_some_and(|start| *start != now))
    }
}

/// Every process registered for `job_id`. Ask before it is told to end: the
/// CLI takes its entry away while it may still be writing.
pub fn workers_of(dir: &Path, job_id: &str) -> Vec<Worker> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| {
            let path = entry.path();
            let json = path.extension().is_some_and(|e| e == "json");
            let parsed: Entry =
                serde_json::from_str(&json.then(|| std::fs::read_to_string(&path).ok())??).ok()?;
            (parsed.job_id.as_deref() == Some(job_id)).then_some(())?;
            Some(Worker { pid: parsed.pid_of(&path)?, start: parsed.proc_start })
        })
        .collect()
}

/// The job ids with a living process registered here.
pub fn live_jobs(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .filter_map(|path| {
            let parsed: Entry = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            let worker = Worker { pid: parsed.pid_of(&path)?, start: parsed.proc_start };
            parsed.job_id.filter(|_| !worker.is_gone())
        })
        .collect()
}

/// Whether every one of `workers` has ended within `limit`.
pub async fn all_gone(workers: &[Worker], limit: std::time::Duration) -> bool {
    let end = tokio::time::Instant::now() + limit;
    while !workers.iter().all(Worker::is_gone) {
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    true
}

/// Field 22 of `/proc/<pid>/stat` (start time in clock ticks). The `comm` field
/// can contain spaces and parentheses, so parsing resumes after its last `)`.
pub fn proc_start_of(pid: i32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(19).map(str::to_owned)
}

/// SIGTERM `pid`, then poll for up to ~2s for it to disappear.
pub async fn terminate(pid: i32) -> bool {
    let Some(p) = rustix::process::Pid::from_raw(pid) else { return false };
    if rustix::process::kill_process(p, rustix::process::Signal::TERM).is_err() {
        return false;
    }
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if !is_alive(pid) {
            return true;
        }
    }
    false
}

fn is_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

#[cfg(test)]
mod tests {
    use super::{
        Entry, Worker, all_gone, conversations, live_pid_for_job, proc_start_of, workers_of,
    };

    fn write(dir: &std::path::Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    #[test]
    fn a_worker_is_in_the_conversation_its_own_process_names() {
        let tmp = tempfile::tempdir().unwrap();
        let me = i32::try_from(std::process::id()).unwrap();
        let terminal = i32::try_from(std::os::unix::process::parent_id()).unwrap();
        if super::parent_of(me).is_none() {
            return;
        }
        let [mine, foreign] = [(); 2].map(|()| uuid::Uuid::new_v4().to_string());
        let entry = |pid: i32, job: &str, session: &str, at: u64| {
            format!(r#"{{"pid":{pid},"jobId":"{job}","sessionId":"{session}","startedAt":{at}}}"#)
        };
        let of = |job: &'static str, terminal: i32| {
            conversations(tmp.path(), std::iter::once((job, terminal)))
                .remove(job)
                .map(|r| r.session)
        };
        write(tmp.path(), "1.json", &entry(me, "aaaa0001", &mine, 1));
        write(tmp.path(), "2.json", &entry(1, "aaaa0001", &foreign, 9));
        write(tmp.path(), "3.json", &entry(1, "aaaa0002", &foreign, 9));
        write(tmp.path(), "4.json", &entry(i32::MAX, "aaaa0003", &foreign, 9));
        write(tmp.path(), "5.key", "x");
        assert_eq!(of("aaaa0001", terminal), Some(mine), "a newer claim of another process");
        assert_eq!(of("aaaa0002", terminal), None, "only a foreign process claims it");
        assert_eq!(of("aaaa0003", terminal), None, "a process that is gone");
        write(tmp.path(), "1.json", &entry(me, "aaaa0001", "../elsewhere", 1));
        assert_eq!(of("aaaa0001", terminal), None);
    }

    #[test]
    fn matches_the_job_and_verifies_the_start_time() {
        let tmp = tempfile::tempdir().unwrap();
        let me = std::process::id().to_string();
        let Some(start) = proc_start_of(i32::try_from(std::process::id()).unwrap()) else {
            return;
        };

        write(
            tmp.path(),
            &format!("{me}.json"),
            &format!(
                r#"{{"pid":{me},"jobId":"deadbeef","procStart":"{start}","cwd":"/w","kind":"bg"}}"#
            ),
        );
        let pid = i32::try_from(std::process::id()).unwrap();
        assert_eq!(live_pid_for_job(tmp.path(), "deadbeef"), Some(pid));

        // A different job never matches.
        assert_eq!(live_pid_for_job(tmp.path(), "cafebabe"), None);
    }

    #[tokio::test]
    async fn a_worker_that_left_the_registry_is_waited_for_until_it_has_ended() {
        let (none, long) = (std::time::Duration::ZERO, std::time::Duration::from_secs(10));
        let tmp = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        let start = proc_start_of(pid);
        let entry = serde_json::json!({ "pid": pid, "jobId": "deadbeef", "procStart": start });
        write(tmp.path(), &format!("{pid}.json"), &entry.to_string());
        write(tmp.path(), "x.json", "not json");
        let workers = workers_of(tmp.path(), "deadbeef");
        assert_eq!(workers, [Worker { pid, start: start.clone() }]);
        assert!(workers_of(tmp.path(), "cafebabe").is_empty());

        std::fs::remove_file(tmp.path().join(format!("{pid}.json"))).unwrap();
        assert_eq!(live_pid_for_job(tmp.path(), "deadbeef"), None, "off the list");
        assert!(!all_gone(&workers, none).await, "but still there");
        let ends = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            child.kill().unwrap();
            child.wait().unwrap();
        });
        assert!(all_gone(&workers, long).await);
        ends.join().unwrap();

        let me = i32::try_from(std::process::id()).unwrap();
        assert!(!all_gone(&[Worker { pid: me, start: None }], none).await, "no start: it counts");
        if start.is_some() {
            let recycled = Worker { pid: me, start: Some("999999999999".to_owned()) };
            assert!(all_gone(&[recycled], none).await);
        }
    }

    #[test]
    fn refuses_a_recycled_pid_or_an_unverifiable_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let me = std::process::id();
        write(
            tmp.path(),
            &format!("{me}.json"),
            &format!(r#"{{"pid":{me},"jobId":"deadbeef","procStart":"999999999999"}}"#),
        );
        assert_eq!(live_pid_for_job(tmp.path(), "deadbeef"), None);

        write(tmp.path(), "1.json", r#"{"pid":1,"jobId":"c0ffee00"}"#);
        assert_eq!(live_pid_for_job(tmp.path(), "c0ffee00"), None);
    }

    #[test]
    fn tolerates_foreign_shapes_and_non_json_files() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "292048.key", "not json");
        write(
            tmp.path(),
            "292048.json",
            r#"{"peerToken":"8c0b","procStart":"578153231","pidDomain":"linux:x:pid:[4026531836]"}"#,
        );
        assert_eq!(live_pid_for_job(tmp.path(), "deadbeef"), None);

        let parsed: Entry = serde_json::from_str(
            r#"{"peerToken":"8c0b","procStart":"578153231","pidDomain":"linux"}"#,
        )
        .unwrap();
        assert_eq!(parsed.job_id, None);
        assert_eq!(parsed.proc_start.as_deref(), Some("578153231"));
    }
}
