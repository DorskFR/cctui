//! The tool of an app that a person can lend to a session: the app's own program on this
//! computer, which the session starts as a tool server.
//!
//! The server names a plugin, never a path: the program carries the plugin's id and is looked
//! for only in the folders of the user's apps.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use cctui_proto::api::SessionPlugin;
use cctui_proto::ws::LentTicket;
use serde_json::{Map, Value, json};

/// Seconds a call may take; the app's own limit lies below it.
pub const TOOL_TIMEOUT_SECS: u64 = 130;
const MAX_ARGS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LentTool {
    id: String,
    exe: String,
    args: Vec<String>,
}

fn plain_name(name: &str) -> bool {
    name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-'))
}

fn plain_word(word: &str) -> bool {
    word.len() <= 40
        && word.starts_with(|c: char| c.is_ascii_alphanumeric())
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Nobody but the user or the system can have written the program.
fn trusted(program: &Path) -> bool {
    // Follows a link: what counts is the file that would run.
    std::fs::metadata(program).is_ok_and(|m| {
        m.is_file()
            && m.mode() & 0o100 != 0
            && m.mode() & 0o022 == 0
            && [rustix::process::getuid().as_raw(), 0].contains(&m.uid())
    })
}

fn find_in(home: &Path, plugin: &SessionPlugin) -> Option<LentTool> {
    let tool = plugin.tool.as_ref()?;
    let id = &plugin.id;
    if !crate::plugins::safe_segment(id)
        || !plain_name(&tool.name)
        || tool.args.len() > MAX_ARGS
        || !tool.args.iter().all(|a| plain_word(a))
    {
        tracing::warn!(%id, "lent tool refused: its name or its words are not plain");
        return None;
    }
    let program: PathBuf = [
        home.join("Library/Application Support").join(&tool.name).join(id),
        home.join(".local/bin").join(id),
    ]
    .into_iter()
    .find(|p| p.exists())?;
    if !trusted(&program) {
        tracing::warn!(
            %id, program = %program.display(),
            "lent tool refused: others can write its program, or it can't run"
        );
        return None;
    }
    let exe = program.to_str()?.to_owned();
    Some(LentTool { id: id.clone(), exe, args: tool.args.clone() })
}

/// The tools of `plugins` whose app is on this computer.
#[must_use]
pub fn find(plugins: &[SessionPlugin]) -> Vec<LentTool> {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else { return Vec::new() };
    plugins.iter().filter_map(|p| find_in(Path::new(&home), p)).collect()
}

/// Who has each app of this computer, as the server last said. Only in memory.
static LOANS: LazyLock<Mutex<HashMap<String, LentTicket>>> = LazyLock::new(Mutex::default);

pub fn announce(app: &str, loan: Option<LentTicket>) {
    let mut loans = LOANS.lock().unwrap_or_else(PoisonError::into_inner);
    match loan {
        Some(loan) if crate::plugins::safe_segment(app) => {
            loans.insert(app.to_owned(), loan);
        }
        _ => {
            loans.remove(app);
        }
    }
}

/// What proves to `app` that a call comes from `session`, if that session has it.
#[must_use]
pub fn ticket(app: &str, session: &str) -> Option<uuid::Uuid> {
    let loans = LOANS.lock().unwrap_or_else(PoisonError::into_inner);
    loans.get(app).filter(|l| l.session_id == session).map(|l| l.ticket)
}

impl LentTool {
    /// Apart from the name of a server the app may have for its own planner.
    #[must_use]
    pub fn server_name(&self) -> String {
        format!("lent-{}", self.id)
    }

    /// Codex, opencode and ACP agents get their session id only after this is written: the
    /// tool asks the daemon's socket with `whoami` for the real one.
    fn env(session_key: &str, sock: &Path) -> [(&'static str, String); 2] {
        [
            (crate::preview::SESSION_ID_VAR, session_key.to_owned()),
            ("CCTUI_AGENT_SOCK", sock.to_string_lossy().into_owned()),
        ]
    }

    fn env_object(session_key: &str, sock: &Path) -> Value {
        Self::env(session_key, sock).into_iter().map(|(k, v)| (k.to_owned(), json!(v))).collect()
    }

    /// Adds it to the `mcpServers` of a Claude Code config.
    pub fn add_to_claude(&self, servers: &mut Value, session_key: &str, sock: &Path) {
        servers[self.server_name()] = json!({
            "type": "stdio",
            "command": self.exe,
            "args": self.args,
            "env": Self::env_object(session_key, sock),
        });
    }

    /// `-c key=value` overrides for codex, the values as TOML literals.
    #[must_use]
    pub fn codex_overrides(
        &self,
        session_key: &str,
        sock: &Path,
        quoted: fn(&str) -> String,
    ) -> Vec<(String, String)> {
        let at = format!("mcp_servers.{}", self.server_name());
        let args = self.args.iter().map(|a| quoted(a)).collect::<Vec<_>>().join(", ");
        let mut out = vec![
            (format!("{at}.command"), quoted(&self.exe)),
            (format!("{at}.args"), format!("[{args}]")),
            (format!("{at}.tool_timeout_sec"), TOOL_TIMEOUT_SECS.to_string()),
        ];
        out.extend(
            Self::env(session_key, sock).map(|(k, v)| (format!("{at}.env.{k}"), quoted(&v))),
        );
        out
    }

    /// Adds it to the `mcp` block of an `opencode.json`.
    pub fn add_to_opencode(
        &self,
        servers: &mut Map<String, Value>,
        session_key: &str,
        sock: &Path,
    ) {
        let command: Vec<&String> = std::iter::once(&self.exe).chain(&self.args).collect();
        servers.insert(
            self.server_name(),
            json!({
                "type": "local",
                "command": command,
                "environment": Self::env_object(session_key, sock),
                "enabled": true,
            }),
        );
    }

    /// The stdio entry of an ACP `mcpServers` list.
    #[must_use]
    pub fn acp_server(&self, session_key: &str, sock: &Path) -> Value {
        let env: Vec<Value> = Self::env(session_key, sock)
            .into_iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        json!({ "name": self.server_name(), "command": self.exe, "args": self.args, "env": env })
    }

    #[cfg(test)]
    #[must_use]
    pub fn sample() -> Self {
        Self {
            id: "demo".to_owned(),
            exe: "/home/u/.local/bin/demo".to_owned(),
            args: vec!["tools".to_owned(), "lent".to_owned()],
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use cctui_proto::api::SessionTool;

    use super::*;

    fn plugin(id: &str, name: &str, args: &[&str]) -> SessionPlugin {
        SessionPlugin {
            id: id.to_owned(),
            version: "1".to_owned(),
            skills_hash: "abc".to_owned(),
            files: Vec::new(),
            env: std::collections::BTreeMap::new(),
            tool: Some(SessionTool {
                name: name.to_owned(),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
            }),
        }
    }

    fn put(home: &Path, rel: &str, mode: u32) -> PathBuf {
        let at = home.join(rel);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(mode)).unwrap();
        at
    }

    #[test]
    fn the_program_is_the_apps_own_in_its_folders() {
        let home = tempfile::tempdir().unwrap();
        let demo = plugin("demo", "Demo App", &["tools", "lent"]);
        assert_eq!(find_in(home.path(), &demo), None, "not on this computer");
        let linux = put(home.path(), ".local/bin/demo", 0o755);
        assert_eq!(find_in(home.path(), &demo).unwrap().exe, linux.to_str().unwrap());
        let mac = put(home.path(), "Library/Application Support/Demo App/demo", 0o755);
        let found = find_in(home.path(), &demo).unwrap();
        assert_eq!((found.exe.as_str(), found.args.len()), (mac.to_str().unwrap(), 2));
        let none = SessionPlugin { tool: None, ..demo };
        assert_eq!(find_in(home.path(), &none), None, "a plugin without a tool");
    }

    #[test]
    fn a_program_others_can_write_or_nobody_can_start_is_none() {
        let home = tempfile::tempdir().unwrap();
        let demo = plugin("demo", "Demo", &[]);
        for mode in [0o757, 0o775, 0o644] {
            put(home.path(), ".local/bin/demo", mode);
            assert_eq!(find_in(home.path(), &demo), None, "{mode:o}");
        }
        let real = put(home.path(), "elsewhere", 0o777);
        let at = home.path().join(".local/bin/demo");
        std::fs::remove_file(&at).unwrap();
        std::os::unix::fs::symlink(&real, &at).unwrap();
        assert_eq!(find_in(home.path(), &demo), None, "a link to one that others can write");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(find_in(home.path(), &demo).is_some());
    }

    #[test]
    fn nothing_from_the_server_leads_elsewhere() {
        let home = tempfile::tempdir().unwrap();
        put(home.path(), ".local/bin/demo", 0o755);
        put(home.path(), "demo", 0o755);
        for (id, name, args) in [
            ("../../demo", "Demo", vec![]),
            ("Demo", "Demo", vec![]),
            ("demo", "../..", vec![]),
            ("demo", "a/b", vec![]),
            ("demo", "", vec![]),
            ("demo", "Demo", vec!["-c"]),
            ("demo", "Demo", vec!["/etc/passwd"]),
            ("demo", "Demo", vec!["a b"]),
            ("demo", "Demo", vec![""]),
            ("demo", "Demo", vec!["a"; 9]),
        ] {
            assert_eq!(
                find_in(home.path(), &plugin(id, name, &args)),
                None,
                "{id} {name} {args:?}"
            );
        }
        assert!(find_in(home.path(), &plugin("demo", "Demo", &["a"; 8])).is_some());
    }
}
