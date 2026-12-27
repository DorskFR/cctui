//! Read identity fields from `~/.claude/jobs/<short>/state.json`.
//!
//! The `list` op returns lagging/null `name`/`intent` on long-running
//! sessions (§4.3 of the protocol doc). The on-disk `state.json` is the
//! source of truth for identity. We read it on every poll tick (file is
//! small, kernel page-cache makes this cheap) rather than firing a
//! `notify` watcher per session.

use std::path::{Path, PathBuf};

use cctui_proto::adapter::SessionChild;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct StateJson {
    pub name: Option<String>,
    pub intent: Option<String>,
    pub activity: Option<String>,
    /// Model the session runs on, parsed from `respawnFlags` (`--model`).
    pub model: Option<String>,
    /// Reasoning effort, parsed from `respawnFlags` (`--effort`).
    pub effort: Option<String>,
    /// The post-reset session id. `/clear` (and `/compact`) rotate the live
    /// session into a NEW transcript file; the claude binary records the new
    /// id here while leaving `sessionId` pinned to the immutable spawn id.
    /// This is the only place the rotated id surfaces — the control socket's
    /// `list` op keeps reporting the stale spawn `sessionId`.
    pub resume_session_id: Option<String>,
    /// The immutable spawn session id (`sessionId`). Together with
    /// `resume_session_id` and `cwd` this is everything a hibernated worker
    /// needs to be revived via a resume `dispatch`.
    pub session_id: Option<String>,
    /// Working directory the worker ran in — required by the resume
    /// `dispatch` payload.
    pub cwd: Option<String>,
    /// `createdAt` (ISO-8601): stable session origin; server `registered_at`
    /// resets on re-discovery, so age lies after a daemon restart.
    pub created_at: Option<String>,
    /// Last tempo the worker persisted (`idle`, `active`, …).
    pub tempo: Option<String>,
    /// `updatedAt` (ISO-8601) of the last persisted status write.
    pub updated_at: Option<String>,
    #[serde(default)]
    pub children: Vec<SessionChild>,
}

impl StateJson {
    pub fn read(jobs_root: &Path, short: &str) -> Option<Self> {
        let path = jobs_root.join(short).join("state.json");
        let bytes = std::fs::read(&path).ok()?;
        let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        Some(Self::from_value(&v))
    }

    fn from_value(v: &serde_json::Value) -> Self {
        let get_str = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_owned);
        let children = v
            .get("children")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| {
                        Some(SessionChild {
                            id: c.get("id").and_then(|x| x.as_str())?.to_owned(),
                            href: c.get("href").and_then(|x| x.as_str())?.to_owned(),
                            kind: c.get("kind").and_then(|x| x.as_str())?.to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Model/effort live in the `respawnFlags` array the claude binary
        // writes (e.g. `["--name","x","--model","opus[1m]","--effort","low"]`).
        let flags: Vec<String> = v
            .get("respawnFlags")
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().filter_map(|f| f.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let flag_val = |name: &str| {
            flags.iter().position(|f| f == name).and_then(|i| flags.get(i + 1)).cloned()
        };
        Self {
            name: get_str("name"),
            intent: get_str("intent"),
            activity: get_str("activity"),
            model: flag_val("--model"),
            effort: flag_val("--effort"),
            resume_session_id: get_str("resumeSessionId"),
            session_id: get_str("sessionId"),
            cwd: get_str("cwd"),
            created_at: get_str("createdAt"),
            tempo: get_str("tempo"),
            updated_at: get_str("updatedAt"),
            children,
        }
    }

    /// Write `name` (and `nameSource:"user"`) into the on-disk `state.json`
    /// for `short`, preserving every other field. The claude daemon has no
    /// rename op on its control socket, and our status poll reads the display
    /// name from this file — so a rename must land here or it is silently
    /// reverted on the next tick.
    pub fn write_name(jobs_root: &Path, short: &str, name: &str) -> std::io::Result<()> {
        let path = jobs_root.join(short).join("state.json");
        let bytes = std::fs::read(&path)?;
        let mut v: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let Some(obj) = v.as_object_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "state.json is not a JSON object",
            ));
        };
        obj.insert("name".to_owned(), serde_json::Value::String(name.to_owned()));
        obj.insert("nameSource".to_owned(), serde_json::Value::String("user".to_owned()));
        // Write to a sibling temp file then rename for an atomic replace, so a
        // concurrent reader never observes a truncated file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&v)?)?;
        std::fs::rename(&tmp, &path)
    }

    /// Preserve the managed settings reference in the native daemon's durable
    /// respawn flags. Some spare-claim versions persist only model changes,
    /// overriding the complete flags supplied in the dispatch request.
    /// This is an optimistic repair, not a CAS with the native writer: callers
    /// rescan and retry if Claude rewrites the state again.
    pub fn repair_settings_flag(
        jobs_root: &Path,
        short: &str,
        settings: &Path,
        chosen: Option<&str>,
    ) -> std::io::Result<bool> {
        use std::io::Write;
        let path = jobs_root.join(short).join("state.json");
        if std::fs::symlink_metadata(&path)?.file_type().is_symlink()
            || std::fs::symlink_metadata(settings)?.file_type().is_symlink()
        {
            return Ok(false);
        }
        let bytes = std::fs::read(&path)?;
        let mut value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let Some(obj) = value.as_object_mut() else { return Ok(false) };
        // Do not manufacture a native job or overwrite a caller-owned setting.
        if obj.get("sessionId").and_then(serde_json::Value::as_str).is_none()
            || obj.get("cwd").and_then(serde_json::Value::as_str).is_none()
        {
            return Ok(false);
        }
        let Some(flags) = obj.get_mut("respawnFlags").and_then(serde_json::Value::as_array_mut)
        else {
            return Ok(false);
        };
        let eased = chosen.is_some_and(|m| drop_freer_mode(flags, m));
        let named = flags.iter().any(|flag| {
            flag.as_str().is_none_or(|f| f == "--settings" || f.starts_with("--settings="))
        });
        if !named {
            flags.extend([serde_json::json!("--settings"), serde_json::json!(settings)]);
        }
        if named && !eased {
            return Ok(false);
        }
        // A unique sibling avoids colliding with either Claude's temp file or
        // another cctui write. NamedTempFile also keeps the state private (0600).
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        tmp.write_all(&serde_json::to_vec(&value)?)?;
        if std::fs::read(&path)? != bytes {
            return Ok(false);
        }
        tmp.persist(&path).map_err(|e| e.error)?;
        Ok(true)
    }

    #[must_use]
    pub fn proto_children(&self) -> Vec<SessionChild> {
        self.children.clone()
    }
}

/// Claude Code notes a mode set in its terminal, or by approving a plan, as `--permission-mode` in
/// these flags, which outranks the settings file. Take out one freer than chosen in cctui.
fn drop_freer_mode(flags: &mut Vec<serde_json::Value>, chosen: &str) -> bool {
    use super::control::freedom;
    let freer = |v: &str| freedom(v) > freedom(chosen);
    let before = flags.len();
    let mut at = 0;
    while at < flags.len() {
        let flag = flags[at].as_str().unwrap_or_default();
        let (value, width) = match flag.strip_prefix("--permission-mode") {
            Some("") => (flags.get(at + 1).and_then(|v| v.as_str()).unwrap_or_default(), 2),
            Some(rest) if rest.starts_with('=') => (&rest[1..], 1),
            _ => {
                at += 1;
                continue;
            }
        };
        if freer(value) {
            flags.drain(at..(at + width).min(flags.len()));
        } else {
            at += width;
        }
    }
    flags.len() != before
}

/// Default jobs root: `<HOME>/.claude/jobs`.
#[must_use]
pub fn default_jobs_root() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")).join(".claude").join("jobs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_minimal_state_json() {
        let tmp = tempfile::tempdir().unwrap();
        let short = "deadbeef";
        let job_dir = tmp.path().join(short);
        std::fs::create_dir(&job_dir).unwrap();
        std::fs::write(
            job_dir.join("state.json"),
            br#"{
                "name": "fix bug",
                "intent": "/work CCT-1",
                "cwd": "/home/me/repo",
                "createdAt": "2026-07-15T19:25:30.428Z",
                "sessionId": "6e189420-f9a4-493f-b3d9-e0a80ac254c1",
                "children": [
                    {"id": "1972", "href": "https://github.com/o/r/pull/1972", "kind": "pr"}
                ]
            }"#,
        )
        .unwrap();
        let s = StateJson::read(tmp.path(), short).unwrap();
        assert_eq!(s.name.as_deref(), Some("fix bug"));
        assert_eq!(s.intent.as_deref(), Some("/work CCT-1"));
        assert_eq!(s.created_at.as_deref(), Some("2026-07-15T19:25:30.428Z"));
        assert_eq!(s.children.len(), 1);
        assert_eq!(s.proto_children()[0].kind, "pr");
        // No reset has happened, so the post-reset id is absent.
        assert_eq!(s.resume_session_id, None);
    }

    #[test]
    fn reads_resume_session_id_after_reset() {
        // After `/clear`, the claude binary leaves `sessionId` pinned to the
        // immutable spawn id and records the rotated id in `resumeSessionId`.
        // The daemon must follow the latter to keep tailing the live transcript.
        let tmp = tempfile::tempdir().unwrap();
        let short = "deadbeef";
        let job_dir = tmp.path().join(short);
        std::fs::create_dir(&job_dir).unwrap();
        std::fs::write(
            job_dir.join("state.json"),
            br#"{
                "sessionId": "0995ecd5-62a9-4333-bbc4-9e62f44578ad",
                "resumeSessionId": "c2337470-90a0-4f85-b3db-4e5b25ffeea7",
                "cwd": "/home/me/repo"
            }"#,
        )
        .unwrap();
        let s = StateJson::read(tmp.path(), short).unwrap();
        assert_eq!(s.resume_session_id.as_deref(), Some("c2337470-90a0-4f85-b3db-4e5b25ffeea7"));
    }

    #[test]
    fn write_name_sets_name_and_preserves_other_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let short = "deadbeef";
        let job_dir = tmp.path().join(short);
        std::fs::create_dir(&job_dir).unwrap();
        std::fs::write(
            job_dir.join("state.json"),
            br#"{"name":"old","intent":"/work CCT-1","sessionId":"abc","cwd":"/repo"}"#,
        )
        .unwrap();
        StateJson::write_name(tmp.path(), short, "new name").unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(job_dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(v["name"], "new name");
        assert_eq!(v["nameSource"], "user");
        // untouched fields survive
        assert_eq!(v["intent"], "/work CCT-1");
        assert_eq!(v["sessionId"], "abc");
        assert_eq!(v["cwd"], "/repo");
        // re-read through the typed view
        let s = StateJson::read(tmp.path(), short).unwrap();
        assert_eq!(s.name.as_deref(), Some("new name"));
    }

    #[test]
    fn missing_file_returns_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(StateJson::read(tmp.path(), "nonexistent").is_none());
    }

    /// The typed view exposes no field that could capture a gateway token, so a
    /// state.json carrying an `env`/`reattachEnv` block never lets cctui carry
    /// the token off disk, and `write_name` introduces none of its own.
    #[test]
    fn state_json_never_surfaces_or_writes_a_gateway_token() {
        let tmp = tempfile::tempdir().unwrap();
        let short = "deadbeef";
        let job_dir = tmp.path().join(short);
        std::fs::create_dir(&job_dir).unwrap();
        let token = "cctui_s_SECRET_TOKEN_VALUE";
        std::fs::write(
            job_dir.join("state.json"),
            format!(
                r#"{{
                    "sessionId": "abc",
                    "cwd": "/repo",
                    "reattachEnv": {{ "ANTHROPIC_AUTH_TOKEN": "{token}" }},
                    "env": {{ "ANTHROPIC_AUTH_TOKEN": "{token}" }},
                    "respawnFlags": ["--model", "opus", "--settings", "/some/path.json"]
                }}"#
            ),
        )
        .unwrap();
        let s = StateJson::read(tmp.path(), short).unwrap();
        let seen = format!("{s:?}");
        assert!(!seen.contains(token), "typed StateJson must not carry the token: {seen}");
        assert_eq!(s.model.as_deref(), Some("opus"));

        StateJson::write_name(tmp.path(), short, "renamed").unwrap();
        let raw = String::from_utf8(std::fs::read(job_dir.join("state.json")).unwrap()).unwrap();
        assert!(raw.contains("renamed"), "write_name applied");
        // write_name preserves the daemon's own file verbatim but adds nothing
        // token-shaped of its own — the only token here is the one the fixture
        // planted, never one cctui introduced.
        assert_eq!(raw.matches(token).count(), 2, "write_name must not add token copies");
    }
}

#[cfg(test)]
mod respawn_settings_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repairs_missing_settings_without_overwriting_native_state() {
        let tmp = tempfile::tempdir().unwrap();
        let job = tmp.path().join("aabbccdd");
        std::fs::create_dir(&job).unwrap();
        let settings = tmp.path().join("settings.json");
        std::fs::write(&settings, "{}").unwrap();
        let state = job.join("state.json");
        let original = json!({"sessionId":"s", "cwd":"/project", "tokens":123, "respawnFlags":["--model","opus"],"unknown":{"preserve":true}});
        std::fs::write(&state, original.to_string()).unwrap();
        assert!(StateJson::repair_settings_flag(tmp.path(), "aabbccdd", &settings, None).unwrap());
        let got: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
        assert_eq!(got["tokens"], 123);
        assert_eq!(got["unknown"], original["unknown"]);
        assert_eq!(got["respawnFlags"], json!(["--model", "opus", "--settings", settings]));
        assert!(!StateJson::repair_settings_flag(tmp.path(), "aabbccdd", &settings, None).unwrap());
        for value in [
            json!({}),
            json!({"sessionId":"s","cwd":"/p","respawnFlags":["--settings","/other"]}),
            json!({"sessionId":"s","cwd":"/p","respawnFlags":["--settings=/other"]}),
        ] {
            std::fs::write(&state, value.to_string()).unwrap();
            assert!(
                !StateJson::repair_settings_flag(tmp.path(), "aabbccdd", &settings, None).unwrap()
            );
            assert_eq!(std::fs::read_to_string(&state).unwrap(), value.to_string());
        }
        std::fs::write(&state, "broken JSON").unwrap();
        assert!(StateJson::repair_settings_flag(tmp.path(), "aabbccdd", &settings, None).is_err());
        assert_eq!(std::fs::read_to_string(&state).unwrap(), "broken JSON");
    }

    #[test]
    fn a_freer_mode_than_the_launch_leaves_the_flags() {
        const ASK: &str = "default";
        let s = ["--settings", "/s", "--permission-mode"];
        for (flags, chosen, want) in [
            (
                json!([s[0], s[1], s[2], "acceptEdits", "--model", "m"]),
                ASK,
                json!([s[0], s[1], "--model", "m"]),
            ),
            (
                json!([s[0], s[1], "--permission-mode=bypassPermissions"]),
                "auto",
                json!([s[0], s[1]]),
            ),
            (json!([s[0], s[1], s[2], "never-heard-of"]), ASK, json!([s[0], s[1]])),
            (json!([s[0], s[1], s[2], "auto"]), "acceptEdits", json!([s[0], s[1]])),
            (json!([s[0], s[1], s[2]]), ASK, json!([s[0], s[1]])),
            (json!([s[0], s[1], s[2], "plan"]), ASK, json!([s[0], s[1], s[2], "plan"])),
            (
                json!([s[0], s[1], s[2], "default"]),
                "bypassPermissions",
                json!([s[0], s[1], s[2], "default"]),
            ),
        ] {
            let mut got = flags.as_array().unwrap().clone();
            assert_eq!(drop_freer_mode(&mut got, chosen), flags != want, "{flags}");
            assert_eq!(json!(got), want);
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_job_state() {
        let tmp = tempfile::tempdir().unwrap();
        let job = tmp.path().join("aabbccdd");
        std::fs::create_dir(&job).unwrap();
        let target = tmp.path().join("other.json");
        std::fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, job.join("state.json")).unwrap();
        assert!(!StateJson::repair_settings_flag(tmp.path(), "aabbccdd", &target, None).unwrap());
    }
}
