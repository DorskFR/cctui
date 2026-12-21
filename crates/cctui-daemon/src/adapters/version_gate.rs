//! Cycle a harness process the installed CLI has moved past. Harnesses supply
//! the versions and the busy evidence; the decision lives here.
//!
//! Busy counts can deadlock (a stale process breaks its work, which parks and
//! keeps counting), so a deferral with no busy noted for [`ESCALATE_AFTER`]
//! escalates to a cycle unless vetoed.
//!
//! A cycle only ever moves to a newer version, and a pair that one cycle did
//! not resolve is not cycled again: the restart cannot reach that version.

use std::cmp::Ordering;
use std::time::{Duration, Instant};

/// Each check shells the harness binary; upgrades land a few times a day.
pub const CHECK_MIN_INTERVAL: Duration = Duration::from_mins(5);

pub const ESCALATE_AFTER: Duration = Duration::from_mins(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Nothing,
    Deferred { running: String, local: String },
    Cycle { running: String, local: String, escalated: bool },
}

/// `Some(true)` work is in flight, `Some(false)` idle, `None` unknown.
pub type Busy = Option<bool>;

/// First whitespace token that starts with a digit: `2.1.218 (Claude Code)`,
/// `codex-cli 0.153.4`, `1.18.7`.
#[must_use]
pub fn parse_cli_version(stdout: &str) -> Option<String> {
    stdout
        .split_whitespace()
        .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_owned)
}

/// Semver precedence of two `X.Y.Z[-pre][+build]` strings; `None` when either
/// does not parse, so an unreadable version never looks newer.
#[must_use]
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (a_core, a_pre) = split_version(a)?;
    let (b_core, b_pre) = split_version(b)?;
    let width = a_core.len().max(b_core.len());
    let at = |core: &[u64], i: usize| core.get(i).copied().unwrap_or(0);
    let core = (0..width).map(|i| at(&a_core, i).cmp(&at(&b_core, i))).find(|o| o.is_ne());
    if let Some(order) = core {
        return Some(order);
    }
    Some(match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => compare_prerelease(a, b),
    })
}

fn split_version(v: &str) -> Option<(Vec<u64>, Option<&str>)> {
    let v = v.trim().trim_start_matches('v');
    let v = v.split_once('+').map_or(v, |(head, _)| head);
    let (core, pre) = v.split_once('-').map_or((v, None), |(c, p)| (c, Some(p)));
    let core = core.split('.').map(|n| n.parse().ok()).collect::<Option<Vec<u64>>>()?;
    Some((core, pre))
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut a = a.split('.');
    let mut b = b.split('.');
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if order.is_ne() {
                    return order;
                }
            }
        }
    }
}

/// A missing version decides nothing, and neither does a local version that
/// is not newer than the running one; unknown busy defers like busy does.
#[must_use]
pub fn decide(running: Option<&str>, local: Option<&str>, busy: Busy) -> Decision {
    let (Some(running), Some(local)) = (running, local) else {
        return Decision::Nothing;
    };
    if compare_versions(local, running) != Some(Ordering::Greater) {
        return Decision::Nothing;
    }
    let (running, local) = (running.to_owned(), local.to_owned());
    if busy == Some(false) {
        Decision::Cycle { running, local, escalated: false }
    } else {
        Decision::Deferred { running, local }
    }
}

#[derive(Debug, Default)]
pub struct VersionGate {
    last_check: Option<Instant>,
    /// A manual restart request: a cycle happens at the first idle check.
    /// Cleared once the versions agree or the cycle runs.
    requested: bool,
    /// The request's first check skips the interval; once deferred, re-checks
    /// keep the interval, since a drain waiting on hours of work gains little
    /// from probing the harness every reconcile.
    skip_interval: bool,
    /// Deferred pair and when work was last noted busy (or the deferral
    /// began), whichever is later.
    deferred: Option<(String, String, Instant)>,
    warned: Option<(String, String)>,
    vetoed: Option<(String, String)>,
    /// The pair last cycled. Seeing it again means the cycle did not move the
    /// running version, so it is not repeated unless a restart is requested.
    cycled: Option<(String, String)>,
}

impl VersionGate {
    /// Whether [`CHECK_MIN_INTERVAL`] has elapsed, or a restart was just
    /// requested; records `now` when it has.
    pub fn due(&mut self, now: Instant) -> bool {
        let permit = std::mem::take(&mut self.skip_interval)
            || self.last_check.is_none_or(|t| now.duration_since(t) >= CHECK_MIN_INTERVAL);
        if permit {
            self.last_check = Some(now);
        }
        permit
    }

    /// Reset the escalation clock: escalation requires quiescence across the
    /// whole window, not just at check time.
    pub const fn note_busy(&mut self, now: Instant) {
        if let Some((_, _, since)) = self.deferred.as_mut() {
            *since = now;
        }
    }

    /// Ask for a cycle at the first idle check, checking now rather than at
    /// the next interval. Repeating a pending request changes nothing. Never
    /// turns a busy deferral into a cycle: the request only waits.
    pub const fn request(&mut self) {
        if !self.requested {
            self.requested = true;
            self.skip_interval = true;
        }
    }

    /// Let the next [`Self::due`] pass regardless of the interval, e.g. right
    /// after an update moved the installed binary.
    pub const fn check_now(&mut self) {
        self.skip_interval = true;
    }

    #[must_use]
    pub const fn requested(&self) -> bool {
        self.requested
    }

    #[must_use]
    pub fn check(
        &mut self,
        running: Option<&str>,
        local: Option<&str>,
        busy: Busy,
        veto: bool,
        now: Instant,
    ) -> Decision {
        let decision = self.escalate(decide(running, local, busy), now, veto);
        let decision = self.once_per_pair(decision, running.is_some() && local.is_some());
        if !matches!(decision, Decision::Deferred { .. }) {
            self.requested = false;
        }
        decision
    }

    /// A missing version keeps the memory: a probe that fails once must not
    /// re-arm a cycle that already proved useless.
    fn once_per_pair(&mut self, decision: Decision, both_known: bool) -> Decision {
        match decision {
            Decision::Cycle { running, local, escalated } => {
                let pair = (running, local);
                if self.cycled.as_ref() == Some(&pair) && !self.requested {
                    return Decision::Nothing;
                }
                let (running, local) = pair.clone();
                self.cycled = Some(pair);
                Decision::Cycle { running, local, escalated }
            }
            Decision::Nothing => {
                if both_known {
                    self.cycled = None;
                }
                Decision::Nothing
            }
            deferred @ Decision::Deferred { .. } => deferred,
        }
    }

    /// Upgrade a deferral of the same pair that sat [`ESCALATE_AFTER`] to a
    /// cycle; any other decision clears the clock. `veto` holds the deferral
    /// but leaves the clock armed, so the cycle happens once it lifts.
    #[must_use]
    pub fn escalate(&mut self, decision: Decision, now: Instant, veto: bool) -> Decision {
        let Decision::Deferred { running, local } = decision else {
            self.deferred = None;
            return decision;
        };
        let due = match &self.deferred {
            Some((r, l, since)) if *r == running && *l == local => {
                now.duration_since(*since) >= ESCALATE_AFTER
            }
            _ => {
                self.deferred = Some((running.clone(), local.clone(), now));
                false
            }
        };
        if !due {
            return Decision::Deferred { running, local };
        }
        if veto {
            if first_for(&mut self.vetoed, &running, &local) {
                tracing::warn!(
                    %running,
                    %local,
                    "version mismatch is past the escalation window but cycling is vetoed; \
                     deferring until the veto lifts"
                );
            }
            return Decision::Deferred { running, local };
        }
        self.deferred = None;
        Decision::Cycle { running, local, escalated: true }
    }

    /// True the first time this exact mismatch is seen, so a deferral logs
    /// once instead of every check.
    pub fn first_warning_for(&mut self, running: &str, local: &str) -> bool {
        first_for(&mut self.warned, running, local)
    }
}

fn first_for(seen: &mut Option<(String, String)>, running: &str, local: &str) -> bool {
    let pair = (running.to_owned(), local.to_owned());
    if seen.as_ref() == Some(&pair) {
        return false;
    }
    *seen = Some(pair);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deferred(r: &str, l: &str) -> Decision {
        Decision::Deferred { running: r.into(), local: l.into() }
    }

    fn cycle(r: &str, l: &str, escalated: bool) -> Decision {
        Decision::Cycle { running: r.into(), local: l.into(), escalated }
    }

    #[test]
    fn parses_the_first_numeric_token() {
        assert_eq!(parse_cli_version("1.18.7\n").as_deref(), Some("1.18.7"));
        assert_eq!(parse_cli_version(""), None);
        assert_eq!(parse_cli_version("some unexpected banner"), None);
    }

    #[test]
    fn decision_table() {
        assert_eq!(decide(Some("1"), Some("1"), Some(false)), Decision::Nothing);
        assert_eq!(decide(Some("1"), Some("1"), Some(true)), Decision::Nothing);
        assert_eq!(decide(None, Some("2"), Some(false)), Decision::Nothing);
        assert_eq!(decide(Some("1"), None, Some(false)), Decision::Nothing);
        assert_eq!(decide(Some("1"), Some("2"), Some(false)), cycle("1", "2", false));
        assert_eq!(decide(Some("1"), Some("2"), Some(true)), deferred("1", "2"));
        assert_eq!(decide(Some("1"), Some("2"), None), deferred("1", "2"));
    }

    #[test]
    fn due_permits_first_then_backs_off() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        assert!(g.due(t0));
        assert!(!g.due(t0 + Duration::from_secs(1)));
        assert!(g.due(t0 + CHECK_MIN_INTERVAL));
    }

    #[test]
    fn a_deferral_escalates_after_the_quiet_window() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        assert_eq!(g.escalate(deferred("1", "2"), t0, false), deferred("1", "2"));
        assert_eq!(
            g.escalate(deferred("1", "2"), t0 + ESCALATE_AFTER, false),
            cycle("1", "2", true)
        );
    }

    #[test]
    fn noted_busy_resets_the_clock() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        g.note_busy(t0);
        let _ = g.escalate(deferred("1", "2"), t0, false);
        g.note_busy(t0 + ESCALATE_AFTER);
        assert_eq!(g.escalate(deferred("1", "2"), t0 + ESCALATE_AFTER, false), deferred("1", "2"));
        assert_eq!(
            g.escalate(deferred("1", "2"), t0 + ESCALATE_AFTER * 2, false),
            cycle("1", "2", true)
        );
    }

    #[test]
    fn a_new_pair_or_a_resolution_restarts_the_clock() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        let _ = g.escalate(deferred("1", "2"), t0, false);
        assert_eq!(g.escalate(deferred("1", "3"), t0 + ESCALATE_AFTER, false), deferred("1", "3"));
        let _ = g.escalate(Decision::Nothing, t0 + ESCALATE_AFTER, false);
        assert_eq!(
            g.escalate(deferred("1", "3"), t0 + ESCALATE_AFTER * 2, false),
            deferred("1", "3")
        );
    }

    #[test]
    fn a_veto_holds_the_cycle_but_keeps_the_clock_armed() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        let _ = g.escalate(deferred("1", "2"), t0, true);
        assert_eq!(g.escalate(deferred("1", "2"), t0 + ESCALATE_AFTER, true), deferred("1", "2"));
        assert_eq!(
            g.escalate(deferred("1", "2"), t0 + ESCALATE_AFTER, false),
            cycle("1", "2", true)
        );
    }

    /// The manual "restart when idle" action: it skips the interval but still
    /// never cycles over live work, and it stays armed until the cycle runs.
    #[test]
    fn a_requested_restart_waits_for_idle_and_then_clears() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        assert!(g.due(t0));
        assert!(!g.due(t0 + Duration::from_secs(1)));
        g.request();
        let t1 = t0 + Duration::from_secs(2);
        assert!(g.due(t1));
        assert_eq!(g.check(Some("1"), Some("2"), Some(true), false, t1), deferred("1", "2"));
        assert!(g.requested(), "busy keeps the request armed");
        assert!(g.due(t1 + CHECK_MIN_INTERVAL));
        assert_eq!(g.check(Some("1"), Some("2"), Some(false), false, t1), cycle("1", "2", false));
        assert!(!g.requested(), "the cycle consumed the request");
        assert!(!g.due(t0 + Duration::from_secs(4)));

        g.request();
        assert_eq!(g.check(Some("2"), Some("2"), Some(false), false, t0), Decision::Nothing);
        assert!(!g.requested(), "nothing to restart clears the request");
    }

    /// Only the request's first check skips the interval: a drain deferred by
    /// hours of work re-probes every [`CHECK_MIN_INTERVAL`], not every reconcile,
    /// even though the claude wrapper re-requests after each deferral.
    #[test]
    fn a_deferred_request_rechecks_at_the_normal_interval() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        g.request();
        assert!(g.due(t0));
        assert_eq!(g.check(Some("1"), Some("2"), Some(true), false, t0), deferred("1", "2"));
        g.request();
        assert!(!g.due(t0 + Duration::from_secs(45)), "a pending request re-arms nothing");
        assert!(!g.due((t0 + CHECK_MIN_INTERVAL).checked_sub(Duration::from_secs(1)).unwrap()));
        assert!(g.due(t0 + CHECK_MIN_INTERVAL));
        assert!(g.requested(), "the request still waits for idle");
    }

    #[test]
    fn decide_never_cycles_to_an_older_version() {
        for busy in [Some(false), Some(true), None] {
            assert_eq!(decide(Some("0.177.4"), Some("0.177.3"), busy), Decision::Nothing);
            assert_eq!(decide(Some("2.1.220"), Some("2.1.99"), busy), Decision::Nothing);
            assert_eq!(decide(Some("1.0.0"), Some("1.0.0-rc.1"), busy), Decision::Nothing);
            assert_eq!(decide(Some("1.0"), Some("1.0.0"), busy), Decision::Nothing);
            assert_eq!(decide(Some("1.0.0"), Some("garbage"), busy), Decision::Nothing);
        }
        assert_eq!(
            decide(Some("2.1.99"), Some("2.1.220"), Some(false)),
            cycle("2.1.99", "2.1.220", false)
        );
        assert_eq!(
            decide(Some("1.0.0-rc.1"), Some("1.0.0"), Some(false)),
            cycle("1.0.0-rc.1", "1.0.0", false)
        );
    }

    #[test]
    fn versions_order_by_semver_precedence() {
        use Ordering::{Equal, Greater, Less};
        let cases = [
            ("0.177.4", "0.177.3", Greater),
            ("0.10.0", "0.9.9", Greater),
            ("1.0.0", "1.0.0+build.7", Equal),
            ("1.0.0-alpha", "1.0.0-alpha.1", Less),
            ("1.0.0-alpha.1", "1.0.0-alpha.beta", Less),
            ("1.0.0-beta.2", "1.0.0-beta.11", Less),
            ("1.0.0-rc.1", "1.0.0", Less),
            ("v1.2.3", "1.2.3", Equal),
        ];
        for (a, b, want) in cases {
            assert_eq!(compare_versions(a, b), Some(want), "{a} vs {b}");
            assert_eq!(compare_versions(b, a), Some(want.reverse()), "{b} vs {a}");
        }
        assert_eq!(compare_versions("1.x", "1.0"), None);
    }

    /// A restart that brings back the same running version would otherwise
    /// cycle again at every check.
    #[test]
    fn an_unresolved_pair_cycles_once_until_versions_change_or_a_restart_is_requested() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        let idle = |g: &mut VersionGate| g.check(Some("1"), Some("2"), Some(false), false, t0);
        assert_eq!(idle(&mut g), cycle("1", "2", false));
        assert_eq!(idle(&mut g), Decision::Nothing);
        assert_eq!(g.check(Some("1"), None, Some(false), false, t0), Decision::Nothing);
        assert_eq!(idle(&mut g), Decision::Nothing, "a failed probe does not re-arm the cycle");
        g.request();
        assert_eq!(idle(&mut g), cycle("1", "2", false), "a requested restart retries");
        assert_eq!(idle(&mut g), Decision::Nothing);
        assert_eq!(g.check(Some("2"), Some("2"), Some(false), false, t0), Decision::Nothing);
        assert_eq!(idle(&mut g), cycle("1", "2", false), "a resolved pair re-arms");
    }

    #[test]
    fn check_now_skips_one_interval() {
        let mut g = VersionGate::default();
        let t0 = Instant::now();
        assert!(g.due(t0));
        g.check_now();
        assert!(g.due(t0 + Duration::from_secs(1)));
        assert!(!g.due(t0 + Duration::from_secs(2)));
    }

    #[test]
    fn warns_once_per_version_pair() {
        let mut g = VersionGate::default();
        assert!(g.first_warning_for("1", "2"));
        assert!(!g.first_warning_for("1", "2"));
        assert!(g.first_warning_for("1", "3"));
    }
}
