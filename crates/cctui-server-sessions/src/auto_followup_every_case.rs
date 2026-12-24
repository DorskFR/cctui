//! Every case of when a session goes on in a follow-up by itself.

use cctui_proto::api::auto_followup::{
    AutoFollowupOverride, AutoFollowupSetting, AutoFollowupThreshold, ContextWindow, FollowupHold,
    SendFollowup, ThresholdUnit, WindowSource,
};
use cctui_proto::classifier::{Bucket, ClassifyInput, classify};
use serde_json::{Value, json};

use super::{Hold, Signals, fires, hold, pin_holds, setting_of, shown_hold, threshold_at};

const HOLDS: [Option<Hold>; 6] = [
    None,
    Some(Hold::Closed),
    Some(Hold::Child),
    Some(Hold::Pinned),
    Some(Hold::Busy),
    Some(Hold::Waiting),
];

const fn threshold(unit: ThresholdUnit, value: u64) -> AutoFollowupThreshold {
    AutoFollowupThreshold { unit, value }
}

const THRESHOLDS: [AutoFollowupThreshold; 4] = [
    threshold(ThresholdUnit::Tokens, 1),
    threshold(ThresholdUnit::Tokens, 150_000),
    threshold(ThresholdUnit::Percent, 1),
    threshold(ThresholdUnit::Percent, 80),
];

/// A closed session and a child never follow up. A pin holds the rest, then a running turn, then
/// one stopped halfway: at a prompt that is open or at an account's limit.
#[test]
fn a_session_is_held_for_the_first_reason_that_applies() {
    let mut cases = 0;
    let mut running = 0;
    for status in
        ["new", "active", "inactive", "archived", "draft", "ended", "failed", "queued", "new-word"]
    {
        let open = matches!(status, "new" | "active" | "inactive" | "new-word");
        for tempo in [None, Some("active"), Some("idle"), Some("blocked"), Some("hibernated")] {
            for agent_state in [None, Some("working"), Some("idle"), Some("blocked"), Some("done")]
            {
                for activity in [None, Some("success"), Some("failure"), Some("needs_input")] {
                    for flags in 0..16_u8 {
                        cases += 1;
                        let flag = |n: u8| flags & (1 << n) != 0;
                        let (ended, pinned, child, limited) = (flag(0), flag(1), flag(2), flag(3));
                        let signals = Signals {
                            status,
                            ended,
                            pinned,
                            child,
                            tempo,
                            agent_state,
                            activity,
                            soft_limit: limited.then_some("weekly"),
                        };
                        let input = ClassifyInput {
                            tempo,
                            state: agent_state,
                            activity,
                            ..ClassifyInput::default()
                        };
                        let runs = classify(&input, &std::collections::HashMap::new());
                        let prompt_open = tempo == Some("blocked")
                            && !matches!(activity, Some("success" | "failure"));
                        let want = if ended || !open {
                            Some(Hold::Closed)
                        } else if child {
                            Some(Hold::Child)
                        } else if pinned {
                            Some(Hold::Pinned)
                        } else if limited || prompt_open {
                            Some(Hold::Waiting)
                        } else if runs == Bucket::Working {
                            Some(Hold::Busy)
                        } else {
                            None
                        };
                        running += usize::from(want == Some(Hold::Busy));
                        assert_eq!(hold(&signals), want, "{signals:?}");
                    }
                }
            }
        }
    }
    assert!(running >= 50, "{running}");
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A follow-up starts exactly when it is switched on, nothing holds the session, there is a text
/// to send, and the context has reached the threshold. A percent needs a window that is not a
/// guess. What holds it is shown only where the threshold would apply without it.
#[test]
fn a_followup_starts_at_its_threshold_and_never_before() {
    let mut cases = 0;
    let windows = [
        None,
        Some(WindowSource::Known),
        Some(WindowSource::Observed),
        Some(WindowSource::Assumed),
    ];
    for enabled in [false, true] {
        for threshold in THRESHOLDS {
            for source in windows {
                let setting = AutoFollowupSetting { enabled, threshold };
                let window = source.map(|source| ContextWindow { tokens: 200_000, source });
                let known = matches!(source, Some(WindowSource::Known | WindowSource::Observed));
                let limit = match threshold.unit {
                    ThresholdUnit::Tokens => Some(threshold.value),
                    ThresholdUnit::Percent => known.then_some(2_000 * threshold.value),
                }
                .filter(|_| enabled);
                for held in HOLDS {
                    let at = threshold_at(setting, window, held);
                    assert_eq!(
                        at,
                        limit.filter(|_| held.is_none()),
                        "{setting:?} {window:?} {held:?}"
                    );
                    let shown = match held {
                        Some(Hold::Pinned) => Some(FollowupHold::Pinned),
                        Some(Hold::Busy) => Some(FollowupHold::Busy),
                        Some(Hold::Waiting) => Some(FollowupHold::Waiting),
                        _ => None,
                    };
                    assert_eq!(
                        shown_hold(setting, window, held),
                        shown.filter(|_| limit.is_some())
                    );
                    let edge = limit.unwrap_or(5);
                    for context in [None, Some(edge - 1), Some(edge), Some(u64::MAX)] {
                        for text in ["go on", " \n"] {
                            for send in [SendFollowup::Auto, SendFollowup::Never] {
                                cases += 1;
                                let want = held.is_none()
                                    && send == SendFollowup::Auto
                                    && text == "go on"
                                    && limit.is_some_and(|l| context.is_some_and(|c| c >= l));
                                assert_eq!(fires(send, text, context, at), want);
                            }
                        }
                    }
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Only a threshold of the session's own, not switched off, wins over its pin.
#[test]
fn a_pin_holds_unless_the_session_has_its_own_threshold() {
    for pinned in [false, true] {
        assert_eq!(pin_holds(pinned, None), pinned);
        for enabled in [None, Some(false), Some(true)] {
            for own in [None, Some(THRESHOLDS[0])] {
                let over = AutoFollowupOverride { enabled, threshold: own };
                let wins = own.is_some() && enabled != Some(false);
                assert_eq!(pin_holds(pinned, Some(&over)), pinned && !wins, "{over:?}");
            }
        }
    }
}

/// A stored setting or override counts as a whole or not at all.
#[test]
fn a_stored_setting_counts_only_when_all_of_it_is_valid() {
    let off = AutoFollowupSetting::default();
    let numbers = [json!(null), json!(-1), json!(0), json!(1), json!(100), json!(101), json!("5")];
    for enabled in [json!(null), json!(false), json!(true), json!("yes")] {
        for unit in ["tokens", "percent", "pages"] {
            for value in &numbers {
                let stored =
                    json!({ "enabled": enabled, "threshold": { "unit": unit, "value": value } });
                let number = value.as_u64().filter(|v| *v > 0 && (unit == "tokens" || *v <= 100));
                let number = number.filter(|_| unit != "pages");
                let unit =
                    if unit == "tokens" { ThresholdUnit::Tokens } else { ThresholdUnit::Percent };
                let own = number.map(|v| threshold(unit, v));
                let want = enabled
                    .as_bool()
                    .zip(own)
                    .map(|(enabled, threshold)| AutoFollowupSetting { enabled, threshold });
                assert_eq!(
                    setting_of(&json!({ "autoFollowup": stored })),
                    want.unwrap_or(off),
                    "{stored}"
                );
                let over = super::override_of(&json!({ "auto_followup": stored }));
                let want = own.filter(|_| enabled.is_null() || enabled.is_boolean()).map(|t| {
                    AutoFollowupOverride { enabled: enabled.as_bool(), threshold: Some(t) }
                });
                assert_eq!(over, want, "{stored}");
            }
        }
    }
    for nothing in [Value::Null, json!({}), json!({ "autoFollowup": "yes", "auto_followup": {} })] {
        assert_eq!(setting_of(&nothing), off);
        assert_eq!(super::override_of(&nothing), None);
    }
}
