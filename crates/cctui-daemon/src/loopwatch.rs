//! Re-exec the daemon when its transport loop stops turning.
//!
//! The keepalive, half-open detection and reconnect all live in the
//! supervisor's loop, so an `await` there that never resolves stops all three
//! without an error while every other task looks healthy. The supervisor
//! [`beat`]s on every turn; a dedicated OS thread (a runtime with every worker
//! blocked must still be caught) re-execs in place like `SIGHUP` past
//! [`WEDGED_AFTER`], keeping PID and cgroup so sessions survive.
//!
//! Armed only by `cctui-daemon run`: test supervisors beat an unarmed watch.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Gap between two beats after which the loop counts as wedged.
pub const WEDGED_AFTER: Duration = Duration::from_mins(5);

/// How often the watch thread looks at the last beat.
const CHECK_EVERY: Duration = Duration::from_secs(15);

/// Exit code when no in-place re-exec is possible (sysexits `EX_SOFTWARE`):
/// non-zero, so `Restart=on-failure` and launchd's `SuccessfulExit=false`
/// both restart the service.
pub const EXIT_WEDGED: i32 = 70;

/// What the loop was doing at its last beat, logged when it wedges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Connecting = 0,
    Serving = 1,
    Draining = 2,
    Backoff = 3,
}

impl Phase {
    const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Connecting,
            1 => Self::Serving,
            2 => Self::Draining,
            _ => Self::Backoff,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Serving => "serving",
            Self::Draining => "draining after the connection ended",
            Self::Backoff => "waiting to reconnect",
        }
    }
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    u64::try_from(epoch().elapsed().as_millis()).unwrap_or(u64::MAX)
}

static LAST_BEAT_MS: AtomicU64 = AtomicU64::new(0);
static PHASE: AtomicU8 = AtomicU8::new(Phase::Connecting as u8);
static DISARMED: AtomicBool = AtomicBool::new(false);

/// Record that the transport loop is turning, in `phase`.
pub fn beat(phase: Phase) {
    LAST_BEAT_MS.store(now_ms(), Ordering::Relaxed);
    PHASE.store(phase as u8, Ordering::Relaxed);
}

/// Stop watching: a shutdown tail may outlast a loop turn.
pub fn disarm() {
    DISARMED.store(true, Ordering::Relaxed);
}

/// Whether a loop last seen at `last_ms` is wedged at `now_ms`.
#[must_use]
pub const fn is_wedged(now_ms: u64, last_ms: u64, after: Duration) -> bool {
    now_ms.saturating_sub(last_ms) > after.as_millis() as u64
}

/// Start the watch thread. Call once, from `run`, before the supervisor.
pub fn arm() {
    beat(Phase::Connecting);
    let spawned = std::thread::Builder::new().name("cctui-loopwatch".into()).spawn(|| {
        loop {
            std::thread::sleep(CHECK_EVERY);
            if DISARMED.load(Ordering::Relaxed) {
                return;
            }
            let last = LAST_BEAT_MS.load(Ordering::Relaxed);
            if is_wedged(now_ms(), last, WEDGED_AFTER) {
                recover(now_ms().saturating_sub(last));
            }
        }
    });
    if let Err(err) = spawned {
        tracing::warn!(%err, "cannot start the transport-loop watchdog");
    }
}

fn recover(stalled_ms: u64) -> ! {
    let phase = Phase::from_u8(PHASE.load(Ordering::Relaxed));
    tracing::error!(
        stalled_secs = stalled_ms / 1000,
        phase = phase.as_str(),
        "transport loop wedged: no turn within the watchdog window; re-execing to recover"
    );
    #[cfg(unix)]
    if let Some(exe) = crate::selfupdate::install_path() {
        // No tokio sleep: the runtime may be what is stuck.
        crate::selfupdate::reexec_prep().cancel();
        std::thread::sleep(Duration::from_secs(3));
        crate::selfupdate::reexec(&exe);
    }
    std::process::exit(EXIT_WEDGED);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gap_inside_the_window_is_not_wedged() {
        let after = Duration::from_mins(5);
        assert!(!is_wedged(1_000, 1_000, after));
        assert!(!is_wedged(300_000, 0, after));
        assert!(is_wedged(300_001, 0, after));
    }

    #[test]
    fn a_beat_from_the_future_never_trips() {
        assert!(!is_wedged(0, 10_000, Duration::from_secs(1)));
    }

    #[test]
    fn the_window_outlasts_every_legitimate_gap() {
        let worst = Duration::from_mins(1) * 2 + Duration::from_secs(15) + Duration::from_secs(20);
        assert!(WEDGED_AFTER > worst);
    }

    #[test]
    fn phases_round_trip() {
        for p in [Phase::Connecting, Phase::Serving, Phase::Draining, Phase::Backoff] {
            assert_eq!(Phase::from_u8(p as u8), p);
        }
    }
}
