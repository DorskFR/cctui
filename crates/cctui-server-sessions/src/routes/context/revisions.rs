//! The saved versions of a context item.

use axum::extract::{Path, State};
use axum::http::StatusCode;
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

type Row = (i32, Jsonb<ContextItemSpec>, Option<String>, DateTime<Utc>);

/// Versions kept per item; older ones are dropped as new ones land.
pub const MAX_REVISIONS: i32 = 50;

/// Record `item` as it now stands. Best-effort: a save never fails on its
/// history.
pub async fn keep(pool: &PgPool, item: &ContextItem) {
    let done = sqlx::query(
        "WITH kept AS ( \
             INSERT INTO context_item_revisions (item_id, version, spec, by_session, created_at) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING) \
         DELETE FROM context_item_revisions WHERE item_id = $1 AND version <= $2 - $6",
    )
    .bind(item.id)
    .bind(item.version)
    .bind(Jsonb(spec_of(item)))
    .bind(item.updated_by_session.as_deref())
    .bind(item.updated_at)
    .bind(MAX_REVISIONS)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(item = %item.id, version = item.version, error = %e, "revision not kept");
    }
}

/// [`keep`] for the row a write returned.
pub async fn kept(
    pool: &PgPool,
    item: Option<ContextItem>,
) -> Result<Option<ContextItem>, sqlx::Error> {
    if let Some(item) = &item {
        keep(pool, item).await;
    }
    Ok(item)
}

/// Newest first; `None` when the item is not the caller's.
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
        "SELECT version, spec, by_session, created_at FROM context_item_revisions \
          WHERE item_id = $1 ORDER BY version DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    Ok(Some(
        rows.into_iter()
            .map(|(version, spec, by_session, created_at)| ContextRevision {
                version,
                spec: spec.0,
                by_session,
                created_at,
            })
            .collect(),
    ))
}

/// `GET /context/{id}/revisions`.
pub async fn list_revisions<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<ContextRevision>>, AppError> {
    list(state.pool(), ctx.user_id, id)
        .await?
        .map(Json)
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "context item not found"))
}
