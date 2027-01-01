//! Admin-only CRUD for users and machines.
//!
//! Admin handlers require the `admin` scope on a person's credential.
//! Keys are returned in plaintext exactly once — on create or rotate —
//! and stored only as `sha256(token)`.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::IdentityContext;
use cctui_server_kernel::auth::{
    AuthContext, Scope, machine_token, mint_secret, sha256_hex, user_token,
};
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::key_authority::{
    self, Grant, Locked, LockedCaller, ManagedKey, Provisioner, may_issue,
};
use cctui_server_kernel::store::client_keys;

pub use cctui_proto::api::admin::{
    ApiKeyRow, CreateUserRequest, CreateUserResponse, KeyRevokeOutcome, MachineRow, MintKeyRequest,
    MintKeyResponse, RelabelTokenRequest, RenameMachineRequest, RevokeKeysRequest,
    RevokeKeysResponse, RotateResponse, SetAclsRequest, UpdateUserRequest, UserAclsResponse,
    UserRow, UserTokenRow,
};

fn forbid_or(ctx: &AuthContext) -> Result<(), AppError> {
    ctx.requires(Scope::Admin).map_err(|s| AppError::new(s, "admin token required"))
}

/// The admin scope, held by a person.
///
/// These handlers hand out credentials, so a machine or dispatcher key never
/// reaches them.
async fn human_admin(pool: &sqlx::PgPool, ctx: &AuthContext) -> Result<(), AppError> {
    forbid_or(ctx)?;
    require_human(pool, ctx).await
}

pub(super) async fn require_human(pool: &sqlx::PgPool, ctx: &AuthContext) -> Result<(), AppError> {
    if cctui_server_kernel::auth::is_human_credential(pool, ctx).await? {
        Ok(())
    } else {
        Err(AppError::new(StatusCode::FORBIDDEN, "a user credential is required"))
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn create_user<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    headers: HeaderMap,
    Json(req): Json<CreateUserRequest>,
) -> Result<Json<CreateUserResponse>, AppError> {
    human_admin(state.pool(), &ctx).await?;
    if req.name.trim().is_empty() {
        return Err(AppError::new(StatusCode::BAD_REQUEST, "name required"));
    }
    let mut tx = state.pool().begin().await?;
    provisioning(&mut tx, &ctx, &headers, ctx.user_id).await?;
    let id = Uuid::new_v4();
    let token = user_token(&mint_secret());
    let hash = sha256_hex(&token);
    key_authority::insert_user(&mut tx, id, &req.name, &hash).await?;
    // A fresh user's ceiling: everything but admin.
    let default_ceiling = [Scope::Read, Scope::Enroll, Scope::Spawn, Scope::Dispatch];
    cctui_server_kernel::store::acls::set_user_ceiling(&mut tx, id, &default_ceiling).await?;
    let preview = cctui_server_kernel::auth::token_preview(&token);
    cctui_server_kernel::auth::register_key(
        &mut *tx,
        cctui_server_kernel::auth::NewKey {
            user_id: id,
            key_hash: &hash,
            key_preview: Some(&preview),
            label: Some("primary"),
            kind: "user",
            machine_id: None,
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        },
        Grant::primary(default_ceiling.into()),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user_id = %id, name = %req.name, "user created");
    Ok(Json(CreateUserResponse { id, name: req.name, key: token }))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list_users<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<Vec<UserRow>>, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let rows: Vec<UserRow> = sqlx::query_as(
        "SELECT u.id, u.name, u.created_at, u.revoked_at, u.disabled_at, \
         EXISTS (SELECT 1 FROM user_acls a WHERE a.user_id = u.id AND a.scope = 'dispatch') \
             AS can_dispatch, \
         (SELECT max(k.last_used_at) FROM auth_keys k WHERE k.user_id = u.id) AS last_seen_at \
         FROM users u ORDER BY u.created_at",
    )
    .fetch_all(state.pool())
    .await?;
    Ok(Json(rows))
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %id)
)]
pub async fn revoke_user<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let mut tx = state.pool().begin().await?;
    admin_caller(&mut tx, &ctx, &headers, id).await?;
    refuse_env_admin(&mut tx, id).await?;
    let res =
        sqlx::query("UPDATE users SET revoked_at = now() WHERE id = $1 AND revoked_at IS NULL")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::new(StatusCode::NOT_FOUND, "user not found"));
    }
    cctui_server_kernel::store::tokens::revoke_by_user(&mut *tx, id).await?;
    tx.commit().await?;
    state.auth_config().purge_all();
    tracing::info!(user_id = %id, "user revoked");
    Ok(StatusCode::NO_CONTENT)
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %id)
)]
pub async fn rotate_user<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<RotateResponse>, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let mut tx = state.pool().begin().await?;
    provisioning(&mut tx, &ctx, &headers, id).await?;
    let token = rotate_primary_key(&mut tx, id).await?;
    tx.commit().await?;
    state.auth_config().purge_all();
    tracing::info!(user_id = %id, "user key rotated");
    Ok(Json(RotateResponse { id, key: token }))
}

/// Replace a user's primary credential: retire the old secret everywhere auth
/// would accept it, then mint the replacement with the owner's current ceiling
/// as its grant. One transaction holding the user row, so even concurrent
/// rotations never leave two live keys or none. Returns the new plaintext token.
#[tracing::instrument(target = "otel", skip_all, fields(target_user_id = %id))]
async fn rotate_primary_key(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
) -> Result<String, AppError> {
    let secret = mint_secret();
    let token = user_token(&secret);
    let hash = sha256_hex(&token);
    let preview = cctui_server_kernel::auth::token_preview(&token);

    let old_hash: Option<String> = sqlx::query_scalar(
        "SELECT key_hash FROM users WHERE id = $1 AND revoked_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(old_hash) = old_hash else {
        return Err(AppError::new(StatusCode::NOT_FOUND, "user not found"));
    };
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut **tx, id).await?;
    crate::identity::me::retire_hash(tx, &old_hash).await?;
    key_authority::set_primary_hash(tx, id, &hash).await?;
    cctui_server_kernel::auth::register_key(
        &mut **tx,
        cctui_server_kernel::auth::NewKey {
            user_id: id,
            key_hash: &hash,
            key_preview: Some(&preview),
            label: Some("primary"),
            kind: "user",
            machine_id: None,
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        },
        Grant::primary(ceiling),
    )
    .await?;
    Ok(token)
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id)
)]
pub async fn list_user_machines<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(user_id): Path<Uuid>,
) -> Result<Json<Vec<MachineRow>>, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let mut rows: Vec<MachineRow> = sqlx::query_as(
        "SELECT id, user_id, name, display_name, first_seen_at, last_seen_at, revoked_at, kind, \
                hue, key_preview, COALESCE(isolated, false) AS isolated \
         FROM machines WHERE user_id = $1 AND deleted_at IS NULL ORDER BY first_seen_at",
    )
    .bind(user_id)
    .fetch_all(state.pool())
    .await?;
    // Derive the online/stale/offline tier from `last_seen_at` age so
    // the UI can render a machine health dot without re-implementing the
    // thresholds client-side.
    for row in &mut rows {
        row.liveness = cctui_server_kernel::dispatch_types::derive_liveness(row.last_seen_at);
    }
    Ok(Json(rows))
}

/// Soft-delete an already revoked machine.
///
/// Only allowed once the machine is already
/// revoked — we preserve the row itself so historical FK references
/// (sessions, archive entries) don't break, but hide it from the admin UI.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, machine_id = %id))]
pub async fn delete_machine<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let owner = machine_owner(state.pool(), id).await?;
    let mut tx = state.pool().begin().await?;
    admin_caller(&mut tx, &ctx, &headers, owner).await?;
    key_authority::lock_machine(&mut tx, id).await?;
    let res = sqlx::query(
        "UPDATE machines SET deleted_at = now() \
         WHERE id = $1 AND revoked_at IS NOT NULL AND deleted_at IS NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::new(StatusCode::CONFLICT, "machine must be revoked before delete"));
    }
    tx.commit().await?;
    tracing::info!(machine_id = %id, "machine deleted (soft)");
    cctui_server_kernel::events::record(
        state.pool(),
        state.bus(),
        cctui_server_kernel::events::Event::new(
            cctui_server_kernel::events::kind::MACHINE_DELETED,
            cctui_server_kernel::events::Actor::User(ctx.user_id),
        )
        .machine(id),
    );
    Ok(StatusCode::NO_CONTENT)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, machine_id = %id))]
pub async fn revoke_machine<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let owner = machine_owner(state.pool(), id).await?;
    let mut tx = state.pool().begin().await?;
    let caller = admin_caller(&mut tx, &ctx, &headers, owner).await?;
    retire_machine(&state, tx, &caller, owner, id).await
}

/// Revoke one of the caller's own machines.
///
/// `DELETE /machines/{machine_id}` has the effect of the admin's revoke. A
/// machine of somebody else is not found, whoever asks: an admin has its own
/// route for those.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, machine_id = %id))]
pub async fn revoke_own_machine<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    require_human(state.pool(), &ctx).await?;
    let owner = ctx.user_id;
    let own: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM machines \
                         WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL)",
    )
    .bind(id)
    .bind(owner)
    .fetch_one(state.pool())
    .await?;
    if !own {
        return Err(AppError::not_found("machine not found"));
    }
    let mut tx = state.pool().begin().await?;
    let caller = person_caller(&mut tx, &ctx, &headers, owner).await?;
    retire_machine(&state, tx, &caller, owner, id).await
}

/// End `owner`'s machine and its keys for a caller holding every scope of them.
async fn retire_machine<S: IdentityContext>(
    state: &S,
    mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
    caller: &LockedCaller,
    owner: Uuid,
    id: Uuid,
) -> Result<StatusCode, AppError> {
    let machine = key_authority::lock_machine(&mut tx, id).await?.filter(|m| !m.revoked);
    let Some(machine) = machine else {
        return Err(AppError::new(StatusCode::NOT_FOUND, "machine not found"));
    };
    if machine.kind == "dispatch" {
        return Err(AppError::conflict(
            "this row stands for dispatched workers: it has no key to revoke",
        ));
    }
    let held = machine_scopes(&mut tx, owner, &machine).await?;
    if !may_issue(caller, owner, &held) {
        return Err(AppError::new(StatusCode::FORBIDDEN, WIDER));
    }
    sqlx::query("UPDATE machines SET revoked_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    key_authority::revoke_machine_keys(&mut *tx, id).await?;
    let tokens = cctui_server_kernel::store::tokens::revoke_by_machine(&mut *tx, id).await?;
    let key_ids: Vec<Uuid> = machine.keys.iter().map(|k| k.id).collect();
    let issued_workers = key_authority::issued_live_workers(&mut *tx, &key_ids).await?;
    crate::identity::me::retire_hash(&mut tx, &machine.key_hash).await?;
    tx.commit().await?;
    purge_machine(state.auth_config(), &machine, issued_workers);
    // Client keys bound to it end with it.
    state.auth_config().purge_all();
    tracing::info!(machine_id = %id, session_tokens = tokens, "machine revoked");
    cctui_server_kernel::events::record(
        state.pool(),
        state.bus(),
        cctui_server_kernel::events::Event::new(
            cctui_server_kernel::events::kind::MACHINE_REVOKED,
            cctui_server_kernel::events::Actor::User(caller.user_id),
        )
        .severity(cctui_server_kernel::events::Severity::Warn)
        .machine(id),
    );
    Ok(StatusCode::NO_CONTENT)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, machine_id = %id))]
pub async fn rename_machine<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<RenameMachineRequest>,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let trimmed = req.display_name.as_ref().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(h) = req.hue
        && !(0..360).contains(&h)
    {
        return Err(AppError::new(StatusCode::BAD_REQUEST, "hue must be in 0..360"));
    }
    let outcome = sqlx::query(
        "UPDATE machines SET display_name = $1, hue = $2, isolated = COALESCE($4, isolated) \
          WHERE id = $3",
    )
    .bind(&trimmed)
    .bind(req.hue)
    .bind(id)
    .bind(req.isolated)
    .execute(state.pool())
    .await?;
    if outcome.rows_affected() == 0 {
        return Err(AppError::new(StatusCode::NOT_FOUND, "machine not found"));
    }
    tracing::info!(machine_id = %id, display_name = ?trimmed, isolated = ?req.isolated, "machine changed");
    Ok(StatusCode::NO_CONTENT)
}

/// Update a user's mutable fields (rename + dispatch toggle).
///
/// `name` is `NOT NULL`, so a blank name is rejected rather than cleared;
/// `can_dispatch` adds or removes the `dispatch` scope of the user's ceiling,
/// under the rules of [`set_user_acls`]. Fields left `None` are untouched, so
/// the UI can PATCH just the field it changed.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %id)
)]
pub async fn update_user<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<UpdateUserRequest>,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let name = match req.name.as_deref().map(str::trim) {
        Some("") => {
            return Err(AppError::new(StatusCode::BAD_REQUEST, "name required"));
        }
        other => other,
    };
    if name.is_none() && req.can_dispatch.is_none() && req.disabled.is_none() {
        return Err(AppError::new(StatusCode::BAD_REQUEST, "nothing to update"));
    }
    let mut tx = state.pool().begin().await?;
    let (caller, proof) = provisioner(&mut tx, &ctx, &headers, id).await?;
    if req.disabled == Some(true) {
        refuse_env_admin(&mut tx, id).await?;
    }
    if req.disabled == Some(false) && proof.is_none() {
        let disabled: Option<bool> =
            sqlx::query_scalar("SELECT disabled_at IS NOT NULL FROM users WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        if disabled == Some(true) {
            return Err(AppError::new(StatusCode::FORBIDDEN, WIDENS));
        }
    }
    // COALESCE keeps the existing value when a field is NULL (not supplied).
    // `disabled` maps to the timestamp: true → now() (kept if already set so
    // the original disable time survives repeats), false → NULL.
    let outcome = sqlx::query(
        "UPDATE users SET \
            name = COALESCE($1, name), \
            can_dispatch = COALESCE($2, can_dispatch), \
            disabled_at = CASE \
                WHEN $3::bool IS NULL THEN disabled_at \
                WHEN $3 THEN COALESCE(disabled_at, now()) \
                ELSE NULL END \
         WHERE id = $4",
    )
    .bind(name)
    .bind(req.can_dispatch)
    .bind(req.disabled)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if outcome.rows_affected() == 0 {
        return Err(AppError::new(StatusCode::NOT_FOUND, "user not found"));
    }
    if let Some(allowed) = req.can_dispatch {
        set_dispatch_scope(&mut tx, &caller, proof.is_some(), id, allowed).await?;
    }
    tx.commit().await?;
    // Both must take effect immediately, not after the auth-cache TTL.
    if req.disabled == Some(true) || req.can_dispatch.is_some() {
        state.auth_config().purge_all();
    }
    tracing::info!(user_id = %id, name, can_dispatch = ?req.can_dispatch, disabled = ?req.disabled, "user updated");
    Ok(StatusCode::NO_CONTENT)
}

/// Adds or removes `dispatch` in `user_id`'s ceiling; no change when it is
/// already as asked. `whole` says the caller holds its own whole ceiling.
#[tracing::instrument(target = "otel", skip_all, fields(target_user_id = %user_id, allowed))]
async fn set_dispatch_scope(
    tx: &mut sqlx::PgConnection,
    caller: &LockedCaller,
    whole: bool,
    user_id: Uuid,
    allowed: bool,
) -> Result<(), AppError> {
    let mut ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, user_id).await?;
    let changed =
        if allowed { ceiling.insert(Scope::Dispatch) } else { ceiling.remove(&Scope::Dispatch) };
    if !changed {
        return Ok(());
    }
    if !whole && caller.user_id == user_id {
        return Err(AppError::new(StatusCode::FORBIDDEN, OWN_ACCOUNT));
    }
    if !whole && allowed {
        return Err(AppError::new(StatusCode::FORBIDDEN, WIDENS));
    }
    let scopes: Vec<Scope> = ceiling.into_iter().collect();
    cctui_server_kernel::store::acls::set_user_ceiling(tx, user_id, &scopes).await?;
    Ok(())
}

/// Permanently delete a revoked user and everything owned by it.
///
/// Mirrors `delete_machine`'s "must be revoked first" guard so a live user is
/// never destroyed by a mis-click. `machines`, `user_tokens`, `triggers` and
/// uploaded skills cascade on the FK; `sessions` reference the user/machine
/// WITHOUT cascade, so we null those references first (history is preserved,
/// just disowned). All in one transaction so a partial failure rolls back.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %id)
)]
pub async fn purge_user<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let mut tx = state.pool().begin().await?;
    admin_caller(&mut tx, &ctx, &headers, id).await?;
    refuse_env_admin(&mut tx, id).await?;
    let revoked: Option<(Option<DateTime<Utc>>,)> =
        sqlx::query_as("SELECT revoked_at FROM users WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((revoked_at,)) = revoked else {
        return Err(AppError::new(StatusCode::NOT_FOUND, "user not found"));
    };
    if revoked_at.is_none() {
        return Err(AppError::new(StatusCode::CONFLICT, "user must be revoked before delete"));
    }
    // Disown sessions that reference this user or any of its machines (no FK
    // cascade there — preserve the transcript rows, just drop ownership).
    sqlx::query(
        "UPDATE sessions SET machine_uuid = NULL \
         WHERE machine_uuid IN (SELECT id FROM machines WHERE user_id = $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE sessions SET user_id = NULL WHERE user_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let outcome = sqlx::query("DELETE FROM users WHERE id = $1").bind(id).execute(&mut *tx).await?;
    if outcome.rows_affected() == 0 {
        return Err(AppError::new(StatusCode::NOT_FOUND, "user not found"));
    }
    tx.commit().await?;
    state.auth_config().purge_all();
    tracing::info!(user_id = %id, "user purged");
    Ok(StatusCode::NO_CONTENT)
}

/// List a user's tokens. Token secrets are never recoverable —
/// this returns only metadata so the UI can relabel/revoke them.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %id)
)]
pub async fn list_user_tokens<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<UserTokenRow>>, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let rows: Vec<UserTokenRow> = sqlx::query_as(
        "SELECT id, label, created_at, expires_at, revoked_at, token_preview \
         FROM user_tokens WHERE user_id = $1 ORDER BY created_at",
    )
    .bind(id)
    .fetch_all(state.pool())
    .await?;
    Ok(Json(rows))
}

/// Relabel a token by its `user_tokens` or `auth_keys` id (its owner or an
/// admin). `None`/blank clears the label.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id, token_id = %token_id)
)]
pub async fn relabel_user_token<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((user_id, token_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(req): Json<RelabelTokenRequest>,
) -> Result<StatusCode, AppError> {
    self_or_admin(&ctx, user_id)?;
    let trimmed = req.label.as_ref().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mut tx = state.pool().begin().await?;
    let token_id = key_authority::token_id_of(&mut *tx, user_id, token_id)
        .await?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "token not found"))?;
    may_manage_token(&mut tx, &ctx, &headers, key_authority::may_edit, user_id, token_id).await?;
    match key_authority::relabel_token(&mut tx, user_id, token_id, trimmed.as_deref()).await? {
        key_authority::Relabel::Done => tx.commit().await?,
        key_authority::Relabel::Missing => {
            return Err(AppError::new(StatusCode::NOT_FOUND, "token not found"));
        }
        key_authority::Relabel::CrossesPlugin => {
            return Err(AppError::new(
                StatusCode::CONFLICT,
                "a plugin's token keeps its plugin: label, and a person's token cannot take one",
            ));
        }
    }
    tracing::info!(%user_id, %token_id, label = ?trimmed, "token relabeled");
    Ok(StatusCode::NO_CONTENT)
}

/// Look up the secret behind a `user_tokens` row. Revocation keys off the hash,
/// not the row id: the same secret also has an `auth_keys` row under a different
/// id, and auth resolves that one first.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(target_user_id = %user_id, token_id = %token_id)
)]
async fn user_token_hash(
    exec: impl sqlx::PgExecutor<'_>,
    user_id: Uuid,
    token_id: Uuid,
) -> Result<String, AppError> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT token_hash FROM user_tokens WHERE id = $1 AND user_id = $2")
            .bind(token_id)
            .bind(user_id)
            .fetch_optional(exec)
            .await?;
    row.map(|(h,)| h).ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "token not found"))
}

/// Revoke a single token everywhere auth would accept it. Idempotent.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id, token_id = %token_id)
)]
pub async fn revoke_user_token<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((user_id, token_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let mut tx = state.pool().begin().await?;
    may_manage_token(&mut tx, &ctx, &headers, key_authority::may_manage, user_id, token_id).await?;
    let hash = user_token_hash(&mut *tx, user_id, token_id).await?;
    key_authority::retire_hash(&mut tx, &hash).await?;
    tx.commit().await?;
    state.auth_config().purge_all();
    tracing::info!(%user_id, %token_id, "token revoked");
    Ok(StatusCode::NO_CONTENT)
}

/// Hard-delete a token row.
///
/// This is "revoke + purge" in one go. Unlike
/// `revoke_user_token` (which keeps the row around showing `revoked`), this
/// removes it entirely. A token is pure auth surface with no historical FK, so
/// deleting the row is safe and equivalent to revoking from a security view.
/// The auth cache is purged so the secret stops working immediately.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id, token_id = %token_id)
)]
pub async fn delete_user_token<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((user_id, token_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let mut tx = state.pool().begin().await?;
    may_manage_token(&mut tx, &ctx, &headers, key_authority::may_manage, user_id, token_id).await?;
    let hash = user_token_hash(&mut *tx, user_id, token_id).await?;
    key_authority::delete_token(&mut tx, user_id, token_id, &hash).await?;
    tx.commit().await?;
    state.auth_config().purge_all();
    tracing::info!(%user_id, %token_id, "token purged");
    Ok(StatusCode::NO_CONTENT)
}

/// Rotate a machine's key (admin only).
///
/// `POST /admin/machines/{id}/rotate` issues a fresh key and retires the old
/// one in one transaction, refused before anything is retired unless the
/// caller holds every scope the replacement would. A live key's scopes and
/// lifetime carry over; an expired one renews as permanent with what the key
/// the machine points at held.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, machine_id = %id))]
pub async fn rotate_machine<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<RotateResponse>, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let machine: Option<(Uuid, String)> =
        sqlx::query_as("SELECT user_id, kind FROM machines WHERE id = $1 AND revoked_at IS NULL")
            .bind(id)
            .fetch_optional(state.pool())
            .await?;
    let Some((owner, kind)) = machine else {
        return Err(AppError::new(StatusCode::NOT_FOUND, "machine not found"));
    };
    if kind == "dispatch" {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            "a dispatch machine has no key to rotate: its workers authenticate with \
             session-bound keys from their dispatcher",
        ));
    }
    let mut tx = state.pool().begin().await?;
    let caller = admin_caller(&mut tx, &ctx, &headers, owner).await?;
    let machine = key_authority::lock_machine(&mut tx, id).await?.filter(|m| !m.revoked);
    let Some(machine) = machine else {
        return Err(AppError::new(StatusCode::NOT_FOUND, "machine not found"));
    };
    let grant = rotation_grant(&mut tx, owner, &machine).await?;
    if !may_issue(&caller, owner, grant.scopes()) {
        return Err(AppError::new(StatusCode::FORBIDDEN, WIDER));
    }
    let expires_at = grant.expires_at();
    let key_ids: Vec<Uuid> = machine.keys.iter().map(|k| k.id).collect();
    let issued_workers = key_authority::issued_live_workers(&mut *tx, &key_ids).await?;

    let retired = key_authority::revoke_machine_keys(&mut *tx, id).await?;
    let token = machine_token(&mint_secret());
    let hash = sha256_hex(&token);
    let preview = cctui_server_kernel::auth::token_preview(&token);
    key_authority::set_machine_hash(&mut tx, id, &hash, &preview).await?;
    cctui_server_kernel::auth::register_key(
        &mut *tx,
        cctui_server_kernel::auth::NewKey {
            user_id: owner,
            key_hash: &hash,
            key_preview: Some(&preview),
            label: Some(&machine.name),
            kind: "machine",
            machine_id: Some(id),
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        },
        grant,
    )
    .await?;
    tx.commit().await?;
    purge_machine(state.auth_config(), &machine, issued_workers);
    for retired in &retired {
        state.auth_config().purge(retired);
    }
    tracing::info!(machine_id = %id, ?expires_at, "machine key rotated");
    Ok(Json(RotateResponse { id, key: token }))
}

const REENROLL: &str = "every key of this machine was revoked: re-enroll it";
const AMBIGUOUS: &str = "this machine's expired keys do not include the one it points at: \
     re-enroll it";

/// The replacement key, from the machine's locked keys within the owner's
/// current ceiling: the live keys' scopes and latest expiry; else, all of them
/// expired, the scopes of the one `machines.key_hash` names, permanently; the
/// whole ceiling only for a machine enrolled before `auth_keys`.
async fn rotation_grant(
    tx: &mut sqlx::PgConnection,
    owner: Uuid,
    machine: &key_authority::LockedMachine,
) -> Result<Grant, AppError> {
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, owner).await?;
    let live: Vec<&key_authority::MachineKey> = machine.keys.iter().filter(|k| k.live).collect();
    let (keys, expires_at) = if !live.is_empty() {
        let lasting = live.iter().any(|k| k.expires_at.is_none());
        let latest = live.iter().filter_map(|k| k.expires_at).max();
        (live, if lasting { None } else { latest })
    } else if let Some(current) = machine.keys.iter().find(|k| k.key_hash == machine.key_hash) {
        (vec![current], None)
    } else if !machine.keys.is_empty() {
        return Err(AppError::new(StatusCode::CONFLICT, AMBIGUOUS));
    } else if machine.keyed {
        return Err(AppError::new(StatusCode::CONFLICT, REENROLL));
    } else {
        return Ok(Grant::machine_rotation(ceiling, None));
    };
    let mut held = std::collections::BTreeSet::new();
    for key in keys {
        held.extend(cctui_server_kernel::store::acls::key_grant(&mut *tx, key.id).await?);
    }
    Ok(Grant::machine_rotation(held.intersection(&ceiling).copied().collect(), expires_at))
}

/// Drop a machine's retired hashes from the auth cache; everything when its
/// keys issued live worker keys, whose cached principals are not indexed by them.
fn purge_machine(
    auth: &cctui_server_kernel::auth::AuthConfig,
    machine: &key_authority::LockedMachine,
    issued_workers: bool,
) {
    if issued_workers {
        auth.purge_all();
        return;
    }
    auth.purge(&machine.key_hash);
    for key in &machine.keys {
        auth.purge(&key.key_hash);
    }
}

/// What a machine's unrevoked keys hold within the owner's current ceiling; a
/// machine enrolled before `auth_keys` holds its kind's share of the ceiling.
async fn machine_scopes(
    tx: &mut sqlx::PgConnection,
    owner: Uuid,
    machine: &key_authority::LockedMachine,
) -> Result<std::collections::BTreeSet<Scope>, AppError> {
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, owner).await?;
    if !machine.keyed {
        return Ok(key_authority::Enrollee::Machine.kind_set(&ceiling));
    }
    let mut held = std::collections::BTreeSet::new();
    for key in &machine.keys {
        held.extend(cctui_server_kernel::store::acls::key_grant(&mut *tx, key.id).await?);
    }
    Ok(held.intersection(&ceiling).copied().collect())
}

// ===========================================================================
// Per-user ceiling and per-key grant management for the Users page. Every key
// a caller mints, edits or revokes is held to `key_authority`: never more than
// the credential that could have issued it.
// ===========================================================================

/// Allow if the caller is admin, or is acting on its own account.
pub(super) fn self_or_admin(ctx: &AuthContext, target: Uuid) -> Result<(), AppError> {
    if ctx.is_admin() || ctx.user_id == target {
        Ok(())
    } else {
        Err(AppError::new(StatusCode::FORBIDDEN, "admin scope required"))
    }
}

const WIDENS: &str = "only a person's credential holding its account's whole ceiling can \
     raise a user's ceiling or re-enable a user";
const WHOLE_CEILING: &str = "only a person's credential holding its account's whole ceiling can \
     create a user or rotate a primary key";
const WIDER: &str = "this credential does not hold every scope of what it would manage";

const ENV_ADMIN: &str = "the environment admin is configured on the server: remove its token \
     from CCTUI_ADMIN_TOKENS to retire it";
const OWN_ACCOUNT: &str = "only a person's credential holding its account's whole ceiling can \
     change its own ceiling";

/// The caller, locked with `owner` and narrowed to its live grant, still a
/// person's admin credential.
async fn admin_caller(
    tx: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    headers: &HeaderMap,
    owner: Uuid,
) -> Result<LockedCaller, AppError> {
    let caller = person_caller(tx, ctx, headers, owner).await?;
    forbid_or(&caller)?;
    Ok(caller)
}

/// [`live_caller`], refused unless it is a person's credential.
pub(super) async fn person_caller(
    tx: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    headers: &HeaderMap,
    owner: Uuid,
) -> Result<LockedCaller, AppError> {
    let caller = live_caller(tx, ctx, headers, owner).await?;
    if !caller.is_person() {
        return Err(AppError::new(StatusCode::FORBIDDEN, "a user credential is required"));
    }
    Ok(caller)
}

async fn refuse_env_admin(tx: &mut sqlx::PgConnection, user_id: Uuid) -> Result<(), AppError> {
    if key_authority::is_env_admin_user(&mut *tx, user_id).await? {
        return Err(AppError::new(StatusCode::FORBIDDEN, ENV_ADMIN));
    }
    Ok(())
}

async fn machine_owner(pool: &sqlx::PgPool, id: Uuid) -> Result<Uuid, AppError> {
    sqlx::query_scalar("SELECT user_id FROM machines WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "machine not found"))
}

/// The admin caller, locked with `owner` and narrowed to its live grant, and
/// whether it holds its own account's whole ceiling.
async fn provisioner(
    tx: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    headers: &HeaderMap,
    owner: Uuid,
) -> Result<(LockedCaller, Option<Provisioner>), AppError> {
    let caller = admin_caller(tx, ctx, headers, owner).await?;
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, caller.user_id).await?;
    let proof = Provisioner::verify(tx, &caller, &ceiling).await?;
    Ok((caller, proof))
}

async fn provisioning(
    tx: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    headers: &HeaderMap,
    owner: Uuid,
) -> Result<Provisioner, AppError> {
    provisioner(tx, ctx, headers, owner)
        .await?
        .1
        .ok_or_else(|| AppError::new(StatusCode::FORBIDDEN, WHOLE_CEILING))
}

fn credential_hash(headers: &HeaderMap) -> Result<String, AppError> {
    cctui_server_kernel::auth::bearer_or_cookie(headers)
        .map(|token| sha256_hex(&token))
        .ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED, "no credential presented"))
}

/// The caller narrowed to its credential's current grant, locked with `owner`
/// until `tx` ends; 401 once that credential no longer authenticates.
async fn live_caller(
    tx: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    headers: &HeaderMap,
    owner: Uuid,
) -> Result<LockedCaller, AppError> {
    let credential = credential_hash(headers)?;
    cctui_server_kernel::key_authority::lock_caller(tx, ctx, &credential, owner)
        .await?
        .ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED, "this key is no longer valid"))
}

type Allowed = fn(&LockedCaller, &ManagedKey) -> bool;

/// 401 if the caller's credential died since it authenticated, 404 unless
/// `user_id` owns `key_id` (live, or any `user_tokens` row for a token), 403
/// unless `allowed`. Returns the caller narrowed to its current grant; the
/// owners and both keys stay locked until `tx` ends.
async fn may_manage(
    tx: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    headers: &HeaderMap,
    allowed: Allowed,
    user_id: Uuid,
    key_id: Uuid,
) -> Result<LockedCaller, AppError> {
    let credential = credential_hash(headers)?;
    let locked = ManagedKey::lock(tx, ctx, &credential, user_id, key_id).await?;
    permitted(locked, allowed, "key not found")
}

async fn may_manage_token(
    tx: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    headers: &HeaderMap,
    allowed: Allowed,
    user_id: Uuid,
    token_id: Uuid,
) -> Result<LockedCaller, AppError> {
    let credential = credential_hash(headers)?;
    let locked = ManagedKey::lock_token(tx, ctx, &credential, user_id, token_id).await?;
    permitted(locked, allowed, "token not found")
}

fn permitted(locked: Locked, allowed: Allowed, missing: &str) -> Result<LockedCaller, AppError> {
    let (target, caller) = match locked {
        Locked::CallerGone => {
            return Err(AppError::new(StatusCode::UNAUTHORIZED, "this key is no longer valid"));
        }
        Locked::Missing => return Err(AppError::new(StatusCode::NOT_FOUND, missing)),
        Locked::Target { target, caller } => (target, caller),
    };
    if allowed(&caller, &target) {
        Ok(caller)
    } else {
        Err(AppError::new(StatusCode::FORBIDDEN, WIDER))
    }
}

/// `GET /users/{id}/acls` — the user's ceiling. Self or admin.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id)
)]
pub async fn get_user_acls<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(user_id): Path<Uuid>,
) -> Result<Json<UserAclsResponse>, AppError> {
    self_or_admin(&ctx, user_id)?;
    let scopes = cctui_server_kernel::store::acls::user_ceiling(state.pool(), user_id).await?;
    Ok(Json(UserAclsResponse { user_id, scopes: scopes.iter().map(ToString::to_string).collect() }))
}

fn parse_scopes(raw: &[String]) -> Result<Vec<Scope>, AppError> {
    raw.iter()
        .map(|s| {
            Scope::parse(s).ok_or_else(|| {
                AppError::new(StatusCode::BAD_REQUEST, format!("unknown scope: {s}"))
            })
        })
        .collect()
}

/// Replace a user's ceiling (admin only).
///
/// `PATCH /users/{id}/acls`: granting a
/// user new capabilities is privileged. Setting the ceiling re-intersects all
/// of the user's keys at the next request (the drift-killer), so demotion is
/// immediate; the cache is purged to skip the TTL.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id)
)]
pub async fn set_user_acls<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(user_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<SetAclsRequest>,
) -> Result<StatusCode, AppError> {
    human_admin(state.pool(), &ctx).await?;
    let scopes = parse_scopes(&req.scopes)?;
    let mut tx = state.pool().begin().await?;
    let (caller, proof) = provisioner(&mut tx, &ctx, &headers, user_id).await?;
    if proof.is_none() && caller.user_id == user_id {
        return Err(AppError::new(StatusCode::FORBIDDEN, OWN_ACCOUNT));
    }
    let current = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, user_id).await?;
    if proof.is_none() && !scopes.iter().all(|s| current.contains(s)) {
        return Err(AppError::new(StatusCode::FORBIDDEN, WIDENS));
    }
    cctui_server_kernel::store::acls::set_user_ceiling(&mut tx, user_id, &scopes).await?;
    // Keep the legacy can_dispatch flag in sync: the dispatch scope
    // supersedes it, but other code paths / older clients may still read it.
    let can_dispatch = scopes.contains(&Scope::Dispatch);
    sqlx::query("UPDATE users SET can_dispatch = $1 WHERE id = $2")
        .bind(can_dispatch)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // A ceiling change affects every key the user owns; we don't track which
    // hashes are cached, so drop the whole cache (short TTL, repopulates fast).
    state.auth_config().purge_all();
    tracing::info!(%user_id, ?scopes, "user ceiling updated");
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /users/{id}/keys` — the user's `auth_keys` with their granted scopes. Self
/// or admin.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id)
)]
pub async fn list_user_keys<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(user_id): Path<Uuid>,
) -> Result<Json<Vec<ApiKeyRow>>, AppError> {
    self_or_admin(&ctx, user_id)?;
    let mut rows: Vec<ApiKeyRow> = sqlx::query_as(
        "SELECT id, label, key_preview, kind, created_at, expires_at, revoked_at, last_used_at \
         FROM auth_keys WHERE user_id = $1 ORDER BY created_at",
    )
    .bind(user_id)
    .fetch_all(state.pool())
    .await?;
    let mut clients = client_keys::infos(state.pool(), user_id).await?;
    for row in &mut rows {
        row.client = clients.remove(&row.id);
        let scopes: Vec<(String,)> = sqlx::query_as("SELECT scope FROM key_acls WHERE key_id = $1")
            .bind(row.id)
            .fetch_all(state.pool())
            .await
            .unwrap_or_default();
        row.scopes = scopes.into_iter().map(|(s,)| s).collect();
    }
    Ok(Json(rows))
}

/// Mint a scoped key for the user (self or admin).
///
/// `POST /users/{id}/keys`: a scope beyond the caller or the owner's ceiling
/// is dropped; the key expires only when asked to. With `client`, see
/// [`super::client_key`].
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id)
)]
pub async fn mint_user_key<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(user_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<MintKeyRequest>,
) -> Result<Json<MintKeyResponse>, AppError> {
    self_or_admin(&ctx, user_id)?;
    if let Some(client) = &req.client {
        return super::client_key::mint(&state, &ctx, user_id, &headers, &req, client).await;
    }
    let requested = parse_scopes(&req.scopes)?;
    let mut tx = state.pool().begin().await?;
    let caller = person_caller(&mut tx, &ctx, &headers, user_id).await?;
    self_or_admin(&caller, user_id)?;
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, user_id).await?;
    let grant = Grant::delegated(&caller, user_id, &ceiling, requested, req.expires_at);
    let granted: Vec<String> = grant.scopes().iter().map(ToString::to_string).collect();
    let expires_at = grant.expires_at();

    let token = user_token(&mint_secret());
    let hash = sha256_hex(&token);
    let preview = cctui_server_kernel::auth::token_preview(&token);

    let key = cctui_server_kernel::auth::NewKey {
        user_id,
        key_hash: &hash,
        key_preview: Some(&preview),
        label: req.label.as_deref(),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    key_authority::mirror_user_token(&mut *tx, &key, &grant).await?;
    let key_id = cctui_server_kernel::auth::register_key(&mut *tx, key, grant).await?;
    tx.commit().await?;
    tracing::info!(%user_id, %key_id, ?granted, ?expires_at, "key minted");
    Ok(Json(MintKeyResponse { id: key_id, key: token, scopes: granted, expires_at }))
}

/// Edit a key's granted scopes in place.
///
/// `PATCH /users/{id}/keys/{kid}/acls` edits the grant (the secret/hash is
/// untouched, so the token keeps working); cache purged so it takes effect now.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id, key_id = %key_id)
)]
pub async fn set_key_acls<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((user_id, key_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(req): Json<SetAclsRequest>,
) -> Result<StatusCode, AppError> {
    self_or_admin(&ctx, user_id)?;
    let requested = parse_scopes(&req.scopes)?;
    let mut tx = state.pool().begin().await?;
    let caller =
        may_manage(&mut tx, &ctx, &headers, key_authority::may_edit, user_id, key_id).await?;
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM auth_keys WHERE id = $1")
        .bind(key_id)
        .fetch_optional(&mut *tx)
        .await?;
    if kind.as_deref() == Some(client_keys::CLIENT_KIND) {
        return Err(AppError::conflict("a client key's rights come with its kind"));
    }
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, user_id).await?;
    let grant = Grant::delegated(&caller, user_id, &ceiling, requested, None);
    let granted = grant.scopes();
    cctui_server_kernel::key_authority::replace_key_scopes(&mut tx, key_id, &grant).await?;
    tx.commit().await?;
    state.auth_config().purge_all();
    tracing::info!(%user_id, %key_id, ?granted, "key scopes edited");
    Ok(StatusCode::NO_CONTENT)
}

/// Revoke a key (self or admin).
///
/// `DELETE /users/{id}/keys/{kid}` retires the key's secret everywhere auth
/// would accept it, keeping the audit row. Besides the key itself, only a
/// person's key holding every scope of the target may revoke it, so a narrower
/// key cannot lock its owner out.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id, key_id = %key_id)
)]
pub async fn revoke_user_key<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((user_id, key_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    self_or_admin(&ctx, user_id)?;
    require_human(state.pool(), &ctx).await?;
    revoke_one(&state, &ctx, &headers, user_id, key_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub const MAX_BULK_REVOKE: usize = 500;

/// Revoke several keys in one call (self or admin).
///
/// `POST /users/{id}/keys/revoke` applies the single-key rules to each key in
/// its own transaction and reports one outcome per key, so a refused key
/// neither blocks nor hides the others. The caller's own key goes last: once
/// it is revoked the caller can no longer manage the rest.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, target_user_id = %user_id, count = req.ids.len())
)]
pub async fn revoke_user_keys<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(user_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<RevokeKeysRequest>,
) -> Result<Json<RevokeKeysResponse>, AppError> {
    self_or_admin(&ctx, user_id)?;
    if req.ids.len() > MAX_BULK_REVOKE {
        return Err(AppError::new(
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_BULK_REVOKE} keys per call"),
        ));
    }
    require_human(state.pool(), &ctx).await?;
    let mut outcomes = Vec::with_capacity(req.ids.len());
    for key_id in revoke_order(req.ids, ctx.key_id) {
        let error = match revoke_one(&state, &ctx, &headers, user_id, key_id).await {
            Ok(()) => None,
            Err(e) => Some(e.into_parts().1.0.error),
        };
        outcomes.push(KeyRevokeOutcome { id: key_id, revoked: error.is_none(), error });
    }
    Ok(Json(RevokeKeysResponse { outcomes }))
}

fn revoke_order(ids: Vec<Uuid>, own: Uuid) -> Vec<Uuid> {
    let mut seen = std::collections::HashSet::new();
    let mut order: Vec<Uuid> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
    if let Some(at) = order.iter().position(|id| *id == own) {
        order.remove(at);
        order.push(own);
    }
    order
}

async fn revoke_one<S: IdentityContext>(
    state: &S,
    ctx: &AuthContext,
    headers: &HeaderMap,
    user_id: Uuid,
    key_id: Uuid,
) -> Result<(), AppError> {
    let mut tx = state.pool().begin().await?;
    may_manage(&mut tx, ctx, headers, key_authority::may_manage, user_id, key_id).await?;
    if key_authority::is_env_admin_key(&mut *tx, key_id).await? {
        return Err(AppError::new(StatusCode::FORBIDDEN, ENV_ADMIN));
    }
    let (hash, retired) = revoke_key_rows(&mut tx, user_id, key_id).await?;
    tx.commit().await?;
    crate::identity::me::purge_retired(state.auth_config(), &hash, &retired);
    for dispatcher in retired.dispatchers {
        state.bus().evict_dispatcher(dispatcher);
    }
    tracing::info!(%user_id, %key_id, "key revoked");
    Ok(())
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(target_user_id = %user_id, key_id = %key_id)
)]
async fn revoke_key_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: Uuid,
    key_id: Uuid,
) -> Result<(String, crate::identity::me::Retired), AppError> {
    let hash: Option<String> = sqlx::query_scalar(
        "SELECT key_hash FROM auth_keys \
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL FOR UPDATE",
    )
    .bind(key_id)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(hash) = hash else {
        return Err(AppError::new(StatusCode::NOT_FOUND, "key not found"));
    };
    let retired = crate::identity::me::retire_hash(tx, &hash).await?;
    Ok((hash, retired))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn ctx(user_id: Uuid, scopes: &[Scope]) -> AuthContext {
        AuthContext {
            user_id,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: scopes.iter().copied().collect::<BTreeSet<_>>(),
            expires_at: None,
        }
    }

    #[test]
    fn forbid_or_gates_on_admin_scope() {
        assert!(forbid_or(&ctx(Uuid::new_v4(), &[Scope::Admin])).is_ok());
        let Err(AppError::Status(status, _)) = forbid_or(&ctx(Uuid::new_v4(), &[Scope::Read]))
        else {
            panic!("expected a status error");
        };
        assert_eq!(status, StatusCode::FORBIDDEN);
        let Err(AppError::Status(status, _)) = forbid_or(&ctx(Uuid::new_v4(), &[])) else {
            panic!("expected a status error");
        };
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[test]
    fn bulk_revoke_dedupes_and_takes_the_callers_own_key_last() {
        let [a, b, own] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        assert_eq!(revoke_order(vec![own, a, b, a, own], own), vec![a, b, own]);
        assert_eq!(revoke_order(vec![b, a], own), vec![b, a], "order kept without the own key");
        assert!(revoke_order(Vec::new(), own).is_empty());
    }

    #[test]
    fn self_or_admin_allows_owner_and_admin_but_denies_other() {
        let me = Uuid::new_v4();
        let other = Uuid::new_v4();

        assert!(self_or_admin(&ctx(me, &[Scope::Read]), me).is_ok(), "acting on own account");
        assert!(self_or_admin(&ctx(me, &[Scope::Admin]), other).is_ok(), "admin acts on anyone");

        let Err(AppError::Status(status, _)) = self_or_admin(&ctx(me, &[Scope::Read]), other)
        else {
            panic!("expected a status error");
        };
        assert_eq!(status, StatusCode::FORBIDDEN, "non-admin cannot touch another account");
    }

    #[test]
    fn parse_scopes_accepts_known_and_rejects_unknown() {
        let ok = parse_scopes(&["read".into(), "admin".into(), "dispatch".into()]).unwrap();
        assert_eq!(ok, vec![Scope::Read, Scope::Admin, Scope::Dispatch]);

        assert!(parse_scopes(&[]).unwrap().is_empty());

        let Err(AppError::Status(status, _)) = parse_scopes(&["read".into(), "root".into()]) else {
            panic!("expected a status error");
        };
        assert_eq!(status, StatusCode::BAD_REQUEST, "an unknown scope is rejected");
    }

    // ---- revocation against a real database ----
    //
    // Auth resolves `auth_keys` BEFORE the legacy `user_tokens` /
    // `users.key_hash` rows, so a revoke that touches only the legacy row leaves
    // the credential working. These drive the handlers' DB cores and assert
    // through `AuthConfig::validate`, which is the exact call whose `None` the
    // middleware turns into a 401.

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
            .bind(format!("revocation-test-{user_id}"))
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

    /// The shape `mint_user_key` / `mint_user_token` produce: a `user_tokens`
    /// row and an `auth_keys` row for one secret, each with its own id.
    async fn mint_dual_written_token(pool: &sqlx::PgPool, user_id: Uuid) -> (String, Uuid) {
        let token = user_token(&mint_secret());
        let hash = sha256_hex(&token);
        let token_id: (Uuid,) = sqlx::query_as(
            "INSERT INTO user_tokens (user_id, token_hash, label, token_preview) \
             VALUES ($1, $2, 'test', 'prev') RETURNING id",
        )
        .bind(user_id)
        .bind(&hash)
        .fetch_one(pool)
        .await
        .unwrap();
        cctui_server_kernel::auth::register_key(
            pool,
            cctui_server_kernel::auth::NewKey {
                user_id,
                key_hash: &hash,
                key_preview: Some("prev"),
                label: Some("test"),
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
        (token, token_id.0)
    }

    /// A fresh config, so the answer comes from the database and not the cache.
    async fn resolves(pool: &sqlx::PgPool, token: &str) -> bool {
        cctui_server_kernel::auth::AuthConfig::new(vec![], pool.clone())
            .validate(token)
            .await
            .is_some()
    }

    #[tokio::test]
    async fn a_revoked_user_token_stops_authenticating() {
        let name = "a_revoked_user_token_stops_authenticating";
        let Some(pool) = test_pool(name).await else { return };
        let user_id = seed_user(&pool, &format!("not-a-sha-{}", Uuid::new_v4())).await;
        let (token, token_id) = mint_dual_written_token(&pool, user_id).await;
        assert!(resolves(&pool, &token).await, "the token works before revoke");

        let hash = user_token_hash(&pool, user_id, token_id).await.unwrap();
        crate::identity::me::revoke_by_hash(&pool, &hash).await.unwrap();

        assert!(!resolves(&pool, &token).await, "a revoked token must not authenticate");
        let live: Option<chrono::DateTime<Utc>> =
            sqlx::query_scalar("SELECT revoked_at FROM auth_keys WHERE key_hash = $1")
                .bind(&hash)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(live.is_some(), "the auth_keys row auth reads first is revoked too");
    }

    #[tokio::test]
    async fn a_deleted_user_token_stops_authenticating() {
        let name = "a_deleted_user_token_stops_authenticating";
        let Some(pool) = test_pool(name).await else { return };
        let user_id = seed_user(&pool, &format!("not-a-sha-{}", Uuid::new_v4())).await;
        let (token, token_id) = mint_dual_written_token(&pool, user_id).await;
        assert!(resolves(&pool, &token).await, "the token works before delete");

        let hash = user_token_hash(&pool, user_id, token_id).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        key_authority::delete_token(&mut tx, user_id, token_id, &hash).await.unwrap();
        tx.commit().await.unwrap();

        assert!(!resolves(&pool, &token).await, "a deleted token must not authenticate");
        let remaining: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM user_tokens WHERE token_hash = $1) \
                  + (SELECT count(*) FROM auth_keys WHERE key_hash = $1)",
        )
        .bind(&hash)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(remaining, 0, "neither row survives the purge");

        let again = user_token_hash(&pool, user_id, token_id).await;
        assert_eq!(
            again.err().map(|e| e.status()),
            Some(StatusCode::NOT_FOUND),
            "a second delete is a 404, not a 500"
        );
    }

    #[tokio::test]
    async fn rotating_a_user_key_retires_the_old_secret() {
        let name = "rotating_a_user_key_retires_the_old_secret";
        let Some(pool) = test_pool(name).await else { return };
        // The pre-rotation state `create_user` leaves behind: the primary secret
        // in `users.key_hash` AND in an `auth_keys` row.
        let old = user_token(&mint_secret());
        let old_hash = sha256_hex(&old);
        let user_id = seed_user(&pool, &old_hash).await;
        cctui_server_kernel::auth::register_key(
            &pool,
            cctui_server_kernel::auth::NewKey {
                user_id,
                key_hash: &old_hash,
                key_preview: Some("prev"),
                label: Some("primary"),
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
        assert!(resolves(&pool, &old).await, "the old key works before rotation");

        let new = rotate_primary(&pool, user_id).await.unwrap();

        assert!(!resolves(&pool, &old).await, "the rotated-out key must not authenticate");
        let ctx = cctui_server_kernel::auth::AuthConfig::new(vec![], pool.clone())
            .validate(&new)
            .await
            .expect("the replacement key authenticates");
        assert_eq!(ctx.user_id, user_id);
        assert!(ctx.has(Scope::Read), "the replacement carries the owner's ceiling");
        assert!(!ctx.has(Scope::Admin));
    }

    async fn rotate_primary(pool: &sqlx::PgPool, user_id: Uuid) -> Result<String, AppError> {
        let mut tx = pool.begin().await?;
        let token = rotate_primary_key(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(token)
    }

    async fn revoke_rows(
        pool: &sqlx::PgPool,
        user_id: Uuid,
        key_id: Uuid,
    ) -> Result<(String, crate::identity::me::Retired), AppError> {
        let mut tx = pool.begin().await?;
        let revoked = revoke_key_rows(&mut tx, user_id, key_id).await?;
        tx.commit().await?;
        Ok(revoked)
    }

    async fn waiting_behind(pool: &sqlx::PgPool, holder: i32) -> i64 {
        sqlx::query_scalar(
            "WITH RECURSIVE blocked(pid) AS ( \
                 SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) \
                 UNION \
                 SELECT a.pid FROM pg_stat_activity a, blocked b \
                 WHERE b.pid = ANY(pg_blocking_pids(a.pid)) \
             ) SELECT count(*) FROM blocked",
        )
        .bind(holder)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// Both rotations must have done their unlocked reads before either commits:
    /// the user row stays locked until both are queued behind it.
    #[tokio::test]
    async fn concurrent_rotations_leave_exactly_one_live_primary_key() {
        let name = "concurrent_rotations_leave_exactly_one_live_primary_key";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        let old = user_token(&mint_secret());
        let old_hash = sha256_hex(&old);
        let user_id = seed_user(&pool, &old_hash).await;
        register(&pool, user_id, &old_hash, "user").await;

        let mut lock = pool.begin().await.unwrap();
        let holder: i32 =
            sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *lock).await.unwrap();
        sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .execute(&mut *lock)
            .await
            .unwrap();

        let rotations: Vec<_> = (0..2)
            .map(|_| {
                let pool = pool.clone();
                tokio::spawn(async move { rotate_primary(&pool, user_id).await.unwrap() })
            })
            .collect();
        let probe = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while waiting_behind(&probe, holder).await < 2 {
            assert!(std::time::Instant::now() < deadline, "both rotations queue on the user row");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        lock.commit().await.unwrap();

        let mut tokens = Vec::new();
        for rotation in rotations {
            tokens.push(rotation.await.unwrap());
        }
        assert!(!resolves(&pool, &old).await, "the original key is retired");
        let mut live = Vec::new();
        for token in &tokens {
            if resolves(&pool, token).await {
                live.push(sha256_hex(token));
            }
        }
        assert_eq!(live.len(), 1, "two concurrent rotations left {} live primary keys", live.len());
        let primary: String = sqlx::query_scalar("SELECT key_hash FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(live[0], primary, "the live key is the one users.key_hash names");
    }

    async fn register(pool: &sqlx::PgPool, user_id: Uuid, hash: &str, kind: &str) -> Uuid {
        cctui_server_kernel::auth::register_key(
            pool,
            cctui_server_kernel::auth::NewKey {
                user_id,
                key_hash: hash,
                key_preview: Some("prev"),
                label: Some("primary"),
                kind,
                machine_id: None,
                dispatcher_id: None,
                session_id: None,
                passkey_id: None,
            },
            cctui_server_kernel::key_authority::Grant::fixture(std::iter::once(Scope::Read), None),
        )
        .await
        .unwrap()
    }

    /// `create_user` stores the primary secret in `users.key_hash` and in
    /// `auth_keys`; revoking the key row must retire both.
    #[tokio::test]
    async fn revoked_primary_key_stops_authenticating() {
        let name = "revoked_primary_key_stops_authenticating";
        let Some(pool) = test_pool(name).await else { return };
        let token = user_token(&mint_secret());
        let hash = sha256_hex(&token);
        let user_id = seed_user(&pool, &hash).await;
        let key_id = register(&pool, user_id, &hash, "user").await;
        assert!(resolves(&pool, &token).await, "the primary key works before revoke");

        let (retired_hash, retired) = revoke_rows(&pool, user_id, key_id).await.unwrap();
        assert_eq!(retired_hash, hash);
        assert!(retired.rows >= 2, "auth_keys and users.key_hash are both retired");

        assert!(!resolves(&pool, &token).await, "a revoked primary key must not authenticate");
        let still_primary: bool =
            sqlx::query_scalar("SELECT key_hash = $1 FROM users WHERE id = $2")
                .bind(&hash)
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!still_primary, "users.key_hash no longer holds the secret");
        let again = revoke_rows(&pool, user_id, key_id).await;
        assert_eq!(again.err().map(|e| e.status()), Some(StatusCode::NOT_FOUND));
    }

    /// Keys revoked before every revoke path retired the mirrors leave live
    /// legacy rows behind. An `auth_keys` row in any state wins over them.
    #[tokio::test]
    async fn a_key_revoked_in_auth_keys_never_falls_back_to_legacy_rows() {
        let name = "a_key_revoked_in_auth_keys_never_falls_back_to_legacy_rows";
        let Some(pool) = test_pool(name).await else { return };
        let primary = user_token(&mint_secret());
        let primary_hash = sha256_hex(&primary);
        let user_id = seed_user(&pool, &primary_hash).await;
        register(&pool, user_id, &primary_hash, "user").await;
        let (minted, _) = mint_dual_written_token(&pool, user_id).await;
        let machine = machine_token(&mint_secret());
        let machine_hash = sha256_hex(&machine);
        sqlx::query(
            "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
             VALUES ($1, $2, 'host', $3, 'persistent', 'prev')",
        )
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(&machine_hash)
        .execute(&pool)
        .await
        .unwrap();
        register(&pool, user_id, &machine_hash, "machine").await;
        for token in [&primary, &minted, &machine] {
            assert!(resolves(&pool, token).await, "each key works before revoke");
        }

        sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE user_id = $1")
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();

        for (token, which) in
            [(&primary, "users.key_hash"), (&minted, "user_tokens"), (&machine, "machines")]
        {
            assert!(!resolves(&pool, token).await, "a live {which} row must not revive the key");
        }
    }

    #[tokio::test]
    async fn revoking_a_dispatcher_key_retires_the_dispatcher() {
        let name = "revoking_a_dispatcher_key_retires_the_dispatcher";
        let Some(pool) = test_pool(name).await else { return };
        let user_id = seed_user(&pool, &format!("not-a-sha-{}", Uuid::new_v4())).await;
        let token = machine_token(&mint_secret());
        let hash = sha256_hex(&token);
        let dispatcher_id = Uuid::new_v4();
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
        let key_id = register(&pool, user_id, &hash, "dispatcher").await;
        sqlx::query("UPDATE auth_keys SET dispatcher_id = $1 WHERE id = $2")
            .bind(dispatcher_id)
            .bind(key_id)
            .execute(&pool)
            .await
            .unwrap();

        let (_, retired) = revoke_rows(&pool, user_id, key_id).await.unwrap();
        assert_eq!(retired.dispatchers, vec![dispatcher_id], "its live socket gets evicted");
        let revoked: bool =
            sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM dispatchers WHERE id = $1")
                .bind(dispatcher_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(revoked, "the dispatcher row the socket authenticates against is revoked");
        assert!(!resolves(&pool, &token).await);
    }
}
