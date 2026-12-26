//! Counts of the calls that reach the guard, and what the rules made of them.
//!
//! The ones that were only watched count apart. Of a call only its tool's name is kept, of a refused
//! one also the command's.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};

use crate::dialect::Dialect;

#[derive(Debug, Default)]
pub struct Tally(Mutex<Counts>);

#[derive(Debug, Default)]
struct Counts {
    /// Per harness: its calls, and whether the last one was only watched.
    asking: BTreeMap<&'static str, (u64, bool)>,
    watched: Judged,
    bound: Judged,
    /// The refused calls of the step the last of them was in, by name.
    again: (i64, BTreeMap<String, u64>),
}

#[derive(Debug, Default)]
struct Judged {
    /// Calls per step.
    calls: BTreeMap<i64, u64>,
    /// Calls a rule forbids, per step, tool and rule.
    refused: BTreeMap<(i64, &'static str, String), u64>,
}

impl Judged {
    fn report(&self) -> Value {
        let refused: Vec<_> = self
            .refused
            .iter()
            .map(|((step, tool, rule), calls)| {
                json!({ "step": step, "tool": tool, "rule": rule, "calls": calls })
            })
            .collect();
        json!({ "judged": self.calls, "refused": refused })
    }
}

/// So many refusals of the same thing in one step are worth a person's look.
const AGAIN_AND_AGAIN: u64 = 3;
const NAMES: usize = 64;

impl Tally {
    pub fn asked(&self, dialect: Dialect, watched: bool) {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (calls, last) = counts.asking.entry(dialect.name()).or_default();
        *calls += 1;
        *last = watched;
        drop(counts);
    }

    /// A call was judged; `reason` is why the rules refuse it, or would if it were not only `watched`.
    pub fn judged(&self, step: i64, tool: &str, reason: Option<&str>, watched: bool) {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let judged = if watched { &mut counts.watched } else { &mut counts.bound };
        *judged.calls.entry(step).or_default() += 1;
        if let Some(reason) = reason {
            *judged.refused.entry((step, tool_of(tool), rule_of(reason))).or_default() += 1;
        }
    }

    /// The call `named` was refused, and did not run.
    pub fn refused_call(&self, step: i64, named: &str) {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.again.0 != step {
            counts.again = (step, BTreeMap::new());
        }
        let refused = &mut counts.again.1;
        if refused.len() < NAMES || refused.contains_key(named) {
            *refused.entry(named.to_owned()).or_default() += 1;
        }
        drop(counts);
    }

    /// The body of `GET /calls`.
    #[must_use]
    pub fn report(&self) -> Value {
        let counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let asking: BTreeMap<_, _> = counts
            .asking
            .iter()
            .map(|(harness, (calls, watched))| {
                (*harness, json!({ "calls": calls, "watched": watched }))
            })
            .collect();
        let (step, names) = &counts.again;
        let again = names
            .iter()
            .filter(|(_, times)| **times >= AGAIN_AND_AGAIN)
            .max_by_key(|(_, times)| **times)
            .map(|(call, times)| json!({ "step": step, "call": call, "times": times }));
        let (watched, bound) = (counts.watched.report(), counts.bound.report());
        drop(counts);
        json!({ "asking": asking, "watched": watched, "bound": bound, "again": again })
    }
}

/// The tools of Claude Code, the one harness that is watched.
const TOOLS: &[&str] = &[
    "Bash",
    "Read",
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "Grep",
    "Glob",
    "LSP",
    "Monitor",
    "WebFetch",
    "WebSearch",
    "Agent",
    "Task",
    "Skill",
    "ToolSearch",
    "TodoWrite",
    "TaskCreate",
    "TaskUpdate",
    "TaskList",
    "TaskGet",
    "TaskStop",
    "SendMessage",
    "AskUserQuestion",
];

/// The name comes from the caller: only known ones are kept, so that the counts stay small.
fn tool_of(tool: &str) -> &'static str {
    let known = TOOLS.iter().find(|known| **known == tool);
    let class = if tool.starts_with("mcp__") { "MCP" } else { "other" };
    known.copied().unwrap_or(class)
}

/// The rule behind a reason. A reason can quote the command, which must not get into the counts.
fn rule_of(reason: &str) -> String {
    let rule = if reason.starts_with('\'') && reason.ends_with(" is disallowed in this step") {
        reason.trim_end_matches(" in this step")
    } else if reason == "session complete" {
        reason
    } else if reason.contains("requires 'Bash'") {
        "needs 'Bash'"
    } else if reason.contains("not in allowed list") {
        "not allowed"
    } else {
        "other"
    };
    rule.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::check_rules;

    #[test]
    fn a_rule_is_counted_without_the_command_that_broke_it() {
        let words = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        for (allowed, disallowed, rule) in [
            (&["Bash"][..], &["secret-tool"][..], "'secret-tool' is disallowed"),
            (&["ls"], &[], "not allowed"),
            (&["ls"], &["*"], "not allowed"),
            (&["*"], &["*"], "other"),
        ] {
            let input = json!({ "command": "secret-tool --key hunter2" });
            let (ok, reason) = check_rules("Bash", &input, &words(allowed), &words(disallowed));
            assert!(!ok);
            assert_eq!(rule_of(&reason), rule, "{reason}");
        }
        let input = json!({ "command": "ls $(hunter2)" });
        let (_, reason) = check_rules("Bash", &input, &words(&["ls"]), &[]);
        assert_eq!(rule_of(&reason), "needs 'Bash'");
        assert_eq!(rule_of("no grant for hunter2"), "other");
    }

    #[test]
    fn an_invented_tool_name_is_not_kept() {
        for (tool, kept) in
            [("Bash", "Bash"), ("mcp__a__hunter2", "MCP"), ("hunter2", "other"), ("", "other")]
        {
            assert_eq!(tool_of(tool), kept);
        }
    }

    #[test]
    fn the_report_adds_up_per_harness_step_tool_and_rule() {
        let tally = Tally::default();
        tally.asked(Dialect::Claude, true);
        tally.asked(Dialect::Codex, false);
        tally.asked(Dialect::Codex, false);
        tally.judged(1, "Bash", None, true);
        tally.judged(1, "Bash", Some("'rm' is disallowed in this step"), true);
        tally.judged(1, "Bash", Some("'rm' is disallowed in this step"), true);
        tally.judged(2, "Edit", Some("Tool not in allowed list for this step"), true);
        tally.judged(1, "Codex", None, false);
        assert_eq!(
            tally.report(),
            json!({
                "asking": {
                    "claude": { "calls": 1, "watched": true },
                    "codex": { "calls": 2, "watched": false },
                },
                "watched": {
                    "judged": { "1": 3, "2": 1 },
                    "refused": [
                        { "step": 1, "tool": "Bash", "rule": "'rm' is disallowed", "calls": 2 },
                        { "step": 2, "tool": "Edit", "rule": "not allowed", "calls": 1 },
                    ],
                },
                "bound": { "judged": { "1": 1 }, "refused": [] },
                "again": null,
            })
        );
    }

    #[test]
    fn the_same_refusal_three_times_in_one_step_is_named() {
        let tally = Tally::default();
        let again = || tally.report()["again"].clone();
        for call in ["git push", "git push", "make"] {
            tally.refused_call(1, call);
        }
        assert_eq!(again(), Value::Null);
        tally.refused_call(1, "git push");
        assert_eq!(again(), json!({ "step": 1, "call": "git push", "times": 3 }));
        tally.refused_call(2, "make");
        assert_eq!(again(), Value::Null, "another step starts anew");
    }
}
