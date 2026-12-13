//! `GET /api/v1/me` — who the presented token resolves to.
//!
//! Returns the resolved role + identity plus a non-secret preview of the
//! presented token (same shape as `token_preview`, never the full secret).

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};

pub use cctui_proto::api::me::MeResponse;

use super::IdentityContext;
use cctui_server_kernel::auth::{AuthContext, token_preview};
use cctui_server_kernel::error::AppError;

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "me", user_id = %ctx.user_id))]
pub async fn me<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    headers: HeaderMap,
) -> Result<Json<MeResponse>, StatusCode> {
    let role = if ctx.is_admin() {
        "admin"
    } else if ctx.machine_id.is_some() {
        "machine"
    } else {
        "user"
    };
    // The middleware already validated this header; re-read it only to build
    // the display preview (the AuthContext deliberately doesn't carry secrets).
    let preview = headers
        .get(http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(token_preview)
        .unwrap_or_default();

    let user_name = sqlx::query_as::<_, (String,)>("SELECT name FROM users WHERE id = $1")
        .bind(ctx.user_id)
        .fetch_optional(state.pool())
        .await
        .map_err(|e| {
            tracing::error!("db error: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .map(|(n,)| n);

    let (sign_in, full_scopes) = provisioning(state.pool(), &ctx, &headers).await.map_err(|e| {
        tracing::error!("db error: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    Ok(Json(MeResponse {
        role: role.into(),
        user_id: Some(ctx.user_id),
        user_name,
        machine_id: ctx.machine_id,
        scopes: ctx.scopes.iter().map(std::string::ToString::to_string).collect(),
        token_preview: preview,
        can_provision: sign_in && full_scopes && ctx.has(cctui_server_kernel::auth::Scope::Enroll),
        sign_in,
        full_scopes,
        key_expires_at: ctx.expires_at,
    }))
}

/// Whether the presented credential is a sign-in, and whether it holds every
/// scope of its account: the two conditions a permanent enrollment needs.
async fn provisioning(
    pool: &sqlx::PgPool,
    ctx: &AuthContext,
    headers: &HeaderMap,
) -> Result<(bool, bool), sqlx::Error> {
    use cctui_server_kernel::key_authority::Provisioner;
    let mut conn = pool.acquire().await?;
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *conn, ctx.user_id).await?;
    let full_scopes = Provisioner::holds_ceiling(ctx, &ceiling);
    let Some(token) = cctui_server_kernel::auth::bearer_or_cookie(headers) else {
        return Ok((false, full_scopes));
    };
    let hash = cctui_server_kernel::auth::sha256_hex(&token);
    Ok((Provisioner::is_sign_in(&mut conn, ctx, &hash).await?, full_scopes))
}

/// `DELETE /api/v1/me/key` — revoke the credential the caller is holding, so
/// `cctui logout --revoke` leaves nothing live behind.
///
/// A machine key is refused: the daemon's credential is not a session a human
/// may end from a client. So is the env admin token: it is retired by removing
/// it from the server's configuration.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "revoke_current_key", user_id = %ctx.user_id))]
pub async fn revoke_current_key<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    if ctx.machine_id.is_some() {
        return Err(AppError::new(StatusCode::FORBIDDEN, "a machine key cannot revoke itself"));
    }
    // Revoke by hash, not by id: `ctx.key_id` is the `auth_keys` row, and the
    // mirrors `resolve` falls back on key off the hash under their own ids. A
    // revoke that misses one of them leaves the credential working through the
    // legacy path.
    let Some(token) = cctui_server_kernel::auth::bearer_or_cookie(&headers) else {
        return Err(AppError::new(StatusCode::BAD_REQUEST, "no bearer credential to revoke"));
    };
    let hash = cctui_server_kernel::auth::sha256_hex(&token);
    let env_admin: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth_keys WHERE key_hash = $1 AND kind = $2)",
    )
    .bind(&hash)
    .bind(cctui_server_kernel::key_authority::ENV_ADMIN_KIND)
    .fetch_one(state.pool())
    .await?;
    if env_admin || ctx.key_id.is_nil() {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "the environment admin token is configured on the server: remove it from \
             CCTUI_ADMIN_TOKENS to retire it",
        ));
    }

    let mut tx = state.pool().begin().await?;
    let retired = retire_hash(&mut tx, &hash).await?;
    tx.commit().await?;
    if retired.rows == 0 {
        return Err(AppError::new(StatusCode::NOT_FOUND, "this credential is already revoked"));
    }

    // The positive-auth cache would otherwise keep the dead key working for its TTL.
    purge_retired(state.auth_config(), &hash, &retired);
    for dispatcher in retired.dispatchers {
        state.bus().evict_dispatcher(dispatcher);
    }
    tracing::info!(user_id = %ctx.user_id, key_id = %ctx.key_id, "key revoked by its holder");
    Ok(StatusCode::NO_CONTENT)
}

/// Retire every row auth would accept this hash from, in one transaction.
///
/// Returns how many rows stopped being usable.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "revoke_by_hash"))]
pub async fn revoke_by_hash(pool: &sqlx::PgPool, hash: &str) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let retired = retire_hash(&mut tx, hash).await?;
    tx.commit().await?;
    Ok(retired.rows)
}

/// What [`retire_hash`] stopped.
#[derive(Debug, Default)]
pub struct Retired {
    pub rows: u64,
    /// Dispatchers whose key this was: their live sockets must be evicted.
    pub dispatchers: Vec<uuid::Uuid>,
    /// The key issued live worker keys, which authenticate only while it does.
    pub issued_workers: bool,
}

/// Drop `hash` from the auth cache; everything when it was a dispatcher's key or
/// issued live worker keys, whose cached principals are not indexed by it.
pub fn purge_retired(auth: &cctui_server_kernel::auth::AuthConfig, hash: &str, retired: &Retired) {
    if retired.dispatchers.is_empty() && !retired.issued_workers {
        auth.purge(hash);
    } else {
        auth.purge_all();
    }
}

/// Retire `hash` everywhere auth reads it, inside the caller's transaction.
///
/// Locks the owners' `users` rows before any `auth_keys` row, the order every
/// key-management transaction takes.
///
/// Covers `auth_keys`, `user_tokens`, `machines`, `users.key_hash` and, for a
/// dispatcher's key, its `dispatchers` row. Every revoke path goes through
/// here: a mirror left live would keep the credential working.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "retire_hash"))]
pub async fn retire_hash(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    hash: &str,
) -> Result<Retired, sqlx::Error> {
    let logged = |table: &'static str| move |e: &sqlx::Error| tracing::error!(table, error = %e, "retiring a key failed");
    sqlx::query(
        "SELECT id FROM users WHERE key_hash = $1 \
            OR id IN (SELECT user_id FROM auth_keys WHERE key_hash = $1 \
                      UNION SELECT user_id FROM user_tokens WHERE token_hash = $1 \
                      UNION SELECT user_id FROM machines WHERE key_hash = $1) \
         ORDER BY id FOR UPDATE",
    )
    .bind(hash)
    .execute(&mut **tx)
    .await
    .inspect_err(logged("users"))?;
    let revoked: Vec<(uuid::Uuid, Option<uuid::Uuid>)> = sqlx::query_as(
        "UPDATE auth_keys SET revoked_at = now() \
         WHERE key_hash = $1 AND revoked_at IS NULL RETURNING id, dispatcher_id",
    )
    .bind(hash)
    .fetch_all(&mut **tx)
    .await
    .inspect_err(logged("auth_keys"))?;
    let rows = revoked.len() as u64
        + cctui_server_kernel::key_authority::retire_legacy_hash(tx, hash).await?;
    let ids: Vec<uuid::Uuid> = revoked.iter().map(|(id, _)| *id).collect();
    let issued_workers =
        cctui_server_kernel::key_authority::issued_live_workers(&mut **tx, &ids).await?;
    let owners: Vec<uuid::Uuid> = revoked.into_iter().filter_map(|(_, d)| d).collect();
    if owners.is_empty() {
        return Ok(Retired { rows, dispatchers: Vec::new(), issued_workers });
    }
    let dispatchers: Vec<uuid::Uuid> = sqlx::query_scalar(
        "UPDATE dispatchers SET revoked_at = now() \
         WHERE id = ANY($1) AND revoked_at IS NULL RETURNING id",
    )
    .bind(&owners)
    .fetch_all(&mut **tx)
    .await
    .inspect_err(logged("dispatchers"))?;
    Ok(Retired { rows: rows + dispatchers.len() as u64, dispatchers: owners, issued_workers })
}

#[cfg(test)]
mod tests {
    use super::revoke_by_hash;
    use cctui_server_kernel::auth::{AuthConfig, NewKey, Scope, register_key, sha256_hex};
    use uuid::Uuid;

    async fn test_pool(name: &str) -> Option<sqlx::PgPool> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    async fn seed_user(pool: &sqlx::PgPool, key_hash: &str) -> Uuid {
        let user_id = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user_id)
            .bind(format!("revoke-test-{user_id}"))
            .bind(key_hash)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'read')")
            .bind(user_id)
            .execute(pool)
            .await
            .unwrap();
        user_id
    }

    /// The device-login shape: a `user_tokens` row and an `auth_keys` row for
    /// the same secret, each with its own id. Revoking must kill both, or the
    /// legacy fallback keeps authenticating the "revoked" key.
    #[tokio::test]
    async fn revoking_a_device_style_key_also_kills_its_user_tokens_mirror() {
        let name = "revoking_a_device_style_key_also_kills_its_user_tokens_mirror";
        let Some(pool) = test_pool(name).await else { return };
        let user_id = seed_user(&pool, &format!("not-a-sha-{}", Uuid::new_v4())).await;

        let token =
            cctui_server_kernel::auth::user_token(&cctui_server_kernel::auth::mint_secret());
        let hash = sha256_hex(&token);
        sqlx::query(
            "INSERT INTO user_tokens (user_id, token_hash, label, token_preview) \
             VALUES ($1, $2, 'device: test', 'prev')",
        )
        .bind(user_id)
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
        let key_id = register_key(
            &pool,
            NewKey {
                user_id,
                key_hash: &hash,
                key_preview: Some("prev"),
                label: Some("device: test"),
                kind: "user",
                machine_id: None,
                dispatcher_id: None,
                session_id: None,
                passkey_id: None,
            },
            cctui_server_kernel::key_authority::Grant::fixture(std::iter::once(Scope::Read), None),
        )
        .await
        .unwrap();
        assert_ne!(key_id, user_id, "the auth_keys id is its own uuid");

        let cfg = AuthConfig::new(vec![], pool.clone());
        assert!(cfg.validate(&token).await.is_some(), "the key works before revoke");

        assert!(revoke_by_hash(&pool, &hash).await.unwrap() >= 2, "both rows are retired");

        // A fresh config, so this is the database's answer and not a cache hit.
        let after = AuthConfig::new(vec![], pool.clone());
        assert!(
            after.validate(&token).await.is_none(),
            "a revoked device key must not resolve through the legacy user_tokens path"
        );
        assert_eq!(revoke_by_hash(&pool, &hash).await.unwrap(), 0, "revoking twice is a no-op");
    }

    /// A legacy `users.key_hash` credential has no `auth_keys` row of its own,
    /// and its `key_id` is the user id, so an id-keyed revoke did nothing.
    #[tokio::test]
    async fn revoking_a_legacy_users_key_hash_credential_retires_it() {
        let name = "revoking_a_legacy_users_key_hash_credential_retires_it";
        let Some(pool) = test_pool(name).await else { return };
        let token = format!("cctui_u_legacy-{}", Uuid::new_v4());
        let hash = sha256_hex(&token);
        let user_id = seed_user(&pool, &hash).await;

        let cfg = AuthConfig::new(vec![], pool.clone());
        let ctx = cfg.validate(&token).await.expect("the legacy key works before revoke");
        assert_eq!(ctx.key_id, user_id, "which is why an id-keyed revoke missed it");

        assert_eq!(revoke_by_hash(&pool, &hash).await.unwrap(), 1);

        let after = AuthConfig::new(vec![], pool.clone());
        assert!(after.validate(&token).await.is_none(), "the legacy key must stop resolving");
        // The user itself is untouched: this revokes a credential, not an account.
        let live: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar("SELECT revoked_at FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(live.is_none(), "revoking a key must not revoke the user");
    }
}
