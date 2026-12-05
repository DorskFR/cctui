use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::super::session_registry;

/// Hooks, MCP and a spare claim can take minutes before a worker writes its
/// job state or settles in `list`.
pub(super) const BOOT_GRACE: Duration = Duration::from_mins(3);

#[derive(Debug)]
pub(super) struct BootGrace {
    grace: Duration,
    first_seen: HashMap<String, Instant>,
    worker_alive: fn(&str) -> bool,
}

impl Default for BootGrace {
    fn default() -> Self {
        Self::new(BOOT_GRACE, registered_live)
    }
}

impl BootGrace {
    pub(super) fn new(grace: Duration, worker_alive: fn(&str) -> bool) -> Self {
        Self { grace, first_seen: HashMap::new(), worker_alive }
    }

    pub(super) fn note(&mut self, short: &str, now: Instant) {
        self.first_seen.entry(short.to_owned()).or_insert(now);
    }

    pub(super) fn forget(&mut self, short: &str) {
        self.first_seen.remove(short);
    }

    pub(super) fn hold(&self, short: &str, now: Instant) -> Option<&'static str> {
        let booting = self
            .first_seen
            .get(short)
            .is_some_and(|at| now.saturating_duration_since(*at) < self.grace);
        if booting {
            Some("within the boot grace period")
        } else if (self.worker_alive)(short) {
            Some("its worker process is still alive")
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(super) const fn expire(&mut self) {
        self.grace = Duration::ZERO;
    }
}

fn registered_live(short: &str) -> bool {
    session_registry::default_dir()
        .is_some_and(|dir| session_registry::live_pid_for_job(&dir, short).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn dead(_: &str) -> bool {
        false
    }

    const fn alive(_: &str) -> bool {
        true
    }

    #[test]
    fn a_young_short_is_held_and_released_after_the_grace() {
        let mut g = BootGrace::new(Duration::from_mins(1), dead);
        let t = Instant::now();
        g.note("w1", t);
        assert!(g.hold("w1", t + Duration::from_secs(59)).is_some());
        assert_eq!(g.hold("w1", t + Duration::from_mins(1)), None);
    }

    #[test]
    fn a_second_sighting_does_not_restart_the_grace() {
        let mut g = BootGrace::new(Duration::from_mins(1), dead);
        let t = Instant::now();
        g.note("w1", t);
        g.note("w1", t + Duration::from_secs(50));
        assert_eq!(g.hold("w1", t + Duration::from_secs(61)), None);
    }

    #[test]
    fn a_live_worker_process_is_held_past_the_grace() {
        let g = BootGrace::new(Duration::ZERO, alive);
        assert_eq!(g.hold("w1", Instant::now()), Some("its worker process is still alive"));
    }
}
