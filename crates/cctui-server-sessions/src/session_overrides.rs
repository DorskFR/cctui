//! What one session's launches do differently from its account's settings.
//!
//! Applied on every launch, so a change reaches a running session when it next
//! starts. Nothing here can touch the hook policy, the soft limits or the
//! scrubbing of secrets.

use std::collections::HashSet;

use cctui_proto::api::SpawnRequest;
use cctui_proto::api::profiles::AutoModeRules;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

const MAX_RULES: usize = 200;
const MAX_RULE_CHARS: usize = 2000;
const DENY: &str = "/permissions/deny";
/// The rules that keep Claude Code from making worktrees.
const WORKTREE_DENIES: [&str; 2] = ["EnterWorktree", "Bash(git worktree add:*)"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub auto_mode: Option<AutoModeRules>,
    pub allow_worktrees: bool,
    /// Launch without the standing rules, save those marked for delivery.
    pub skip_rules: bool,
}

type Row = (Option<Json<AutoModeRules>>, bool, bool);

impl From<Row> for Overrides {
    fn from((auto_mode, allow_worktrees, skip_rules): Row) -> Self {
        Self { auto_mode: auto_mode.map(|j| j.0), allow_worktrees, skip_rules }
    }
}

/// A profile's rules, trimmed; `None` when they say nothing.
pub fn clean(rules: AutoModeRules) -> Result<Option<AutoModeRules>, &'static str> {
    let list = |rules: Option<Vec<String>>| -> Result<Option<Vec<String>>, &'static str> {
        let Some(rules) = rules else { return Ok(None) };
        let rules: Vec<String> =
            rules.iter().map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()).collect();
        if rules.len() > MAX_RULES || rules.iter().any(|r| r.chars().count() > MAX_RULE_CHARS) {
            return Err("auto mode takes at most 200 rules per list, 2000 characters each");
        }
        Ok(Some(rules))
    };
    let out = AutoModeRules {
        environment: list(rules.environment)?,
        allow: list(rules.allow)?,
        soft_deny: list(rules.soft_deny)?,
        hard_deny: list(rules.hard_deny)?,
        classify_all_shell: rules.classify_all_shell,
    };
    Ok(Some(out).filter(|r| *r != AutoModeRules::default()))
}

/// Whether the account's settings keep the agent from making worktrees.
#[must_use]
pub fn blocks_worktrees(settings: Option<&Value>) -> bool {
    settings
        .and_then(|s| s.pointer(DENY))
        .and_then(Value::as_array)
        .is_some_and(|deny| deny.iter().any(|r| r == WORKTREE_DENIES[0]))
}

impl Overrides {
    /// The account's settings as this session launches with them. A list of
    /// the profile replaces the account's list of that name.
    #[must_use]
    pub fn apply(&self, settings: Option<Value>) -> Option<Value> {
        let mut out = settings;
        if self.allow_worktrees
            && let Some(deny) =
                out.as_mut().and_then(|s| s.pointer_mut(DENY)).and_then(Value::as_array_mut)
        {
            deny.retain(|r| !WORKTREE_DENIES.iter().any(|w| r == w));
        }
        if let Some(rules) = &self.auto_mode {
            let own = json!({ "autoMode": rules });
            match out.as_mut() {
                Some(base) => cctui_proto::util::deep_merge(base, own),
                None => out = Some(own),
            }
        }
        out
    }
}

/// The overrides of a launch.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn of(pool: &PgPool, key: &str) -> sqlx::Result<Overrides> {
    let found: Option<Row> = sqlx::query_as(
        "SELECT auto_mode, allow_worktrees, skip_rules FROM session_overrides \
          WHERE session_key = $1",
    )
    .bind(key)
    .fetch_optional(pool)
    .await?;
    Ok(found.map(Overrides::from).unwrap_or_default())
}

/// Keep the auto mode rules of the profile a Claude Code session starts with.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn remember_profile(
    pool: &PgPool,
    spawn_key: &str,
    profile_id: Option<Uuid>,
    profile_owner: Uuid,
) {
    let Some(profile_id) = profile_id else { return };
    let done = sqlx::query(
        "INSERT INTO session_overrides (session_key, auto_mode) \
         SELECT $1, auto_mode FROM session_profiles \
          WHERE id = $2 AND user_id = $3 AND harness = 'claude-code' AND auto_mode IS NOT NULL \
         ON CONFLICT (session_key) DO UPDATE SET auto_mode = EXCLUDED.auto_mode",
    )
    .bind(spawn_key)
    .bind(profile_id)
    .bind(profile_owner)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%spawn_key, error = %e, "the profile's auto mode rules were not kept");
    }
}

/// Keep what `req` chose that the session will not show: to run without an
/// account, and a speed. Its follow-ups are launched with the same.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn remember_launch(pool: &PgPool, spawn_key: &str, req: &SpawnRequest) {
    let named = req.account.as_deref().is_some_and(|a| !a.trim().is_empty());
    let own_login = req.no_account && !named;
    let service_tier = cctui_server_kernel::execution_settings::normalize_service_tier(
        req.service_tier.as_deref(),
    );
    if !own_login && service_tier.is_none() {
        return;
    }
    let done = sqlx::query(
        "INSERT INTO session_overrides (session_key, own_login, service_tier) \
         VALUES ($1, $2, $3) ON CONFLICT (session_key) DO UPDATE SET \
             own_login = EXCLUDED.own_login, service_tier = EXCLUDED.service_tier",
    )
    .bind(spawn_key)
    .bind(own_login)
    .bind(service_tier)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%spawn_key, error = %e, "the launch's own login and speed were not kept");
    }
}

/// Give a fork, a follow-up or a child the auto mode rules of its source.
///
/// A list its own profile brings replaces that list, the others are the
/// source's. Without this a session could shed its rules by starting another.
/// What a person allowed the one session stays with it.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn inherit(pool: &PgPool, new_key: &str, source: &str) {
    let done = sqlx::query(
        "INSERT INTO session_overrides (session_key, auto_mode) \
         SELECT $1, auto_mode FROM session_overrides \
          WHERE session_key = $2 AND auto_mode IS NOT NULL \
         ON CONFLICT (session_key) DO UPDATE SET auto_mode = \
             EXCLUDED.auto_mode || COALESCE(session_overrides.auto_mode, '{}'::jsonb)",
    )
    .bind(new_key)
    .bind(source)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%new_key, %source, error = %e, "auto mode rules not inherited");
    }
}

/// Give a fork the speed that was chosen for its source, and return it. `None`:
/// nobody chose one, the account decides.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %new_key))]
pub async fn inherit_speed(pool: &PgPool, new_key: &str, source: &str) -> Option<String> {
    sqlx::query_scalar(
        "INSERT INTO session_overrides (session_key, service_tier) \
         SELECT $1, service_tier FROM session_overrides \
          WHERE session_key = $2 AND service_tier IS NOT NULL \
         ON CONFLICT (session_key) DO UPDATE SET service_tier = EXCLUDED.service_tier \
         RETURNING service_tier",
    )
    .bind(new_key)
    .bind(source)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(%new_key, %source, error = %e, "the speed was not inherited");
        None
    })
}

/// Later launches ask by session id: copy what the launch key holds, save what
/// a person gives to one session: the right to answer for its children, and
/// auto-approve.
pub async fn claim(pool: &PgPool, session_id: &str, spawn_key: Option<&str>) {
    let Some(spawn_key) = spawn_key.filter(|k| *k != session_id) else { return };
    let done = sqlx::query(
        "INSERT INTO session_overrides \
             (session_key, auto_mode, allow_worktrees, skip_rules, voice, own_login, \
              service_tier, chosen_mode) \
         SELECT $1, auto_mode, allow_worktrees, skip_rules, voice, own_login, service_tier, \
                chosen_mode \
           FROM session_overrides \
          WHERE session_key = $2 ON CONFLICT (session_key) DO UPDATE SET \
             chosen_mode = COALESCE(session_overrides.chosen_mode, EXCLUDED.chosen_mode)",
    )
    .bind(session_id)
    .bind(spawn_key)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "session overrides not re-keyed");
    }
}

/// Change what is `Some`; the rest stays.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn set(
    pool: &PgPool,
    session_id: &str,
    allow_worktrees: Option<bool>,
    skip_rules: Option<bool>,
) -> sqlx::Result<Overrides> {
    let row: Row = sqlx::query_as(
        "INSERT INTO session_overrides (session_key, allow_worktrees, skip_rules) \
         VALUES ($1, COALESCE($2, false), COALESCE($3, false)) \
         ON CONFLICT (session_key) DO UPDATE SET \
             allow_worktrees = COALESCE($2, session_overrides.allow_worktrees), \
             skip_rules = COALESCE($3, session_overrides.skip_rules), updated_at = now() \
         RETURNING auto_mode, allow_worktrees, skip_rules",
    )
    .bind(session_id)
    .bind(allow_worktrees)
    .bind(skip_rules)
    .fetch_one(pool)
    .await?;
    Ok(row.into())
}

/// Those of `sessions` whose tool permission prompts are answered `allow`
/// without asking.
///
/// Distinct from the agent's own `auto` permission mode: it works in `ask`
/// mode too.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn auto_approving(pool: &PgPool, sessions: &[String]) -> sqlx::Result<HashSet<String>> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT session_key FROM session_overrides \
          WHERE session_key = ANY($1) AND auto_approve",
    )
    .bind(sessions)
    .fetch_all(pool)
    .await?;
    Ok(ids.into_iter().collect())
}

/// `false` when there is no such session.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn set_auto_approve(pool: &PgPool, session_id: &str, on: bool) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "INSERT INTO session_overrides (session_key, auto_approve) \
         SELECT id, $2 FROM sessions WHERE id = $1 \
         ON CONFLICT (session_key) DO UPDATE SET \
             auto_approve = EXCLUDED.auto_approve, updated_at = now()",
    )
    .bind(session_id)
    .bind(on)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The JSON a profile stores: `{}` clears its rules, `None` leaves them.
#[must_use]
pub fn stored(rules: Option<&AutoModeRules>) -> Option<Json<AutoModeRules>> {
    rules.cloned().map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(allow: &[&str]) -> AutoModeRules {
        AutoModeRules {
            allow: Some(allow.iter().map(|r| (*r).to_owned()).collect()),
            ..AutoModeRules::default()
        }
    }

    #[test]
    fn a_profiles_list_replaces_the_accounts_and_leaves_the_others() {
        let account = json!({
            "autoMode": { "allow": ["$defaults", "account"], "hard_deny": ["$defaults", "never"] },
            "editorMode": "vim",
        });
        let own =
            Overrides { auto_mode: Some(rules(&["$defaults", "profile"])), ..Overrides::default() };
        let got = own.apply(Some(account)).unwrap();
        assert_eq!(
            got,
            json!({
                "autoMode": {
                    "allow": ["$defaults", "profile"], "hard_deny": ["$defaults", "never"],
                },
                "editorMode": "vim",
            })
        );
        assert_eq!(
            own.apply(None).unwrap(),
            json!({ "autoMode": { "allow": ["$defaults", "profile"] } }),
            "an account without settings"
        );
    }

    #[test]
    fn allowing_worktrees_takes_off_only_the_worktree_rules() {
        let account = json!({
            "permissions": { "deny": ["EnterWorktree", "Bash(git worktree add:*)", "Bash(rm:*)"] },
            "hooks": { "Stop": [] },
        });
        assert!(blocks_worktrees(Some(&account)));
        let own = Overrides { allow_worktrees: true, ..Overrides::default() };
        let got = own.apply(Some(account.clone())).unwrap();
        assert_eq!(got["permissions"]["deny"], json!(["Bash(rm:*)"]));
        assert_eq!(got["hooks"], account["hooks"]);
        assert!(!blocks_worktrees(Some(&got)));
        assert_eq!(Overrides::default().apply(Some(account.clone())), Some(account));
    }

    #[test]
    fn rules_are_trimmed_bounded_and_empty_ones_say_nothing() {
        let spaced = AutoModeRules {
            allow: Some(vec!["  a ".into(), String::new()]),
            ..AutoModeRules::default()
        };
        assert_eq!(clean(spaced).unwrap(), Some(rules(&["a"])));
        assert_eq!(clean(AutoModeRules::default()).unwrap(), None);
        assert_eq!(clean(rules(&[])).unwrap(), Some(rules(&[])), "no rules at all, on purpose");
        assert!(clean(rules(&["x"; MAX_RULES + 1])).is_err());
        assert!(clean(rules(&["x".repeat(MAX_RULE_CHARS + 1).as_str()])).is_err());
    }

    #[tokio::test]
    async fn one_sessions_override_stays_its_own_and_survives_the_new_id() {
        let Some(url) = cctui_server_kernel::test_support::db_url("session_overrides") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let [key, session, other] =
            ["key", "session", "other"].map(|k| format!("{k}-{}", Uuid::new_v4()));
        set(&pool, &key, Some(true), None).await.expect("set");
        claim(&pool, &session, Some(&key)).await;
        assert!(of(&pool, &session).await.expect("read").allow_worktrees);
        assert_eq!(of(&pool, &other).await.expect("read"), Overrides::default());

        let both = set(&pool, &session, None, Some(true)).await.expect("set");
        assert!(both.allow_worktrees && both.skip_rules, "the one not named stays");
        let back = set(&pool, &session, Some(false), None).await.expect("set");
        assert!(!back.allow_worktrees && back.skip_rules);

        let [child, profiled] = ["child", "profiled"].map(|k| format!("{k}-{}", Uuid::new_v4()));
        for (key, rule) in [(&session, "source"), (&profiled, "its own")] {
            sqlx::query(
                "INSERT INTO session_overrides (session_key, auto_mode) VALUES ($1, $2) \
                 ON CONFLICT (session_key) DO UPDATE SET auto_mode = EXCLUDED.auto_mode",
            )
            .bind(key)
            .bind(Json(rules(&[rule])))
            .execute(&pool)
            .await
            .expect("rules");
        }
        inherit(&pool, &child, &session).await;
        let got = of(&pool, &child).await.expect("read");
        assert_eq!(got.auto_mode, Some(rules(&["source"])));
        assert!(!got.skip_rules, "what a person allowed one session is not passed on");
        let kept = AutoModeRules { hard_deny: Some(vec!["never".into()]), ..rules(&["source"]) };
        sqlx::query("UPDATE session_overrides SET auto_mode = $2 WHERE session_key = $1")
            .bind(&session)
            .bind(Json(kept))
            .execute(&pool)
            .await
            .expect("rules");
        inherit(&pool, &profiled, &session).await;
        assert_eq!(
            of(&pool, &profiled).await.expect("read").auto_mode,
            Some(AutoModeRules { hard_deny: Some(vec!["never".into()]), ..rules(&["its own"]) }),
            "a list it brings replaces that list only"
        );
        sqlx::query("DELETE FROM session_overrides WHERE session_key = ANY($1)")
            .bind(vec![key, session, child, profiled])
            .execute(&pool)
            .await
            .ok();
    }
}
