//! Re-exec the daemon when its transport loop stops turning.
//!
//! The keepalive, half-open detection and reconnect all live in the
//! supervisor's loop, so an `await` there that never resolves stops all three
//! without an error while every other task looks healthy. The supervisor
//! [`beat`]s on every turn; a dedicated OS thread (a runtime with every worker
//! blocked must still be caught) re-execs in place like `SIGHUP` past
//! [`WEDGED_AFTER`], keeping PID and cgroup so sessions survive.
//!
//! A re-exec cannot clear a syscall the kernel holds (an `open()` on a folder
//! the daemon lost access to), so after [`GIVE_UP_AFTER`] consecutive wedges
//! in the same phase the watch stops re-execing and reports the machine
//! unhealthy until the loop turns again.
//!
//! Armed only by `cctui-daemon run`: test supervisors beat an unarmed watch.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Gap between two beats after which the loop counts as wedged.
pub const WEDGED_AFTER: Duration = Duration::from_mins(5);

/// Consecutive wedges in one phase after which re-exec is abandoned.
pub const GIVE_UP_AFTER: u8 = 3;

/// A process that turned this long without wedging starts the count afresh.
const HEALTHY_RESET: Duration = Duration::from_mins(30);

/// Carries `<phase>:<count>` of the wedge that triggered a re-exec into the
/// next image, the only state that survives it.
const WEDGES_ENV: &str = "CCTUI_LOOPWATCH_WEDGES";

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
/// `<phase>:<count>` of the wedges so far, `0` for none.
static WEDGES: AtomicU64 = AtomicU64::new(0);
static GAVE_UP: AtomicBool = AtomicBool::new(false);

/// A run of wedges in one phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wedges {
    pub phase: Phase,
    pub count: u8,
}

impl Wedges {
    fn parse(raw: &str) -> Option<Self> {
        let (phase, count) = raw.trim().split_once(':')?;
        let phase = Phase::from_u8(phase.parse().ok()?);
        let count = count.parse().ok().filter(|c| *c > 0)?;
        Some(Self { phase, count })
    }

    fn encode(self) -> String {
        format!("{}:{}", self.phase as u8, self.count)
    }

    const fn pack(run: Option<Self>) -> u64 {
        match run {
            Some(w) => ((w.phase as u64) << 8) | w.count as u64,
            None => 0,
        }
    }

    const fn unpack(v: u64) -> Option<Self> {
        let count = (v & 0xff) as u8;
        if count == 0 {
            return None;
        }
        Some(Self { phase: Phase::from_u8((v >> 8) as u8), count })
    }

    /// The run after one more wedge in `phase`.
    #[must_use]
    pub const fn after(earlier: Option<Self>, phase: Phase) -> Self {
        match earlier {
            Some(w) if w.phase as u8 == phase as u8 => {
                Self { phase, count: w.count.saturating_add(1) }
            }
            _ => Self { phase, count: 1 },
        }
    }

    #[must_use]
    pub const fn gives_up(self) -> bool {
        self.count >= GIVE_UP_AFTER
    }
}

/// The wedge run this process is part of, if any.
#[must_use]
pub fn wedges() -> Option<Wedges> {
    Wedges::unpack(WEDGES.load(Ordering::Relaxed))
}

/// Whether the watch stopped re-execing a loop that keeps wedging: the
/// machine serves nothing until the loop turns again.
#[must_use]
pub fn gave_up() -> bool {
    GAVE_UP.load(Ordering::Relaxed)
}

/// Hand the wedge run to the image `cmd` will execve into; any other re-exec
/// starts the count afresh.
pub fn export_for_reexec(cmd: &mut std::process::Command) {
    match wedges() {
        Some(run) => cmd.env(WEDGES_ENV, run.encode()),
        None => cmd.env_remove(WEDGES_ENV),
    };
}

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
    let inherited = std::env::var(WEDGES_ENV).ok().as_deref().and_then(Wedges::parse);
    WEDGES.store(Wedges::pack(inherited), Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("cctui-loopwatch".into()).spawn(|| {
        loop {
            std::thread::sleep(CHECK_EVERY);
            if DISARMED.load(Ordering::Relaxed) {
                return;
            }
            let last = LAST_BEAT_MS.load(Ordering::Relaxed);
            if is_wedged(now_ms(), last, WEDGED_AFTER) {
                if !GAVE_UP.load(Ordering::Relaxed) {
                    recover(now_ms().saturating_sub(last));
                }
            } else if GAVE_UP.swap(false, Ordering::Relaxed) {
                tracing::warn!("transport loop turning again after the watchdog gave up");
                WEDGES.store(0, Ordering::Relaxed);
            } else if epoch().elapsed() > HEALTHY_RESET {
                WEDGES.store(0, Ordering::Relaxed);
            }
        }
    });
    if let Err(err) = spawned {
        tracing::warn!(%err, "cannot start the transport-loop watchdog");
    }
}

fn recover(stalled_ms: u64) {
    let phase = Phase::from_u8(PHASE.load(Ordering::Relaxed));
    let run = Wedges::after(wedges(), phase);
    WEDGES.store(Wedges::pack(Some(run)), Ordering::Relaxed);
    if run.gives_up() {
        GAVE_UP.store(true, Ordering::Relaxed);
        tracing::error!(
            stalled_secs = stalled_ms / 1000,
            phase = phase.as_str(),
            wedges = run.count,
            "transport loop wedged again in the same phase; re-exec cannot clear a blocked \
             syscall, so the watchdog stops re-execing. The machine is unhealthy until the loop \
             turns again: check folder access with `cctui-daemon doctor`"
        );
        return;
    }
    tracing::error!(
        wedges = run.count,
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
mod every_case;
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
    fn the_third_wedge_in_one_phase_gives_up_re_exec() {
        let first = Wedges::after(None, Phase::Serving);
        let second = Wedges::after(Some(first), Phase::Serving);
        let third = Wedges::after(Some(second), Phase::Serving);
        assert_eq!(third, Wedges { phase: Phase::Serving, count: 3 });
        assert!(!first.gives_up() && !second.gives_up());
        assert!(third.gives_up());
    }

    #[test]
    fn a_wedge_in_another_phase_starts_a_new_run() {
        let serving = Wedges { phase: Phase::Serving, count: 2 };
        let other = Wedges::after(Some(serving), Phase::Connecting);
        assert_eq!(other, Wedges { phase: Phase::Connecting, count: 1 });
        assert!(!other.gives_up());
    }

    /// The run crosses the re-exec through the environment.
    #[test]
    fn a_wedge_run_survives_its_encoding() {
        for run in
            [Wedges { phase: Phase::Serving, count: 2 }, Wedges { phase: Phase::Backoff, count: 1 }]
        {
            assert_eq!(Wedges::parse(&run.encode()), Some(run));
            assert_eq!(Wedges::unpack(Wedges::pack(Some(run))), Some(run));
        }
        assert_eq!(Wedges::unpack(Wedges::pack(None)), None);
        for junk in ["", "1", "1:0", "x:2", "1:-1", "1:300"] {
            assert_eq!(Wedges::parse(junk), None, "{junk}");
        }
    }

    #[test]
    fn phases_round_trip() {
        for p in [Phase::Connecting, Phase::Serving, Phase::Draining, Phase::Backoff] {
            assert_eq!(Phase::from_u8(p as u8), p);
        }
    }
}
