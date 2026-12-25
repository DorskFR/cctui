//! `cctui-daemon hook-shim run-checks`: a Stop hook that lets the agent finish
//! only once the repository's checks pass.
//!
//! A Stop hook keeps the agent working with exit 2 alone; the exit 1 of a test
//! runner reads as a broken hook and lets it finish. A check that can never
//! pass must not hold a session either, so after `tries` failures the agent may
//! stop and the user is told.

use std::fmt::Write as _;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::shim::{BLOCK, Outcome};

const TAIL_LINES: usize = 80;
const TAIL_CHARS: usize = 8000;
/// `sh` found no such command, or may not run it.
const CANNOT_RUN: [i32; 2] = [126, 127];
const GUIDE: &str = "Fix the cause, then finish. If a check is wrong or cannot be reached, say \
                     what is blocking you; do not work around it.";

/// How one run of the checks ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// `None`: stopped after the time limit, or killed.
    pub code: Option<i32>,
    pub output: String,
}

fn told(message: &str) -> Outcome {
    Outcome {
        code: 0,
        stdout: json!({ "systemMessage": message }).to_string(),
        stderr: String::new(),
    }
}

/// The end of `output`, which is where a runner says what failed.
#[must_use]
pub fn tail(output: &str) -> String {
    let lines: Vec<&str> = output.trim_end().lines().collect();
    let text = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let over = text.chars().count().saturating_sub(TAIL_CHARS);
    text.chars().skip(over).collect()
}

/// What the hook answers after failure number `failed` of `tries`.
#[must_use]
pub fn answer(command: &str, checked: &Checked, failed: u32, tries: u32) -> Outcome {
    let how = match checked.code {
        Some(0) => {
            return Outcome { code: 0, stdout: String::new(), stderr: String::new() };
        }
        Some(code) if CANNOT_RUN.contains(&code) => {
            return told(&format!("The checks did not run: `{command}` cannot be started here."));
        }
        Some(code) => format!("failed with exit {code}"),
        None => "did not finish in time".to_owned(),
    };
    if failed >= tries {
        return told(&format!(
            "The checks still fail after {failed} tries, so the session stopped: `{command}` {how}."
        ));
    }
    let mut stderr = format!("`{command}` {how} (try {failed} of {tries}).\n");
    let end = tail(&checked.output);
    if !end.is_empty() {
        let _ = writeln!(stderr, "Last lines of its output:\n{end}");
    }
    let _ = writeln!(stderr, "{GUIDE}");
    Outcome { code: BLOCK, stdout: String::new(), stderr }
}

/// Failures in a row, kept per session outside the repository.
struct Tries(PathBuf);

impl Tries {
    fn of(dir: &Path, session: &str) -> Self {
        let name: String = session
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
            .take(80)
            .collect();
        Self(dir.join(name))
    }

    fn read(&self) -> u32 {
        std::fs::read_to_string(&self.0).ok().and_then(|n| n.trim().parse().ok()).unwrap_or(0)
    }

    /// Whether the count is on disk: without it the hook could block forever.
    fn write(&self, n: u32) -> bool {
        self.0.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
            && std::fs::write(&self.0, n.to_string()).is_ok()
    }

    fn clear(&self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Decide on one Stop. `run` runs the checks in the session's folder.
#[must_use]
pub fn decide(
    stdin: &str,
    dir: &Path,
    command: &str,
    tries: u32,
    run: impl FnOnce(Option<&Path>) -> std::io::Result<Checked>,
) -> Outcome {
    let payload: Value = serde_json::from_str(stdin).unwrap_or(Value::Null);
    let count = Tries::of(dir, payload["session_id"].as_str().unwrap_or("unknown"));
    // The harness says `false` when the agent stops for the first time after a
    // message of the user: a new task gets all its tries.
    if payload["stop_hook_active"] == false {
        count.clear();
    }
    let checked = match run(payload["cwd"].as_str().map(Path::new)) {
        Ok(checked) => checked,
        Err(err) => return told(&format!("The checks did not run: {err}")),
    };
    let failed = count.read() + 1;
    let out = answer(command, &checked, failed, tries.max(1));
    if out.code != BLOCK {
        count.clear();
    } else if !count.write(failed) {
        return told("The checks fail, and their tries cannot be counted, so the session stopped.");
    }
    out
}

/// Output goes to a file, so a chatty check cannot fill a pipe nobody reads.
fn execute(command: &str, cwd: Option<&Path>, limit: Duration) -> std::io::Result<Checked> {
    use std::os::unix::process::CommandExt as _;
    let mut log = tempfile::tempfile()?;
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .process_group(0);
    if let Some(cwd) = cwd.filter(|c| c.is_dir()) {
        cmd.current_dir(cwd);
    }
    let mut child = cmd.spawn()?;
    let until = Instant::now() + limit;
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        if Instant::now() >= until {
            let group = format!("-{}", child.id());
            let _ = Command::new("kill").args(["-KILL", &group]).status();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    log.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    log.read_to_end(&mut bytes)?;
    Ok(Checked { code, output: String::from_utf8_lossy(&bytes).into_owned() })
}

fn state_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("cctui").join("stop-checks")
}

#[must_use]
pub fn run(command: &str, tries: u32, limit: Duration) -> i32 {
    let mut stdin = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin);
    let out = decide(&stdin, &state_dir(), command, tries, |cwd| execute(command, cwd, limit));
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    out.code
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(20);

    fn stop(active: bool, cwd: &Path) -> String {
        json!({ "session_id": "s/1", "cwd": cwd, "stop_hook_active": active }).to_string()
    }

    #[test]
    fn green_checks_let_the_agent_finish_without_a_word() {
        let tmp = tempfile::tempdir().unwrap();
        let out = decide(&stop(false, tmp.path()), tmp.path(), "true", 3, |cwd| {
            execute("true", cwd, LONG)
        });
        assert_eq!(out, Outcome { code: 0, stdout: String::new(), stderr: String::new() });
    }

    #[test]
    fn red_checks_send_their_last_lines_back_and_give_up_after_the_tries() {
        let (state, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(
            repo.path().join("check.sh"),
            "seq 1 200\necho 'FAILED widgets::adds' >&2\nexit 1\n",
        )
        .unwrap();
        let fail = |active| {
            decide(&stop(active, repo.path()), state.path(), "sh check.sh", 3, |cwd| {
                execute("sh check.sh", cwd, LONG)
            })
        };
        let first = fail(false);
        assert_eq!(first.code, BLOCK, "exit 1 of a runner still holds the agent");
        assert!(first.stderr.starts_with("`sh check.sh` failed with exit 1 (try 1 of 3)."));
        assert!(first.stderr.contains("\n200\nFAILED widgets::adds\n"), "{}", first.stderr);
        assert!(!first.stderr.contains("\n100\n"), "only the end: {}", first.stderr);
        assert!(first.stderr.contains("do not work around it"));
        assert!(fail(true).stderr.contains("try 2 of 3"));

        let last = fail(true);
        assert_eq!(last.code, 0, "an impossible check cannot hold a session");
        let told: Value = serde_json::from_str(&last.stdout).unwrap();
        assert!(told["systemMessage"].as_str().unwrap().contains("after 3 tries"), "{told}");

        assert!(fail(true).stderr.contains("try 1 of 3"), "the count starts over");
        assert!(fail(false).stderr.contains("try 1 of 3"), "as it does for a new message");
        assert_eq!(std::fs::read_dir(repo.path()).unwrap().count(), 1, "nothing in the repo");
    }

    #[test]
    fn a_repo_without_the_script_is_not_held() {
        let tmp = tempfile::tempdir().unwrap();
        let out = decide(&stop(false, tmp.path()), tmp.path(), "scripts/check.sh", 3, |cwd| {
            execute("scripts/check.sh", cwd, LONG)
        });
        assert_eq!(out.code, 0);
        assert!(out.stdout.contains("did not run"), "{}", out.stdout);
    }

    #[test]
    fn a_check_past_its_time_counts_as_failed() {
        let started = Instant::now();
        let got = execute("echo started; sleep 30", None, Duration::from_millis(400)).unwrap();
        assert_eq!(got, Checked { code: None, output: "started\n".to_owned() });
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(answer("c", &got, 1, 3).stderr.contains("did not finish in time"));
    }

    #[test]
    fn a_count_that_cannot_be_kept_never_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("not-a-folder");
        std::fs::write(&file, "").unwrap();
        let red = Checked { code: Some(1), output: String::new() };
        let out = decide(&stop(true, tmp.path()), &file, "c", 3, |_| Ok(red));
        assert_eq!(out.code, 0);
    }

    #[test]
    fn the_tail_is_bounded_in_characters_too() {
        assert_eq!(tail(&"é".repeat(TAIL_CHARS + 5)).chars().count(), TAIL_CHARS);
        assert_eq!(tail(""), "");
    }
}
