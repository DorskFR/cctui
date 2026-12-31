//! The secrets in this server's own environment never reach the event store.
//!
//! The daemon masks what has the shape of a secret. A token of no known shape
//! passes it, so the values this server runs on are masked by comparison,
//! wherever in a line they stand.

use std::sync::LazyLock;

use cctui_crypto::redact::{UserLiterals, mask_user_json, names_a_secret};
use cctui_proto::adapter::AdapterEvent;

static OWN: LazyLock<UserLiterals> = LazyLock::new(|| {
    of(std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))))
});

/// The values of the variables named like a secret, each one of a list, and the
/// password of any address.
fn of(vars: impl Iterator<Item = (String, String)>) -> UserLiterals {
    let mut own = UserLiterals::new();
    for (name, value) in vars {
        if let Some(password) = password_of(&value) {
            own.insert(password);
        }
        for part in value.split(',').map(str::trim).filter(|part| names_a_secret(&name, part)) {
            own.insert(part);
        }
    }
    own
}

/// Long enough not to be a word that text uses by itself.
const MIN_PASSWORD_LEN: usize = 8;

fn password_of(address: &str) -> Option<&str> {
    let (_, rest) = address.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (credentials, _) = authority.rsplit_once('@')?;
    let (_, password) = credentials.split_once(':')?;
    (password.len() >= MIN_PASSWORD_LEN).then_some(password)
}

/// Masks this server's own secrets in what `event` stores.
pub fn mask(event: &mut AdapterEvent) {
    mask_with(event, &OWN);
}

fn mask_with(event: &mut AdapterEvent, own: &UserLiterals) {
    if own.is_empty() {
        return;
    }
    let (AdapterEvent::Message { local_id, payload, .. }
    | AdapterEvent::ToolUse { local_id, payload }) = event
    else {
        return;
    };
    let masked = mask_user_json(payload, own);
    if masked > 0 {
        tracing::warn!(session_id = %local_id, masked, "masked this server's own secrets in an event");
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn own(vars: &[(&str, &str)]) -> UserLiterals {
        of(vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())))
    }

    #[test]
    fn an_own_secret_is_masked_whatever_the_line_looks_like() {
        let own = own(&[
            ("CCTUI_ADMIN_TOKENS", "Plain-Words-9, second.One_7of3"),
            ("CCTUI_VAULT_KEY", "correct-Horse-battery"),
            ("DATABASE_URL", "postgres://cctui:hunter2hunter2@db/cctui"),
        ]);
        let lines = "main.tf:17:  CCTUI_ADMIN_TOKENS = \"Plain-Words-9\"\n\
                     | second.One_7of3 | (correct-Horse-battery) psql hunter2hunter2";
        let payload = json!({ "role": "user", "content": [{ "type": "text", "text": lines }] });
        let mut event = AdapterEvent::ToolUse { local_id: "s".into(), payload };
        mask_with(&mut event, &own);
        let AdapterEvent::ToolUse { payload, .. } = event else { unreachable!() };
        let text = payload["content"][0]["text"].as_str().unwrap();
        for secret in ["Plain-Words-9", "second.One_7of3", "correct-Horse", "hunter2"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(text.starts_with("main.tf:17:  CCTUI_ADMIN_TOKENS = \"["), "{text}");
    }

    #[test]
    fn a_setting_that_is_no_secret_is_never_masked() {
        let own = own(&[
            ("CCTUI_SESSION_TOKEN_TTL_HOURS", "720"),
            ("CCTUI_OPENAI_OAUTH_TOKEN_URL", "https://auth.example.com/oauth/token"),
            ("CCTUI_VAULT_KEY_FILE", "/var/run/secrets/vault-key"),
            ("CCTUI_HOST", "cctui-server-Number-1"),
            ("CCTUI_EXTERNAL_URL", "https://cctui.example.com:8443/@me"),
            ("CCTUI_NTFY_TOKEN", ""),
        ]);
        assert!(own.is_empty(), "{:?}", own.values());
    }
}
