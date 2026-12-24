//! Taking a harness process down with everything it forked.

use std::time::Duration;

use tokio::process::Child;

/// How long a harness gets to exit on SIGTERM before its group is `SIGKILL`ed.
const TERM_GRACE: Duration = Duration::from_secs(3);
const GROUP_REAP_POLLS: u32 = 50;
const GROUP_REAP_POLL_EVERY: Duration = Duration::from_millis(20);

/// Terminate `child`'s whole process group: SIGTERM, a grace period, then
/// SIGKILL until the group is gone. Returns once the direct child is reaped.
///
/// `child` must lead its own group (`process_group(0)` at spawn); `what` names
/// it in the log.
pub async fn shutdown(child: &mut Child, what: &str) {
    let pgid = child.id().and_then(|p| i32::try_from(p).ok());
    signal_group(pgid, rustix::process::Signal::TERM);
    if tokio::time::timeout(TERM_GRACE, child.wait()).await.is_err() {
        signal_group(pgid, rustix::process::Signal::KILL);
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    let Some(pgid) = pgid else { return };
    for _ in 0..GROUP_REAP_POLLS {
        if !group_alive(pgid) {
            return;
        }
        signal_group(Some(pgid), rustix::process::Signal::KILL);
        tokio::time::sleep(GROUP_REAP_POLL_EVERY).await;
    }
    if group_alive(pgid) {
        tracing::error!(pgid, "{what} process group survived SIGKILL");
    }
}

/// A fully reaped group yields `ESRCH`.
#[must_use]
pub fn group_alive(pgid: i32) -> bool {
    rustix::process::Pid::from_raw(pgid)
        .is_some_and(|p| rustix::process::test_kill_process_group(p).is_ok())
}

fn signal_group(pgid: Option<i32>, signal: rustix::process::Signal) {
    if let Some(pid) = pgid.and_then(rustix::process::Pid::from_raw) {
        let _ = rustix::process::kill_process_group(pid, signal);
    }
}
