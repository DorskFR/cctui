//! The saved versions of a context item.

use axum::extract::{Path, State};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::{ContextItem, ContextItemSpec, spec_of};
use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use cctui_proto::api::context::ContextRevision;

type Row =
    (i32, Jsonb<ContextItemSpec>, Option<String>, Option<Uuid>, Option<String>, DateTime<Utc>);

/// Versions kept per item; older ones are dropped as new ones land.
pub const MAX_REVISIONS: i32 = 50;

/// Record `item` as it now stands, saved or approved by `by_user`.
/// Best-effort: a save never fails on its history.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn keep(pool: &PgPool, item: &ContextItem, by_user: Option<Uuid>) {
    let done = sqlx::query(
        "WITH kept AS ( \
             INSERT INTO context_item_revisions \
                 (item_id, version, spec, by_session, by_user, created_at) \
             VALUES ($1, $2, $3, $4, $7, $5) ON CONFLICT DO NOTHING) \
         DELETE FROM context_item_revisions WHERE item_id = $1 AND version <= $2 - $6",
    )
    .bind(item.id)
    .bind(item.version)
    .bind(Jsonb(spec_of(item)))
    .bind(item.updated_by_session.as_deref())
    .bind(item.updated_at)
    .bind(MAX_REVISIONS)
    .bind(by_user)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(item = %item.id, version = item.version, error = %e, "revision not kept");
    }
}

/// [`keep`] for the row a write returned.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn kept(
    pool: &PgPool,
    item: Option<ContextItem>,
    by_user: Option<Uuid>,
) -> Result<Option<ContextItem>, sqlx::Error> {
    if let Some(item) = &item {
        keep(pool, item, by_user).await;
    }
    Ok(item)
}

/// Newest first; `None` when the item is not `user_id`'s.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn list(
    pool: &PgPool,
    user_id: Uuid,
    id: Uuid,
) -> Result<Option<Vec<ContextRevision>>, sqlx::Error> {
    let owned: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM context_items WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    if owned.is_none() {
        return Ok(None);
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT r.version, r.spec, r.by_session, r.by_user, u.name, r.created_at \
           FROM context_item_revisions r LEFT JOIN users u ON u.id = r.by_user \
          WHERE r.item_id = $1 ORDER BY r.version DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    Ok(Some(
        rows.into_iter()
            .map(|(version, spec, by_session, by_user, by_user_name, created_at)| ContextRevision {
                version,
                spec: spec.0,
                by_session,
                by_user,
                by_user_name,
                created_at,
            })
            .collect(),
    ))
}

/// `GET /context/{id}/revisions`.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list_revisions<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<ContextRevision>>, AppError> {
    let owner = super::editable(state.pool(), &ctx, id).await?.user_id;
    list(state.pool(), owner, id)
        .await?
        .map(Json)
        .ok_or_else(|| AppError::not_found("context item not found"))
}
