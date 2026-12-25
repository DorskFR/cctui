//! Converts cctui's harness-neutral [`HookPolicy`] into each harness's native
//! hook configuration at launch.

pub mod claude_code;
pub mod codex;
pub mod no_direct_harness;
pub mod run_checks;
mod shell;
pub mod shim;

use cctui_proto::hook_policy::{HookEvent, HookPolicy, HookRule};
use serde_json::{Value, json};

const DAEMON_TOKEN: &str = "cctui-daemon ";
pub const UNRESOLVED_DAEMON: &str =
    "echo 'cctui: the cctui-daemon binary is unresolved, this hook blocks' >&2; exit 2";
/// Exit 2 on a Stop would keep the agent working for ever.
const UNRESOLVED_DAEMON_STOP: &str =
    "echo 'cctui: the cctui-daemon binary is unresolved, this hook did not run' >&2; exit 1";

/// Use the path captured at startup for hooks and relays. During an update,
/// the daemon still accepts launches after its running binary has been unlinked.
#[must_use]
pub fn daemon_exe() -> Option<String> {
    crate::selfupdate::install_path().map(|p| p.to_string_lossy().into_owned())
}

pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Claude's event names, which Codex took over.
const fn event_key(event: HookEvent) -> &'static str {
    match event {
        HookEvent::SessionStart => "SessionStart",
        HookEvent::UserPromptSubmit => "UserPromptSubmit",
        HookEvent::PreToolUse => "PreToolUse",
        HookEvent::PostToolUse => "PostToolUse",
        HookEvent::Stop => "Stop",
    }
}

/// `rule` as one group of a `hooks` block, running `command`.
fn group(rule: &HookRule, command: &str, matcher: &str) -> Value {
    let mut hook = json!({ "type": "command", "command": command });
    if let Some(timeout) = rule.timeout_secs {
        hook["timeout"] = json!(timeout);
    }
    let mut group = json!({ "hooks": [hook] });
    if rule.event.takes_tool() {
        group["matcher"] = json!(matcher);
    }
    group
}

/// Point every rule that calls `cctui-daemon` at `exe`, so a daemon that is
/// not on `PATH` still answers it. Without an `exe` such a rule blocks.
#[must_use]
pub fn materialize(policy: &HookPolicy, exe: Option<&str>) -> HookPolicy {
    let rules = policy
        .rules
        .iter()
        .map(|rule| {
            let Some(rest) = rule.command.strip_prefix(DAEMON_TOKEN) else {
                return rule.clone();
            };
            let command = exe.map_or_else(
                || {
                    tracing::error!(
                        command = %rule.command,
                        "cannot resolve the cctui-daemon binary: this hook rule blocks every call \
                         it matches"
                    );
                    let command = if rule.event == HookEvent::Stop {
                        UNRESOLVED_DAEMON_STOP
                    } else {
                        UNRESOLVED_DAEMON
                    };
                    command.to_owned()
                },
                |exe| format!("{} {rest}", shell_quote(exe)),
            );
            HookRule { command, ..rule.clone() }
        })
        .collect();
    HookPolicy { rules }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{adapter} has no hook seam: the session runs unguarded by hooks")]
pub struct Unsupported {
    pub adapter: String,
}

pub trait HookPolicySink {
    type Launch;

    /// Add the policy's hooks to `launch`, keeping every hook already there.
    ///
    /// # Errors
    /// [`Unsupported`] when the harness cannot take hooks.
    fn apply(&self, policy: &HookPolicy, launch: &mut Self::Launch) -> Result<(), Unsupported>;
}

pub struct NoSeam(pub &'static str);

impl HookPolicySink for NoSeam {
    type Launch = ();

    fn apply(&self, _: &HookPolicy, &mut (): &mut ()) -> Result<(), Unsupported> {
        Err(Unsupported { adapter: self.0.to_owned() })
    }
}

pub const OPENCODE: NoSeam = NoSeam("opencode");

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_proto::hook_policy::{ToolClass, supports_hook_policy};

    fn policy() -> HookPolicy {
        HookPolicy {
            rules: vec![HookRule {
                event: HookEvent::PreToolUse,
                tool: ToolClass::Shell,
                command: "deny".into(),
                timeout_secs: None,
            }],
        }
    }

    #[test]
    fn harnesses_without_a_seam_report_unsupported() {
        assert_eq!(
            OPENCODE.apply(&policy(), &mut ()),
            Err(Unsupported { adapter: OPENCODE.0.to_owned() })
        );
        assert!(!supports_hook_policy(OPENCODE.0), "the server must record opencode unguarded");
    }

    #[test]
    fn claude_code_takes_the_policy_as_the_server_expects() {
        let mut hooks = serde_json::json!({});
        assert_eq!(claude_code::ClaudeCode.apply(&policy(), &mut hooks), Ok(()));
        assert!(supports_hook_policy(claude_code::ClaudeCode::ADAPTER));
    }

    #[test]
    fn daemon_rules_run_this_daemons_binary() {
        let side_door = cctui_proto::hook_policy::no_direct_harness_rule();
        let policy = HookPolicy { rules: vec![side_door.clone(), policy().rules[0].clone()] };
        let got = materialize(&policy, Some("/opt/cctui it's/cctui-daemon"));
        assert_eq!(
            got.rules[0].command,
            r"'/opt/cctui it'\''s/cctui-daemon' hook-shim no-direct-harness || exit 2"
        );
        assert_eq!(got.rules[0].timeout_secs, side_door.timeout_secs);
        assert_eq!(got.rules[1], policy.rules[1], "other rules are untouched");
        let lookalike = HookRule { command: "cctui-daemonx run".into(), ..side_door };
        let unchanged = HookPolicy { rules: vec![lookalike] };
        assert_eq!(materialize(&unchanged, Some("/x")), unchanged);
    }

    #[test]
    fn an_unresolved_daemon_binary_keeps_the_rule_blocking() {
        let policy = HookPolicy { rules: vec![cctui_proto::hook_policy::no_direct_harness_rule()] };
        let stop = HookRule {
            event: HookEvent::Stop,
            command: "cctui-daemon hook-shim run-checks --run true".into(),
            ..policy.rules[0].clone()
        };
        let stop = materialize(&HookPolicy { rules: vec![stop] }, None);
        assert!(stop.rules[0].command.ends_with("exit 1"), "a Stop must not block for ever");
        let got = materialize(&policy, None);
        assert_eq!(got.rules[0].command, UNRESOLVED_DAEMON);
        assert!(got.rules[0].command.ends_with("exit 2"));
    }

    #[test]
    fn both_sinks_hand_the_harness_the_daemons_own_binary() {
        let policy = HookPolicy { rules: vec![cctui_proto::hook_policy::no_direct_harness_rule()] };
        let mut hooks = serde_json::json!({});
        claude_code::ClaudeCode.apply(&policy, &mut hooks).unwrap();
        let claude = hooks["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap().to_owned();
        let exe = daemon_exe().expect("the test binary resolves");
        assert!(claude.starts_with(&shell_quote(&exe)), "{claude}");

        let mut config = serde_json::json!({});
        codex::Codex { exe: Some("/d/cctui-daemon".into()) }.apply(&policy, &mut config).unwrap();
        assert_eq!(
            config["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "'/d/cctui-daemon' hook-shim no-direct-harness || exit 2"
        );
        let mut config = serde_json::json!({});
        codex::Codex { exe: None }.apply(&policy, &mut config).unwrap();
        assert_eq!(config["hooks"]["PreToolUse"][0]["hooks"][0]["command"], UNRESOLVED_DAEMON);
    }

    #[test]
    fn codex_takes_the_policy_as_the_server_expects() {
        let mut config = serde_json::json!({});
        assert_eq!(codex::Codex::current().apply(&policy(), &mut config), Ok(()));
        assert_eq!(config["bypass_hook_trust"], true);
        assert!(supports_hook_policy(codex::Codex::ADAPTER));
    }
}
