//! The Codex `app-server` protocol cctui speaks.
//!
//! Any Codex release whose stable protocol carries [`CLIENT_METHODS`] and
//! [`SERVER_REQUESTS`] is supported. `scripts/check-codex-protocol.sh` checks
//! them against the latest release; the bundle under `schema/` is the output
//! of `codex app-server generate-json-schema`, kept for reference and tests.

/// The first Codex whose `thread/turns/list` is stable. cctui declares
/// `experimentalApi: false`, and an older server rejects the method, so
/// history reads fall back to the rollout tail. Sessions on an older server
/// keep running but are flagged in diagnostics.
pub const CODEX_TURNS_LIST_MIN_VERSION: &str = "0.151.0";

/// The app-server methods cctui sends. `scripts/check-codex-protocol.sh` reads
/// this list and [`SERVER_REQUESTS`] from source.
#[cfg(test)]
pub const CLIENT_METHODS: &[&str] = &[
    "initialize",
    "initialized",
    "thread/start",
    "thread/resume",
    "thread/fork",
    "thread/read",
    "thread/list",
    "thread/turns/list",
    "thread/name/set",
    "turn/start",
    "turn/interrupt",
    "turn/steer",
    "model/list",
];

/// The server requests cctui answers.
#[cfg(test)]
pub const SERVER_REQUESTS: &[&str] = &[
    "item/commandExecution/requestApproval",
    "item/fileChange/requestApproval",
    "item/permissions/requestApproval",
    "item/tool/requestUserInput",
];

/// A parsed `major.minor.patch` triple. Pre-release / build metadata is
/// ignored.
type SemVer = (u64, u64, u64);

/// Parse a leading `major.minor.patch` out of a version string, tolerating a
/// trailing `-pre` / `+build` suffix and extra dotted components.
fn parse_semver(v: &str) -> Option<SemVer> {
    let core = v.trim().split(['-', '+']).next().unwrap_or(v);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// Extract the Codex version from the `userAgent` string returned in the
/// `initialize` response. Codex formats it as
/// `"<client-name>/<codex-version> (<os>; <arch>) …"`, e.g.
/// `"cctui/0.144.1 (Ubuntu 24.4.0; x86_64) …"`, so the version is the token
/// after the first `/`, up to the next whitespace.
#[must_use]
pub fn version_from_user_agent(user_agent: &str) -> Option<String> {
    let after_slash = user_agent.split_once('/')?.1;
    let token = after_slash.split_whitespace().next()?;
    // Only accept it if it looks like a version we can reason about.
    parse_semver(token).map(|_| token.to_owned())
}

/// Whether a discovered Codex version is at or above
/// [`CODEX_TURNS_LIST_MIN_VERSION`]. An unparseable version is treated as
/// unsupported (better to flag than to silently assume compatibility).
#[must_use]
pub fn version_supported(version: &str) -> bool {
    at_least(version, CODEX_TURNS_LIST_MIN_VERSION)
}

/// The first Codex probed to run `thread/start` `config.hooks` under
/// `bypass_hook_trust`. An older one may ignore both keys and start the
/// thread unguarded.
pub const CODEX_HOOKS_MIN_VERSION: &str = "0.166.0";

#[must_use]
pub fn at_least(version: &str, min: &str) -> bool {
    match (parse_semver(version), parse_semver(min)) {
        (Some(got), Some(min)) => got >= min,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_yields_codex_version() {
        let ua = "cctui/0.144.1 (Ubuntu 24.4.0; x86_64) xterm-256color (cctui; 0.0.0)";
        assert_eq!(version_from_user_agent(ua).as_deref(), Some("0.144.1"));
    }

    #[test]
    fn user_agent_without_version_is_none() {
        assert_eq!(version_from_user_agent("no-slash-here").as_deref(), None);
        assert_eq!(version_from_user_agent("codex/notaversion").as_deref(), None);
    }

    #[test]
    fn turns_list_minimum_is_inclusive() {
        assert!(version_supported(CODEX_TURNS_LIST_MIN_VERSION));
        assert!(version_supported("0.151.1"));
        assert!(version_supported("0.177.4"));
        assert!(version_supported("1.0.0"));
        assert!(!version_supported("0.150.9"));
        assert!(!version_supported("0.144.1"));
        assert!(!version_supported("garbage"));
    }

    #[test]
    fn prerelease_and_extra_components_parse() {
        assert_eq!(parse_semver("0.144.1-rc.1"), Some((0, 144, 1)));
        assert_eq!(parse_semver("0.144.1+build.5"), Some((0, 144, 1)));
        assert_eq!(parse_semver("0.144"), Some((0, 144, 0)));
        assert_eq!(parse_semver("1"), Some((1, 0, 0)));
    }

    #[test]
    fn retained_schema_carries_every_method_cctui_drives() {
        let raw = include_str!("schema/codex_app_server_protocol.schemas.json");
        let doc: serde_json::Value =
            serde_json::from_str(raw).expect("retained schema bundle must be valid JSON");
        let mut methods = std::collections::BTreeSet::new();
        collect_enum_strings(&doc, &mut methods);
        for method in CLIENT_METHODS.iter().chain(SERVER_REQUESTS) {
            assert!(methods.contains(*method), "retained schema lacks `{method}`");
        }
    }

    fn collect_enum_strings<'a>(
        v: &'a serde_json::Value,
        out: &mut std::collections::BTreeSet<&'a str>,
    ) {
        match v {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::Array(items)) = map.get("enum") {
                    out.extend(items.iter().filter_map(serde_json::Value::as_str));
                }
                for child in map.values() {
                    collect_enum_strings(child, out);
                }
            }
            serde_json::Value::Array(items) => {
                for child in items {
                    collect_enum_strings(child, out);
                }
            }
            _ => {}
        }
    }
}
