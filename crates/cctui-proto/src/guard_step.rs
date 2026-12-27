//! The workflow guard's live step state, mirrored up from the worker pod.
//!
//! The guard daemon in the pod stays authoritative: cctui only mirrors what
//! `GET /state` reports and relays transition requests to it.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

/// The exit pseudo-step, as the guard persists it.
pub const STEP_EXITED: i64 = -1;

/// What the guard does about a tool call of the session that its step forbids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, derive(TS), ts(export))]
pub enum ToolRules {
    /// It refuses the call.
    Binds,
    /// It writes the call down, and the call runs.
    Watches,
    /// Nothing: the session used tools and the guard was not asked.
    Unchecked,
    /// Nobody can tell yet: the session was not seen to use a tool.
    Unknown,
}

/// One snapshot of the pod's workflow step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct GuardStepState {
    /// `-1` once the session exited the workflow.
    pub step: i64,
    #[serde(default)]
    pub title: String,
    /// Raw `[allowed]` rule text.
    #[serde(default)]
    pub allowed: String,
    /// Raw `[disallowed]` rule text.
    #[serde(default)]
    pub disallowed: String,
    /// Numeric steps the guard accepts a transition to from here.
    #[serde(default)]
    pub transitions: Vec<u32>,
    /// Whether `Exit` is listed; the guard always accepts it regardless.
    #[serde(default)]
    pub exit: bool,
    /// Unset when the guard can't say who asks it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub tools: Option<ToolRules>,
    /// Unset until the guard judged a call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub calls: Option<GuardCalls>,
}

/// What the rules made of the session's tool calls so far.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct GuardCalls {
    /// The refused calls did not run. Otherwise they ran, and would be refused.
    #[serde(default)]
    pub binds: bool,
    #[serde(default)]
    pub steps: Vec<GuardStepCalls>,
    #[serde(default)]
    pub refused: Vec<GuardRefusal>,
    /// One call refused time after time in the current step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub again: Option<GuardAgain>,
}

/// The calls of one step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct GuardStepCalls {
    pub step: i64,
    #[serde(default)]
    pub title: String,
    /// Raw `[allowed]` rule text.
    #[serde(default)]
    pub allowed: String,
    pub judged: u32,
    pub refused: u32,
}

/// A command or tool that a step refused. One call of several commands can count in more than one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct GuardRefusal {
    pub step: i64,
    /// Its name without arguments; empty for a rest that is counted without names.
    pub call: String,
    /// The word that the step's `[allowed]` list lacks; empty when no word would help.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub needs: String,
    /// The step forbids it by name.
    #[serde(default)]
    pub forbidden: bool,
    pub calls: u32,
}

/// The same call refused again and again in one step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct GuardAgain {
    pub step: i64,
    pub call: String,
    pub times: u32,
}

impl GuardStepState {
    #[must_use]
    pub const fn exited(&self) -> bool {
        self.step < 0
    }

    /// What the session is stuck on: the call its current step refuses again and again.
    #[must_use]
    pub fn stuck_on(&self) -> Option<&GuardAgain> {
        let again = self.calls.as_ref()?.again.as_ref()?;
        (again.step == self.step && !self.exited()).then_some(again)
    }

    /// Every target a transition request may name: the listed steps, then
    /// `exit`, which the guard accepts from any step.
    #[must_use]
    pub fn targets(&self) -> Vec<String> {
        if self.exited() {
            return Vec::new();
        }
        let mut out: Vec<String> = self.transitions.iter().map(u32::to_string).collect();
        out.push("exit".to_owned());
        out
    }
}

/// A transition request's target: a step number or `exit`, as the guard's
/// `POST /transition` takes it.
#[must_use]
pub fn transition_target(step: &str) -> serde_json::Value {
    let step = step.trim();
    step.parse::<u32>().map_or_else(|_| serde_json::Value::String(step.to_owned()), Into::into)
}

/// Parse a guard `GET /state` body.
#[must_use]
pub fn parse_state(body: &serde_json::Value) -> Option<GuardStepState> {
    let step = body.get("step")?.as_i64()?;
    let text =
        |key: &str| body.get(key).and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let transitions = body
        .get("transitions")
        .and_then(serde_json::Value::as_array)
        .map(|v| {
            v.iter()
                .filter_map(serde_json::Value::as_u64)
                .filter_map(|n| u32::try_from(n).ok())
                .collect()
        })
        .unwrap_or_default();
    Some(GuardStepState {
        step,
        title: text("title"),
        allowed: text("allowed"),
        disallowed: text("disallowed"),
        transitions,
        exit: body.get("exit").and_then(serde_json::Value::as_bool).unwrap_or(false),
        tools: None,
        calls: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_the_guard_state_body_and_tolerates_old_daemons() {
        let full = parse_state(&json!({
            "step": 2, "title": "Implement", "allowed": "all-read, Bash",
            "disallowed": "remote-write", "transitions": [3, 5], "exit": true
        }))
        .unwrap();
        assert_eq!(full.step, 2);
        assert_eq!(full.title, "Implement");
        assert_eq!(full.transitions, vec![3, 5]);
        assert!(full.exit);
        assert_eq!(full.targets(), vec!["3", "5", "exit"]);

        let old = parse_state(&json!({ "step": 1, "title": "Research" })).unwrap();
        assert!(old.transitions.is_empty());
        assert!(!old.exit);
        assert_eq!(old.targets(), vec!["exit"], "exit is always a valid request");

        assert!(parse_state(&json!({ "error": "internal guard error" })).is_none());
    }

    #[test]
    fn an_exited_session_offers_no_targets() {
        let state = parse_state(&json!({ "step": STEP_EXITED, "title": "unknown" })).unwrap();
        assert!(state.exited());
        assert!(state.targets().is_empty());
    }

    #[test]
    fn a_transition_target_is_a_number_or_the_exit_word() {
        assert_eq!(transition_target(" 3 "), json!(3));
        assert_eq!(transition_target("exit"), json!("exit"));
        assert_eq!(transition_target("Exit"), json!("Exit"));
    }

    #[test]
    fn state_roundtrips_json() {
        let state = GuardStepState {
            step: 4,
            title: "Ship".into(),
            transitions: vec![5],
            tools: Some(ToolRules::Watches),
            calls: Some(GuardCalls {
                refused: vec![GuardRefusal {
                    step: 4,
                    call: "curl".into(),
                    forbidden: true,
                    calls: 2,
                    ..GuardRefusal::default()
                }],
                again: Some(GuardAgain { step: 4, call: "curl".into(), times: 3 }),
                ..GuardCalls::default()
            }),
            ..Default::default()
        };
        let back: GuardStepState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(back, state);
    }

    /// A state without counts looks as it did before there were any, and reads the same.
    #[test]
    fn a_state_without_counts_is_the_old_shape() {
        let state = GuardStepState { step: 1, ..Default::default() };
        let sent = serde_json::to_value(&state).unwrap();
        assert!(sent.get("calls").is_none());
        assert_eq!(serde_json::from_value::<GuardStepState>(sent).unwrap(), state);
        let bare: GuardCalls = serde_json::from_value(json!({})).unwrap();
        assert_eq!(bare, GuardCalls::default());
    }

    #[test]
    fn a_session_is_stuck_only_in_the_step_that_refuses() {
        let again = Some(GuardAgain { step: 1, call: "git push".into(), times: 3 });
        let calls = Some(GuardCalls { again: again.clone(), ..GuardCalls::default() });
        let at = |step: i64| GuardStepState { step, calls: calls.clone(), ..Default::default() };
        assert_eq!(at(1).stuck_on(), again.as_ref());
        assert_eq!(at(2).stuck_on(), None);
        assert_eq!(at(STEP_EXITED).stuck_on(), None);
    }
}
