//! Resolve a caller-supplied name to the account a session binds.
//!
//! Every entry point that accepts an account name accepts a pool name too: if
//! the name is a pool, a member is elected *at bind time* by the pool's
//! strategy and the pool is returned so the caller can stamp it on the
//! session token. Without that stamp the pool is inert for the session —
//! `gateway::failover` keys in-pool rebinding off `session_tokens.pool_id`.
//!
//! Election reuses the ranker in [`crate::account_pick`]; there is exactly one
//! of those, and this module does not add a second.
pub use cctui_server_kernel::accounts_types::{
    AccountResolutionContext, Bound, LIVENESS_ACTIVE_SECS, ResolveError,
};

use uuid::Uuid;

use crate::account_pick::{Pick, pick_account, pick_in_order};
use crate::gateway::Family;

use crate::store::account_pools::{self, AccountPool, STRATEGY_ORDERED};

/// What a name turned out to denote.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Account(String),
    Pool(AccountPool),
}

/// An account and a pool may share a name.
///
/// The account wins: an explicit account name must never be silently redirected to a set
/// of other credentials, and every caller that names an account today keeps its exact
/// behaviour. A pool name only takes effect when no account answers to it.
#[must_use]
pub fn choose_target(name: &str, account_exists: bool, pool: Option<AccountPool>) -> Target {
    match pool {
        Some(pool) if !account_exists => Target::Pool(pool),
        _ => Target::Account(name.to_owned()),
    }
}

/// The member an election bound, with what decided it (for the log).
#[derive(Debug, Clone, PartialEq)]
pub struct Elected {
    pub name: String,
    /// Raw margin of the window that decided, `None` without usage data.
    pub headroom_pct: Option<f64>,
    /// Sustainable-rate score the member was ranked on.
    pub score: Option<f64>,
    /// Reset of the deciding window.
    pub resets_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Rank `candidates` by the pool's strategy and return the elected member.
///
/// Split from the DB work so the election is unit-testable: `Exhausted` is
/// only reached when every member was *readable* and out of allocation, so a
/// flaky usage endpoint leaves a member `usage_known: false` and the pool
/// still elects rather than wedging the caller's queue.
pub fn elect(
    pool_name: &str,
    strategy: &str,
    candidates: &[crate::account_pick::Candidate],
    model: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Elected, ResolveError> {
    let pick = if strategy == STRATEGY_ORDERED {
        pick_in_order(candidates, model, now)
    } else {
        pick_account(candidates, model, now)
    };
    match pick {
        Pick::Chosen { name, headroom_pct, score, resets_at } => {
            Ok(Elected { name, headroom_pct, score, resets_at })
        }
        Pick::Exhausted(blocked) => {
            let detail = blocked
                .iter()
                .map(|b| format!("{}: {}", b.name, b.reason))
                .collect::<Vec<_>>()
                .join("; ");
            Err(ResolveError::Rejected(format!(
                "no account in pool {pool_name:?} has allocation left for this session ({detail})"
            )))
        }
        // `candidates` is non-empty at every call site, so the ranker cannot
        // return None; treat it as exhaustion rather than widening the search.
        Pick::None => Err(ResolveError::Rejected(format!(
            "no account in pool {pool_name:?} can serve this session"
        ))),
    }
}

/// How long a newly bound session counts as in flight before reaching the gateway.
///
/// A wave of spawns binds its sessions well before any of them shows up in the
/// account's usage.
pub const IN_FLIGHT_RECENT_BINDING_MINUTES: i32 = 30;

/// Sessions in flight on each of `providers` (provider-row ids, what
/// `session_tokens.account_id` references), for [`crate::account_pick`]'s load
/// reservation.
///
/// A live token counts when it was minted less than [`IN_FLIGHT_RECENT_BINDING_MINUTES`]
/// ago, or when its session is working, i.e. presented it at the gateway within the
/// active-liveness window. An idle session waiting for its human costs nothing and does
/// not count; an ended one has its tokens revoked.
///
/// Best-effort: a failed read leaves every count at zero, which only degrades
/// the election to the usage alone.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "in_flight_by_provider"))]
pub async fn in_flight_by_provider(
    state: &impl AccountResolutionContext,
    providers: &[Uuid],
) -> std::collections::HashMap<Uuid, u32> {
    let rows: Result<Vec<(Uuid, i64)>, sqlx::Error> = sqlx::query_as(
        "SELECT account_id, COUNT(*) FROM session_tokens \
         WHERE account_id = ANY($1) AND revoked_at IS NULL \
           AND (expires_at IS NULL OR expires_at > now()) \
           AND (created_at > now() - make_interval(mins => $2) \
                OR last_used_at > now() - make_interval(secs => $3)) \
         GROUP BY account_id",
    )
    .bind(providers)
    .bind(IN_FLIGHT_RECENT_BINDING_MINUTES)
    .bind(LIVENESS_ACTIVE_SECS as f64)
    .fetch_all(state.pool())
    .await;
    match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|(provider, n)| (provider, u32::try_from(n).unwrap_or(u32::MAX)))
            .collect(),
        Err(e) => {
            tracing::warn!("account election: counting sessions in flight failed: {e}");
            std::collections::HashMap::new()
        }
    }
}

/// Which of `providers` must be signed in again before they can serve: the gateway
/// flagged them `needs_reauth` after the upstream refused their credentials.
///
/// Read from the table, not from the host's reauthentication cache: that mirror is per
/// replica, and the 401 may have landed on another one.
///
/// A failed read falls back to this replica's mirror, so an election never
/// stops on it.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "needing_reauth"))]
pub async fn needing_reauth(
    state: &impl AccountResolutionContext,
    providers: &[Uuid],
) -> std::collections::HashSet<Uuid> {
    let rows: Result<Vec<Uuid>, sqlx::Error> =
        sqlx::query_scalar("SELECT id FROM account_providers WHERE id = ANY($1) AND needs_reauth")
            .bind(providers)
            .fetch_all(state.pool())
            .await;
    match rows {
        Ok(rows) => rows.into_iter().collect(),
        Err(e) => {
            tracing::warn!("account election: reading reauth flags failed: {e}");
            providers.iter().filter(|p| state.cached_needs_reauth(**p)).copied().collect()
        }
    }
}

/// Whether `user_id` can reach an account called `name` (their own, or one
/// shared with them) — the same reachability `mint` uses.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "account_exists", user_id = %user_id))]
async fn account_exists(
    state: &impl AccountResolutionContext,
    user_id: Uuid,
    name: &str,
) -> Result<bool, sqlx::Error> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT a.id FROM accounts a \
         WHERE a.name = $2 \
           AND (a.user_id = $1 OR EXISTS ( \
               SELECT 1 FROM resource_shares s \
                WHERE s.resource_type = 'account' AND s.resource_id = a.id \
                  AND s.grantee_id = $1 AND s.revoked_at IS NULL)) \
         LIMIT 1",
    )
    .bind(user_id)
    .bind(name)
    .fetch_optional(state.pool())
    .await?;
    Ok(found.is_some())
}

/// Elect the member of `pool` that will serve this session.
///
/// Usage is measured through any redirect chain, so a member pointed elsewhere
/// by an explicit rule is scored on the credential that will actually serve.
/// The elected *name* stays the member's, so mint applies that rule as it
/// would for any launch.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "elect_pool_member", user_id = %user_id, pool_id = %pool.id))]
pub async fn elect_pool_member(
    state: &impl AccountResolutionContext,
    user_id: Uuid,
    family: Family,
    model: Option<&str>,
    pool: &AccountPool,
) -> Result<String, ResolveError> {
    let members = account_pools::usable_members(state.pool(), pool.id, user_id, family.label())
        .await
        .map_err(|e| {
            tracing::error!("reading account pool members: {e}");
            ResolveError::Db
        })?;
    if members.is_empty() {
        // Deliberately not a silent fallback to the wider set: the caller
        // named a boundary, and quietly launching outside it is the exact
        // failure pools exist to prevent.
        return Err(ResolveError::Rejected(format!(
            "pool {:?} has no usable {} account — add one, or check that its members \
             are still shared with you",
            pool.name,
            family.label()
        )));
    }

    // A member whose catalog does not list the session's model would answer
    // `404 model_not_found`: it is out of the election, not merely ranked low.
    let members: Vec<_> = members
        .into_iter()
        .filter(|m| {
            crate::account_pick::serves_model(
                family,
                m.models.as_ref(),
                m.model_aliases.as_ref(),
                model,
            )
        })
        .collect();
    if members.is_empty() {
        return Err(ResolveError::Rejected(format!(
            "no account in pool {:?} can serve model {:?}",
            pool.name,
            model.unwrap_or("(harness default)")
        )));
    }

    let rules = crate::store::account_redirects::live_for_launch(state.pool(), user_id)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("pool account: reading redirects failed, ranking origins: {e}");
            Vec::new()
        });
    let providers: std::collections::HashMap<Uuid, Uuid> =
        members.iter().map(|m| (m.account_id, m.provider_id)).collect();
    // The credential that will actually serve each member: usage and load are
    // both measured there.
    let effective: Vec<Uuid> = members
        .iter()
        .map(|m| {
            crate::store::account_redirects::follow_account_chain(
                &rules,
                m.account_id,
                family.label(),
            )
            .and_then(|to| providers.get(&to).copied())
            .unwrap_or(m.provider_id)
        })
        .collect();
    let usages = futures_util::future::join_all(
        effective.iter().map(|provider| async move { state.usage_for_soft_limit(*provider).await }),
    )
    .await;
    let in_flight = in_flight_by_provider(state, &effective).await;
    let reauth = needing_reauth(state, &effective).await;

    let candidates: Vec<crate::account_pick::Candidate> = members
        .iter()
        .zip(usages)
        .zip(&effective)
        .map(|((m, usage), provider)| crate::account_pick::Candidate {
            name: m.name.clone(),
            windows: usage
                .as_ref()
                .map(cctui_proto::api::soft_limit::normalize_usage_windows)
                .unwrap_or_default(),
            limits: cctui_proto::api::soft_limit::SoftLimits::from_json(
                m.soft_limits_json.as_ref(),
            ),
            usage_known: usage.is_some(),
            in_flight: in_flight.get(provider).copied().unwrap_or(0),
            needs_reauth: reauth.contains(provider),
        })
        .collect();

    let elected = elect(&pool.name, &pool.strategy, &candidates, model, chrono::Utc::now())?;
    let in_flight = candidates.iter().find(|c| c.name == elected.name).map_or(0, |c| c.in_flight);
    tracing::info!(
        %user_id, account = %elected.name, pool = %pool.name, strategy = %pool.strategy,
        family = %family.label(), headroom_pct = elected.headroom_pct, score = elected.score,
        resets_at = elected.resets_at.map(|t| t.to_rfc3339()), in_flight,
        "pool account: bound a member of the pool"
    );
    Ok(elected.name)
}

/// The pool half of resolution only: `name` must name a pool.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "resolve_pool", user_id = %user_id))]
pub async fn resolve_pool(
    state: &impl AccountResolutionContext,
    user_id: Uuid,
    family: Family,
    model: Option<&str>,
    pool_name: &str,
) -> Result<(String, Uuid), ResolveError> {
    let pool = account_pools::by_name(state.pool(), user_id, pool_name)
        .await
        .map_err(|e| {
            tracing::error!("resolving account pool: {e}");
            ResolveError::Db
        })?
        .ok_or_else(|| ResolveError::Rejected(format!("no account pool named {pool_name:?}")))?;
    let account = elect_pool_member(state, user_id, family, model, &pool).await?;
    Ok((account, pool.id))
}

/// Elect within a pool already identified by id — the shape a stored binding
/// (`dispatchers.default_pool_id`) has, where no name is involved and so no
/// account can shadow it.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "resolve_pool_by_id", user_id = %user_id, pool_id = %pool_id))]
pub async fn resolve_pool_by_id(
    state: &impl AccountResolutionContext,
    user_id: Uuid,
    family: Family,
    model: Option<&str>,
    pool_id: Uuid,
) -> Result<(String, Uuid), ResolveError> {
    let pool = account_pools::get(state.pool(), pool_id, Some(user_id))
        .await
        .map_err(|e| {
            tracing::error!("resolving account pool: {e}");
            ResolveError::Db
        })?
        .ok_or_else(|| ResolveError::Rejected("the bound account pool no longer exists".into()))?;
    let account = elect_pool_member(state, user_id, family, model, &pool).await?;
    Ok((account, pool.id))
}

/// Resolve a name that may be either an account or a pool.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "resolve_account_or_pool", user_id = %user_id))]
pub async fn resolve_account_or_pool(
    state: &impl AccountResolutionContext,
    user_id: Uuid,
    family: Family,
    model: Option<&str>,
    name: &str,
) -> Result<Bound, ResolveError> {
    let pool = account_pools::by_name(state.pool(), user_id, name).await.map_err(|e| {
        tracing::error!("resolving account pool: {e}");
        ResolveError::Db
    })?;
    let Some(pool) = pool else { return Ok(Bound { account: name.to_owned(), pool_id: None }) };
    let exists = account_exists(state, user_id, name).await.map_err(|e| {
        tracing::error!("resolving account by name: {e}");
        ResolveError::Db
    })?;
    match choose_target(name, exists, Some(pool)) {
        Target::Account(a) => Ok(Bound { account: a, pool_id: None }),
        Target::Pool(pool) => {
            let account = elect_pool_member(state, user_id, family, model, &pool).await?;
            Ok(Bound { account, pool_id: Some(pool.id) })
        }
    }
}

/// Record the pool a live session may be moved inside. Best-effort: the
/// session is already provisioned on a member, and losing the stamp only costs
/// it the right to be rebound later.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "stamp_pool", session_id = %session_id, pool_id = %pool_id))]
pub async fn stamp_pool(state: &impl AccountResolutionContext, session_id: &str, pool_id: Uuid) {
    if let Err(e) = sqlx::query(
        "UPDATE session_tokens SET pool_id = $2 WHERE session_id = $1 AND revoked_at IS NULL",
    )
    .bind(session_id)
    .bind(pool_id)
    .execute(state.pool())
    .await
    {
        tracing::warn!(%session_id, error = %e, "could not stamp the session's account pool");
    }
}

#[cfg(test)]
mod tests {
    use super::{ResolveError, Target, choose_target, elect};
    use crate::account_pick::Candidate;
    use crate::store::account_pools::{AccountPool, STRATEGY_HEADROOM, STRATEGY_ORDERED};
    use cctui_proto::api::soft_limit::SoftLimits;

    fn pool(name: &str, strategy: &str) -> AccountPool {
        AccountPool {
            id: uuid::Uuid::nil(),
            user_id: uuid::Uuid::nil(),
            name: name.to_owned(),
            strategy: strategy.to_owned(),
            failover: false,
            created_at: chrono::Utc::now(),
        }
    }

    fn candidate(name: &str, five_hour_pct: f64) -> Candidate {
        Candidate {
            name: name.to_owned(),
            windows: vec![cctui_proto::api::soft_limit::UsageWindow {
                key: cctui_proto::api::soft_limit::KEY_SESSION.to_owned(),
                kind: "session".to_owned(),
                label: "5h".to_owned(),
                utilization: five_hour_pct,
                amount_usd: None,
                resets_at: Some(chrono::Utc::now() + chrono::Duration::hours(3)),
                model_id: None,
                model_display_name: None,
            }],
            limits: SoftLimits::default(),
            usage_known: true,
            in_flight: 0,
            needs_reauth: false,
        }
    }

    #[test]
    fn an_account_wins_a_name_shared_with_a_pool() {
        assert_eq!(
            choose_target("work", true, Some(pool("work", STRATEGY_HEADROOM))),
            Target::Account("work".to_owned())
        );
    }

    #[test]
    fn a_pool_name_no_account_answers_to_resolves_to_the_pool() {
        let p = pool("work", STRATEGY_HEADROOM);
        assert_eq!(choose_target("work", false, Some(p.clone())), Target::Pool(p));
    }

    #[test]
    fn an_unknown_name_stays_an_account_name() {
        // The account paths already own the "no such account" error; resolution
        // must not invent a different one.
        assert_eq!(choose_target("nope", false, None), Target::Account("nope".to_owned()));
    }

    #[test]
    fn election_skips_the_exhausted_member() {
        let candidates = [candidate("alpha", 100.0), candidate("beta", 9.0)];
        assert_eq!(
            elect("work", STRATEGY_HEADROOM, &candidates, None, chrono::Utc::now()).unwrap().name,
            "beta"
        );
    }

    #[test]
    fn ordered_election_skips_an_exhausted_first_member() {
        let candidates = [candidate("alpha", 100.0), candidate("beta", 9.0)];
        assert_eq!(
            elect("work", STRATEGY_ORDERED, &candidates, None, chrono::Utc::now()).unwrap().name,
            "beta"
        );
    }

    #[test]
    fn every_member_out_is_rejected_and_names_them() {
        let candidates = [candidate("alpha", 100.0), candidate("beta", 100.0)];
        let err = elect("work", STRATEGY_HEADROOM, &candidates, None, chrono::Utc::now())
            .expect_err("all members exhausted");
        let ResolveError::Rejected(msg) = err else { panic!("expected a rejection") };
        assert!(msg.contains("alpha"), "{msg}");
        assert!(msg.contains("beta"), "{msg}");
    }

    #[test]
    fn a_pool_with_every_member_to_reconnect_is_rejected_and_says_why() {
        let mut alpha = candidate("alpha", 5.0);
        alpha.needs_reauth = true;
        let mut beta = candidate("beta", 0.0);
        beta.needs_reauth = true;
        beta.usage_known = false;
        beta.windows.clear();
        for strategy in [STRATEGY_HEADROOM, STRATEGY_ORDERED] {
            let err =
                elect("work", strategy, &[alpha.clone(), beta.clone()], None, chrono::Utc::now())
                    .expect_err("no member can serve");
            let ResolveError::Rejected(msg) = err else { panic!("expected a rejection") };
            assert!(
                msg.contains(&format!("alpha: {}", crate::account_pick::REAUTH_REASON)),
                "{msg}"
            );
            assert!(
                msg.contains(&format!("beta: {}", crate::account_pick::REAUTH_REASON)),
                "{msg}"
            );
        }
    }

    #[test]
    fn a_member_to_reconnect_gives_way_to_a_sibling() {
        let mut refused = candidate("alpha", 0.0);
        refused.needs_reauth = true;
        let candidates = [refused, candidate("beta", 70.0)];
        for strategy in [STRATEGY_HEADROOM, STRATEGY_ORDERED] {
            assert_eq!(
                elect("work", strategy, &candidates, None, chrono::Utc::now()).unwrap().name,
                "beta"
            );
        }
    }

    #[test]
    fn an_unreadable_member_still_elects() {
        // A flaky usage endpoint must not wedge a dispatch queue.
        let mut unknown = candidate("beta", 0.0);
        unknown.usage_known = false;
        unknown.windows.clear();
        let candidates = [candidate("alpha", 100.0), unknown];
        assert_eq!(
            elect("work", STRATEGY_HEADROOM, &candidates, None, chrono::Utc::now()).unwrap().name,
            "beta"
        );
    }
}

#[cfg(test)]
mod host_boundary_tests {
    use super::*;
    use sqlx::PgPool;
    use std::collections::{HashMap, HashSet};

    struct Host {
        pool: PgPool,
        usage: HashMap<Uuid, serde_json::Value>,
        reauth: HashSet<Uuid>,
    }

    impl AccountResolutionContext for Host {
        fn pool(&self) -> &PgPool {
            &self.pool
        }
        fn cached_needs_reauth(&self, provider: Uuid) -> bool {
            self.reauth.contains(&provider)
        }
        async fn usage_for_soft_limit(&self, provider: Uuid) -> Option<serde_json::Value> {
            self.usage.get(&provider).cloned()
        }
    }

    #[tokio::test]
    async fn database_failures_keep_host_reauth_flags_and_best_effort_load() {
        let provider = Uuid::new_v4();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        pool.close().await;
        let host = Host { pool, usage: HashMap::new(), reauth: HashSet::from([provider]) };
        assert_eq!(needing_reauth(&host, &[provider, Uuid::new_v4()]).await, host.reauth);
        assert!(in_flight_by_provider(&host, &[provider]).await.is_empty());
        assert!(matches!(
            resolve_pool_by_id(&host, Uuid::new_v4(), Family::Openai, None, Uuid::new_v4()).await,
            Err(ResolveError::Db)
        ));
    }

    #[tokio::test]
    async fn pool_launch_requires_only_execution_tables_and_preserves_account_precedence() {
        let Some(url) = cctui_server_kernel::test_support::db_url("core_pool_launch") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query("SET search_path = pg_temp").execute(conn).await?;
                    Ok(())
                })
            })
            .connect(&url)
            .await
            .unwrap();
        // Copy the installed execution schema without foreign keys. Restricting
        // search_path makes every accidental workspace query fail.
        sqlx::raw_sql("CREATE TEMP TABLE accounts (LIKE public.accounts INCLUDING DEFAULTS);
            CREATE TEMP TABLE account_providers (LIKE public.account_providers INCLUDING DEFAULTS INCLUDING GENERATED);
            CREATE TEMP TABLE resource_shares (LIKE public.resource_shares INCLUDING DEFAULTS);
            CREATE TEMP TABLE account_pools (LIKE public.account_pools INCLUDING DEFAULTS);
            CREATE TEMP TABLE account_pool_members (LIKE public.account_pool_members INCLUDING DEFAULTS);
            CREATE TEMP TABLE account_redirects (LIKE public.account_redirects INCLUDING DEFAULTS);
            CREATE TEMP TABLE session_tokens (LIKE public.session_tokens INCLUDING DEFAULTS);")
            .execute(&pool).await.unwrap();
        let owner = Uuid::new_v4();
        let account: Uuid = sqlx::query_scalar(
            "INSERT INTO accounts (user_id, name, pool_eligible)
            VALUES ($1, 'automation', true) RETURNING id",
        )
        .bind(owner)
        .fetch_one(&pool)
        .await
        .unwrap();
        let provider: Uuid = sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider)
            VALUES ($1, $2, 'openai') RETURNING id",
        )
        .bind(owner)
        .bind(account)
        .fetch_one(&pool)
        .await
        .unwrap();
        let group: AccountPool = sqlx::query_as(
            "INSERT INTO account_pools (user_id, name, strategy, failover) \
             VALUES ($1, 'workers', $2, false) \
             RETURNING id, user_id, name, strategy, failover, created_at",
        )
        .bind(owner)
        .bind(STRATEGY_ORDERED)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO account_pool_members (pool_id, account_id, position) VALUES ($1, $2, 0)",
        )
        .bind(group.id)
        .bind(account)
        .execute(&pool)
        .await
        .unwrap();
        let host = Host { pool, usage: HashMap::new(), reauth: HashSet::new() };
        let bound =
            resolve_account_or_pool(&host, owner, Family::Openai, None, "workers").await.unwrap();
        assert_eq!(bound, Bound { account: "automation".into(), pool_id: Some(group.id) });
        assert!(
            resolve_pool_by_id(&host, Uuid::new_v4(), Family::Openai, None, group.id)
                .await
                .is_err()
        );
        assert!(resolve_pool(&host, owner, Family::Anthropic, None, "workers").await.is_err());
        sqlx::query("UPDATE account_providers SET needs_reauth = true WHERE id = $1")
            .bind(provider)
            .execute(&host.pool)
            .await
            .unwrap();
        assert!(resolve_pool(&host, owner, Family::Openai, None, "workers").await.is_err());
        // An explicit account of the same name must bypass pool election,
        // including when the pool has no usable credentials.
        sqlx::query("INSERT INTO accounts (user_id, name) VALUES ($1, 'workers')")
            .bind(owner)
            .execute(&host.pool)
            .await
            .unwrap();
        assert_eq!(
            resolve_account_or_pool(&host, owner, Family::Openai, None, "workers").await.unwrap(),
            Bound { account: "workers".into(), pool_id: None }
        );
        host.pool.close().await;
    }
}
