//! Account pools — the declared set of accounts a session may run on.
//!
//! A pool answers the question neither `auto_account` nor the gateway's
//! failover could: *which accounts are interchangeable for this work?* Before
//! it, both ranked every account the caller could reach, so a personal session
//! could be bound (or, mid-run, rebound) to a work credential with nothing
//! saying that was allowed and nothing recording that it happened.
//!
//! Two rules give the boundary its teeth:
//!
//!   * membership is a deliberate act — no account is ever in a pool because
//!     it happens to be reachable;
//!   * membership is re-checked on every read ([`usable_members`]), not just
//!     when the pool was edited, so revoking a share or clearing
//!     `pool_eligible` takes the account out of every election immediately,
//!     the owner's own pools included.

use cctui_server_kernel::events::Actor;
use serde_json::json;
use sqlx::PgExecutor;
use uuid::Uuid;

use crate::store::account_audit;

pub use cctui_proto::api::account_pools::{AccountPool, AccountPoolMember, SessionRebind};

/// How a launch picks among the members of a pool.
pub const STRATEGY_HEADROOM: &str = "headroom";
pub const STRATEGY_ORDERED: &str = "ordered";

/// Whether `s` names a strategy the table accepts.
#[must_use]
pub fn valid_strategy(s: &str) -> bool {
    matches!(s, STRATEGY_HEADROOM | STRATEGY_ORDERED)
}

const COLS: &str = "id, user_id, name, strategy, failover, created_at";

/// Every pool `owner` owns, name order for a stable UI.
///
/// `owner` scopes the read the same way `get` does: `None` (the admin token, which has no
/// user identity of its own) lists every user's pools rather than nobody's.
#[tracing::instrument(target = "otel", skip_all, fields(owner = ?owner))]
pub async fn list_for_owner(
    exec: impl PgExecutor<'_>,
    owner: Option<Uuid>,
) -> Result<Vec<AccountPool>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM account_pools \
         WHERE $1::uuid IS NULL OR user_id = $1 ORDER BY lower(name)"
    )))
    .bind(owner)
    .fetch_all(exec)
    .await
}

/// One pool by id. `owner` scopes the read; `None` (the admin token) reads any.
#[tracing::instrument(target = "otel", skip_all, fields(pool_id = %id))]
pub async fn get(
    exec: impl PgExecutor<'_>,
    id: Uuid,
    owner: Option<Uuid>,
) -> Result<Option<AccountPool>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM account_pools WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)"
    )))
    .bind(id)
    .bind(owner)
    .fetch_optional(exec)
    .await
}

/// One of the user's pools by the name a spawn typed.
///
/// Case-insensitive, matching the unique index, so `Perso` and `perso` are the
/// same pool and neither can be created twice. A macro keeps its pool's id and
/// sends that instead; a name wins over an id.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn by_name(
    exec: impl PgExecutor<'_>,
    user_id: Uuid,
    name: &str,
) -> Result<Option<AccountPool>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM account_pools \
          WHERE user_id = $1 AND (lower(name) = lower($2) OR id::text = lower($2)) \
          ORDER BY (lower(name) = lower($2)) DESC LIMIT 1"
    )))
    .bind(user_id)
    .bind(name)
    .fetch_optional(exec)
    .await
}

/// The members of `pool_id` as stored, in election order.
#[tracing::instrument(target = "otel", skip_all, fields(pool_id = %pool_id))]
pub async fn members(
    exec: impl PgExecutor<'_>,
    pool_id: Uuid,
) -> Result<Vec<AccountPoolMember>, sqlx::Error> {
    sqlx::query_as(
        "SELECT m.account_id, a.name, m.position, \
                (a.user_id = p.user_id) AS owned, a.pool_eligible \
           FROM account_pool_members m \
           JOIN account_pools p ON p.id = m.pool_id \
           JOIN accounts a      ON a.id = m.account_id \
          WHERE m.pool_id = $1 \
          ORDER BY m.position, lower(a.name)",
    )
    .bind(pool_id)
    .fetch_all(exec)
    .await
}

/// A pool to create, with its members in election order.
pub struct NewPool<'a> {
    pub user_id: Uuid,
    pub name: &'a str,
    pub strategy: &'a str,
    pub failover: bool,
    pub members: &'a [Uuid],
}

/// A patch to a pool. Every field is optional; `None` leaves it as stored.
/// `members` replaces the membership wholesale, in the given order.
#[derive(Default)]
pub struct PoolPatch<'a> {
    pub name: Option<&'a str>,
    pub strategy: Option<&'a str>,
    pub failover: Option<bool>,
    pub members: Option<&'a [Uuid]>,
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %new.user_id))]
pub async fn create(
    pool: &sqlx::PgPool,
    actor: &Actor,
    new: NewPool<'_>,
) -> Result<AccountPool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let created: AccountPool = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO account_pools (user_id, name, strategy, failover) \
         VALUES ($1, $2, $3, $4) RETURNING {COLS}"
    )))
    .bind(new.user_id)
    .bind(new.name)
    .bind(new.strategy)
    .bind(new.failover)
    .fetch_one(&mut *tx)
    .await?;
    set_members(&mut tx, created.id, new.members).await?;
    let to = snapshot(&mut tx, &created).await?;
    let detail = json!({ "pool_id": created.id, "from": null, "to": to });
    account_audit::record(
        pool,
        &mut tx,
        account_audit::POOL_CREATED,
        actor,
        created.user_id,
        detail,
    )
    .await?;
    tx.commit().await?;
    Ok(created)
}

/// Patch a pool and record the change. `None` when `owner` has no such pool.
#[tracing::instrument(target = "otel", skip_all, fields(pool_id = %id))]
pub async fn update(
    pool: &sqlx::PgPool,
    actor: &Actor,
    id: Uuid,
    owner: Option<Uuid>,
    patch: PoolPatch<'_>,
) -> Result<Option<AccountPool>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(before) = locked(&mut tx, id, owner).await? else {
        return Ok(None);
    };
    let from = snapshot(&mut tx, &before).await?;
    if let Some(members) = patch.members {
        set_members(&mut tx, id, members).await?;
    }
    let after: AccountPool = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE account_pools SET \
             name     = COALESCE($2, name), \
             strategy = COALESCE($3, strategy), \
             failover = COALESCE($4, failover), \
             updated_at = now() \
          WHERE id = $1 \
          RETURNING {COLS}"
    )))
    .bind(id)
    .bind(patch.name)
    .bind(patch.strategy)
    .bind(patch.failover)
    .fetch_one(&mut *tx)
    .await?;
    let to = snapshot(&mut tx, &after).await?;
    let detail = json!({ "pool_id": id, "from": from, "to": to });
    account_audit::record(pool, &mut tx, account_audit::POOL_UPDATED, actor, after.user_id, detail)
        .await?;
    tx.commit().await?;
    Ok(Some(after))
}

#[tracing::instrument(target = "otel", skip_all, fields(pool_id = %id))]
pub async fn delete(
    pool: &sqlx::PgPool,
    actor: &Actor,
    id: Uuid,
    owner: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(before) = locked(&mut tx, id, owner).await? else {
        return Ok(false);
    };
    let from = snapshot(&mut tx, &before).await?;
    sqlx::query("DELETE FROM account_pools WHERE id = $1").bind(id).execute(&mut *tx).await?;
    let detail = json!({ "pool_id": id, "from": from, "to": null });
    account_audit::record(
        pool,
        &mut tx,
        account_audit::POOL_DELETED,
        actor,
        before.user_id,
        detail,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn locked(
    tx: &mut sqlx::PgConnection,
    id: Uuid,
    owner: Option<Uuid>,
) -> Result<Option<AccountPool>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM account_pools \
          WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2) FOR UPDATE"
    )))
    .bind(id)
    .bind(owner)
    .fetch_optional(tx)
    .await
}

/// The audited state of a pool: its settings and its members in election order.
async fn snapshot(
    tx: &mut sqlx::PgConnection,
    pool: &AccountPool,
) -> Result<serde_json::Value, sqlx::Error> {
    let members: Vec<Uuid> = sqlx::query_scalar(
        "SELECT account_id FROM account_pool_members WHERE pool_id = $1 ORDER BY position",
    )
    .bind(pool.id)
    .fetch_all(tx)
    .await?;
    Ok(json!({
        "name": pool.name,
        "strategy": pool.strategy,
        "failover": pool.failover,
        "members": members,
    }))
}

/// Replace the membership of `pool_id` with `account_ids`, in the given order.
///
/// Whole-list replacement rather than add/remove endpoints: order is part of
/// the meaning under the `ordered` strategy, and a caller reordering members
/// would otherwise have to guess how two concurrent edits interleave.
async fn set_members(
    tx: &mut sqlx::PgConnection,
    pool_id: Uuid,
    account_ids: &[Uuid],
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM account_pool_members WHERE pool_id = $1")
        .bind(pool_id)
        .execute(&mut *tx)
        .await?;
    for (position, account_id) in account_ids.iter().enumerate() {
        sqlx::query(
            "INSERT INTO account_pool_members (pool_id, account_id, position) \
             VALUES ($1, $2, $3) ON CONFLICT (pool_id, account_id) DO NOTHING",
        )
        .bind(pool_id)
        .bind(account_id)
        .bind(i32::try_from(position).unwrap_or(i32::MAX))
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// One member a launch or a failover may actually bind right now.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct UsableMember {
    pub account_id: Uuid,
    pub name: String,
    /// The credential in the requested family that will serve.
    pub provider_id: Uuid,
    /// Its provider label, which names the status page that covers it.
    pub provider: String,
    /// Set for a compatible endpoint, which no vendor status page covers.
    pub base_url: Option<String>,
    pub soft_limits_json: Option<serde_json::Value>,
    /// That credential's model catalog and alias map, which decide whether it
    /// can serve the session's model at all (the host server performs model validation).
    pub models: Option<serde_json::Value>,
    pub model_aliases: Option<serde_json::Value>,
}

/// The members of `pool_id` that `user_id` may bind in `family`, in election
/// order.
///
/// Re-derives eligibility from the live grant state instead of trusting the
/// membership row: the account must still carry its owner's `pool_eligible`,
/// and still be the pool owner's own or still be shared with them. A cleared
/// `pool_eligible` holds even against the owner's own pools: an election is
/// never how such an account gets bound, only naming it is. A member that
/// fails either test simply is not returned — the pool shrinks quietly to what
/// is genuinely allowed rather than erroring, and the UI shows why from
/// [`members`].
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(pool_id = %pool_id, user_id = %user_id, family = %family)
)]
pub async fn usable_members(
    exec: impl PgExecutor<'_>,
    pool_id: Uuid,
    user_id: Uuid,
    family: &str,
) -> Result<Vec<UsableMember>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id AS account_id, a.name, ap.id AS provider_id, ap.provider, ap.base_url, \
                ap.soft_limits_json, ap.models, ap.model_aliases \
           FROM account_pool_members m \
           JOIN accounts a          ON a.id = m.account_id \
           JOIN account_providers ap ON ap.account_id = a.id AND ap.family = $3 \
          WHERE m.pool_id = $1 \
            AND a.pool_eligible \
            AND (a.user_id = $2 \
                 OR EXISTS ( \
                     SELECT 1 FROM resource_shares s \
                      WHERE s.resource_type = 'account' AND s.resource_id = a.id \
                        AND s.grantee_id = $2 AND s.revoked_at IS NULL)) \
          ORDER BY m.position, lower(a.name)",
    )
    .bind(pool_id)
    .bind(user_id)
    .bind(family)
    .fetch_all(exec)
    .await
}

/// Append a rebind to the session's history.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, pool_id = ?pool_id)
)]
pub async fn record_rebind(
    exec: impl PgExecutor<'_>,
    session_id: &str,
    pool_id: Option<Uuid>,
    from_account: &str,
    to_account: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO session_account_rebinds \
           (session_id, pool_id, from_account, to_account, reason) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(session_id)
    .bind(pool_id)
    .bind(from_account)
    .bind(to_account)
    .bind(reason)
    .execute(exec)
    .await
    .map(|_| ())
}

/// A session's account moves, newest first.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn rebinds_for_session(
    exec: impl PgExecutor<'_>,
    session_id: &str,
) -> Result<Vec<SessionRebind>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, session_id, pool_id, from_account, to_account, reason, created_at \
           FROM session_account_rebinds WHERE session_id = $1 ORDER BY created_at DESC",
    )
    .bind(session_id)
    .fetch_all(exec)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;

    async fn mk_user(db: &PgPool) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) \
             VALUES (gen_random_uuid(), 'pools-' || gen_random_uuid(), gen_random_uuid()::text) \
             RETURNING id",
        )
        .fetch_one(db)
        .await
        .expect("seed user")
    }

    async fn mk_pool(db: &PgPool, user: Uuid, name: &str) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO account_pools (user_id, name, strategy, failover) \
             VALUES ($1, $2, $3, false) RETURNING id",
        )
        .bind(user)
        .bind(name)
        .bind(STRATEGY_ORDERED)
        .fetch_one(db)
        .await
        .expect("seed pool")
    }

    #[tokio::test]
    async fn a_pool_answers_its_owner_by_name_and_by_id() {
        let Some(url) = cctui_server_kernel::test_support::db_url("account_pool_by_id") else {
            return;
        };
        let db = PgPool::connect(&url).await.expect("connect test db");
        let (owner, other) = (mk_user(&db).await, mk_user(&db).await);
        let work = mk_pool(&db, owner, "Work").await;
        let id = work.to_string();
        let found = async |user: Uuid, name: &str| {
            by_name(&db, user, name).await.expect("look the pool up").map(|p| p.id)
        };

        assert_eq!(found(owner, "work").await, Some(work));
        assert_eq!(found(owner, &id).await, Some(work));
        assert_eq!(found(owner, &id.to_uppercase()).await, Some(work));
        assert_eq!(found(other, &id).await, None);
        assert_eq!(found(owner, "no such pool").await, None);

        let named_like_it = mk_pool(&db, owner, &id).await;
        assert_eq!(found(owner, &id).await, Some(named_like_it));
    }
}
