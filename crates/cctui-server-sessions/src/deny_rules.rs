//! A user's own deny rules, `user_settings.data.denyRules`:
//! `[{ "rule": "Read(~/.aws/**)", "on": true }]`.
//!
//! Every session on the user's machines launches with the ones that are on,
//! beside what its account denies. Claude Code holds them in every permission
//! mode, `bypassPermissions` included; the other harnesses do not read them.

use serde_json::{Value, json};

use crate::error::AppError;
use axum::http::StatusCode;

pub const SETTING_KEY: &str = "denyRules";
const MAX_RULES: usize = 200;
const MAX_RULE_CHARS: usize = 500;

/// Whether Claude Code can read `rule`: one it cannot read makes it refuse the
/// whole settings file, and every other rule with it.
#[must_use]
pub fn is_rule(rule: &str) -> bool {
    let named = |name: &str| {
        name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && name.chars().all(|c| c.is_ascii_alphanumeric())
    };
    if let Some(rest) = rule.strip_prefix("mcp__") {
        return !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_alphanumeric() || "_-.*".contains(c));
    }
    let Some((tool, rest)) = rule.split_once('(') else { return named(rule) };
    named(tool)
        && rest.strip_suffix(')').is_some_and(|what| {
            !what.trim().is_empty()
                && !what.contains(['(', ')', '\n'])
                && what.find(":*").is_none_or(|at| at + 2 == what.len())
        })
}

/// The stored shape of `raw`: trimmed, each rule once. `Err` names the first
/// rule that is none.
fn clean(raw: &Value) -> Result<Value, String> {
    let entries = raw.as_array().ok_or("denyRules must be a list")?;
    if entries.len() > MAX_RULES {
        return Err(format!("at most {MAX_RULES} deny rules"));
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for entry in entries {
        let rule = entry.get("rule").and_then(Value::as_str).unwrap_or_default().trim();
        if rule.chars().count() > MAX_RULE_CHARS || !is_rule(rule) {
            let shown: String = rule.chars().take(80).collect();
            return Err(format!("not a deny rule: {shown:?}, write it like Bash(rm *)"));
        }
        if seen.contains(&rule) {
            continue;
        }
        seen.push(rule);
        let on = entry.get("on").and_then(Value::as_bool).unwrap_or(true);
        out.push(json!({ "rule": rule, "on": on }));
    }
    Ok(Value::Array(out))
}

/// Settle `denyRules` of a settings write against the stored blob.
///
/// True when the write changes the list, which only a person may do. A blob
/// without the key comes from a client that does not know it and keeps the
/// stored list.
pub fn settle(data: &mut Value, stored: Option<&Value>) -> Result<bool, AppError> {
    let before = stored.and_then(|s| s.get(SETTING_KEY));
    let Some(obj) = data.as_object_mut() else { return Ok(before.is_some()) };
    let Some(sent) = obj.get(SETTING_KEY) else {
        if let Some(before) = before {
            obj.insert(SETTING_KEY.to_owned(), before.clone());
        }
        return Ok(false);
    };
    let sent = clean(sent).map_err(|e| AppError::new(StatusCode::BAD_REQUEST, e))?;
    let empty = Value::Array(Vec::new());
    let changed = sent != *before.unwrap_or(&empty);
    obj.insert(SETTING_KEY.to_owned(), sent);
    Ok(changed)
}

/// The user's switched-on rules.
#[must_use]
pub fn switched_on(user_settings: Option<&Value>) -> Vec<String> {
    user_settings
        .and_then(|s| s.get(SETTING_KEY)?.as_array())
        .into_iter()
        .flatten()
        .filter(|e| e.get("on").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|e| e.get("rule")?.as_str().map(str::to_owned))
        .collect()
}

/// `settings` with the user's switched-on rules added to what is denied.
#[must_use]
pub fn add_to(settings: Option<Value>, user_settings: Option<&Value>) -> Option<Value> {
    let rules = switched_on(user_settings);
    if rules.is_empty() {
        return settings;
    }
    let mut out = settings.filter(Value::is_object).unwrap_or_else(|| json!({}));
    let mut deny: Vec<Value> =
        out.pointer("/permissions/deny").and_then(Value::as_array).cloned().unwrap_or_default();
    for rule in rules {
        if !deny.iter().any(|d| *d == rule) {
            deny.push(rule.into());
        }
    }
    cctui_proto::util::deep_merge(&mut out, json!({ "permissions": { "deny": deny } }));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_without_a_list_launches_as_before() {
        let account = Some(json!({ "permissions": { "deny": ["EnterWorktree"] } }));
        for user in [None, Some(json!({})), Some(json!({ SETTING_KEY: [] }))] {
            assert_eq!(add_to(account.clone(), user.as_ref()), account);
            assert_eq!(add_to(None, user.as_ref()), None);
        }
        let off = json!({ SETTING_KEY: [{ "rule": "Read(~/.aws/**)", "on": false }] });
        assert_eq!(add_to(account.clone(), Some(&off)), account, "suggested, not switched on");
    }

    #[test]
    fn rules_that_are_on_join_what_the_account_denies() {
        let user = json!({ SETTING_KEY: [
            { "rule": "Read(~/.aws/**)", "on": true },
            { "rule": "Bash(rm *)", "on": false },
            { "rule": "EnterWorktree", "on": true },
        ] });
        let account = json!({
            "permissions": { "deny": ["EnterWorktree"], "allow": ["Bash(ls *)"] },
            "editorMode": "vim",
        });
        assert_eq!(
            add_to(Some(account), Some(&user)).unwrap(),
            json!({
                "permissions": {
                    "deny": ["EnterWorktree", "Read(~/.aws/**)"], "allow": ["Bash(ls *)"],
                },
                "editorMode": "vim",
            })
        );
        assert_eq!(
            add_to(None, Some(&user)).unwrap(),
            json!({ "permissions": { "deny": ["Read(~/.aws/**)", "EnterWorktree"] } }),
            "a session without an account"
        );
    }

    #[test]
    fn a_session_that_may_make_worktrees_keeps_the_users_own_rules() {
        let user = json!({ SETTING_KEY: [{ "rule": "EnterWorktree", "on": true }] });
        let account = json!({ "permissions": { "deny": ["EnterWorktree"] } });
        let own = crate::session_overrides::Overrides {
            allow_worktrees: true,
            ..crate::session_overrides::Overrides::default()
        };
        let got = add_to(own.apply(Some(account)), Some(&user)).unwrap();
        assert_eq!(got["permissions"]["deny"], json!(["EnterWorktree"]));
    }

    #[test]
    fn only_rules_claude_code_reads_are_taken() {
        for rule in [
            "Bash",
            "Read(~/.ssh/id_*)",
            "Bash(git push --force *)",
            "Bash(rm:*)",
            "mcp__github__delete_repo",
        ] {
            assert!(is_rule(rule), "{rule}");
        }
        for rule in ["", "rm -rf", "bash(rm)", "Bash()", "Bash(rm", "Bash(a:* b)", "Bash(a) x"] {
            assert!(!is_rule(rule), "{rule}");
            let mut data = json!({ SETTING_KEY: [{ "rule": rule, "on": true }] });
            assert_eq!(settle(&mut data, None).unwrap_err().status(), StatusCode::BAD_REQUEST);
        }
    }

    #[test]
    fn a_client_that_does_not_know_the_list_cannot_drop_it() {
        let stored = json!({ SETTING_KEY: [{ "rule": "Bash(rm *)", "on": true }] });
        let mut old_tab = json!({ "nav": "top" });
        assert!(!settle(&mut old_tab, Some(&stored)).unwrap());
        assert_eq!(old_tab[SETTING_KEY], stored[SETTING_KEY]);

        let mut same =
            json!({ SETTING_KEY: [{ "rule": " Bash(rm *) " }, { "rule": "Bash(rm *)" }] });
        assert!(!settle(&mut same, Some(&stored)).unwrap());
        for now in [json!([]), json!([{ "rule": "Bash(rm *)", "on": false }])] {
            assert!(settle(&mut json!({ SETTING_KEY: now }), Some(&stored)).unwrap());
        }
        assert!(!settle(&mut json!({ SETTING_KEY: [] }), None).unwrap(), "nothing to nothing");
    }
}
