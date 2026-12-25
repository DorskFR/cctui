use cctui_proto::api::service_tokens::ServiceTokenRow;
use sqlx::PgExecutor;

/// Revoke every live token bound to a session. The `revoked_at IS NULL` guard
/// keeps the write idempotent and avoids re-stamping already-revoked rows.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn revoke_by_session(
    exec: impl PgExecutor<'_>,
    session_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE session_tokens SET revoked_at = now() \
         WHERE session_id = $1 AND revoked_at IS NULL",
    )
    .bind(session_id)
    .execute(exec)
    .await?;
    Ok(())
}

/// Revoke every live token minted for the user or bound to a session the user
/// owns, directly or through one of its machines. Service tokens have no
/// session row, so the `user_id` match is what cuts them.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn revoke_by_user(
    exec: impl PgExecutor<'_>,
    user_id: uuid::Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE session_tokens SET revoked_at = now() \
         WHERE revoked_at IS NULL AND (user_id = $1 OR session_id IN ( \
           SELECT s.id FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
           WHERE COALESCE(s.user_id, m.user_id) = $1))",
    )
    .bind(user_id)
    .execute(exec)
    .await?;
    Ok(())
}

/// Revoke every live token of the sessions on one machine, so that a worker still
/// running there loses its access to the accounts with the machine.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn revoke_by_machine(
    exec: impl PgExecutor<'_>,
    machine_id: uuid::Uuid,
) -> Result<u64, sqlx::Error> {
    let revoked = sqlx::query(
        "UPDATE session_tokens SET revoked_at = now() \
         WHERE revoked_at IS NULL \
           AND session_id IN (SELECT id FROM sessions WHERE machine_uuid = $1)",
    )
    .bind(machine_id)
    .execute(exec)
    .await?;
    Ok(revoked.rows_affected())
}

/// Delete the revoked tokens of a session on one provider that a later one has
/// replaced; returns how many.
///
/// The totals of a provider count a session's usage once per row, so an old row
/// beside the new one counts it twice. The newest row stays, live or not: it is
/// the session's binding. The lock keeps usage that is written meanwhile from
/// being counted for a row that goes.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, provider_id = %provider_id)
)]
pub async fn drop_replaced(
    pool: &sqlx::PgPool,
    session_id: &str,
    provider_id: uuid::Uuid,
) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "SELECT 1 FROM session_usage_totals WHERE session_id = $1 ORDER BY model FOR UPDATE",
    )
    .bind(session_id)
    .execute(&mut *tx)
    .await?;
    let gone = sqlx::query(
        "DELETE FROM session_tokens t \
         WHERE t.session_id = $1 AND t.account_id = $2 AND t.revoked_at IS NOT NULL \
           AND EXISTS (SELECT 1 FROM session_tokens n \
                        WHERE n.session_id = t.session_id AND n.account_id = t.account_id \
                          AND n.id <> t.id \
                          AND (n.revoked_at IS NULL \
                               OR (n.created_at, n.id) > (t.created_at, t.id)))",
    )
    .bind(session_id)
    .bind(provider_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(gone)
}

/// [`drop_replaced`] for every session that still has such rows, one at a time.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn drop_all_replaced(pool: &sqlx::PgPool) -> Result<u64, sqlx::Error> {
    let repeated: Vec<(String, uuid::Uuid)> = sqlx::query_as(
        "SELECT session_id, account_id FROM session_tokens \
         GROUP BY session_id, account_id \
         HAVING count(*) > 1 AND bool_or(revoked_at IS NOT NULL)",
    )
    .fetch_all(pool)
    .await?;
    let mut gone = 0;
    for (session_id, provider_id) in repeated {
        gone += drop_replaced(pool, &session_id, provider_id).await?;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Ok(gone)
}

const SERVICE_SESSION_PREFIX: &str = "svc:";

/// Whether a token's session id is the synthetic one of a service token, which
/// names no session.
#[must_use]
pub fn is_service_session(session_id: &str) -> bool {
    session_id.starts_with(SERVICE_SESSION_PREFIX)
}

/// Mint a non-expiring service token on `provider_id` for `user_id`.
///
/// Only the hash is stored; the plaintext is returned once. The synthetic session id keeps
/// the per-session live index unique without a `sessions` row.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %user_id, provider_id = %provider_id)
)]
pub async fn mint_service(
    exec: impl PgExecutor<'_>,
    user_id: uuid::Uuid,
    provider_id: uuid::Uuid,
    label: &str,
) -> Result<(String, ServiceTokenRow), sqlx::Error> {
    let token = format!("cctui_s_{}", crate::auth::mint_secret());
    let row: ServiceTokenRow = sqlx::query_as(
        "WITH t AS ( \
           INSERT INTO session_tokens \
               (token_hash, session_id, account_id, user_id, kind, label, expires_at) \
           VALUES ($1, $5 || gen_random_uuid()::text, $2, $3, 'service', $4, NULL) \
           RETURNING id, label, account_id, created_at, last_used_at) \
         SELECT t.id, t.label, t.account_id AS provider_id, ap.provider, t.created_at, \
                t.last_used_at \
           FROM t JOIN account_providers ap ON ap.id = t.account_id",
    )
    .bind(crate::auth::sha256_hex(&token))
    .bind(provider_id)
    .bind(user_id)
    .bind(label)
    .bind(SERVICE_SESSION_PREFIX)
    .fetch_one(exec)
    .await?;
    Ok((token, row))
}

/// Live service tokens of every provider of `account_id`, oldest first.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn list_service(
    exec: impl PgExecutor<'_>,
    account_id: uuid::Uuid,
) -> Result<Vec<ServiceTokenRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT t.id, t.label, t.account_id AS provider_id, ap.provider, t.created_at, \
                t.last_used_at \
           FROM session_tokens t JOIN account_providers ap ON ap.id = t.account_id \
          WHERE ap.account_id = $1 AND t.kind = 'service' AND t.revoked_at IS NULL \
          ORDER BY t.created_at, t.id",
    )
    .bind(account_id)
    .fetch_all(exec)
    .await
}

/// Revoke one live service token of `account_id`. `false` when no live token
/// of that account has this id.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(account_id = %account_id, token_id = %token_id)
)]
pub async fn revoke_service(
    exec: impl PgExecutor<'_>,
    account_id: uuid::Uuid,
    token_id: uuid::Uuid,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE session_tokens t SET revoked_at = now() \
           FROM account_providers ap \
          WHERE ap.id = t.account_id AND ap.account_id = $1 \
            AND t.id = $2 AND t.kind = 'service' AND t.revoked_at IS NULL",
    )
    .bind(account_id)
    .bind(token_id)
    .execute(exec)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Move a session's token and metered usage onto its registered identity.
///
/// The host server separately rebinds optional workspace records. A key that
/// already names a registered session is left alone, so this cannot move a live
/// session's credentials.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn rebind_session_id(
    exec: impl PgExecutor<'_> + Copy,
    spawn_key: &str,
    session_id: &str,
) -> Result<(), sqlx::Error> {
    for sql in [
        "UPDATE session_tokens SET session_id = $2 WHERE session_id = $1 \
           AND NOT EXISTS (SELECT 1 FROM sessions WHERE id = $1)",
        "UPDATE session_token_usage SET session_id = $2 WHERE session_id = $1 \
           AND NOT EXISTS (SELECT 1 FROM sessions WHERE id = $1)",
    ] {
        sqlx::query(sql).bind(spawn_key).bind(session_id).execute(exec).await?;
    }
    Ok(())
}

/// Whether a `SessionStarted` carrying `spawn_key`, announced by `machine_id`
/// on behalf of `user_id`, may re-key that spawn onto `session_id`.
///
/// The event is machine-authenticated but its `spawn_key` is attacker-chosen,
/// so three things must hold: the key names no registered session, the target
/// id is either free or already this machine's own session, and every gateway
/// token filed under the key was minted for that user. A token without a
/// recorded user must sit on an account the user owns or holds a live share on.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, machine_id = %machine_id, user_id = %user_id)
)]
pub async fn rebind_allowed(
    pool: &sqlx::PgPool,
    spawn_key: &str,
    session_id: &str,
    machine_id: uuid::Uuid,
    user_id: uuid::Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM sessions WHERE id = $1) \
            AND NOT EXISTS (SELECT 1 FROM sessions WHERE id = $2 \
                              AND (machine_uuid IS DISTINCT FROM $3 \
                                   OR user_id IS DISTINCT FROM $4)) \
            AND NOT EXISTS ( \
                  SELECT 1 FROM session_tokens st \
                    LEFT JOIN account_providers ap ON ap.id = st.account_id \
                   WHERE st.session_id = $1 \
                     AND CASE WHEN st.user_id IS NOT NULL THEN st.user_id <> $4 \
                              ELSE ap.user_id <> $4 \
                                   AND NOT EXISTS (SELECT 1 FROM resource_shares rs \
                                                    WHERE rs.resource_type = 'account' \
                                                      AND rs.resource_id = ap.account_id \
                                                      AND rs.grantee_id = $4 \
                                                      AND rs.revoked_at IS NULL) \
                         END)",
    )
    .bind(spawn_key)
    .bind(session_id)
    .bind(machine_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
}

/// A worker's first model request can reach the gateway before its session row exists.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %token_session_id))]
pub async fn record_spawn_cwd(
    exec: impl PgExecutor<'_>,
    token_session_id: &str,
    working_dir: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE session_tokens SET spawn_working_dir = $2 \
         WHERE session_id = $1 AND revoked_at IS NULL",
    )
    .bind(token_session_id)
    .bind(working_dir)
    .execute(exec)
    .await?;
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn session_id_by_token_hash(
    exec: impl PgExecutor<'_>,
    token_hash: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT session_id FROM session_tokens WHERE token_hash = $1 AND revoked_at IS NULL",
    )
    .bind(token_hash)
    .fetch_optional(exec)
    .await
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn token_hashes_by_session(
    exec: impl PgExecutor<'_>,
    session_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT token_hash FROM session_tokens WHERE session_id = $1 AND revoked_at IS NULL",
    )
    .bind(session_id)
    .fetch_all(exec)
    .await
}

/// Stamp `last_used_at`, throttled to at most one write per minute so the
/// gateway passthrough hot path never turns into a write per request.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn stamp_last_used(
    exec: impl PgExecutor<'_>,
    token_hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE session_tokens SET last_used_at = now() \
         WHERE token_hash = $1 \
           AND (last_used_at IS NULL OR last_used_at < now() - interval '60 seconds')",
    )
    .bind(token_hash)
    .execute(exec)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;
    use uuid::Uuid;

    #[tokio::test]
    async fn a_session_reopened_on_its_account_counts_once_for_it() {
        let Some(url) = crate::test_support::db_url("token_rows_counted_once") else { return };
        let pool = PgPool::connect(&url).await.unwrap();
        let (user, session) = crate::test_support::seed_session(&pool, "reopened").await;
        let mut providers = Vec::new();
        for name in ["here", "before"] {
            let account: Uuid = sqlx::query_scalar(
                "INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id",
            )
            .bind(user)
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap();
            let provider: Uuid = sqlx::query_scalar(
                "INSERT INTO account_providers (user_id, provider, account_id) \
                 VALUES ($1, 'anthropic', $2) RETURNING id",
            )
            .bind(user)
            .bind(account)
            .fetch_one(&pool)
            .await
            .unwrap();
            providers.push(provider);
        }
        let (here, before) = (providers[0], providers[1]);
        sqlx::query(
            "INSERT INTO session_usage_totals (session_id, model, input_tokens) \
             VALUES ($1, 'm', 100)",
        )
        .bind(&session)
        .execute(&pool)
        .await
        .unwrap();
        for (provider, age, live) in
            [(before, 5, false), (here, 4, false), (here, 3, false), (here, 2, true)]
        {
            sqlx::query(
                "INSERT INTO session_tokens (token_hash, session_id, account_id, created_at, \
                                             revoked_at) \
                 VALUES (gen_random_uuid()::text, $1, $2, now() - make_interval(hours => $3), \
                         CASE WHEN $4 THEN NULL ELSE now() END)",
            )
            .bind(&session)
            .bind(provider)
            .bind(age)
            .bind(live)
            .execute(&pool)
            .await
            .unwrap();
        }
        let counted = async |provider: Uuid| -> i64 {
            sqlx::query_scalar(
                "SELECT input_tokens FROM account_provider_usage_totals \
                 WHERE provider_id = $1 AND model = 'm'",
            )
            .bind(provider)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        assert_eq!(counted(here).await, 300, "once per row");

        assert_eq!(super::drop_replaced(&pool, &session, here).await.unwrap(), 2);
        assert_eq!(super::drop_replaced(&pool, &session, before).await.unwrap(), 0);
        assert_eq!((counted(here).await, counted(before).await), (100, 100));
        sqlx::query("UPDATE session_usage_totals SET input_tokens = 110 WHERE session_id = $1")
            .bind(&session)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(counted(here).await, 110, "and what it uses from now on");

        super::revoke_by_session(&pool, &session).await.unwrap();
        assert_eq!(super::drop_replaced(&pool, &session, here).await.unwrap(), 0);
        let bound: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM session_tokens WHERE session_id = $1 AND account_id = $2",
        )
        .bind(&session)
        .bind(here)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(bound, 1, "the newest row still says whose session it is");
        sqlx::query("DELETE FROM session_usage_totals WHERE session_id = $1")
            .bind(&session)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&session).execute(&pool).await.ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(user).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn rebind_does_not_require_workspace_attachment_storage() {
        let Some(url) = crate::test_support::db_url("core_token_rebind") else { return };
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
        sqlx::raw_sql(
            "CREATE TEMP TABLE sessions (id text);              CREATE TEMP TABLE session_tokens (session_id text);              CREATE TEMP TABLE session_token_usage (session_id text);              INSERT INTO session_tokens VALUES ('spawn');              INSERT INTO session_token_usage VALUES ('spawn');",
        )
        .execute(&pool)
        .await
        .unwrap();
        super::rebind_session_id(&pool, "spawn", "registered").await.unwrap();
        for sql in
            ["SELECT session_id FROM session_tokens", "SELECT session_id FROM session_token_usage"]
        {
            let id: String = sqlx::query_scalar(sql).fetch_one(&pool).await.unwrap();
            assert_eq!(id, "registered");
        }
        pool.close().await;
    }

    async fn test_pool(test_name: &str) -> Option<PgPool> {
        let url = crate::test_support::db_url(test_name)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    /// A session with one live gateway token bound to a fresh account.
    async fn session_with_token(pool: &PgPool) -> (String, Uuid) {
        let uid = Uuid::new_v4();
        let machine = Uuid::new_v4();
        let sid = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("tok-{uid}"))
            .bind(format!("htok-{uid}"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(uid)
            .bind(format!("mtok-{machine}"))
            .execute(pool)
            .await
            .unwrap();
        let account: Uuid =
            sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
                .bind(uid)
                .bind(format!("tok-account-{uid}"))
                .fetch_one(pool)
                .await
                .unwrap();
        let provider: Uuid = sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider) \
             VALUES ($1, $2, 'anthropic') RETURNING id",
        )
        .bind(uid)
        .bind(account)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/w', 'archived')",
        )
        .bind(&sid)
        .bind(machine)
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id) \
             VALUES ($1, $2, $3)",
        )
        .bind(format!("hash-{}", Uuid::new_v4()))
        .bind(&sid)
        .bind(provider)
        .execute(pool)
        .await
        .unwrap();
        (sid, provider)
    }

    /// The contract the archive path relies on: the credential stops working,
    /// but the row stays and still names the account, so a resumed session
    /// re-mints instead of launching with an empty gateway env.
    #[tokio::test]
    async fn revoking_a_session_keeps_the_row_and_its_account() {
        let Some(pool) = test_pool("revoking_a_session_keeps_the_row_and_its_account").await else {
            return;
        };
        let (sid, provider) = session_with_token(&pool).await;

        super::revoke_by_session(&pool, &sid).await.unwrap();

        let (live, total, bound): (i64, i64, Option<String>) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE revoked_at IS NULL), count(*), max(account_id::text) \
             FROM session_tokens WHERE session_id = $1",
        )
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(live, 0, "no live token survives the revocation");
        assert_eq!(total, 1, "the row is kept, not deleted");
        assert_eq!(bound, Some(provider.to_string()), "the revoked row still names the account");
    }

    #[tokio::test]
    async fn spawn_cwd_lands_on_live_tokens_only() {
        let Some(pool) = test_pool("spawn_cwd_lands_on_live_tokens_only").await else {
            return;
        };
        let (live, _) = session_with_token(&pool).await;
        let (revoked, _) = session_with_token(&pool).await;
        super::revoke_by_session(&pool, &revoked).await.unwrap();

        super::record_spawn_cwd(&pool, &live, "/srv/exempt").await.unwrap();
        super::record_spawn_cwd(&pool, &revoked, "/srv/exempt").await.unwrap();

        let cwd = async |sid: &str| -> Option<String> {
            sqlx::query_scalar("SELECT spawn_working_dir FROM session_tokens WHERE session_id = $1")
                .bind(sid)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        assert_eq!(cwd(&live).await.as_deref(), Some("/srv/exempt"));
        assert_eq!(cwd(&revoked).await, None, "a revoked token is left alone");
    }

    /// `archive_one` and the stale sweep can both reach the same session, and a
    /// re-archive must not re-stamp `revoked_at`: the first revocation is when
    /// the credential actually died.
    #[tokio::test]
    async fn revoking_twice_keeps_the_first_timestamp() {
        let Some(pool) = test_pool("revoking_twice_keeps_the_first_timestamp").await else {
            return;
        };
        let (sid, _) = session_with_token(&pool).await;

        super::revoke_by_session(&pool, &sid).await.unwrap();
        let first: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT revoked_at FROM session_tokens WHERE session_id = $1")
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .unwrap();
        super::revoke_by_session(&pool, &sid).await.unwrap();
        let second: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT revoked_at FROM session_tokens WHERE session_id = $1")
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(first, second);
    }

    /// A user with one machine and one account provider.
    async fn tenant(pool: &PgPool) -> (Uuid, Uuid, Uuid, Uuid) {
        let uid = Uuid::new_v4();
        let machine = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("rb-{uid}"))
            .bind(format!("hrb-{uid}"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(uid)
            .bind(format!("mrb-{machine}"))
            .execute(pool)
            .await
            .unwrap();
        let account: Uuid =
            sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
                .bind(uid)
                .bind(format!("rb-account-{uid}"))
                .fetch_one(pool)
                .await
                .unwrap();
        let provider: Uuid = sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider) \
             VALUES ($1, $2, 'anthropic') RETURNING id",
        )
        .bind(uid)
        .bind(account)
        .fetch_one(pool)
        .await
        .unwrap();
        (uid, machine, account, provider)
    }

    async fn token_under(pool: &PgPool, key: &str, provider: Uuid) {
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
        )
        .bind(format!("hash-{}", Uuid::new_v4()))
        .bind(key)
        .bind(provider)
        .execute(pool)
        .await
        .unwrap();
    }

    /// The forged-`spawn_key` hijack: a second tenant's daemon announcing a session that
    /// claims the victim's pending spawn key is refused, and the victim's token stays where
    /// it was.
    ///
    /// The owner's own rebind still runs.
    #[tokio::test]
    async fn rebind_is_refused_across_tenants() {
        let Some(pool) = test_pool("rebind_is_refused_across_tenants").await else {
            return;
        };
        let (victim, victim_machine, _, victim_provider) = tenant(&pool).await;
        let (attacker, attacker_machine, _, _) = tenant(&pool).await;
        let spawn_key = Uuid::new_v4().to_string();
        token_under(&pool, &spawn_key, victim_provider).await;
        let stolen = Uuid::new_v4().to_string();

        assert!(
            !super::rebind_allowed(&pool, &spawn_key, &stolen, attacker_machine, attacker)
                .await
                .unwrap(),
            "another tenant's spawn key is not rebindable"
        );
        assert!(
            super::rebind_allowed(&pool, &spawn_key, &stolen, victim_machine, victim)
                .await
                .unwrap(),
            "the owner's own spawn key still rebinds"
        );

        // Even if the gate were bypassed, the write only moves an unregistered key.
        super::rebind_session_id(&pool, &spawn_key, &stolen).await.unwrap();
        let moved: i64 =
            sqlx::query_scalar("SELECT count(*) FROM session_tokens WHERE session_id = $1")
                .bind(&stolen)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(moved, 1);
    }

    /// A grantee of the account cannot claim a spawn key whose token was
    /// minted for the owner.
    #[tokio::test]
    async fn rebind_follows_the_token_user_not_the_share() {
        let Some(pool) = test_pool("rebind_follows_the_token_user_not_the_share").await else {
            return;
        };
        let (owner, owner_machine, account, provider) = tenant(&pool).await;
        let (grantee, grantee_machine, _, _) = tenant(&pool).await;
        sqlx::query(
            "INSERT INTO resource_shares (resource_type, resource_id, grantee_id) \
             VALUES ('account', $1, $2)",
        )
        .bind(account)
        .bind(grantee)
        .execute(&pool)
        .await
        .unwrap();
        let spawn_key = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id, user_id) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(format!("hash-{}", Uuid::new_v4()))
        .bind(&spawn_key)
        .bind(provider)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
        let target = Uuid::new_v4().to_string();

        assert!(
            !super::rebind_allowed(&pool, &spawn_key, &target, grantee_machine, grantee)
                .await
                .unwrap(),
            "a live share does not hand over the owner's pending spawn"
        );
        assert!(
            super::rebind_allowed(&pool, &spawn_key, &target, owner_machine, owner).await.unwrap()
        );
    }

    /// A registered session id is never a spawn key: neither the gate nor the
    /// write will move a live session's credentials onto another id.
    #[tokio::test]
    async fn a_registered_session_is_never_rebound() {
        let Some(pool) = test_pool("a_registered_session_is_never_rebound").await else {
            return;
        };
        let (sid, provider) = session_with_token(&pool).await;
        let (_, owner_machine, _, _) = tenant(&pool).await;
        let target = Uuid::new_v4().to_string();
        let owner: Uuid = sqlx::query_scalar("SELECT user_id FROM account_providers WHERE id = $1")
            .bind(provider)
            .fetch_one(&pool)
            .await
            .unwrap();

        assert!(
            !super::rebind_allowed(&pool, &sid, &target, owner_machine, owner).await.unwrap(),
            "a spawn key that names a registered session is refused"
        );
        super::rebind_session_id(&pool, &sid, &target).await.unwrap();
        let left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM session_tokens WHERE session_id = $1")
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(left, 1, "the live session keeps its token");
    }

    /// A service token is a plain `cctui_s_` credential with no expiry: it
    /// lists on its account, resolves only by hash, and dies on revoke.
    #[tokio::test]
    async fn service_tokens_mint_list_and_revoke() {
        let Some(pool) = test_pool("service_tokens_mint_list_and_revoke").await else {
            return;
        };
        let (uid, _, account, provider) = tenant(&pool).await;

        let (token, row) = super::mint_service(&pool, uid, provider, "translator").await.unwrap();
        assert!(token.starts_with("cctui_s_"));
        assert_eq!(row.label, "translator");
        assert_eq!(row.provider_id, provider);
        assert_eq!(row.provider, "anthropic");
        assert!(row.last_used_at.is_none());

        let (kind, expires, stored): (String, Option<chrono::DateTime<chrono::Utc>>, String) =
            sqlx::query_as("SELECT kind, expires_at, token_hash FROM session_tokens WHERE id = $1")
                .bind(row.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(kind, "service");
        assert!(expires.is_none(), "service tokens never expire");
        assert_eq!(stored, crate::auth::sha256_hex(&token), "only the hash is stored");

        let listed = super::list_service(&pool, account).await.unwrap();
        assert_eq!(listed.iter().map(|t| t.id).collect::<Vec<_>>(), vec![row.id]);

        assert!(super::revoke_service(&pool, account, row.id).await.unwrap());
        assert!(!super::revoke_service(&pool, account, row.id).await.unwrap(), "already revoked");
        assert!(super::list_service(&pool, account).await.unwrap().is_empty());
    }

    /// A revoke scoped to another account is a no-op even with the right id.
    #[tokio::test]
    async fn service_token_revoke_is_scoped_to_its_account() {
        let Some(pool) = test_pool("service_token_revoke_is_scoped_to_its_account").await else {
            return;
        };
        let (uid, _, account, provider) = tenant(&pool).await;
        let (_, _, other_account, _) = tenant(&pool).await;
        let (_, row) = super::mint_service(&pool, uid, provider, "svc").await.unwrap();

        assert!(!super::revoke_service(&pool, other_account, row.id).await.unwrap());
        assert_eq!(super::list_service(&pool, account).await.unwrap().len(), 1);
    }

    /// Disabling or removing a user revokes the service tokens minted for them,
    /// which have no session row to be reached through.
    #[tokio::test]
    async fn revoke_by_user_cuts_service_tokens() {
        let Some(pool) = test_pool("revoke_by_user_cuts_service_tokens").await else {
            return;
        };
        let (uid, _, account, provider) = tenant(&pool).await;
        super::mint_service(&pool, uid, provider, "svc").await.unwrap();

        super::revoke_by_user(&pool, uid).await.unwrap();

        assert!(super::list_service(&pool, account).await.unwrap().is_empty());
    }
}
