//! Pruning of the per-session files the claude adapter writes into
//! `~/.config/cctui` (see `PREFIXES`), and of what the daemon keeps in
//! memory for them.
//!
//! Two mechanisms, because neither alone is sufficient:
//!
//! * A targeted delete when a session ends *for good* (archived, spawn failed,
//!   reaped). A plain worker exit is NOT such a point — cold resume reads the
//!   kept policy and posture back.
//! * A sweep at daemon boot and every few hours for everything the targeted
//!   path missed (daemon killed mid-flight, sessions removed server-side):
//!   files whose `<short>` matches no session this machine still knows about,
//!   and any file past [`MAX_AGE`] regardless. What a relaunch reads back
//!   only goes by that age.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use tokio_util::sync::CancellationToken;

use crate::adapters::claude_code::session_registry;

/// Waits for the first message of a session, see `control::first_context`.
const FIRST_CONTEXT: &str = "first-context-";

const PREFIXES: &[&str] = &[
    FIRST_CONTEXT,
    "hook-conversation-",
    "hook-launch-",
    "hook-policy-",
    "hook-posture-",
    "hook-settings-",
    "mcp-agent-",
    "whip-phrases-",
];

/// Files older than this go regardless of whether their session is still known.
pub const MAX_AGE: Duration = Duration::from_hours(24 * 30);

/// Files younger than this are never swept: a spawn writes them before the
/// session exists anywhere the sweep can see it.
pub const MIN_AGE: Duration = Duration::from_hours(1);

const SWEEP_INTERVAL: Duration = Duration::from_hours(6);

/// How soon to look again while the server has not listed its sessions yet.
const RETRY_INTERVAL: Duration = Duration::from_mins(5);

/// The files that hold a token; every launch writes them anew. The others are
/// read back by a relaunch or a running hook, and only go by [`MAX_AGE`]:
/// sessions in `sdk` and `oneshot` mode have no job state, and the server lists
/// only sessions with a transcript mark, which they never send, so that no list
/// names them says nothing.
const WRITTEN_ANEW: &[&str] = &["hook-settings-", "mcp-agent-"];

/// Shorts of the sessions the server last told this machine it still has.
/// Seeded from the `ResumeMarks` frame the server sends on every connect.
static SERVER_SHORTS: OnceLock<Mutex<Option<HashSet<String>>>> = OnceLock::new();

fn server_shorts() -> &'static Mutex<Option<HashSet<String>>> {
    SERVER_SHORTS.get_or_init(|| Mutex::new(None))
}

/// Record the session ids the server currently lists for this machine.
pub fn note_server_sessions<I, S>(ids: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let shorts: HashSet<String> = ids.into_iter().filter_map(|id| short_of(id.as_ref())).collect();
    if let Ok(mut slot) = server_shorts().lock() {
        *slot = Some(shorts);
    }
}

#[must_use]
pub fn short_of(session_id: &str) -> Option<String> {
    let short = session_id.get(..8)?.to_ascii_lowercase();
    is_short(&short).then_some(short)
}

fn is_short(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The `<short>` a per-session config file belongs to, or `None` for any other
/// file in the directory (`ask-hook-settings.json`, user files, …).
#[must_use]
pub fn session_short(file_name: &str) -> Option<&str> {
    let stem = file_name.strip_suffix(".json")?;
    let short = PREFIXES.iter().find_map(|p| stem.strip_prefix(p))?;
    is_short(short).then_some(short)
}

#[must_use]
pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("cctui"))
}

/// Drop every per-session file belonging to `short`. Best-effort.
pub fn remove_session_files(short: &str) {
    let Some(dir) = config_dir() else { return };
    let removed = remove_session_files_in(&dir, short);
    if removed > 0 {
        tracing::debug!(%short, removed, "pruned per-session config files");
    }
}

fn remove_session_files_in(dir: &Path, short: &str) -> usize {
    PREFIXES.iter().filter(|p| remove(&dir.join(format!("{p}{short}.json")))).count()
}

fn remove(path: &Path) -> bool {
    crate::adapters::claude_code::forget_session_file(path);
    std::fs::remove_file(path).is_ok()
}

fn expired(modified: SystemTime, now: SystemTime, max_age: Duration) -> bool {
    now.duration_since(modified).is_ok_and(|age| age > max_age)
}

fn too_young(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified).is_ok_and(|age| age < MIN_AGE)
}

/// Delete the `WRITTEN_ANEW` files in `dir` whose short is absent from `live`,
/// plus any per-session file past `max_age`; without a `live` list only the
/// latter. Returns the number of files removed.
pub fn sweep_dir<S: std::hash::BuildHasher>(
    dir: &Path,
    live: Option<&HashSet<String, S>>,
    now: SystemTime,
    max_age: Duration,
) -> std::io::Result<usize> {
    let mut removed = 0usize;
    // Nobody else knows a session without a message yet.
    let waits = |short: &str| dir.join(format!("{FIRST_CONTEXT}{short}.json")).exists();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(short) = session_short(name) else { continue };
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
        let stale = expired(modified, now, max_age);
        let orphan = live.is_some_and(|live| !live.contains(short) && !waits(short))
            && WRITTEN_ANEW.iter().any(|p| name.starts_with(p));
        if !stale && (!orphan || too_young(modified, now)) {
            continue;
        }
        if remove(&entry.path()) {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Sessions this machine still knows about: what the server last listed, unioned
/// with the shorts the claude daemon still holds job state for and those with a
/// living process. The union is deliberate: the server lists only on a connect,
/// most running sessions have no job folder, and keeping a file too long is far
/// cheaper than deleting a live session's settings. `None` until the server has
/// listed its sessions: Claude Code clears finished job folders, so they alone
/// miss sessions that still run.
fn live_shorts(listed: Option<HashSet<String>>, jobs_root: &Path) -> Option<HashSet<String>> {
    let mut live = listed?;
    if let Ok(entries) = std::fs::read_dir(jobs_root) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && is_short(name)
            {
                live.insert(name.to_owned());
            }
        }
    }
    if let Some(claude_dir) = jobs_root.parent() {
        let running = session_registry::live_jobs(&claude_dir.join("sessions"));
        live.extend(running.into_iter().filter(|job| is_short(job)));
    }
    Some(live)
}

/// Whether the server's list had arrived, so that nothing was held back.
fn sweep_once() -> bool {
    let listed = server_shorts().lock().ok().and_then(|s| s.clone());
    let live = live_shorts(listed, &crate::adapters::claude_code::state::default_jobs_root());
    if let Some(live) = &live {
        crate::adapters::uploads::sweep(live);
    }
    if let Some(dir) = config_dir().filter(|dir| dir.is_dir()) {
        sweep_config(&dir, live.as_ref());
    }
    live.is_some()
}

fn sweep_config(dir: &Path, live: Option<&HashSet<String>>) {
    match sweep_dir(dir, live, SystemTime::now(), MAX_AGE) {
        Ok(0) => {}
        Ok(removed) => {
            tracing::info!(removed, live = ?live.map(HashSet::len), "swept per-session config files");
        }
        Err(err) => tracing::warn!(%err, path = %dir.display(), "config sweep failed"),
    }
}

/// Sweep now and every few hours until `shutdown`. Never fails the caller.
pub fn spawn_loop(shutdown: CancellationToken) {
    tokio::spawn(async move {
        loop {
            let complete = tokio::task::spawn_blocking(sweep_once).await.unwrap_or(true);
            let wait = if complete { SWEEP_INTERVAL } else { RETRY_INTERVAL };
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = shutdown.cancelled() => return,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn seed(dir: &Path, name: &str, age: Duration) -> PathBuf {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"{}").unwrap();
        f.set_modified(SystemTime::now() - age).unwrap();
        path
    }

    /// The files of a session that has had its first message.
    fn begun() -> impl Iterator<Item = &'static &'static str> {
        PREFIXES.iter().filter(|p| **p != FIRST_CONTEXT)
    }

    #[test]
    fn matcher_accepts_only_the_three_per_session_shapes() {
        assert_eq!(session_short("hook-settings-aabb0011.json"), Some("aabb0011"));
        assert_eq!(session_short("mcp-agent-deadbeef.json"), Some("deadbeef"));
        assert_eq!(session_short("whip-phrases-00000000.json"), Some("00000000"));
        assert_eq!(session_short("hook-posture-aabb0011.json"), Some("aabb0011"));

        for other in [
            "ask-hook-settings.json",
            "hook-settings-.json",
            "hook-settings-aabb0011.txt",
            "hook-settings-aabb001.json",
            "hook-settings-aabb00112.json",
            "hook-settings-AABB0011.json",
            "hook-settings-zzzz0011.json",
            "mcp-agent-deadbeef",
            "config.json",
            "whip-phrases-dead beef.json",
        ] {
            assert_eq!(session_short(other), None, "{other} must not match");
        }
    }

    #[test]
    fn age_cutoff_is_thirty_days_with_a_young_file_grace() {
        let now = SystemTime::now();
        let day = Duration::from_hours(24);
        assert!(expired(now - 31 * day, now, MAX_AGE));
        assert!(!expired(now - 29 * day, now, MAX_AGE));
        assert!(!expired(now, now, MAX_AGE));
        // A clock that jumped backwards must not make everything expire.
        assert!(!expired(now + day, now, MAX_AGE));

        assert!(too_young(now - Duration::from_mins(1), now));
        assert!(!too_young(now - 2 * day, now));
    }

    #[test]
    fn sweep_removes_orphans_and_keeps_live_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let old = Duration::from_hours(24 * 3);
        for i in 0..50u32 {
            let short = format!("{i:08x}");
            for p in begun() {
                seed(dir, &format!("{p}{short}.json"), old);
            }
        }
        for short in ["aaaa0001", "aaaa0002"] {
            for p in PREFIXES {
                seed(dir, &format!("{p}{short}.json"), old);
            }
        }
        seed(dir, "ask-hook-settings.json", old);
        seed(dir, "config.json", old);
        // Just-written files for a session nothing knows about yet survive.
        seed(dir, "hook-settings-bbbb0001.json", Duration::from_secs(5));

        let live: HashSet<String> =
            ["aaaa0001", "aaaa0002"].into_iter().map(str::to_owned).collect();
        let removed = sweep_dir(dir, Some(&live), SystemTime::now(), MAX_AGE).unwrap();

        assert_eq!(removed, 50 * WRITTEN_ANEW.len());
        for short in ["aaaa0001", "aaaa0002"] {
            for p in PREFIXES {
                assert!(dir.join(format!("{p}{short}.json")).exists(), "{p}{short} must survive");
            }
        }
        assert!(dir.join("ask-hook-settings.json").exists());
        assert!(dir.join("config.json").exists());
        assert!(dir.join("hook-settings-bbbb0001.json").exists());
        assert!(!dir.join("hook-settings-00000000.json").exists());
    }

    #[test]
    fn nothing_but_old_age_counts_until_the_server_has_listed_its_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for p in PREFIXES {
            seed(dir, &format!("{p}aaaa0001.json"), Duration::from_hours(24));
            seed(dir, &format!("{p}aaaa0002.json"), Duration::from_hours(24 * 31));
        }
        let jobs = tempfile::tempdir().unwrap();
        std::fs::create_dir(jobs.path().join("bbbb0001")).unwrap();
        let live = live_shorts(None, jobs.path());
        assert_eq!(live, None, "the job folders alone are no list");

        let removed = sweep_dir(dir, live.as_ref(), SystemTime::now(), MAX_AGE).unwrap();
        assert_eq!(removed, PREFIXES.len());
        for p in PREFIXES {
            assert!(dir.join(format!("{p}aaaa0001.json")).exists(), "{p} must survive");
        }

        let listed = live_shorts(Some(HashSet::new()), jobs.path());
        assert_eq!(listed, Some(HashSet::from(["bbbb0001".to_owned()])));
    }

    #[test]
    fn a_session_no_list_names_keeps_what_its_relaunch_reads_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for p in begun() {
            seed(dir, &format!("{p}aaaa0001.json"), Duration::from_hours(2));
        }
        let nobody = HashSet::<String>::new();
        sweep_dir(dir, Some(&nobody), SystemTime::now(), MAX_AGE).unwrap();
        assert!(dir.join("hook-posture-aaaa0001.json").exists(), "whip mode is lost");
        assert!(dir.join("hook-policy-aaaa0001.json").exists(), "the hook rules are lost");
        assert!(dir.join("whip-phrases-aaaa0001.json").exists(), "a running hook reads it");
        assert!(!dir.join("hook-settings-aaaa0001.json").exists(), "it holds a token");

        let much_later = SystemTime::now() + MAX_AGE;
        assert_eq!(
            sweep_dir(dir, Some(&nobody), much_later, MAX_AGE).unwrap(),
            begun().count() - WRITTEN_ANEW.len()
        );
    }

    /// The server lists no session without a transcript, and Claude Code keeps no state of one.
    #[test]
    fn a_session_that_waits_for_its_first_message_keeps_all_its_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for p in PREFIXES {
            seed(dir, &format!("{p}aaaa0001.json"), Duration::from_hours(2));
            if *p != FIRST_CONTEXT {
                seed(dir, &format!("{p}aaaa0002.json"), Duration::from_hours(2));
            }
        }
        let nobody = HashSet::<String>::new();
        let removed = sweep_dir(dir, Some(&nobody), SystemTime::now(), MAX_AGE).unwrap();
        let gone: Vec<_> =
            PREFIXES.iter().filter(|p| !dir.join(format!("{p}aaaa0001.json")).exists()).collect();
        assert!(gone.is_empty(), "{gone:?}");
        assert_eq!(removed, WRITTEN_ANEW.len(), "the other one's go as before");

        let much_later = SystemTime::now() + MAX_AGE;
        sweep_dir(dir, Some(&nobody), much_later, MAX_AGE).unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0, "not for ever");
    }

    #[test]
    fn sweep_removes_a_live_sessions_files_once_past_the_max_age() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        seed(dir, "hook-settings-aaaa0001.json", Duration::from_hours(24 * 31));
        seed(dir, "mcp-agent-aaaa0001.json", Duration::from_hours(24 * 2));
        let live: HashSet<String> = std::iter::once("aaaa0001").map(str::to_owned).collect();

        assert_eq!(sweep_dir(dir, Some(&live), SystemTime::now(), MAX_AGE).unwrap(), 1);
        assert!(!dir.join("hook-settings-aaaa0001.json").exists());
        assert!(dir.join("mcp-agent-aaaa0001.json").exists());
    }

    #[test]
    fn per_session_removal_drops_every_prefix_and_nothing_else() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for p in PREFIXES {
            seed(dir, &format!("{p}aaaa0001.json"), Duration::from_secs(1));
            seed(dir, &format!("{p}aaaa0002.json"), Duration::from_secs(1));
        }

        assert_eq!(remove_session_files_in(dir, "aaaa0001"), PREFIXES.len());
        assert_eq!(remove_session_files_in(dir, "aaaa0001"), 0);
        for p in PREFIXES {
            assert!(!dir.join(format!("{p}aaaa0001.json")).exists());
            assert!(dir.join(format!("{p}aaaa0002.json")).exists());
        }
    }

    #[test]
    fn a_running_session_neither_list_names_is_live() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = tmp.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        for (job, pid) in [("cccc0001", std::process::id()), ("cccc0002", u32::MAX / 2)] {
            let entry = serde_json::json!({ "pid": pid, "jobId": job });
            std::fs::write(sessions.join(format!("{job}.json")), entry.to_string()).unwrap();
        }
        let live = live_shorts(Some(HashSet::new()), &tmp.path().join("jobs"));
        assert_eq!(live, Some(HashSet::from(["cccc0001".to_owned()])));
    }

    #[test]
    fn server_session_ids_are_recorded_as_shorts() {
        note_server_sessions(["aabb0011-1111-2222-3333-444444444444", "not-a-uuid", "short"]);
        let listed = server_shorts().lock().unwrap().clone();
        let live = live_shorts(listed, Path::new("/nonexistent-jobs-root")).unwrap();
        assert!(live.contains("aabb0011"));
        assert_eq!(live.len(), 1);
    }
}
