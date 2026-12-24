//! Worker env names a dispatch payload may not set: the dispatcher's own
//! contract vars and anything that changes how the worker's shell, loader,
//! network stack or the tools it starts as root behave.

const RESERVED_EXACT: [&str; 5] =
    ["SESSION_ID", "REPLY_URL", "SSL_CERT_FILE", "SSL_CERT_DIR", "CURL_CA_BUNDLE"];
const RESERVED_PREFIXES: [&str; 2] = ["CCTUI_", "TASK_"];

/// Obeyed by the shell and the tools that run as root before the worker drops
/// its privileges. The server leaves them out of an account's env too.
const STEERS_ROOT_EXACT: [&str; 15] = [
    "BASH_ENV",
    "ENV",
    "PATH",
    "HOME",
    "XDG_CONFIG_HOME",
    "CURL_HOME",
    "SSH_ASKPASS",
    "SSLKEYLOGFILE",
    "GCONV_PATH",
    "XTABLES_LIBDIR",
    "LOCALDOMAIN",
    "HOSTALIASES",
    // Folders the entrypoint writes to and hands to the agent.
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "OPENCODE_CONFIG_DIR",
];

/// Git runs on the caller's repository, and most of its variables name a
/// program, a folder or a setting. Who commits is the caller's to say.
fn steers_root(upper: &str) -> bool {
    STEERS_ROOT_EXACT.contains(&upper)
        || upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper.starts_with("OPENSSL_")
        || (upper.starts_with("GIT_")
            && !upper.starts_with("GIT_AUTHOR_")
            && !upper.starts_with("GIT_COMMITTER_"))
}

const WORKER_INTERNAL_EXACT: [&str; 16] = [
    "PRIVATE_ALLOW_FILE",
    "TERMINATION_LOG",
    "DISPATCH_ENV_URL",
    "NET_MODE",
    "ACP_AGENTS",
    "WARM_REPO_DIR",
    "PACK_WORKSPACE_DIR",
    "CODEX_PACKAGE_DIR",
    "RESOLV_CONF",
    "DAEMON_PID",
    "IFS",
    "CONTEXT_PACK_TOKEN_FROM",
    // The pre-flight check looks for a cloud identity under these.
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
    "AZURE_FEDERATED_TOKEN_FILE",
];
const WORKER_INTERNAL_PREFIXES: [&str; 5] =
    ["WORKER_", "GUARD_", "PROXY_", "POLICY_", "KUBERNETES_"];

/// The worker entrypoint's own settings: operator plane, never payload.
/// The other `CONTEXT_PACK_*` stay open: the documented payload pack selector.
fn is_worker_internal(upper: &str) -> bool {
    WORKER_INTERNAL_EXACT.contains(&upper)
        || WORKER_INTERNAL_PREFIXES.iter().any(|p| upper.starts_with(p))
        || (upper.starts_with("CONTEXT_") && !upper.starts_with("CONTEXT_PACK_"))
}

#[must_use]
pub fn is_reserved_env_key(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    RESERVED_EXACT.contains(&upper.as_str())
        || RESERVED_PREFIXES.iter().any(|p| upper.starts_with(p))
        || upper.ends_with("_PROXY")
        || steers_root(&upper)
        || is_worker_internal(&upper)
}

const PLUGIN_DENIED_EXACT: [&str; 6] =
    ["HOME", "SHELL", "USER", "NODE_OPTIONS", "TMPDIR", "XDG_CONFIG_HOME"];
const PLUGIN_DENIED_PREFIXES: [&str; 9] = [
    "ANTHROPIC_",
    "CLAUDE_",
    "OPENAI_",
    "FIREWORKS_",
    "CODEX_",
    "GEMINI_",
    "GOOGLE_",
    "QWEN_",
    "GOOSE_",
];

/// Whether a plugin may declare `name` as the env var carrying one of its
/// user settings: `^[A-Z][A-Z0-9_]{0,63}$`, and none of the names that steer
/// the shell, the loader, the harness or cctui itself.
#[must_use]
pub fn valid_plugin_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let shape = chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    shape
        && !is_reserved_env_key(name)
        && !PLUGIN_DENIED_EXACT.contains(&name)
        && !PLUGIN_DENIED_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Payload field listing the `env` keys the server minted itself (gateway
/// routing, account env). The server strips any caller-supplied copy.
pub const SERVER_ENV_KEYS_FIELD: &str = "server_env_keys";

fn is_dispatcher_owned(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    (upper.starts_with("CCTUI_") && upper != crate::codex_config::CONFIG_TOML_ENV)
        || matches!(upper.as_str(), "SESSION_ID" | "REPLY_URL")
        || upper.starts_with("TASK_")
        || steers_root(&upper)
        || is_worker_internal(&upper)
}

/// Whether not even the server may set `name` in a dispatch's env.
#[must_use]
pub fn is_operator_only(name: &str) -> bool {
    !is_env_name(name) || is_dispatcher_owned(name)
}

fn is_env_name(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn first_reserved(payload: &serde_json::Value, exempt: &[&str]) -> Result<(), String> {
    let Some(env) = payload.get("env").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    if let Some(k) = env.keys().find(|k| !is_env_name(k)) {
        return Err(format!("payload env `{k}` is not a variable name"));
    }
    env.keys()
        .find(|k| {
            is_reserved_env_key(k) && (is_dispatcher_owned(k) || !exempt.contains(&k.as_str()))
        })
        .map_or(Ok(()), |k| {
            Err(format!("payload env `{k}` is reserved by the dispatcher and cannot be set"))
        })
}

/// Reject a caller payload whose `env` sets a reserved name.
///
/// # Errors
/// Names the first reserved key found.
pub fn check_caller_payload_env(payload: &serde_json::Value) -> Result<(), String> {
    first_reserved(payload, &[])
}

/// Reject a server-forwarded payload whose `env` sets a reserved name, except
/// server-minted keys named in [`SERVER_ENV_KEYS_FIELD`]. Dispatcher contract
/// vars are never exempt.
///
/// # Errors
/// Names the first reserved key found.
pub fn check_payload_env(payload: &serde_json::Value) -> Result<(), String> {
    let exempt: Vec<&str> = payload
        .get(SERVER_ENV_KEYS_FIELD)
        .and_then(serde_json::Value::as_array)
        .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    first_reserved(payload, &exempt)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reserved_names_are_rejected_case_insensitively() {
        for k in [
            "CCTUI_URL",
            "CCTUI_MACHINE_KEY",
            "SESSION_ID",
            "TASK_PAYLOAD_JSON",
            "REPLY_URL",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "BASH_ENV",
            "ENV",
            "PATH",
            "HTTPS_PROXY",
            "no_proxy",
            "cctui_url",
        ] {
            assert!(is_reserved_env_key(k), "{k} must be reserved");
        }
        for k in ["FEATURE_FLAG", "ANTHROPIC_BASE_URL", "OPENAI_API_KEY", "PATHS", "MY_ENV"] {
            assert!(!is_reserved_env_key(k), "{k} must be allowed");
        }
    }

    #[test]
    fn worker_entrypoint_internals_are_reserved_and_never_exempt() {
        for k in [
            "WORKER_UID",
            "WORKER_USER",
            "WORKER_HOME",
            "WORKER_NET_ALLOW",
            "WORKER_NET_MODE",
            "PROXY_UID",
            "PROXY_PORT",
            "PROXY_HEALTH_PORT",
            "GUARD_PORT",
            "GUARD_STATE",
            "GUARD_RULES_FILE",
            "GUARD_PROXY_CA_FILE",
            "POLICY_FILE",
            "PRIVATE_ALLOW_FILE",
            "CONTEXT_DIR",
            "TERMINATION_LOG",
            "DISPATCH_ENV_URL",
            "NET_MODE",
            "ACP_AGENTS",
            "guard_state",
            "WARM_REPO_DIR",
            "PACK_WORKSPACE_DIR",
            "CODEX_PACKAGE_DIR",
            "RESOLV_CONF",
            "DAEMON_PID",
            "IFS",
            "CONTEXT_PACK_TOKEN_FROM",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "KUBERNETES_SERVICE_HOST",
            "KUBERNETES_SERVICE_PORT",
        ] {
            assert!(is_reserved_env_key(k), "{k} must be reserved");
            let p = json!({ "env": { k: "x" }, SERVER_ENV_KEYS_FIELD: [k] });
            assert!(check_payload_env(&p).unwrap_err().contains(k), "{k} exempted");
        }
        for k in [
            "CONTEXT_PACK_URL",
            "CONTEXT_PACK_REF",
            "CONTEXT_PACK_SUBDIR",
            "CONTEXT_PACK_TOKEN",
            "NETWORK_NAME",
            "MY_WORKER_UID",
        ] {
            assert!(!is_reserved_env_key(k), "{k} must be allowed");
        }
    }

    #[test]
    fn nobody_steers_the_tools_that_run_as_root() {
        for k in [
            "HOME",
            "XDG_CONFIG_HOME",
            "CURL_HOME",
            "SSH_ASKPASS",
            "GCONV_PATH",
            "OPENSSL_CONF",
            "SSLKEYLOGFILE",
            "PATH",
            "LD_PRELOAD",
            "GIT_SSH_COMMAND",
            "GIT_CONFIG_COUNT",
            "GIT_TEMPLATE_DIR",
            "git_exec_path",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "OPENCODE_CONFIG_DIR",
        ] {
            let p = json!({ "env": { k: "x" }, SERVER_ENV_KEYS_FIELD: [k] });
            assert!(check_caller_payload_env(&p).is_err(), "{k}");
            assert!(check_payload_env(&p).is_err(), "{k}: an account's env is no way in");
        }
        for k in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_EMAIL", "GITHUB_TOKEN", "HOMEPAGE"] {
            assert!(check_caller_payload_env(&json!({ "env": { k: "x" } })).is_ok(), "{k}");
        }
    }

    #[test]
    fn a_key_that_is_no_variable_name_is_refused_even_from_the_server() {
        for k in ["", "1A", "A-B", "A B", "PATH=/x", "BASH_FUNC_ls%%", "É"] {
            let p = json!({ "env": { "OK": "1", k: "x" }, SERVER_ENV_KEYS_FIELD: [k] });
            assert!(check_payload_env(&p).unwrap_err().contains(&format!("`{k}`")), "{k:?}");
            assert!(check_caller_payload_env(&p).is_err(), "{k:?}");
        }
        assert!(check_caller_payload_env(&json!({ "env": { "_a1": "x" } })).is_ok());
    }

    /// Read by the root scripts and still the caller's to set.
    const OPEN: [&str; 12] = [
        "CONTEXT_PACK_URL",
        "CONTEXT_PACK_REF",
        "CONTEXT_PACK_SUBDIR",
        "CONTEXT_PACK_TOKEN",
        "GITHUB_TOKEN",
        // `GITHUB_TOKEN_<IDENTITY>`
        "GITHUB_TOKEN_",
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "RESULT_FILE",
        "CLAUDE_BG_ISOLATION",
        // The pre-flight check runs node without it.
        "NODE_OPTIONS",
        // Wording of a refusal.
        "NO_AGENT_MSG",
    ];
    /// Which agents the image holds: read before the payload env arrives.
    const EARLY: [&str; 3] = ["AGENTS_FOUND", "AGENT_BINS", "AGENT_DIRS"];

    /// The capitals after each `$` or `${`, as far as they form a name.
    fn variables(line: &str) -> impl Iterator<Item = &str> {
        line.split('$').skip(1).filter_map(|rest| {
            let rest = rest.trim_start_matches(['{', '#']);
            let end = rest
                .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                .unwrap_or(rest.len());
            let name = &rest[..end];
            name.starts_with(|c: char| c.is_ascii_uppercase()).then_some(name)
        })
    }

    /// Whatever a root script takes from its environment is reserved or on the list above. A
    /// variable is the script's own once a line outside any function sets it, without reading it,
    /// after the payload env has been exported. It cannot see a name built by `eval` or handed to
    /// `printenv`, nor what a tool reads by itself.
    #[test]
    fn every_variable_the_root_scripts_read_is_reserved_or_knowingly_open() {
        let deploy = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/");
        for (script, export) in
            [("worker-entrypoint.sh", Some("phase_dispatch_env")), ("worker-net-init.sh", None)]
        {
            let text = std::fs::read_to_string(format!("{deploy}{script}")).expect(script);
            let lines: Vec<&str> =
                text.lines().filter(|l| !l.trim_start().starts_with('#')).collect();
            let from = export.map_or(0, |call| lines.iter().position(|l| *l == call).expect(call));
            let own: Vec<&str> = lines[from..]
                .iter()
                .filter_map(|l| l.strip_prefix("export ").unwrap_or(l).split_once('='))
                .filter(|(name, value)| !variables(value).any(|v| v == *name))
                .map(|(name, _)| name)
                .collect();
            let read: Vec<&str> = lines.iter().flat_map(|l| variables(l)).collect();
            assert!(read.contains(&"WORKER_DNS_RESOLVER") || read.contains(&"WARM_REPO_DIR"));
            for name in read {
                let known = own.contains(&name) || OPEN.contains(&name) || EARLY.contains(&name);
                assert!(
                    known || is_reserved_env_key(name),
                    "{script} reads ${name}: reserve it above, or list it as open to callers"
                );
            }
        }
    }

    #[test]
    fn check_payload_env_names_the_offending_key() {
        let err = check_payload_env(&json!({ "env": { "OK": "1", "CCTUI_URL": "https://x" } }))
            .unwrap_err();
        assert!(err.contains("CCTUI_URL"), "{err}");
        assert!(check_payload_env(&json!({ "env": { "OK": "1" } })).is_ok());
        assert!(check_payload_env(&json!({})).is_ok());
    }

    #[test]
    fn confinement_switches_can_never_be_server_exempted() {
        for k in [
            "CCTUI_GUARD_EXEC",
            "CCTUI_LANDLOCK_STRICT",
            "cctui_landlock_strict",
            "CCTUI_PREFLIGHT_MODE",
            "CCTUI_WORKER_EXTRA_RW",
            "CCTUI_BASE_URL",
        ] {
            let p = json!({ "env": { k: "0" }, SERVER_ENV_KEYS_FIELD: [k] });
            let err = check_payload_env(&p).unwrap_err();
            assert!(err.contains(k), "{k}: {err}");
            assert!(check_caller_payload_env(&p).is_err(), "{k}");
        }
    }

    #[test]
    fn server_minted_keys_are_exempt_but_contract_vars_are_not() {
        let minted = json!({
            "env": { "CCTUI_CODEX_CONFIG_TOML": "x", "HTTPS_PROXY": "http://p" },
            SERVER_ENV_KEYS_FIELD: ["CCTUI_CODEX_CONFIG_TOML", "HTTPS_PROXY"],
        });
        assert!(check_payload_env(&minted).is_ok());
        assert!(check_caller_payload_env(&minted).is_err());

        let unlisted = json!({
            "env": { "CCTUI_CODEX_CONFIG_TOML": "x", "LD_PRELOAD": "/x.so" },
            SERVER_ENV_KEYS_FIELD: ["CCTUI_CODEX_CONFIG_TOML"],
        });
        assert!(check_payload_env(&unlisted).unwrap_err().contains("LD_PRELOAD"));

        for k in [
            "CCTUI_URL",
            "CCTUI_MACHINE_KEY",
            "CCTUI_DISPATCH_ID",
            "SESSION_ID",
            "REPLY_URL",
            "TASK_ID",
        ] {
            let p = json!({ "env": { k: "x" }, SERVER_ENV_KEYS_FIELD: [k] });
            assert!(check_payload_env(&p).unwrap_err().contains(k), "{k}");
        }
    }

    #[test]
    fn plugin_env_names_are_shaped_and_not_reserved() {
        for ok in ["YUBI_HOST", "X", "A1_B2", &format!("A{}", "B".repeat(63))] {
            assert!(super::valid_plugin_env_name(ok), "{ok}");
        }
        for bad in [
            "",
            "yubi_host",
            "1ABC",
            "A-B",
            "A B",
            &format!("A{}", "B".repeat(64)),
            "PATH",
            "HOME",
            "SHELL",
            "USER",
            "NODE_OPTIONS",
            "LD_PRELOAD",
            "DYLD_X",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_X",
            "CCTUI_WEB_ORIGIN",
            "OPENAI_API_KEY",
            "FIREWORKS_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "QWEN_SANDBOX",
            "GOOSE_PROVIDER",
            "HTTP_PROXY",
            "REPLY_URL",
            "SESSION_ID",
            "BASH_ENV",
            "ENV",
        ] {
            assert!(!super::valid_plugin_env_name(bad), "{bad}");
        }
    }
}
