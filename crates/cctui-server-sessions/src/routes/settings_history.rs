//! `/api/v1/settings/history`: what a user's settings were before each change,
//! and the way back to one of them.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use cctui_proto::api::settings::{SettingsHistory, SettingsPayload, SettingsVersion};

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;

/// The newest versions are all kept.
pub const KEEP_NEWEST: i64 = 20;
/// Older ones thin out to one per hour, up to this age.
pub const KEEP_HOURLY_DAYS: i32 = 7;

/// Keep the copy `revision` names before `next` replaces it.
///
/// Runs in the transaction of that write. Sealed plugin tokens stay out: a
/// revoked one must not live on here.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn keep(
    tx: &mut sqlx::PgConnection,
    user_id: Uuid,
    revision: Option<&str>,
    next: &Value,
) -> Result<(), sqlx::Error> {
    let kept = sqlx::query(
        "INSERT INTO user_settings_history (user_id, version, data, saved_at) \
         SELECT user_id, version, data #- '{plugins,hostTokens}', updated_at FROM user_settings \
          WHERE user_id = $1 AND updated_at::text = $2 AND data IS DISTINCT FROM $3",
    )
    .bind(user_id)
    .bind(revision)
    .bind(next)
    .execute(&mut *tx)
    .await?;
    if kept.rows_affected() == 0 {
        return Ok(());
    }
    // The first copy replaced in an hour is the one the hour began with, so
    // many saves in a row cannot push out what was there before them.
    sqlx::query(
        "DELETE FROM user_settings_history h USING ( \
             SELECT id, replaced_at, \
                    row_number() OVER (ORDER BY replaced_at DESC, id DESC) AS nth, \
                    row_number() OVER (PARTITION BY date_trunc('hour', replaced_at) \
                                       ORDER BY replaced_at, id) AS nth_of_hour \
               FROM user_settings_history WHERE user_id = $1) v \
          WHERE h.id = v.id AND v.nth > $2 \
            AND (v.nth_of_hour > 1 OR v.replaced_at < now() - make_interval(days => $3))",
    )
    .bind(user_id)
    .bind(KEEP_NEWEST)
    .bind(KEEP_HOURLY_DAYS)
    .execute(&mut *tx)
    .await
    .map(drop)
}

/// A copy holds whatever the user once typed into a plugin's fields, and
/// putting one back can loosen what keeps sessions safe.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn person_only<S: SessionsContext>(state: &S, ctx: &AuthContext) -> Result<(), AppError> {
    if cctui_server_kernel::auth::is_human_credential(state.pool(), ctx).await? {
        return Ok(());
    }
    Err(AppError::new(StatusCode::FORBIDDEN, "only a person can open earlier settings"))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<SettingsHistory>, AppError> {
    person_only(&state, &ctx).await?;
    let rows: Vec<(i64, DateTime<Utc>, DateTime<Utc>, i64)> = sqlx::query_as(
        "SELECT id, saved_at, replaced_at, octet_length(data::text)::bigint \
           FROM user_settings_history WHERE user_id = $1 ORDER BY replaced_at DESC, id DESC",
    )
    .bind(ctx.user_id)
    .fetch_all(state.pool())
    .await?;
    let versions = rows
        .into_iter()
        .map(|(id, saved_at, replaced_at, bytes)| SettingsVersion {
            id,
            saved_at,
            replaced_at,
            bytes,
        })
        .collect();
    Ok(Json(SettingsHistory { versions }))
}

pub const OTHER_KEY: &str = "this version has a macro with a redacted part that this server cannot \
     read with its vault key. Nothing was put back";

/// Put an earlier copy back. An ordinary save: what it replaces is kept too.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn restore<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<i64>,
) -> Result<Json<SettingsPayload>, AppError> {
    person_only(&state, &ctx).await?;
    let (version, mut data): (i32, Value) = sqlx::query_as(
        "SELECT version, data FROM user_settings_history WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(ctx.user_id)
    .fetch_optional(state.pool())
    .await?
    .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "this version is no longer kept"))?;
    if !crate::macro_seal::all_open(&data) {
        return Err(AppError::conflict(OTHER_KEY));
    }
    crate::macro_seal::open(&mut data, crate::crypto::vault_key);
    let revision: Option<String> =
        sqlx::query_scalar("SELECT updated_at::text FROM user_settings WHERE user_id = $1")
            .bind(ctx.user_id)
            .fetch_optional(state.pool())
            .await?;
    super::settings::save(&state, &ctx, SettingsPayload { version, data, revision }).await.map(Json)
}
