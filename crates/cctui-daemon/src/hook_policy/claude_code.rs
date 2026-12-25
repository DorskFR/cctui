//! Claude Code: policy rules become groups in the `hooks` block of the
//! per-session `--settings` file, appended after cctui's own.

#[cfg(test)]
use cctui_proto::hook_policy::{HookEvent, HookRule};
use cctui_proto::hook_policy::{HookPolicy, ToolClass};
use serde_json::{Value, json};

use super::{HookPolicySink, Unsupported, event_key, group};

pub struct ClaudeCode;

impl ClaudeCode {
    pub const ADAPTER: &'static str = "claude-code";
}

#[must_use]
pub const fn matcher(tool: ToolClass) -> &'static str {
    match tool {
        ToolClass::Shell => "Bash|Monitor",
        ToolClass::FileEdit => "Edit|MultiEdit|NotebookEdit",
        ToolClass::FileWrite => "Write",
        ToolClass::Subagent => "Task|Agent",
        ToolClass::Any => "*",
    }
}

impl HookPolicySink for ClaudeCode {
    type Launch = Value;

    fn apply(&self, policy: &HookPolicy, hooks: &mut Value) -> Result<(), Unsupported> {
        if !hooks.is_object() {
            *hooks = json!({});
        }
        let policy = super::materialize(policy, super::daemon_exe().as_deref());
        for rule in &policy.rules {
            let groups = &mut hooks[event_key(rule.event)];
            if !groups.is_array() {
                *groups = json!([]);
            }
            if let Some(groups) = groups.as_array_mut() {
                groups.push(group(rule, &rule.command, matcher(rule.tool)));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod every_case;
