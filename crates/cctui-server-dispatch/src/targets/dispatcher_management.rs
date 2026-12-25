//! Enrolled dispatcher listing, binding updates, renaming and removal.
//!
//! Enrollment itself (minting an identity + key) is `POST
//! /api/v1/dispatcher/enroll` ([`crate::targets::dispatcher`]); a dispatcher key
//! is returned once there and never echoed here.
//!
//! Auth: a user-scoped token operates on its own dispatchers; an admin token
//! (no owning user) may list across all users.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::context::DispatchCore;
use crate::targets::dispatcher::{lock_name, refuse_taken_name};
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::key_authority::{ManagedKey, may_manage};

pub use cctui_proto::api::dispatchers::{DispatcherInfo, RenameDispatcher};

#[derive(sqlx::FromRow)]
struct DispatcherRow {
    id: Uuid,
    name: String,
    kind: String,
    key_preview: Option<String>,
    key_expires_at: Option<DateTime<Utc>>,
    last_seen_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    default_account: Option<String>,
    default_pool: Option<String>,
}

impl DispatcherRow {
    fn into_info(self, state: &impl DispatchCore) -> DispatcherInfo {
        let connected = state.bus().dispatcher_connected(self.id);
        let liveness = crate::targets::derive_liveness(self.last_seen_at);
        DispatcherInfo {
            id: self.id,
            name: self.name,
            kind: self.kind,
            key_preview: self.key_preview,
            key_expires_at: self.key_expires_at,
            liveness,
            connected,
            last_seen_at: self.last_seen_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
            default_account: self.default_account,
            default_pool: self.default_pool,
        }
    }
}

fn db_err(e: &sqlx::Error) -> (StatusCode, Json<serde_json::Value>) {
    if let sqlx::Error::Database(dbe) = e
        && dbe.code().as_deref() == Some("23505")
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "a dispatcher with that name already exists" })),
        );
    }
    tracing::error!("dispatchers db error: {e}");
    (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "db error" })))
}

const SELECT_COLS: &str = "d.id, d.name, d.kind, d.key_preview, k.expires_at AS key_expires_at, \
     d.last_seen_at, d.created_at, d.updated_at, a.name AS default_account, p.name AS default_pool \
     FROM dispatchers d \
     LEFT JOIN auth_keys k ON k.key_hash = d.key_hash \
     LEFT JOIN accounts a ON a.id = d.default_account_id \
     LEFT JOIN account_pools p ON p.id = d.default_pool_id";

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list_dispatchers<S: DispatchCore>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<Vec<DispatcherInfo>>, (StatusCode, Json<serde_json::Value>)> {
    // Uniform god-view: admin (`owner_filter` = NULL) sees all
    // dispatchers; a user sees only their own.
    let rows: Vec<DispatcherRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {SELECT_COLS} \
         WHERE ($1::uuid IS NULL OR d.user_id = $1 \
                OR EXISTS (SELECT 1 FROM resource_shares s \
                           WHERE s.resource_type = 'dispatcher' AND s.resource_id = d.id \
                             AND s.grantee_id = $1 AND s.revoked_at IS NULL)) \
         AND d.deleted_at IS NULL AND d.revoked_at IS NULL ORDER BY d.name"
    )))
    .bind(ctx.owner_filter())
    .fetch_all(state.pool())
    .await
    .map_err(|e| db_err(&e))?;

    Ok(Json(rows.into_iter().map(|r| r.into_info(&state)).collect()))
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, dispatcher_id = %id)
)]
pub async fn update_dispatcher<S: DispatchCore>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<RenameDispatcher>,
) -> Result<Json<DispatcherInfo>, (StatusCode, Json<serde_json::Value>)> {
    ctx.requires(Scope::Enroll).map_err(|s| {
        (
            s,
            Json(
                serde_json::json!({ "error": "the enroll scope is required to edit dispatchers" }),
            ),
        )
    })?;
    if req.name.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "name is required" })),
        ));
    }

    let not_found =
        || (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "dispatcher not found" })));

    // Names are resolved against the dispatcher's OWNER, not the caller: an
    // admin editing someone else's dispatcher must not bind its own accounts.
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM dispatchers \
         WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2) AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(ctx.owner_filter())
    .fetch_optional(state.pool())
    .await
    .map_err(|e| db_err(&e))?;
    let Some(owner) = owner else { return Err(not_found()) };

    let account = resolve_binding_id(
        &state,
        owner,
        parse_change(req.default_account.as_deref()),
        "SELECT id FROM accounts WHERE user_id = $1 AND name = $2",
        "account",
    )
    .await?;
    let pool = resolve_binding_id(
        &state,
        owner,
        parse_change(req.default_pool.as_deref()),
        "SELECT id FROM account_pools WHERE user_id = $1 AND lower(name) = lower($2)",
        "account pool",
    )
    .await?;

    let edit = Edit {
        name: req.name.trim(),
        account: (account.is_some(), account.flatten()),
        pool: (pool.is_some(), pool.flatten()),
    };
    save_edit(&state, &ctx, id, &edit).await.map_err(|e| {
        let (status, Json(body)) = e.into_parts();
        (status, Json(serde_json::json!({ "error": body.error })))
    })?;

    let row: Option<DispatcherRow> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {SELECT_COLS} WHERE d.id = $1")))
            .bind(id)
            .fetch_optional(state.pool())
            .await
            .map_err(|e| db_err(&e))?;

    row.map(|r| Json(r.into_info(&state))).ok_or_else(not_found)
}

/// The values an edit writes; a binding is `(changes, new value)`.
struct Edit<'a> {
    name: &'a str,
    account: (bool, Option<Uuid>),
    pool: (bool, Option<Uuid>),
}

/// Check a new name and write the edit in one transaction that holds the name.
/// The old name stays on record with its owner, as a deleted dispatcher's does.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, dispatcher_id = %id)
)]
async fn save_edit(
    state: &impl DispatchCore,
    ctx: &AuthContext,
    id: Uuid,
    edit: &Edit<'_>,
) -> Result<(), AppError> {
    let mut tx = state.pool().begin().await?;
    lock_name(&mut tx, edit.name).await?;
    let current: Option<String> = sqlx::query_scalar(
        "SELECT name FROM dispatchers \
         WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2) AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.owner_filter())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(current) = current else {
        return Err(AppError::not_found("dispatcher not found"));
    };
    if edit.name != current {
        refuse_taken_name(&mut tx, state.dispatcher_registry(), ctx, edit.name).await?;
        sqlx::query(
            "INSERT INTO dispatchers (user_id, name, kind, revoked_at, deleted_at) \
             SELECT user_id, name, kind, now(), now() FROM dispatchers WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE dispatchers SET name = $2, \
           default_account_id = CASE WHEN $3 THEN $4 ELSE default_account_id END, \
           default_pool_id = CASE WHEN $5 THEN $6 ELSE default_pool_id END, \
           updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(edit.name)
    .bind(edit.account.0)
    .bind(edit.account.1)
    .bind(edit.pool.0)
    .bind(edit.pool.1)
    .execute(&mut *tx)
    .await
    .map_err(|e| AppError::or_conflict(e, "a dispatcher with that name already exists"))?;
    tx.commit().await?;
    Ok(())
}

/// What an edit says about one binding field.
#[derive(Debug, PartialEq, Eq)]
enum Change<'a> {
    Keep,
    Clear,
    Set(&'a str),
}

/// Absent leaves the binding alone; a blank string unbinds it. Pure so the
/// three-way distinction — which JSON alone cannot express — is testable.
fn parse_change(raw: Option<&str>) -> Change<'_> {
    match raw.map(str::trim) {
        None => Change::Keep,
        Some("") => Change::Clear,
        Some(name) => Change::Set(name),
    }
}

/// `None` to leave the column alone, `Some(None)` to null it, `Some(Some(id))`
/// to point it somewhere. A named row that does not exist is a 404.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn resolve_binding_id(
    state: &impl DispatchCore,
    owner: Uuid,
    change: Change<'_>,
    lookup_sql: &'static str,
    label: &str,
) -> Result<Option<Option<Uuid>>, (StatusCode, Json<serde_json::Value>)> {
    match change {
        Change::Keep => Ok(None),
        Change::Clear => Ok(Some(None)),
        Change::Set(name) => {
            let found: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(lookup_sql))
                .bind(owner)
                .bind(name)
                .fetch_optional(state.pool())
                .await
                .map_err(|e| db_err(&e))?;
            found.map(|id| Some(Some(id))).ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "error": format!("no {label} named {name:?}") })),
                )
            })
        }
    }
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, dispatcher_id = %id)
)]
pub async fn delete_dispatcher<S: DispatchCore>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    ctx.requires(Scope::Enroll).map_err(|s| {
        (s, Json(serde_json::json!({ "error": "the enroll scope is required to delete dispatchers" })))
    })?;
    let refuse =
        |status: StatusCode, msg: &str| (status, Json(serde_json::json!({ "error": msg })));
    let credential = cctui_server_kernel::auth::bearer_or_cookie(&headers)
        .map(|token| cctui_server_kernel::auth::sha256_hex(&token))
        .ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "no credential presented"))?;

    let mut tx = state.pool().begin().await.map_err(|e| db_err(&e))?;
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM dispatchers \
         WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2) AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(ctx.owner_filter())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_err(&e))?;
    let Some(owner) = owner else {
        return Err(refuse(StatusCode::NOT_FOUND, "dispatcher not found"));
    };
    let key_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM auth_keys WHERE dispatcher_id = $1 AND revoked_at IS NULL",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| db_err(&e))?;
    let Some((caller, keys)) = ManagedKey::lock_all(&mut tx, &ctx, &credential, owner, &key_ids)
        .await
        .map_err(|e| db_err(&e))?
    else {
        return Err(refuse(StatusCode::UNAUTHORIZED, "this key is no longer valid"));
    };
    // A dispatcher with no key rows stands for a permanent key holding the whole ceiling.
    let keys = if keys.is_empty() {
        let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, owner)
            .await
            .map_err(|e| db_err(&e))?;
        vec![ManagedKey { id: Uuid::nil(), user_id: owner, scopes: ceiling, expires_at: None }]
    } else {
        keys
    };
    if !keys.iter().all(|key| may_manage(&caller, key)) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "this key cannot retire a dispatcher with more scopes than its own",
        ));
    }

    let res = sqlx::query(
        "UPDATE dispatchers SET revoked_at = COALESCE(revoked_at, now()), deleted_at = now() \
         WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|e| db_err(&e))?;
    if res.rows_affected() == 0 {
        return Err(refuse(StatusCode::NOT_FOUND, "dispatcher not found"));
    }
    cctui_server_kernel::key_authority::revoke_dispatcher_keys(&mut *tx, id)
        .await
        .map_err(|e| db_err(&e))?;
    tx.commit().await.map_err(|e| db_err(&e))?;
    state.auth_config().purge_all();

    // Drop any live connection so the dispatcher can't keep operating under a
    // removed identity (it'll fail to re-auth on reconnect).
    state.bus().evict_dispatcher(id);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::{Change, Scope, Uuid, parse_change};
    use cctui_server_kernel::key_authority::revoke_dispatcher_keys;

    #[test]
    fn an_absent_field_keeps_a_binding_and_a_blank_one_clears_it() {
        // A rename that says nothing about the bindings must not silently drop
        // the dispatcher's pool.
        assert_eq!(parse_change(None), Change::Keep);
        assert_eq!(parse_change(Some("")), Change::Clear);
        assert_eq!(parse_change(Some("   ")), Change::Clear);
        assert_eq!(parse_change(Some(" work ")), Change::Set("work"));
    }

    /// Delete marks `dispatchers.revoked_at`, but auth resolves `auth_keys`
    /// first — the enrollment key outlives the dispatcher unless that row is
    /// revoked too.
    #[tokio::test]
    async fn deleting_a_dispatcher_kills_its_enrollment_key() {
        let name = "deleting_a_dispatcher_kills_its_enrollment_key";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");

        let user_id = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user_id)
            .bind(format!("dispatcher-revoke-test-{user_id}"))
            .bind(format!("not-a-sha-{}", Uuid::new_v4()))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'dispatch')")
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();

        let dispatcher_id = Uuid::new_v4();
        let token =
            cctui_server_kernel::auth::machine_token(&cctui_server_kernel::auth::mint_secret());
        let hash = cctui_server_kernel::auth::sha256_hex(&token);
        sqlx::query(
            "INSERT INTO dispatchers (id, user_id, name, kind, key_hash, key_preview) \
             VALUES ($1, $2, $3, 'http', $4, 'prev')",
        )
        .bind(dispatcher_id)
        .bind(user_id)
        .bind(format!("d-{dispatcher_id}"))
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
        cctui_server_kernel::auth::register_key(
            &pool,
            cctui_server_kernel::auth::NewKey {
                user_id,
                key_hash: &hash,
                key_preview: Some("prev"),
                label: Some("d"),
                kind: "dispatcher",
                machine_id: None,
                dispatcher_id: Some(dispatcher_id),
                session_id: None,
                passkey_id: None,
            },
            cctui_server_kernel::key_authority::Grant::fixture(
                std::iter::once(Scope::Dispatch),
                None,
            ),
        )
        .await
        .unwrap();

        let before = cctui_server_kernel::auth::AuthConfig::new(vec![], pool.clone());
        assert!(before.validate(&token).await.is_some(), "the key works before delete");

        sqlx::query("UPDATE dispatchers SET revoked_at = now(), deleted_at = now() WHERE id = $1")
            .bind(dispatcher_id)
            .execute(&pool)
            .await
            .unwrap();
        let hashes = revoke_dispatcher_keys(&pool, dispatcher_id).await.unwrap();
        assert_eq!(hashes, vec![hash], "the caller gets the hash to evict from cache");

        let after = cctui_server_kernel::auth::AuthConfig::new(vec![], pool.clone());
        assert!(
            after.validate(&token).await.is_none(),
            "a deleted dispatcher's key must not authenticate"
        );
        assert!(
            revoke_dispatcher_keys(&pool, dispatcher_id).await.unwrap().is_empty(),
            "deleting twice is a no-op"
        );
    }
}
