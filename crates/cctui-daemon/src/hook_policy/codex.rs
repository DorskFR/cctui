//! Codex: policy rules become the `hooks` block of the `thread/start`,
//! `thread/resume` and `thread/fork` `params.config`.
//!
//! Trust: `bypass_hook_trust` is set on the thread. Codex snapshots hooks per
//! thread, so the bypass also lets the user's and the repo's untrusted
//! `hooks.json` run in that thread. Accepted: those hooks only add checks
//! (and run code the agent could already run through its shell tool), while
//! pre-seeding `hooks.state.<key>.trusted_hash` for cctui's hooks alone would
//! depend on Codex's private hashing.
//!
//! `features.hooks = true` (a dotted key, so it cannot replace the whole
//! `features` table) rides along because a trusted repo's or the user's
//! `features.hooks = false` otherwise drops every hook, injected ones included.

pub mod interactive;

use cctui_proto::hook_policy::{
    HookEvent, HookPolicy, HookRule, NO_DIRECT_HARNESS_COMMAND, ToolClass,
};
use serde_json::{Value, json};

use super::shim::Tools;
use super::{HookPolicySink, Unsupported, event_key, group, shell_quote};

/// Rides along with every shell guard: commands typed into an interactive
/// session through `write_stdin` never reach `PreToolUse`.
pub const NO_INTERACTIVE_SHELL_COMMAND: &str =
    "cctui-daemon hook-shim no-interactive-shell || exit 2";
const NO_INTERACTIVE_SHELL_TIMEOUT_SECS: u32 = 10;

fn with_interactive_refusal(policy: &HookPolicy) -> HookPolicy {
    let mut policy = policy.clone();
    let guards_shell = policy.rules.iter().any(|r| {
        r.event == HookEvent::PreToolUse && matches!(r.tool, ToolClass::Shell | ToolClass::Any)
    });
    // Only this very rule stands in for it: on another event or with a shorter
    // timeout the same command would guard nothing.
    let refusal = HookRule {
        event: HookEvent::PreToolUse,
        tool: ToolClass::Shell,
        command: NO_INTERACTIVE_SHELL_COMMAND.to_owned(),
        timeout_secs: Some(NO_INTERACTIVE_SHELL_TIMEOUT_SECS),
    };
    if guards_shell && !policy.rules.contains(&refusal) {
        policy.rules.push(refusal);
    }
    policy
}

pub struct Codex {
    /// The daemon binary the `hook-shim` runs from. `None`: rules that need
    /// the shim block every call they match instead.
    pub exe: Option<String>,
}

impl Codex {
    pub const ADAPTER: &'static str = "codex";

    #[must_use]
    pub fn current() -> Self {
        Self { exe: super::daemon_exe() }
    }
}

#[must_use]
pub const fn matcher(tool: ToolClass) -> &'static str {
    match tool {
        ToolClass::Shell => "Bash",
        ToolClass::FileEdit | ToolClass::FileWrite => "apply_patch",
        ToolClass::Subagent => "spawn_agent",
        ToolClass::Any => "*",
    }
}

/// Which calls the shim hands to a rule. A rule on the shell or on subagents
/// needs it too: Codex runs the call when a hook answers `ask`. The two shell
/// guards of cctui never do.
fn shim_tools(rule: &HookRule) -> Option<Tools> {
    match rule.tool {
        _ if !rule.event.takes_tool() => None,
        ToolClass::FileEdit => Some(Tools::Edit),
        ToolClass::FileWrite => Some(Tools::Write),
        ToolClass::Any => Some(Tools::Any),
        ToolClass::Shell | ToolClass::Subagent => (rule.event == HookEvent::PreToolUse
            && ![NO_DIRECT_HARNESS_COMMAND, NO_INTERACTIVE_SHELL_COMMAND]
                .contains(&rule.command.as_str()))
        .then_some(Tools::Any),
    }
}

impl Codex {
    fn command(&self, rule: &HookRule, tools: Option<Tools>) -> String {
        let Some(tools) = tools else { return rule.command.clone() };
        self.exe.as_deref().map_or_else(
            || "echo 'cctui: hook shim unavailable' >&2; exit 2".to_owned(),
            |exe| {
                format!(
                    "{} hook-shim apply-patch --tools {} --run {}",
                    shell_quote(exe),
                    tools.as_arg(),
                    shell_quote(&rule.command)
                )
            },
        )
    }
}

fn object(slot: &mut Value) -> &mut serde_json::Map<String, Value> {
    if !slot.is_object() {
        *slot = json!({});
    }
    slot.as_object_mut().unwrap_or_else(|| unreachable!())
}

impl HookPolicySink for Codex {
    /// The thread request's `params.config` object.
    type Launch = Value;

    fn apply(&self, policy: &HookPolicy, config: &mut Value) -> Result<(), Unsupported> {
        if policy.rules.is_empty() {
            return Ok(());
        }
        let asked = with_interactive_refusal(policy);
        let policy = super::materialize(&asked, self.exe.as_deref());
        let config = object(config);
        let hooks = object(config.entry("hooks").or_insert_with(|| json!({})));
        for (asked, rule) in asked.rules.iter().zip(&policy.rules) {
            let command = self.command(rule, shim_tools(asked));
            let groups = hooks.entry(event_key(rule.event)).or_insert_with(|| json!([]));
            if !groups.is_array() {
                *groups = json!([]);
            }
            if let Some(groups) = groups.as_array_mut() {
                groups.push(group(rule, &command, matcher(rule.tool)));
            }
        }
        if let Some(features) = config.get_mut("features").and_then(Value::as_object_mut) {
            features.insert("hooks".to_owned(), json!(true));
        }
        config.insert("features.hooks".to_owned(), json!(true));
        config.insert("bypass_hook_trust".to_owned(), json!(true));
        Ok(())
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_hooks_survive_a_daemon_swap() {
        use std::process::Command;
        use std::{env, fs};

        // Use a private link to the test binary. Never replace the Cargo artifact.
        const CHILD: &str = "CCTUI_TEST_HOOK_SWAP_DIR";
        let exe = env::current_exe().unwrap();
        if let Some(dir) = env::var_os(CHILD) {
            let dir = std::path::PathBuf::from(dir);
            assert_eq!(exe, dir.join("cctui-daemon"));
            let installed = crate::selfupdate::install_path().unwrap();
            assert_eq!(installed, exe);
            fs::rename(dir.join("replacement"), &exe).unwrap();
            assert_ne!(env::current_exe().unwrap(), installed);
            let policy =
                HookPolicy { rules: vec![cctui_proto::hook_policy::no_direct_harness_rule()] };
            let mut config = json!({});
            Codex::current().apply(&policy, &mut config).unwrap();
            let prefix = shell_quote(&installed.to_string_lossy());
            let hooks = config["hooks"]["PreToolUse"].as_array().unwrap();
            assert_eq!(hooks.len(), 2);
            let relay = crate::adapters::agent_mcp::AgentMcp::for_session("test").unwrap();
            assert_eq!(relay.acp_server()["command"], installed.to_str().unwrap());
            for group in hooks {
                let cmd = group["hooks"][0]["command"].as_str().unwrap();
                assert!(cmd.starts_with(&prefix), "{cmd}");
            }
            return;
        }

        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let link = dir.path().join("cctui-daemon");
        fs::hard_link(&exe, &link).unwrap();
        fs::write(dir.path().join("replacement"), b"new").unwrap();
        let status = Command::new(link)
            .arg("codex_hooks_survive_a_daemon_swap")
            .env(CHILD, dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read(dir.path().join("cctui-daemon")).unwrap(), b"new");
    }

    #[test]
    fn the_shim_cli_takes_no_interactive_shell() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            shim: super::super::shim::ShimCmd,
        }
        let cli = Cli::try_parse_from(["hook-shim", "no-interactive-shell"]).unwrap();
        assert!(matches!(cli.shim, super::super::shim::ShimCmd::NoInteractiveShell));
    }
}
