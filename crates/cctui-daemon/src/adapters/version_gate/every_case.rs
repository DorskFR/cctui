//! Every pair of versions, and every short history of checks, requests and work.

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Oldest first; the versions of one line are equal.
const AGES: [&[&str]; 16] = [
    &["0.9.9", "0.9.9+z"],
    &["0.10.0", "0.10"],
    &["1.0.0-1", "1-1"],
    &["1.0.0-2"],
    &["1.0.0-11"],
    &["1.0.0-alpha", "1.0.0-alpha+1"],
    &["1.0.0-alpha.1"],
    &["1.0.0-alpha.beta"],
    &["1.0.0-beta.2"],
    &["1.0.0-beta.11"],
    &["1.0.0-rc-1.1"],
    &["1.0.0", "1", "1.0", "v1.0.0", " 1.0.0\n", "1.0.0+b-1.2"],
    &["1.0.0.1"],
    &["1.0.2"],
    &["1.0.10"],
    &["2.0.0-rc.1"],
];
const UNREADABLE: [&str; 6] = ["", "x", "1.x", "1..0", "-1", "1.0.0 beta"];

/// Versions are ordered as semver says, a missing part being 0; what cannot be read is neither
/// newer nor older. A harness restarts only for a newer version: when idle at once, else, or when
/// that is unknown, later. Every pair of these.
#[test]
fn only_a_newer_version_is_worth_a_restart() {
    let all: Vec<(Option<usize>, &str)> = AGES
        .iter()
        .enumerate()
        .flat_map(|(age, names)| names.iter().map(move |n| (Some(age), *n)))
        .chain(UNREADABLE.map(|n| (None, n)))
        .collect();
    let mut cases = 0;
    for (age, local) in &all {
        for (other, running) in &all {
            let want = age.zip(*other).map(|(a, b)| a.cmp(&b));
            assert_eq!(compare_versions(local, running), want, "{local:?} and {running:?}");
            for busy in [Some(false), Some(true), None] {
                cases += 1;
                let (running, local) = ((*running).to_owned(), (*local).to_owned());
                let got = decide(Some(&running), Some(&local), busy);
                let want = match (want, busy) {
                    (Some(Ordering::Greater), Some(false)) => {
                        Decision::Cycle { running, local, escalated: false }
                    }
                    (Some(Ordering::Greater), _) => Decision::Deferred { running, local },
                    _ => Decision::Nothing,
                };
                assert_eq!(got, want);
            }
        }
        assert_eq!(decide(None, Some(local), Some(false)), Decision::Nothing);
        assert_eq!(decide(Some(local), None, Some(false)), Decision::Nothing);
    }
    for (printed, version) in [
        ("2.1.218 (Claude Code)", Some("2.1.218")),
        ("codex-cli 0.153.4\n", Some("0.153.4")),
        ("\n1.18.7 2.0", Some("1.18.7")),
        ("v1.2 is out", None),
        ("", None),
    ] {
        assert_eq!(parse_cli_version(printed).as_deref(), version);
    }
    searched(cases + 5);
}

/// What happens before a check, the versions it sees, whether work is in flight and a veto holds.
#[derive(Clone, Copy)]
struct Step {
    before: &'static str,
    seen: (Option<&'static str>, Option<&'static str>),
    busy: Busy,
    veto: bool,
    waited: Duration,
}

const STEPS: [Step; 12] = {
    const OLD: (Option<&str>, Option<&str>) = (Some("1"), Some("2"));
    const LONG: Duration = ESCALATE_AFTER;
    const fn step(before: &'static str, busy: Busy, waited: Duration) -> Step {
        Step { before, seen: OLD, busy, veto: false, waited }
    }
    let short = LONG.saturating_sub(Duration::from_secs(1));
    let idle = step("", Some(false), short);
    let busy = step("", Some(true), LONG);
    [
        idle,
        busy,
        step("", Some(true), short),
        step("", None, Duration::from_secs(1)),
        step("work", Some(true), Duration::from_secs(1)),
        step("request", Some(false), short),
        step("request", Some(true), short),
        Step { veto: true, ..busy },
        Step { seen: (Some("1"), Some("3")), ..idle },
        Step { seen: (Some("1"), Some("3")), ..busy },
        Step { seen: (Some("2"), Some("2")), ..idle },
        Step { seen: (Some("1"), None), ..idle },
    ]
};

/// An outdated harness restarts when idle, or after 30 minutes of the same deferral without work
/// or a veto, and once for a pair of versions: again only when asked, or when the versions met in
/// between. A request holds until a check does not defer. Every history of 4 of these steps, each
/// answer worked out from the history alone.
#[test]
fn a_restart_waits_for_idle_and_is_not_repeated() {
    assert_eq!(ESCALATE_AFTER.as_secs(), 30 * 60);
    let start = Instant::now();
    let n = STEPS.len();
    for code in 0..n.pow(4) {
        let mut gate = VersionGate::default();
        let mut now = start;
        // Since when the present deferral is quiet, the pair it is for, the pair last restarted.
        let (mut quiet, mut waiting, mut done) = (now, None, None);
        let mut asked = false;
        for i in 0..4 {
            let Step { before, seen, busy, veto, waited } = STEPS[code / n.pow(i) % n];
            now += waited;
            match before {
                "work" => {
                    gate.note_busy(now);
                    quiet = now;
                }
                "request" => {
                    gate.request();
                    asked = true;
                }
                _ => {}
            }
            assert_eq!(gate.requested(), asked);
            let outdated = seen.1.is_some() && seen.0 != seen.1;
            if waiting != Some(seen) {
                quiet = now;
            }
            let tired = now - quiet >= ESCALATE_AFTER && !veto;
            let defers = outdated && busy != Some(false) && !tired;
            let restarts = outdated && !defers && (asked || done != Some(seen));
            let pair = || (seen.0.unwrap().to_owned(), seen.1.unwrap().to_owned());
            let want = if defers {
                let (running, local) = pair();
                Decision::Deferred { running, local }
            } else if restarts {
                let (running, local) = pair();
                Decision::Cycle { running, local, escalated: busy != Some(false) }
            } else {
                Decision::Nothing
            };
            let got = gate.check(seen.0, seen.1, busy, veto, now);
            assert_eq!(got, want, "step {i} of {code}");
            waiting = defers.then_some(seen);
            asked &= defers;
            if restarts {
                done = Some(seen);
            } else if seen.0 == seen.1 {
                done = None;
            }
        }
    }
    searched(n.pow(4));
}

/// A check is due at first, 5 minutes after the last one, and once right after an update or a new
/// request; asking again while a request is pending changes nothing. Every history of 5 steps.
#[test]
fn a_check_is_due_every_five_minutes_or_when_asked() {
    assert_eq!(CHECK_MIN_INTERVAL.as_secs(), 5 * 60);
    let start = Instant::now();
    let waits = [Duration::ZERO, Duration::from_secs(299), CHECK_MIN_INTERVAL];
    let n = waits.len() * 3;
    for code in 0..n.pow(5) {
        let mut gate = VersionGate::default();
        let (mut now, mut last, mut pending) = (start, None, false);
        for i in 0..5 {
            let step = code / n.pow(i) % n;
            now += waits[step % 3];
            let asked = match step / 3 {
                0 => false,
                1 => {
                    gate.check_now();
                    true
                }
                _ => {
                    gate.request();
                    !std::mem::replace(&mut pending, true)
                }
            };
            let want = asked || last.is_none_or(|t| now - t >= CHECK_MIN_INTERVAL);
            assert_eq!(gate.due(now), want, "step {i} of {code}");
            if want {
                last = Some(now);
            }
        }
    }
    searched(n.pow(5));
}

/// A mismatch is worth a warning when it is not the one last warned of. Every 4 of 3 pairs.
#[test]
fn a_mismatch_is_warned_of_once() {
    let pairs = [("1", "2"), ("1", "3"), ("2", "3")];
    for code in 0..81 {
        let mut gate = VersionGate::default();
        let mut last = None;
        for i in 0..4 {
            let pair = pairs[code / 3_usize.pow(i) % 3];
            assert_eq!(gate.first_warning_for(pair.0, pair.1), last != Some(pair));
            last = Some(pair);
        }
    }
    searched(81);
}
