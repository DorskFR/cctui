use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use uuid::Uuid;

use crate::auth::{AuthContext, mint_secret, sha256_hex, user_token};
use crate::context::SessionsContext;
use crate::error::AppError;

pub use cctui_proto::api::admin::{MintTokenRequest, MintTokenResponse};

// ---- /api/v1/users/{id}/tokens ----

/// Only a human credential may mint a human token: a machine or dispatcher key
/// would otherwise escalate itself. Admin may mint for anyone, a user only for
/// itself.
fn authorize_token_mint(ctx: &AuthContext, human: bool, user_id: Uuid) -> Result<(), &'static str> {
    if !human || ctx.machine_id.is_some() {
        return Err("only a user credential can mint user tokens");
    }
    if !ctx.is_admin() && ctx.user_id != user_id {
        return Err("cannot mint tokens for another user");
    }
    Ok(())
}

pub async fn mint_user_token<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(user_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<MintTokenRequest>,
) -> Result<Json<MintTokenResponse>, AppError> {
    let human = crate::auth::is_human_credential(state.pool(), &ctx).await?;
    authorize_token_mint(&ctx, human, user_id)
        .map_err(|msg| AppError::new(StatusCode::FORBIDDEN, msg))?;
    let credential = crate::auth::bearer_or_cookie(&headers)
        .map(|token| sha256_hex(&token))
        .ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED, "no credential presented"))?;

    let mut tx = state.pool().begin().await?;
    let caller =
        cctui_server_kernel::key_authority::lock_caller(&mut tx, &ctx, &credential, user_id)
            .await?
            .ok_or_else(|| {
                AppError::new(StatusCode::UNAUTHORIZED, "this key is no longer valid")
            })?;
    authorize_token_mint(&caller, human, user_id)
        .map_err(|msg| AppError::new(StatusCode::FORBIDDEN, msg))?;
    let ceiling = crate::store::acls::user_ceiling(&mut *tx, user_id).await?;
    let grant = cctui_server_kernel::key_authority::Grant::delegated(
        &caller,
        &ceiling,
        ceiling.iter().copied(),
        req.expires_at,
    );
    let expires_at = grant.expires_at();
    let token = user_token(&mint_secret());
    let hash = sha256_hex(&token);
    let preview = crate::auth::token_preview(&token);
    sqlx::query(
        "INSERT INTO user_tokens (user_id, token_hash, label, expires_at, token_preview) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(user_id)
    .bind(&hash)
    .bind(req.label.as_deref())
    .bind(expires_at)
    .bind(&preview)
    .execute(&mut *tx)
    .await?;
    crate::auth::register_key(
        &mut *tx,
        crate::auth::NewKey {
            user_id,
            key_hash: &hash,
            key_preview: Some(&preview),
            label: req.label.as_deref(),
            kind: "user",
            machine_id: None,
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        },
        grant,
    )
    .await?;
    tx.commit().await?;

    Ok(Json(MintTokenResponse { token, label: req.label, expires_at }))
}

#[cfg(test)]
mod mint_token_tests {

    use super::{AuthContext, Uuid, authorize_token_mint};
    use crate::auth::Scope;

    fn ctx(user_id: Uuid, machine: bool, scopes: &[Scope]) -> AuthContext {
        AuthContext {
            user_id,
            key_id: Uuid::new_v4(),
            machine_id: machine.then(Uuid::new_v4),
            scopes: scopes.iter().copied().collect(),
            expires_at: None,
        }
    }

    #[test]
    fn machine_key_cannot_mint_for_its_own_user() {
        let uid = Uuid::new_v4();
        assert!(authorize_token_mint(&ctx(uid, true, &Scope::all()), true, uid).is_err());
        assert!(authorize_token_mint(&ctx(uid, false, &[Scope::Read]), true, uid).is_ok());
    }

    #[test]
    fn dispatcher_key_cannot_mint_for_its_own_user() {
        let uid = Uuid::new_v4();
        let dispatcher = ctx(uid, false, &[Scope::Read, Scope::Dispatch]);
        assert!(authorize_token_mint(&dispatcher, false, uid).is_err());
    }

    #[test]
    fn only_admin_mints_for_another_user() {
        let target = Uuid::new_v4();
        let other = Uuid::new_v4();
        assert!(authorize_token_mint(&ctx(other, false, &[Scope::Read]), true, target).is_err());
        assert!(authorize_token_mint(&ctx(other, false, &Scope::all()), true, target).is_ok());
    }
}
