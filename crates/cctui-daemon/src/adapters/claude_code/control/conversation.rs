//! Which conversation a session is in. `/clear` gives it a new id: Claude Code's `state.json`
//! names it, and for a session served from a spare, which has none, only the CLI's registry of
//! running processes. After the process is gone nobody does, so the daemon keeps it.

use std::path::{Path, PathBuf};

/// `session`: the id the server knows. `conversation`: the one it runs in now.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Rotated {
    session: String,
    conversation: String,
}

fn path_of(short: &str) -> Option<PathBuf> {
    super::settings::hook_settings_path(&format!("hook-conversation-{short}.json"))
}

fn mac(key: &str, short: &str, kept: &Rotated) -> [u8; 32] {
    let (session, conversation) = (kept.session.as_bytes(), kept.conversation.as_bytes());
    let parts =
        [b"cctui-hook-conversation\0", short.as_bytes(), b"\0", session, b"\0", conversation];
    super::settings::hmac_sha256(key.as_bytes(), &parts)
}

/// Sealed: whoever could write it would decide which session of the server a worker speaks for.
/// Without a key nothing is kept.
pub(super) fn keep(short: &str, session: &str, conversation: &str, seal_key: Option<&str>) {
    let (Some(path), Some(key)) = (path_of(short), seal_key) else { return };
    let kept = Rotated { session: session.to_owned(), conversation: conversation.to_owned() };
    if session == conversation || recall_in(&path, short, key).as_ref() == Some(&kept) {
        return;
    }
    let doc = serde_json::json!({ "kept": kept, "mac": hex::encode(mac(key, short, &kept)) });
    let written = serde_json::to_vec(&doc)
        .map_err(std::io::Error::other)
        .and_then(|doc| cctui_proto::util::write_private(&path, &doc));
    if let Err(err) = written {
        tracing::warn!(%short, %err, "the conversation after a /clear was not kept");
    }
}

/// Claude Code restarts a crashed worker in its first conversation, whatever came after it.
pub(super) fn forget(short: &str) {
    if let Some(path) = path_of(short) {
        let _ = std::fs::remove_file(path);
    }
}

fn recall(short: &str, seal_key: Option<&str>) -> Option<Rotated> {
    recall_in(&path_of(short)?, short, seal_key?)
}

fn recall_in(path: &Path, short: &str, key: &str) -> Option<Rotated> {
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let kept: Rotated = serde_json::from_value(doc["kept"].clone()).ok()?;
    let sealed = hex::decode(doc["mac"].as_str()?).ok()?;
    super::settings::same_mac(&sealed, &mac(key, short, &kept)).then_some(kept)
}

/// The conversation `session` was in when its worker last ran, where a `/clear` changed it.
pub(super) fn kept_for(short: &str, session: &str, seal_key: Option<&str>) -> Option<String> {
    recall(short, seal_key).filter(|kept| kept.session == session).map(|kept| kept.conversation)
}

/// The id the server knows for a worker that names `reported`: a worker woken after a `/clear`
/// names the conversation it resumed.
pub(super) fn session_of(short: &str, reported: &str, seal_key: Option<&str>) -> String {
    recall(short, seal_key)
        .filter(|kept| kept.conversation == reported)
        .map_or_else(|| reported.to_owned(), |kept| kept.session)
}

#[cfg(test)]
mod tests {
    use super::super::settings::ConfigRootOverride;
    use super::{forget, keep, kept_for, path_of, session_of};

    #[test]
    fn only_a_record_sealed_for_this_worker_is_believed() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        let key = Some("the machine's key");
        let known = |short: &str| (session_of(short, "now", key), kept_for(short, "first", key));
        let nothing = ("now".to_owned(), None);

        keep("aaaa0001", "first", "now", None);
        assert_eq!(known("aaaa0001"), nothing, "without a key nothing is kept");
        keep("aaaa0001", "first", "now", key);
        assert_eq!(known("aaaa0001"), ("first".to_owned(), Some("now".to_owned())));
        assert_eq!(session_of("aaaa0001", "other", key), "other");
        assert_eq!(kept_for("aaaa0001", "other", key), None);

        let sealed = std::fs::read_to_string(path_of("aaaa0001").unwrap()).unwrap();
        for (case, short, body) in [
            ("no seal", "aaaa0002", r#"{"kept":{"session":"first","conversation":"now"}}"#.into()),
            ("another worker's", "aaaa0003", sealed.clone()),
            ("another session", "aaaa0001", sealed.replace("first", "victim")),
            ("cut off", "aaaa0001", sealed[..20].to_owned()),
        ] {
            std::fs::write(path_of(short).unwrap(), body).unwrap();
            assert_eq!(known(short), nothing, "{case}");
        }
        keep("aaaa0001", "first", "now", key);
        forget("aaaa0001");
        assert_eq!(known("aaaa0001"), nothing);
    }
}
