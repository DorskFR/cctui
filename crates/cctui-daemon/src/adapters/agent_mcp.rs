//! Adapter-agnostic `CctuiAgent` MCP wiring.
//!
//! The same relay `claude_code` gets via `--mcp-config`, rendered for codex
//! (`-c mcp_servers.…` process overrides), opencode (the `mcp` block of its
//! per-session config) and ACP agents (a stdio entry of `mcpServers`).
//!
//! The session id baked into the relay's argv is the LAUNCH key, not the id the
//! harness eventually mints: codex mints a thread id and opencode a `ses_…` only
//! after the process is already running. [`crate::agenttool::bind_session_alias`]
//! maps the launch key onto the real id once it is known, so a tool call made
//! against the launch key still resolves to the real parent session.

use std::path::PathBuf;

use cctui_proto::api::SpawnCapability;
use serde_json::{Value, json};

use crate::lent_tool::LentTool;

/// MCP server name registered in the harness config. Matches the key
/// `claude_code`'s `--mcp-config` uses so the tool is namespaced identically
/// across harnesses.
pub const SERVER_NAME: &str = "cctui";

/// A resolved `CctuiAgent` relay launch for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMcp {
    exe: String,
    session_key: String,
    sock: PathBuf,
    tools: Option<String>,
    lent: Vec<LentTool>,
}

impl AgentMcp {
    /// The relay for `session_key`, or `None` when the session has no spawn
    /// capability — a session the server never granted spawn rights must not
    /// even see the tool.
    #[must_use]
    pub fn for_capability(session_key: &str, capability: Option<&SpawnCapability>) -> Option<Self> {
        if capability.is_none_or(SpawnCapability::is_empty) {
            return None;
        }
        Self::for_session(session_key)
    }

    /// The relay for a session whose grant is already established. Takes no
    /// capability: every call it makes is authorized server-side against the
    /// durable grant, so declaring it cannot widen what the session may do.
    #[must_use]
    pub fn for_session(session_key: &str) -> Option<Self> {
        if session_key.trim().is_empty() {
            tracing::warn!("CctuiAgent: no session key for the launch; not offering the tool");
            return None;
        }
        let Some(exe) = crate::hook_policy::daemon_exe() else {
            tracing::warn!("CctuiAgent: cannot resolve the daemon executable");
            return None;
        };
        let tools = crate::mcp::tools_arg(crate::serverfeatures::current());
        Some(
            Self::new(
                exe,
                session_key.to_owned(),
                crate::agenttool::socket_for_launch().to_path_buf(),
            )
            .with_tools(tools),
        )
    }

    #[must_use]
    pub const fn new(exe: String, session_key: String, sock: PathBuf) -> Self {
        Self { exe, session_key, sock, tools: None, lent: Vec::new() }
    }

    /// Restrict the relay to the `--tools` list; `None` offers every tool.
    #[must_use]
    pub fn with_tools(mut self, tools: Option<String>) -> Self {
        self.tools = tools;
        self
    }

    /// The tools of apps the person can lend to the session.
    #[must_use]
    pub fn with_lent(mut self, lent: Vec<LentTool>) -> Self {
        self.lent = lent;
        self
    }

    #[must_use]
    pub fn session_key(&self) -> &str {
        &self.session_key
    }

    fn argv(&self) -> Vec<String> {
        crate::mcp::relay_argv(&self.session_key, &self.sock, self.tools.as_deref())
    }

    /// `codex app-server -c key=value` overrides declaring the relay. The values
    /// are TOML literals (already quoted / bracketed), so they are passed
    /// through verbatim rather than re-quoted like the scalar config knobs.
    #[must_use]
    pub fn codex_config_overrides(&self) -> Vec<(String, String)> {
        let args = self.argv().iter().map(|a| toml_string(a)).collect::<Vec<_>>().join(", ");
        let mut out = vec![
            (format!("mcp_servers.{SERVER_NAME}.command"), toml_string(&self.exe)),
            (format!("mcp_servers.{SERVER_NAME}.args"), format!("[{args}]")),
            // Codex cuts a tool call after 300 s unless told otherwise.
            (
                format!("mcp_servers.{SERVER_NAME}.tool_timeout_sec"),
                crate::mcp::HARNESS_TOOL_TIMEOUT_SECS.to_string(),
            ),
        ];
        for tool in &self.lent {
            out.extend(tool.codex_overrides(&self.session_key, &self.sock, toml_string));
        }
        out
    }

    /// The `mcp` block merged into the session's `opencode.json`.
    #[must_use]
    pub fn opencode_config(&self) -> Value {
        let mut command = vec![self.exe.clone()];
        command.extend(self.argv());
        let relay = json!({ "type": "local", "command": command, "enabled": true });
        let mut servers = serde_json::Map::from_iter([(SERVER_NAME.to_owned(), relay)]);
        for tool in &self.lent {
            tool.add_to_opencode(&mut servers, &self.session_key, &self.sock);
        }
        Value::Object(servers)
    }

    /// The stdio entry of an ACP `session/new` / `load` / `resume`
    /// `mcpServers` list.
    #[must_use]
    pub fn acp_server(&self) -> Value {
        json!({
            "name": SERVER_NAME,
            "command": self.exe,
            "args": self.argv(),
            "env": [],
        })
    }

    /// Every stdio entry of an ACP `mcpServers` list.
    #[must_use]
    pub fn acp_servers(&self) -> Vec<Value> {
        std::iter::once(self.acp_server())
            .chain(self.lent.iter().map(|t| t.acp_server(&self.session_key, &self.sock)))
            .collect()
    }
}

/// Sessions whose launch registered the tool, keyed by their real id.
///
/// A resume re-launches the harness process, so the `-c` / config declaration
/// has to be rebuilt; the gateway-env pull that carries the capability is
/// deliberately skipped there when the stored env still holds a credential, so
/// the launch decision is remembered here instead of re-derived.
static BY_SESSION: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, AgentMcp>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Remember `mcp` as `session_id`'s relay so a later resume re-declares it.
pub fn remember(session_id: &str, mcp: &AgentMcp) {
    if let Ok(mut map) = BY_SESSION.lock() {
        map.insert(session_id.to_owned(), mcp.clone());
    }
}

/// The relay a previous launch of `session_id` registered, if any.
#[must_use]
pub fn recall(session_id: &str) -> Option<AgentMcp> {
    BY_SESSION.lock().ok().and_then(|map| map.get(session_id).cloned())
}

/// Escape a value as a TOML basic string. Codex parses `-c key=value` as TOML,
/// so a path with a quote or backslash must not be able to break out.
fn toml_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::{AgentMcp, SERVER_NAME, toml_string};
    use cctui_proto::api::SpawnCapability;

    fn cap(adapters: &[&str]) -> SpawnCapability {
        SpawnCapability {
            adapters: adapters.iter().map(|a| (*a).to_owned()).collect(),
            ..Default::default()
        }
    }

    fn fixture() -> AgentMcp {
        AgentMcp::new(
            "/usr/bin/cctui-daemon".to_owned(),
            "spawn-key-1".to_owned(),
            "/run/cctui-agent.sock".into(),
        )
    }

    #[test]
    fn no_capability_means_no_tool() {
        assert!(AgentMcp::for_capability("spawn-key-1", None).is_none());
        assert!(
            AgentMcp::for_capability("spawn-key-1", Some(&cap(&[]))).is_none(),
            "an empty capability grants nothing, so the tool must stay absent"
        );
    }

    #[test]
    fn a_capability_without_a_session_key_offers_no_tool() {
        assert!(AgentMcp::for_capability("  ", Some(&cap(&["codex"]))).is_none());
    }

    #[test]
    fn a_capability_offers_the_relay_keyed_to_the_session() {
        let mcp = AgentMcp::for_capability("spawn-key-1", Some(&cap(&["codex"])))
            .expect("a non-empty capability offers the tool");
        assert_eq!(mcp.session_key(), "spawn-key-1");
    }

    /// A session launched without an explicit capability is granted the machine
    /// default, so it gets the relay — `CctuiAgent` and the read-only `CctuiUsage`.
    #[test]
    fn the_default_grant_mounts_the_relay() {
        let mcp =
            AgentMcp::for_capability("spawn-key-1", Some(&SpawnCapability::machine_default()))
                .expect("the default grant offers the tool");
        assert_eq!(mcp.session_key(), "spawn-key-1");
    }

    #[test]
    fn a_lent_tool_is_a_server_of_its_own_beside_the_relay() {
        let mcp = fixture().with_lent(vec![crate::lent_tool::LentTool::sample()]);
        let env = serde_json::json!({
            "CCTUI_SESSION_ID": "spawn-key-1",
            "CCTUI_AGENT_SOCK": "/run/cctui-agent.sock",
        });
        let codex: std::collections::BTreeMap<_, _> =
            mcp.codex_config_overrides().into_iter().collect();
        let of = |key: &str| codex[&format!("mcp_servers.lent-demo.{key}")].as_str();
        assert_eq!(of("command"), "\"/home/u/.local/bin/demo\"");
        assert_eq!(of("args"), "[\"tools\", \"lent\"]");
        assert_eq!(of("tool_timeout_sec"), "130");
        assert_eq!(of("env.CCTUI_SESSION_ID"), "\"spawn-key-1\"");
        assert_eq!(of("env.CCTUI_AGENT_SOCK"), "\"/run/cctui-agent.sock\"");
        assert!(codex.contains_key("mcp_servers.cctui.command"));

        let opencode = mcp.opencode_config();
        assert_eq!(
            opencode["lent-demo"]["command"],
            serde_json::json!(["/home/u/.local/bin/demo", "tools", "lent"])
        );
        assert_eq!(opencode["lent-demo"]["environment"], env);
        assert_eq!(opencode["cctui"], fixture().opencode_config()["cctui"]);

        let acp = mcp.acp_servers();
        assert_eq!((acp.len(), &acp[0]), (2, &fixture().acp_server()));
        assert_eq!(acp[1]["name"], "lent-demo");
        assert_eq!(
            acp[1]["env"][0],
            serde_json::json!({ "name": "CCTUI_SESSION_ID", "value": "spawn-key-1" })
        );
        assert_eq!(fixture().acp_servers().len(), 1);
    }

    #[test]
    fn codex_overrides_register_the_relay_as_an_mcp_server() {
        let overrides = fixture().codex_config_overrides();
        let by_key = |k: &str| {
            overrides.iter().find(|(key, _)| key == k).map_or_else(
                || panic!("missing override {k}; got {overrides:?}"),
                |(_, v)| v.clone(),
            )
        };
        assert_eq!(
            by_key(&format!("mcp_servers.{SERVER_NAME}.command")),
            "\"/usr/bin/cctui-daemon\""
        );
        let args = by_key(&format!("mcp_servers.{SERVER_NAME}.args"));
        assert_eq!(
            args,
            "[\"mcp-agent\", \"--session\", \"spawn-key-1\", \"--sock\", \"/run/cctui-agent.sock\"]"
        );
    }

    #[test]
    fn codex_waits_longer_than_the_longest_agent_call() {
        let key = format!("mcp_servers.{SERVER_NAME}.tool_timeout_sec");
        let overrides = fixture().codex_config_overrides();
        let (_, value) = overrides.iter().find(|(k, _)| *k == key).expect("tool timeout override");
        let secs: u64 = value.parse().expect("a bare TOML integer");
        assert!(secs > crate::mcp::resolve_timeout(Some(u64::MAX)).as_secs(), "{secs}");
    }

    #[test]
    fn opencode_config_declares_a_local_stdio_server() {
        let cfg = fixture().opencode_config();
        let server = &cfg[SERVER_NAME];
        assert_eq!(server["type"], "local");
        assert_eq!(server["enabled"], true);
        let command: Vec<&str> =
            server["command"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(
            command,
            vec![
                "/usr/bin/cctui-daemon",
                "mcp-agent",
                "--session",
                "spawn-key-1",
                "--sock",
                "/run/cctui-agent.sock",
            ]
        );
    }

    /// Harness parity is structural: all three harnesses launch the SAME relay
    /// argv, so whatever `mcp::tool_schemas` advertises — the peer tools
    /// included — is offered identically under `claude_code`, codex, opencode and ACP.
    /// A per-harness allowlist appearing here would break that and must fail.
    #[test]
    fn every_harness_registers_the_same_relay_and_therefore_the_same_tools() {
        let mcp = fixture();
        let codex = mcp.codex_config_overrides();
        let codex_args = codex
            .iter()
            .find(|(k, _)| k.split('.').next_back() == Some("args"))
            .map(|(_, v)| v.clone())
            .expect("codex args override");
        let opencode: Vec<String> = mcp.opencode_config()[SERVER_NAME]["command"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        let claude =
            crate::mcp::mcp_config(&mcp.exe, mcp.session_key(), &mcp.sock, mcp.tools.as_deref());
        let claude_args: Vec<String> = claude["mcpServers"][SERVER_NAME]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();

        assert_eq!(claude_args, mcp.argv());
        assert_eq!(opencode[1..], mcp.argv()[..]);
        assert_eq!(mcp.acp_server()["args"], serde_json::json!(mcp.argv()));
        for arg in mcp.argv() {
            assert!(codex_args.contains(&arg), "{arg} missing from the codex override");
        }

        let names: Vec<String> = crate::mcp::tool_schemas()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        for tool in [
            crate::mcp::TOOL_NAME,
            crate::mcp::USAGE_TOOL_NAME,
            crate::mcp::ARCHIVE_TOOL_NAME,
            crate::mcp::PEERS_TOOL_NAME,
            crate::mcp::SEND_TOOL_NAME,
            crate::mcp::HISTORY_TOOL_NAME,
            crate::mcp::ROOM_TOOL_NAME,
            crate::mcp::SPEAK_TOOL_NAME,
            crate::mcp::CONTEXT_TOOL_NAME,
        ] {
            assert!(
                names.iter().any(|n| n == tool),
                "{tool} is not advertised by the shared relay"
            );
        }
    }

    /// What each harness is told to run, read back as the relay reads it.
    fn relay_of(harness: &str, mcp: &AgentMcp) -> Vec<String> {
        let words = |v: &serde_json::Value| -> Vec<String> {
            v.as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect()
        };
        match harness {
            "claude-code" => {
                let tools = mcp.tools.as_deref();
                let config = crate::mcp::mcp_config(&mcp.exe, mcp.session_key(), &mcp.sock, tools);
                words(&config["mcpServers"][SERVER_NAME]["args"])
            }
            "codex" => {
                let key = format!("mcp_servers.{SERVER_NAME}.args");
                let overrides = mcp.codex_config_overrides();
                let args = &overrides.iter().find(|(k, _)| *k == key).unwrap().1;
                words(&serde_json::from_str(args).unwrap())
            }
            _ => words(&mcp.opencode_config()[SERVER_NAME]["command"]),
        }
    }

    fn schedule_is_offered_to(harness: &str) {
        use cctui_proto::features::{Feature, FeatureSet};
        let offered = |features| {
            let mcp = fixture().with_tools(crate::mcp::tools_arg(features));
            let argv = relay_of(harness, &mcp);
            let tools = argv.iter().position(|arg| arg == "--tools").map(|at| argv[at + 1].clone());
            crate::mcp::Offered::parse(tools.as_deref()).contains("CctuiSchedule")
        };
        assert!(offered(FeatureSet::all()), "{harness}");
        assert!(offered(FeatureSet::all().without(Feature::Rooms)), "{harness}");
        assert!(!offered(FeatureSet::all().without(Feature::Automation)), "{harness}");
        assert_eq!(crate::mcp::tool_kind("CctuiSchedule"), Some("schedule"));
        assert!(crate::mcp::tool_schemas().iter().any(|tool| tool["name"] == "CctuiSchedule"));
    }

    #[test]
    fn claude_code_is_offered_the_schedule_tool() {
        schedule_is_offered_to("claude-code");
    }

    #[test]
    fn codex_is_offered_the_schedule_tool() {
        schedule_is_offered_to("codex");
    }

    #[test]
    fn opencode_is_offered_the_schedule_tool() {
        schedule_is_offered_to("opencode");
    }

    #[test]
    fn a_restricted_relay_carries_its_tool_list_to_every_harness() {
        let mcp = fixture().with_tools(Some("CctuiUsage,CctuiUserActionAdd".to_owned()));
        let tail = ["--tools".to_owned(), "CctuiUsage,CctuiUserActionAdd".to_owned()];
        assert!(mcp.argv().ends_with(&tail), "{:?}", mcp.argv());
        assert_eq!(mcp.acp_server()["args"], serde_json::json!(mcp.argv()));
        let codex = mcp.codex_config_overrides();
        let args_key = format!("mcp_servers.{SERVER_NAME}.args");
        assert!(codex.iter().any(|(k, v)| *k == args_key && v.contains("--tools")));
        let opencode = &mcp.opencode_config()[SERVER_NAME]["command"];
        assert_eq!(opencode.as_array().unwrap().len(), mcp.argv().len() + 1);
    }

    #[test]
    fn acp_server_is_a_stdio_entry_running_the_relay() {
        assert_eq!(
            fixture().acp_server(),
            serde_json::json!({
                "name": "cctui",
                "command": "/usr/bin/cctui-daemon",
                "args": ["mcp-agent", "--session", "spawn-key-1", "--sock", "/run/cctui-agent.sock"],
                "env": [],
            })
        );
    }

    #[test]
    fn toml_values_are_escaped_so_a_path_cannot_break_out() {
        assert_eq!(toml_string(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}
