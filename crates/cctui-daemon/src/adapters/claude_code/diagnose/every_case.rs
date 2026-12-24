use std::time::Duration;

use cctui_proto::adapter::PermissionMode;
use serde_json::json;

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The state is the first claim that holds, in this order: a prompt a hook reported, a prompt the
/// control socket reported, a worker that is gone, the last snapshot, nothing seen. Bound: every
/// combination of the signals; texts absent, empty and set.
#[test]
fn the_state_is_the_first_claim_that_holds() {
    use VerdictSource::{Activity, Hook, Timeout};
    let texts = [None, Some(""), Some("x")];
    let mut cases = 0;
    for bits in 0..32_u8 {
        let on = |b: u8| bits & (1 << b) != 0;
        for (needs, tempo, state) in
            texts.iter().flat_map(|n| texts.iter().flat_map(|t| texts.map(|s| (*n, *t, s))))
        {
            cases += 1;
            let input = ArbitrationInput {
                pending_ask: on(0),
                parked_perm_hook: on(1),
                control_needs: needs,
                reported_dead: on(2),
                in_roster: on(3),
                state_json_on_disk: on(4),
                tempo,
                state,
            };
            let gone = on(2) || !on(3);
            let part = |t: Option<&str>| t.unwrap_or("?").to_owned();
            let claims = [
                (on(0), "blocked: awaiting ask answer".to_owned(), Hook),
                (on(1), "blocked: awaiting permission decision".to_owned(), Hook),
                (needs.is_some(), format!("blocked: {}", part(needs)), Activity),
                (
                    gone && on(4),
                    "hibernated (worker exited; revivable on reply)".to_owned(),
                    Activity,
                ),
                (on(2), "dead (claude reports process gone)".to_owned(), Activity),
                (!on(3), "ended (not in live roster, no job state on disk)".to_owned(), Activity),
                (tempo.or(state).is_some(), format!("{}/{}", part(tempo), part(state)), Activity),
                (true, "unknown (no status observed yet)".to_owned(), Timeout),
            ];
            let want = claims.into_iter().find(|c| c.0).map(|(_, text, source)| (text, source));
            assert_eq!(Some(arbitrate(&input)), want, "{input:?}");
        }
    }
    let sources = [Hook, Activity, Timeout].map(VerdictSource::as_str);
    assert_eq!(sources, ["hook", "activity", "timeout"]);
    searched(cases);
}

/// Working: a hook in the last 10 s. Hooks suspect: no such hook, but output in the last 5 s at a
/// positive rate. Idle: neither, a living worker, three quiet looks. Uncertain: anything else.
/// Bound: both sides of each limit, never seen, and a clock that ran backwards.
#[test]
fn activity_takes_the_hook_then_the_output_then_three_quiet_looks() {
    use ActivityVerdict::{HooksSuspectDead, Idle, Uncertain, Working};
    let mut cases = 0;
    for hook in [None, Some(-1), Some(0), Some(10_000), Some(10_001)] {
        for output in [None, Some(-1), Some(0), Some(5_000), Some(5_001)] {
            for rate in [0.0, 0.1, 4_000.0, f64::NAN] {
                for (alive, looks) in
                    [false, true].into_iter().flat_map(|a| [0, 2, 3, 4].map(|n| (a, n)))
                {
                    cases += 1;
                    let input = ActivityInput {
                        hook_age_ms: hook,
                        pty_last_output_age_ms: output,
                        pty_bytes_per_min: rate,
                        liveness_alive: alive,
                        idle_confirmations: looks,
                    };
                    let by_hook = matches!(hook, Some(..=10_000));
                    let by_output = matches!(output, Some(..=5_000)) && rate > 0.0;
                    let want = match (by_hook, by_output, alive && looks >= 3) {
                        (true, ..) => Working,
                        (_, true, _) => HooksSuspectDead,
                        (.., true) => Idle,
                        _ => Uncertain,
                    };
                    assert_eq!(arbitrate_activity(&input), want, "{input:?}");
                }
            }
        }
    }
    assert!(HooksSuspectDead.as_str().starts_with("hooks-suspect-dead"));
    assert_eq!(
        [Working, Idle, Uncertain].map(ActivityVerdict::as_str),
        ["working", "idle", "uncertain"]
    );
    searched(cases);
}

/// Every permission mode, every event kind the report names and one it does not, and the clock
/// before, at and after 1970 and past the last millisecond an `i64` holds.
#[test]
fn labels_and_times() {
    let modes = PermissionMode::ALL.map(permission_label);
    assert_eq!(modes, ["default", "auto", "yolo", "whip"]);
    let kinds = [
        ("session_ended", json!({ "reason": { "kind": "completed" } })),
        ("message", json!({ "payload": {} })),
        ("tool_use", json!({ "payload": {} })),
        ("status", json!({})),
        ("token_usage", json!({ "message_id": "m", "input_tokens": 1, "output_tokens": 1 })),
        ("session_model", json!({ "model": "m" })),
        ("ask_resolved", json!({})),
    ];
    for (kind, mut event) in kinds {
        event["kind"] = kind.into();
        event["local_id"] = "s".into();
        let event: AdapterEvent = serde_json::from_value(event).unwrap();
        assert_eq!(event_kind(&event), if kind == "ask_resolved" { "other" } else { kind });
    }
    let after = |ms| to_unix_ms(UNIX_EPOCH + Duration::from_millis(ms));
    assert_eq!([after(0), after(1), after(1_234)], [0, 1, 1_234]);
    assert_eq!(to_unix_ms(UNIX_EPOCH - Duration::from_millis(5)), 0);
    assert_eq!(to_unix_ms(UNIX_EPOCH + Duration::from_secs(1 << 60)), i64::MAX);
    assert!(now_unix_ms() > 1_700_000_000_000, "the clock is past 2023");
    searched(4 + 7 + 6);
}
