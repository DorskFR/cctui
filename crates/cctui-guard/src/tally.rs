//! Counts of the calls that reach the guard, and what the rules made of them.
//!
//! The ones that were only watched count apart. Of a call only its tool's name is kept, of a refused
//! one also the names of the commands that were refused.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};

use crate::dialect::Dialect;
use crate::rules::allows_a_command;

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
    /// Those of them a rule refuses.
    stopped: BTreeMap<i64, u64>,
    refused: BTreeMap<Entry, u64>,
}

/// The step, the tool and what was refused.
type Entry = (i64, &'static str, Refused);

/// One thing the rules refuse. A line of several commands can hold more than one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Refused {
    /// The command or the tool, without arguments. Empty for what no longer fits into the counts.
    pub call: String,
    rule: String,
    /// The step forbids it by name; it is not only missing in the list.
    forbidden: bool,
}

impl Refused {
    #[must_use]
    pub fn new(call: String, reason: &str) -> Self {
        let forbidden = reason.ends_with(" is disallowed in this step")
            || reason == "All tools blocked in this step";
        Self { call, rule: rule_of(reason), forbidden }
    }
}

impl Judged {
    fn report(&self) -> Value {
        let refused: Vec<_> = self
            .refused
            .iter()
            .map(|((step, tool, what), calls)| {
                json!({
                    "step": step, "tool": tool, "rule": what.rule, "call": what.call,
                    "forbidden": what.forbidden, "calls": calls,
                })
            })
            .collect();
        json!({ "judged": self.calls, "stopped": self.stopped, "refused": refused })
    }

    fn add(&mut self, step: i64, tool: &'static str, what: Refused) {
        let mut entry = (step, tool, what);
        if self.refused.len() >= ENTRIES && !self.refused.contains_key(&entry) {
            entry.2 = Refused { call: String::new(), rule: "other".to_owned(), forbidden: false };
        }
        *self.refused.entry(entry).or_default() += 1;
    }
}

/// So many refusals of the same thing in one step are worth a person's look.
const AGAIN_AND_AGAIN: u64 = 3;
const NAMES: usize = 64;
/// So many different refusals are told apart.
const ENTRIES: usize = 128;

impl Tally {
    pub fn asked(&self, dialect: Dialect, watched: bool) {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (calls, last) = counts.asking.entry(dialect.name()).or_default();
        *calls += 1;
        *last = watched;
        drop(counts);
    }

    /// A call was judged; `refused` is what the rules refuse of it, or would if it were not only
    /// `watched`.
    pub fn judged(&self, step: i64, tool: &str, refused: Vec<Refused>, watched: bool) {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let judged = if watched { &mut counts.watched } else { &mut counts.bound };
        *judged.calls.entry(step).or_default() += 1;
        if !refused.is_empty() {
            *judged.stopped.entry(step).or_default() += 1;
        }
        for mut what in refused {
            if tool == "Bash" && what.rule == "not allowed" && !allows_a_command(&what.call) {
                "needs 'Bash'".clone_into(&mut what.rule);
            }
            judged.add(step, tool_of(tool), what);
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
    } else if reason.contains("not in allowed list")
        || reason.contains("is not in the allowed list")
    {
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
            let forbidden = Refused::new(String::new(), &reason).forbidden;
            assert_eq!(forbidden, rule != "not allowed", "{reason}");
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
        let rm = || Refused::new("rm".to_owned(), "'rm' is disallowed in this step");
        let missing =
            |call: &str| Refused::new(call.to_owned(), "Tool not in allowed list for this step");
        tally.judged(1, "Bash", vec![], true);
        tally.judged(1, "Bash", vec![rm()], true);
        tally.judged(1, "Bash", vec![rm(), missing("cat")], true);
        tally.judged(2, "Edit", vec![missing("Edit")], true);
        tally.judged(1, "Codex", vec![], false);
        assert_eq!(
            tally.report(),
            json!({
                "asking": {
                    "claude": { "calls": 1, "watched": true },
                    "codex": { "calls": 2, "watched": false },
                },
                "watched": {
                    "judged": { "1": 3, "2": 1 },
                    "stopped": { "1": 2, "2": 1 },
                    "refused": [
                        { "step": 1, "tool": "Bash", "rule": "not allowed", "call": "cat",
                          "forbidden": false, "calls": 1 },
                        { "step": 1, "tool": "Bash", "rule": "'rm' is disallowed", "call": "rm",
                          "forbidden": true, "calls": 2 },
                        { "step": 2, "tool": "Edit", "rule": "not allowed", "call": "Edit",
                          "forbidden": false, "calls": 1 },
                    ],
                },
                "bound": { "judged": { "1": 1 }, "stopped": {}, "refused": [] },
                "again": null,
            })
        );
    }

    #[test]
    fn the_kinds_of_refusals_are_bounded() {
        let tally = Tally::default();
        for n in 0..ENTRIES * 2 {
            let missing = Refused::new(format!("tool{n}"), "Tool not in allowed list");
            tally.judged(1, "Bash", vec![missing], true);
        }
        let report = tally.report();
        let refused = report["watched"]["refused"].as_array().unwrap();
        assert_eq!(refused.len(), ENTRIES + 1);
        let rest = refused.iter().find(|r| r["call"] == "").unwrap();
        assert_eq!(rest["calls"], ENTRIES, "the rest is still counted");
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
