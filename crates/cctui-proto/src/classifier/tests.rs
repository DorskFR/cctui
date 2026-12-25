//! Every combination of the signals a session can carry.

use super::*;

const TEMPOS: [Option<&str>; 6] =
    [None, Some("active"), Some("idle"), Some("blocked"), Some("hibernated"), Some("new-word")];
const STATES: [Option<&str>; 10] = [
    None,
    Some("working"),
    Some("running"),
    Some("done"),
    Some("stopped"),
    Some("killed"),
    Some("failed"),
    Some("idle"),
    Some("blocked"),
    Some("adopted"),
];
const ACTIVITIES: [Option<&str>; 5] =
    [None, Some("success"), Some("failure"), Some("stopped"), Some("needs_input")];
const PR: &str = "https://example.com/pull/1";

fn child(kind: &str) -> [SessionChild; 1] {
    [SessionChild { id: "1".into(), href: PR.into(), kind: kind.into() }]
}

const fn red_pr() -> PrStatus<'static> {
    PrStatus {
        state: "OPEN",
        checks_passed: 1,
        checks_failed: 1,
        checks_pending: 0,
        review: "APPROVED",
    }
}

/// An ended row is completed, an account at its limit needs its user, a busy user hint is work.
/// Past those: it is working while a turn runs or nothing was ever reported, unless a verdict or a
/// wait stands against it; it needs its user when it waits or is idle with a pull request in
/// trouble; else it is completed.
#[test]
fn a_session_is_in_the_one_group_its_signals_say() {
    let children = child("pr");
    let mut cases = 0;
    for tempo in TEMPOS {
        for state in STATES {
            for activity in ACTIVITIES {
                let finished = matches!(state, Some("done" | "stopped" | "killed" | "failed"));
                let failed = matches!(activity, Some("failure" | "stopped"));
                let succeeded = activity == Some("success");
                assert_eq!(reports_finished(state, activity), finished || failed || succeeded);
                let turn_runs = tempo == Some("active")
                    || (tempo != Some("hibernated")
                        && matches!(state, Some("working" | "running")));
                let silent = (tempo, state, activity) == (None, None, None);
                for q in [None, Some("busy"), Some("waiting")] {
                    for trouble in [false, true] {
                        for (ended, limited) in
                            [(false, false), (false, true), (true, false), (true, true)]
                        {
                            cases += 1;
                            let input = ClassifyInput {
                                tempo,
                                state,
                                activity,
                                children: &children,
                                q,
                                soft_limit_blocked: limited.then_some("weekly"),
                                ended,
                            };
                            let cache: HashMap<String, PrStatus<'_>> =
                                trouble.then(|| (PR.to_owned(), red_pr())).into_iter().collect();
                            let waits = q == Some("waiting")
                                || (trouble && !turn_runs && !finished)
                                || (tempo == Some("blocked") && !succeeded);
                            let want = if ended {
                                Bucket::Done
                            } else if limited {
                                Bucket::Blocked
                            } else if q == Some("busy") {
                                Bucket::Working
                            } else if !failed && waits {
                                Bucket::Blocked
                            } else if !failed && !succeeded && (turn_runs || silent) {
                                Bucket::Working
                            } else {
                                Bucket::Done
                            };
                            assert_eq!(classify(&input, &cache), want, "{input:?} pr {trouble}");
                        }
                    }
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// An open pull request the cache knows needs its user when a check failed, or when it is not
/// approved and still has checks running or a review to get.
#[test]
fn a_pull_request_in_trouble_is_an_open_one_with_a_failure_or_a_missing_review() {
    let mut cases = 0;
    for state in ["OPEN", "MERGED", "CLOSED"] {
        for review in ["APPROVED", "REVIEW_REQUIRED", "CHANGES_REQUESTED", ""] {
            for (checks_failed, checks_pending) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                for kind in ["pr", "issue"] {
                    for known in [false, true] {
                        cases += 1;
                        let status = OwnedPrStatus {
                            state: state.into(),
                            checks_passed: 3,
                            checks_failed,
                            checks_pending,
                            review: review.into(),
                        };
                        let cache = PrStatusCache::new();
                        cache.upsert(PR, status.clone());
                        if !known {
                            cache.remove(PR);
                        }
                        let input = ClassifyInput {
                            state: Some("idle"),
                            children: &[child("branch"), child(kind)].concat(),
                            ..ClassifyInput::default()
                        };
                        let missing = review == "REVIEW_REQUIRED"
                            || (review != "APPROVED" && checks_pending == 1);
                        let trouble = state == "OPEN" && (checks_failed == 1 || missing);
                        let want = if trouble && kind == "pr" && known {
                            Bucket::Blocked
                        } else {
                            Bucket::Done
                        };
                        let snapshot = cache.snapshot();
                        let got = classify(&input, &PrStatusCache::borrow_map(&snapshot));
                        assert_eq!(got, want, "{status:?} {kind} known {known}");
                    }
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[test]
fn a_group_has_one_name_on_the_wire_and_one_on_screen() {
    for (bucket, wire, label) in [
        (Bucket::Working, "\"working\"", "Working"),
        (Bucket::Blocked, "\"blocked\"", "Needs input"),
        (Bucket::Done, "\"done\"", "Completed"),
    ] {
        assert_eq!(serde_json::to_string(&bucket).unwrap(), wire);
        assert_eq!(serde_json::from_str::<Bucket>(wire).unwrap(), bucket);
        assert_eq!(bucket.label(), label);
    }
    assert_eq!(serde_json::from_str::<Bucket>("\"review\"").unwrap(), Bucket::Blocked);
}
