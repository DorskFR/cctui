//! Lifts a soft-limit block once the window behind it has room again.
//!
//! A session's next successful request lifts its block too, but a session that
//! went idle at the limit makes none: its timers and scheduled messages wait
//! behind the block. A spent dollar budget never resets, so it is left alone.

use std::collections::{BTreeMap, HashMap, HashSet};

use cctui_proto::api::soft_limit::{
    self, KEY_SESSION_USD, PACE_REASON_PREFIX, SESSION_SCOPE_PREFIX, SoftLimits, UsageWindow,
};
use cctui_server_kernel::live_sessions_predicate;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::accounts::AccountsContext;

/// One credential a blocked session is bound to.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Bound {
    session_id: String,
    key: String,
    provider_id: Uuid,
    soft_limits_json: Option<serde_json::Value>,
}

/// How many sessions one sweep of a server lets go on. A window resets for every
/// session of its account at once, and all of them starting together would be a
/// rush on the account and on their machines.
const LIFTS_PER_SWEEP: usize = 4;

const BLOCKED_SQL: &str = concat!(
    "SELECT DISTINCT s.id AS session_id, s.soft_limit_key AS key, p.id AS provider_id, \
            p.soft_limits_json \
       FROM sessions s \
       JOIN session_tokens t ON t.session_id = s.id AND t.revoked_at IS NULL \
       JOIN account_providers p ON p.id = t.account_id \
      WHERE s.soft_limit_reason IS NOT NULL AND s.soft_limit_key <> $1 \
        AND NOT starts_with(s.soft_limit_key, $2) AND s.ended_at IS NULL AND ",
    live_sessions_predicate!("s"),
);

/// Whether `bound` caps the window that blocked its session.
fn caps_the_window(bound: &Bound, caps: &SoftLimits) -> bool {
    let window = bound.key.strip_prefix(PACE_REASON_PREFIX).unwrap_or(&bound.key);
    caps.limits.contains_key(window)
}

/// The sessions no credential of theirs holds any more, each with the key of the
/// block that was looked at. The row does not say
/// which credential set the block, so each of them has to let go; one whose
/// usage is not known holds on.
fn free<'a>(
    bound: &'a [Bound],
    usage: &HashMap<Uuid, Vec<UsageWindow>>,
    now: DateTime<Utc>,
) -> Vec<(&'a str, &'a str)> {
    let mut sessions: BTreeMap<(&str, &str), bool> = BTreeMap::new();
    for b in bound {
        let caps = SoftLimits::from_json(b.soft_limits_json.as_ref());
        let lets_go = !caps_the_window(b, &caps)
            || usage
                .get(&b.provider_id)
                .is_some_and(|windows| soft_limit::block_lifted_by(&b.key, windows, &caps, now));
        *sessions.entry((b.session_id.as_str(), b.key.as_str())).or_insert(true) &= lets_go;
    }
    sessions.into_iter().filter(|(_, free)| *free).map(|(blocked, _)| blocked).collect()
}

/// Reads usage through the cache, so at most once per TTL and credential.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep(state: &impl AccountsContext) {
    let bound: Vec<Bound> = match sqlx::query_as(BLOCKED_SQL)
        .bind(KEY_SESSION_USD)
        .bind(SESSION_SCOPE_PREFIX)
        .fetch_all(state.pool())
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "looking up sessions blocked at a limit failed");
            return;
        }
    };
    let mut usage: HashMap<Uuid, Vec<UsageWindow>> = HashMap::new();
    // An unknown usage counts as asked too: many sessions can wait on one credential.
    let mut asked: HashSet<Uuid> = HashSet::new();
    for b in &bound {
        let caps = SoftLimits::from_json(b.soft_limits_json.as_ref());
        if !caps_the_window(b, &caps) || !asked.insert(b.provider_id) {
            continue;
        }
        let read = crate::gateway::usage::usage_for_soft_limit(state, b.provider_id).await;
        if let Some(read) = read {
            usage.insert(b.provider_id, soft_limit::normalize_usage_windows(&read));
        }
    }
    let free = free(&bound, &usage, Utc::now());
    if free.len() > LIFTS_PER_SWEEP {
        tracing::info!(waiting = free.len(), "limits have reset, sessions go on a few at a time");
    }
    for (session_id, key) in free.into_iter().take(LIFTS_PER_SWEEP) {
        crate::gateway::limits::clear_soft_limit_block_under(state, session_id, key).await;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    async fn bind(
        pool: &sqlx::PgPool,
        user: Uuid,
        session: &str,
        limits: serde_json::Value,
    ) -> Uuid {
        let account: Uuid =
            sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
                .bind(user)
                .bind(Uuid::new_v4().to_string())
                .fetch_one(pool)
                .await
                .unwrap();
        let provider: Uuid = sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider, soft_limits_json) \
             VALUES ($1, $2, 'anthropic', $3) RETURNING id",
        )
        .bind(user)
        .bind(account)
        .bind(limits)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(session)
        .bind(provider)
        .execute(pool)
        .await
        .unwrap();
        provider
    }

    async fn block(pool: &sqlx::PgPool, session: &str, key: &str) {
        sqlx::query(
            "UPDATE sessions SET soft_limit_reason = 'limit', soft_limit_key = $2 WHERE id = $1",
        )
        .bind(session)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn blocked(pool: &sqlx::PgPool, session: &str) -> bool {
        sqlx::query_scalar("SELECT soft_limit_reason IS NOT NULL FROM sessions WHERE id = $1")
            .bind(session)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_block_ends_with_its_window_and_an_own_budget_does_not() {
        use cctui_server_kernel::test_support::{seed_session, with_isolated_database};
        with_isolated_database("limit_resets", |pool| async move {
            cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
            let capped = json!({ "session": { "cap_pct": 90 } });
            let (user, waiting) = seed_session(&pool, "limit-waiting").await;
            let provider = bind(&pool, user, &waiting, capped.clone()).await;
            // The second credential has no such cap and must not lift the block.
            bind(&pool, user, &waiting, json!({ "weekly_all": { "cap_pct": 90 } })).await;
            block(&pool, &waiting, soft_limit::KEY_SESSION).await;
            let (user, spent) = seed_session(&pool, "limit-spent").await;
            bind(&pool, user, &spent, capped).await;
            block(&pool, &spent, &format!("{SESSION_SCOPE_PREFIX}{KEY_SESSION_USD}")).await;

            let host = crate::test_host::Host::new(pool.clone());
            let usage_is = |pct: f64| {
                let resets_at = (Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
                let usage = json!({ "five_hour": { "utilization": pct, "resets_at": resets_at } });
                crate::gateway::usage::cache_usage(
                    cctui_server_kernel::accounts_types::UsageContext::usage_cache(&host),
                    provider,
                    Some(usage),
                );
            };
            usage_is(95.0);
            sweep(&host).await;
            assert!(blocked(&pool, &waiting).await, "the window is still full");

            usage_is(3.0);
            sweep(&host).await;
            assert!(!blocked(&pool, &waiting).await, "the window has reset");
            assert!(blocked(&pool, &spent).await, "a budget does not reset");

            let seen = soft_limit::KEY_SESSION;
            crate::gateway::limits::clear_soft_limit_block_under(&host, &spent, seen).await;
            assert!(blocked(&pool, &spent).await, "another limit blocks it by now");
        })
        .await;
    }

    #[tokio::test]
    async fn the_sessions_of_a_reset_account_go_on_a_few_at_a_time() {
        use cctui_server_kernel::test_support::{seed_session, with_isolated_database};
        with_isolated_database("limit_resets_spread", |pool| async move {
            cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
            for n in 0..=LIFTS_PER_SWEEP {
                let (user, session) = seed_session(&pool, &format!("limit-rush-{n}")).await;
                // Its caps no longer hold the window that blocked it.
                bind(&pool, user, &session, json!({})).await;
                block(&pool, &session, soft_limit::KEY_SESSION).await;
            }
            let (user, stopped) = seed_session(&pool, "limit-stopped").await;
            bind(&pool, user, &stopped, json!({})).await;
            block(&pool, &stopped, soft_limit::KEY_SESSION).await;
            sqlx::query("UPDATE sessions SET ended_at = now(), status = 'ended' WHERE id = $1")
                .bind(&stopped)
                .execute(&pool)
                .await
                .unwrap();
            let host = crate::test_host::Host::new(pool.clone());
            let still = async || {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM sessions WHERE soft_limit_reason IS NOT NULL",
                )
                .fetch_one(&pool)
                .await
                .unwrap()
            };
            sweep(&host).await;
            assert_eq!(still().await, 2);
            sweep(&host).await;
            assert_eq!(still().await, 1);
            assert!(blocked(&pool, &stopped).await, "a stopped session is left alone");
        })
        .await;
    }

    #[test]
    fn a_credential_with_unknown_usage_holds_the_block() {
        let bound = Bound {
            session_id: "s".to_owned(),
            key: "pace:session".to_owned(),
            provider_id: Uuid::new_v4(),
            soft_limits_json: Some(json!({ "session": { "pace_cap": 1.5 } })),
        };
        assert!(free(std::slice::from_ref(&bound), &HashMap::new(), Utc::now()).is_empty());
        let uncapped = Bound { soft_limits_json: None, ..bound };
        assert_eq!(free(&[uncapped], &HashMap::new(), Utc::now()), [("s", "pace:session")]);
    }
}
