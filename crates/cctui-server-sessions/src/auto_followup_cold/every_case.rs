//! Every stored setting, every reported state, and every way an answer reaches a follow-up.

use super::*;
use serde_json::json;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The setting says what a cold send does; unknown is `auto`. The key of today counts wherever it
/// stands, even with nonsense in it, else what the old key meant. Every pair of the two.
#[test]
fn the_setting_of_today_counts_before_the_old_one() {
    use ColdFollowup::{Auto, Modal, Off, Offer};
    let today = [
        ("auto", Auto),
        ("modal", Modal),
        ("offer", Offer),
        ("off", Off),
        ("Off", Auto),
        ("", Auto),
    ];
    let before = [("default", Modal), ("off", Off), ("auto", Auto), ("offer", Auto), ("x", Auto)];
    let mut cases = 0;
    for (old, old_means) in before.map(|(v, m)| (json!(v), m)).into_iter().chain([(json!(7), Auto)])
    {
        let of = |display: Value| ColdFollowup::of_settings(&json!({"display": display}));
        assert_eq!(of(json!({"followupWhenCold": old})), old_means, "{old}");
        let odd = [(json!(null), Auto), (json!(true), Auto)];
        for (new, means) in today.map(|(v, m)| (json!(v), m)).into_iter().chain(odd) {
            cases += 1;
            let got = of(json!({"coldFollowup": new, "followupWhenCold": old}));
            assert_eq!(got, means, "{new} over {old}");
            assert_eq!(got.follows_up(), [Auto, Modal].contains(&means));
        }
    }
    for nothing in [json!(null), json!({}), json!({"display": null}), json!({"display": "off"})] {
        cases += 1;
        assert_eq!(ColdFollowup::of_settings(&nothing), Auto, "{nothing}");
    }
    searched(cases);
}

/// Cold is more than the cache's time after the last turn, to the second and past it; with no turn
/// yet, or one ahead of the clock, nothing is cold.
#[test]
fn cold_starts_after_the_cache_time() {
    let now = DateTime::from_timestamp(1_788_177_600, 0).unwrap();
    let mut cases = 0;
    for ttl in [0, 300, 3_600, u32::MAX] {
        assert!(!is_cold(None, now, ttl));
        for past in [-5_000, -1, 0, 1, 1_000] {
            cases += 1;
            let at = now - Duration::seconds(i64::from(ttl)) - Duration::milliseconds(past);
            assert_eq!(is_cold(Some(at), now, ttl), past > 0, "{ttl} s and {past} ms");
        }
    }
    searched(cases + 4);
}

/// A session is in a turn while its worker runs and says it works: an active tempo, or a working
/// state that is not parked, and no finished activity. Every mix of what can be reported.
#[test]
fn a_session_in_a_turn_is_never_followed_up() {
    let tempos = [None, Some("active"), Some("idle"), Some("blocked"), Some("hibernated")];
    let states = [None, Some("working"), Some("running"), Some("done"), Some("stopped")];
    let activities = [None, Some("tool"), Some("failure"), Some("stopped"), Some("success")];
    let mut cases = 0;
    for status in ["active", "new", "inactive"] {
        for tempo in tempos {
            for state in states {
                for activity in activities {
                    cases += 1;
                    let row = ColdRow {
                        adapter_id: None,
                        model: None,
                        short_cache: false,
                        child: false,
                        settings: None,
                        last_turn_at: None,
                        status: status.to_owned(),
                        tempo: tempo.map(str::to_owned),
                        agent_state: state.map(str::to_owned),
                        activity: activity.map(str::to_owned),
                    };
                    let busy = tempo == Some("active")
                        || (matches!(state, Some("working" | "running"))
                            && !matches!(tempo, Some("blocked" | "hibernated")));
                    let over = matches!(activity, Some("failure" | "stopped" | "success"));
                    let want = status != "inactive" && busy && !over;
                    assert_eq!(row.working(), want, "{status} {tempo:?} {state:?} {activity:?}");
                }
            }
        }
    }
    searched(cases);
}

fn ask(question: &str, questions: Option<Value>) -> PendingAsk {
    PendingAsk {
        session_id: "s".to_owned(),
        question: question.to_owned(),
        questions,
        preamble: None,
        prompt_id: None,
        received_at: Utc::now(),
    }
}

/// The follow-up reads each question with the labels picked for it, but only if every pick is one
/// of the options and every question has one: else the typed text, under its question unless it
/// quotes it. No answer is lost. Every pair of picks for two questions, and every shape of an ask.
#[test]
fn an_answer_reaches_the_follow_up_whole() {
    let questions = json!([
        {"question": "Which?", "header": "DB", "options": [{"label": "A"}, {"label": "B"}]},
        {"question": "Why?", "header": "", "options": [{"label": "C"}, {"nolabel": 1}]},
    ]);
    let picks: [&[usize]; 8] = [&[], &[0], &[1], &[0, 1], &[1, 0], &[2], &[0, 2], &[9, 9]];
    let first = [None, Some("A"), Some("B"), Some("A, B"), Some("B, A"), None, None, None];
    let second = [None, Some("C"), None, None, None, None, None, None];
    let lead = ask_instruction(None, None, "");
    let mut cases = 0;
    let mut check =
        |ask: Option<&PendingAsk>, picks: Option<&[Vec<usize>]>, text: &str, want: &str| {
            cases += 1;
            let got = ask_instruction(ask, picks, text);
            assert_eq!(got.strip_prefix(lead.as_str()), Some(want), "{picks:?} {text:?}");
        };
    let asked = ask(" Which? ", Some(questions));
    for (a, one) in picks.iter().zip(first) {
        for (b, two) in picks.iter().zip(second) {
            let want = one.zip(two).map_or_else(
                || "Which?\n→ typed".to_owned(),
                |(one, two)| format!("**DB** — Which?\n→ {one}\n\nWhy?\n→ {two}"),
            );
            check(Some(&asked), Some(&[a.to_vec(), b.to_vec()]), " typed ", &want);
        }
    }
    let picked = [vec![0]];
    for short in [&picked[..], &[]] {
        check(Some(&asked), Some(short), "typed", "Which?\n→ typed");
    }
    for shape in [None, Some(json!(null)), Some(json!([])), Some(json!([{"question": "Which?"}]))] {
        let odd = ask("Which?", shape);
        for picks in [None, Some(&picked[..]), Some(&[][..])] {
            check(Some(&odd), picks, "typed", "Which?\n→ typed");
            check(Some(&odd), picks, "Which?\n→ B\n", "Which?\n→ B");
        }
    }
    check(Some(&ask("", None)), None, "typed", "typed");
    check(None, Some(&picked), " typed", "typed");
    searched(cases);
}
