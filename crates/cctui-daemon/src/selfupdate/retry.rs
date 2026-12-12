//! Retry policy for a release whose post-swap health check failed: the same
//! version is retried with exponential backoff, at most [`MAX_ATTEMPTS`] times,
//! until a different version is offered or the daemon restarts.

use std::time::{Duration, Instant};

pub const MAX_ATTEMPTS: u32 = 3;

const BACKOFF_BASE: Duration = Duration::from_mins(5);

#[derive(Debug, PartialEq, Eq)]
pub enum Gate {
    Attempt(u32),
    Wait(Duration),
    GaveUp,
}

#[derive(Debug, Default)]
pub struct ReleaseRetry {
    version: Option<String>,
    failures: u32,
    not_before: Option<Instant>,
}

impl ReleaseRetry {
    fn track(&mut self, version: &str) {
        if self.version.as_deref() != Some(version) {
            *self = Self { version: Some(version.to_owned()), ..Self::default() };
        }
    }

    pub fn gate(&mut self, version: &str, now: Instant) -> Gate {
        self.track(version);
        if self.failures >= MAX_ATTEMPTS {
            return Gate::GaveUp;
        }
        match self.not_before {
            Some(at) if at > now => Gate::Wait(at - now),
            _ => Gate::Attempt(self.failures + 1),
        }
    }

    pub fn failed(&mut self, version: &str, now: Instant) -> Option<Duration> {
        self.track(version);
        self.failures += 1;
        if self.failures >= MAX_ATTEMPTS {
            self.not_before = None;
            return None;
        }
        let wait = BACKOFF_BASE * 2u32.pow(self.failures - 1);
        self.not_before = Some(now + wait);
        Some(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_the_third_failure_gives_up() {
        let t0 = Instant::now();
        let mut r = ReleaseRetry::default();
        assert_eq!(r.gate("1.0.0", t0), Gate::Attempt(1));
        assert_eq!(r.failed("1.0.0", t0), Some(BACKOFF_BASE));
        assert_eq!(
            r.gate("1.0.0", t0 + Duration::from_mins(1)),
            Gate::Wait(Duration::from_mins(4))
        );
        let t1 = t0 + BACKOFF_BASE;
        assert_eq!(r.gate("1.0.0", t1), Gate::Attempt(2));
        assert_eq!(r.failed("1.0.0", t1), Some(BACKOFF_BASE * 2));
        let t2 = t1 + BACKOFF_BASE * 2;
        assert_eq!(r.gate("1.0.0", t2), Gate::Attempt(3));
        assert_eq!(r.failed("1.0.0", t2), None);
        assert_eq!(r.gate("1.0.0", t2 + Duration::from_hours(24)), Gate::GaveUp);
        assert_eq!(r.gate("1.0.1", t2), Gate::Attempt(1));
    }
}
