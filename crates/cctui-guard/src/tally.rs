//! Counts of the calls that reach the guard: which harness asks, and what the rules made of the ones
//! that were only watched. Nothing of a call is kept but its tool's name.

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
    /// Watched calls per step.
    judged: BTreeMap<i64, u64>,
    /// Watched calls a rule forbids, per step, tool and rule.
    refused: BTreeMap<(i64, &'static str, String), u64>,
}

impl Tally {
    pub fn asked(&self, dialect: Dialect, watched: bool) {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (calls, last) = counts.asking.entry(dialect.name()).or_default();
        *calls += 1;
        *last = watched;
        drop(counts);
    }

    /// A watched call was judged; `reason` is why it would have been refused.
    pub fn judged(&self, step: i64, tool: &str, reason: Option<&str>) {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *counts.judged.entry(step).or_default() += 1;
        if let Some(reason) = reason {
            *counts.refused.entry((step, tool_of(tool), rule_of(reason))).or_default() += 1;
        }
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
        let refused: Vec<_> = counts
            .refused
            .iter()
            .map(|((step, tool, rule), calls)| {
                json!({ "step": step, "tool": tool, "rule": rule, "calls": calls })
            })
            .collect();
        let judged = counts.judged.clone();
        drop(counts);
        json!({ "asking": asking, "watched": { "judged": judged, "refused": refused } })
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
        tally.judged(1, "Bash", None);
        tally.judged(1, "Bash", Some("'rm' is disallowed in this step"));
        tally.judged(1, "Bash", Some("'rm' is disallowed in this step"));
        tally.judged(2, "Edit", Some("Tool not in allowed list for this step"));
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
            })
        );
    }
}
