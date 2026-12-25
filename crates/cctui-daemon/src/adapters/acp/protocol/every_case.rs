//! Every short list of permission options and every shape of the answers an agent gives.

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The kinds an option can have, one no agent has yet and one missing among them.
const KINDS: [&str; 8] = [
    "allow_once",
    "allow_always",
    "reject_once",
    "reject_always",
    "allow_turn",
    "reject_turn",
    "",
    "?",
];

fn selected(id: Option<&String>) -> Value {
    id.map_or_else(
        || json!({ "outcome": "cancelled" }),
        |id| json!({ "outcome": "selected", "optionId": id }),
    )
}

/// Yes never picks a refusal and no never anything but one, the one-time option first; an
/// unattended yes and a guard's no pick a one-time option or nothing; an option that is not on the
/// list is not picked. Every list of up to 3 of 8 kinds, an option without an id among them.
#[test]
fn an_answer_never_turns_into_its_opposite() {
    let n = KINDS.len();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for length in 0..=3 {
        for code in 0..n.pow(length) {
            cases += 1;
            let kinds: Vec<&str> = (0..length).map(|at| KINDS[code / n.pow(at) % n]).collect();
            let ids: Vec<String> = (0..kinds.len()).map(|at| format!("o{at}")).collect();
            let mut sent = vec![json!({ "name": "no id", "kind": "allow_once" })];
            sent.extend(ids.iter().zip(&kinds).map(|(id, k)| json!({ "optionId": id, "kind": k })));
            let options = parse_permission_options(&json!({ "options": sent }));
            assert_eq!(options.len(), kinds.len());
            let first = |fits: &dyn Fn(&str) -> bool| {
                kinds.iter().position(|kind| fits(kind)).map(|at| &ids[at])
            };
            let once = first(&|kind| kind == "allow_once");
            let never = first(&|kind| kind == "reject_once");
            let yes = once
                .or_else(|| first(&|kind| kind == "allow_always"))
                .or_else(|| first(&|kind| kind.starts_with("allow")))
                .or_else(|| first(&|kind| !kind.starts_with("reject")));
            let no = never
                .or_else(|| first(&|kind| kind == "reject_always"))
                .or_else(|| first(&|kind| kind.starts_with("reject")));
            assert_eq!(
                auto_allow(&options),
                once.map(|id| json!({ "outcome": selected(Some(id)) }))
            );
            let guard = guard_reject(&options, "é");
            assert_eq!(guard, json!({ "outcome": selected(never), "_meta": { "reason": "é" } }));
            for id in &ids {
                let want = Some(json!({ "outcome": selected(Some(id)) }));
                assert_eq!(permission_selected(&options, id), want);
                assert_eq!(permission_selected(&options, &format!("{id}x")), None);
            }
            for (allow, want) in [(true, yes), (false, no)] {
                let got = permission_response(&options, allow);
                if got != json!({ "outcome": selected(want) }) {
                    wrong.push((kinds.clone(), allow, got));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    searched(cases);
}

/// A turn's tokens are read from `usage`, and from the quota block when there is none, in each of
/// its spellings; what is no count is 0. Every pair of these.
#[test]
fn a_turn_counts_its_tokens_wherever_they_are() {
    let turn = |input_tokens, output_tokens, cached_read_tokens, cached_write_tokens| TurnUsage {
        input_tokens,
        output_tokens,
        cached_read_tokens,
        cached_write_tokens,
    };
    let full = json!({
        "inputTokens": 1, "outputTokens": 2, "cachedReadTokens": 3, "cachedWriteTokens": 4,
    });
    let usages = [
        (Value::Null, None),
        (json!(7), None),
        (full, Some(turn(1, 2, 3, 4))),
        (json!({ "inputTokens": -1, "outputTokens": 2 }), Some(turn(0, 2, 0, 0))),
    ];
    let quotas = [
        (Value::Null, None),
        (json!({}), None),
        (json!({ "token_count": { "input_tokens": 5, "output_tokens": 6 } }), Some((5, 6))),
        (json!({ "token_count": null, "input_tokens": 5, "output_tokens": 6 }), Some((5, 6))),
        (json!({ "inputTokens": 5, "outputTokens": 6 }), Some((5, 6))),
        (json!({ "promptTokens": 5, "candidatesTokens": 6 }), Some((5, 6))),
        (json!({ "promptTokens": 5 }), Some((5, 0))),
    ];
    let mut cases = 0;
    for (usage, counted) in &usages {
        for (quota, spent) in &quotas {
            for (stop, reason) in [(json!("refusal"), "refusal"), (Value::Null, "end_turn")] {
                cases += 1;
                let meta = json!({ "quota": quota });
                let answer = json!({ "stopReason": stop, "usage": usage, "_meta": meta });
                let from_quota = || spent.map(|(input, output)| turn(input, output, 0, 0));
                let want = PromptOutcome {
                    stop_reason: reason.to_owned(),
                    usage: counted.clone().or_else(from_quota),
                };
                assert_eq!(parse_prompt(&answer), want, "{answer}");
            }
        }
    }
    searched(cases);
}

/// Modes and models are listed in the agent's order, an entry without an id left out, and only with
/// a current one; a reattached session keeps the id it was asked for, a new one must have one.
/// Every list of up to 3 of 5 entries, in both vocabularies.
#[test]
fn a_session_lists_what_its_agent_offers() {
    let mut cases = 0;
    for (list, current, available, id) in [
        ("modes", "currentModeId", "availableModes", "id"),
        ("models", "currentModelId", "availableModels", "modelId"),
    ] {
        let choice = |name: &str, description: Option<&str>| Choice {
            id: "日本".to_owned(),
            name: name.to_owned(),
            description: description.map(str::to_owned),
        };
        let entries = [
            (json!({ id: "日本", "name": "é", "description": "x" }), Some(choice("é", Some("x")))),
            (json!({ id: "日本" }), Some(choice("", None))),
            (json!({ "name": "é" }), None),
            (json!({ id: 1 }), None),
            (json!("日本"), None),
        ];
        let n = entries.len();
        for length in 0..=3 {
            for code in 0..n.pow(length) {
                cases += 1;
                let picked: Vec<_> = (0..length).map(|at| &entries[code / n.pow(at) % n]).collect();
                let sent: Vec<&Value> = picked.iter().map(|(entry, _)| entry).collect();
                let offers = json!({ current: "now", available: sent });
                let answer = json!({ "sessionId": "theirs", list: offers });
                let want = Selection {
                    current: "now".to_owned(),
                    available: picked.iter().filter_map(|(_, read)| read.clone()).collect(),
                };
                let again = parse_reattach("ours", &answer).expect("a session");
                assert_eq!(again.session_id, "ours");
                let new = parse_new_session(&answer).expect("a session");
                assert_eq!(new.session_id, "theirs");
                for session in [again, new] {
                    let (got, other) = if list == "modes" {
                        (session.modes, session.models)
                    } else {
                        (session.models, session.modes)
                    };
                    assert_eq!((got.as_ref(), other), (Some(&want), None), "{answer}");
                }
                let unnamed = json!({ "sessionId": "", list: { available: sent } });
                assert!(parse_new_session(&unnamed).is_err());
                let kept = parse_reattach("ours", &unnamed).expect("a session");
                assert_eq!((kept.modes, kept.models), (None, None));
            }
        }
    }
    searched(cases);
}
