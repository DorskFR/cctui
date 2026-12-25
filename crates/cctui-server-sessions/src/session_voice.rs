//! The voice and playback speed one session speaks with, kept beside its other
//! overrides. A follow-up and a fork go on in the same voice; a child the
//! agent starts does not.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cctui_proto::api::SessionListItem;
use cctui_proto::voice::VoiceOverride;
use cctui_proto::ws::ServerEvent;
use sqlx::PgPool;

use crate::context::SessionsContext;
use crate::error::AppError;

#[tracing::instrument(target = "otel", skip_all)]
pub async fn of_all(
    pool: &PgPool,
    session_ids: &[String],
) -> sqlx::Result<HashMap<String, VoiceOverride>> {
    let rows: Vec<(String, sqlx::types::Json<VoiceOverride>)> = sqlx::query_as(
        "SELECT session_key, voice FROM session_overrides \
          WHERE session_key = ANY($1) AND voice IS NOT NULL",
    )
    .bind(session_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id, voice)| (id, voice.0)).collect())
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn of(pool: &PgPool, session_id: &str) -> sqlx::Result<Option<VoiceOverride>> {
    let ids = [session_id.to_owned()];
    Ok(of_all(pool, &ids).await?.remove(session_id))
}

/// `false` when there is no such session; an empty override clears it.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn set(pool: &PgPool, session_id: &str, over: &VoiceOverride) -> sqlx::Result<bool> {
    let stored = (!over.is_empty()).then_some(sqlx::types::Json(over));
    let done = sqlx::query(
        "INSERT INTO session_overrides (session_key, voice) \
         SELECT id, $2::jsonb FROM sessions WHERE id = $1 \
         ON CONFLICT (session_key) DO UPDATE SET voice = EXCLUDED.voice, updated_at = now()",
    )
    .bind(session_id)
    .bind(stored)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Best-effort: a lost voice leaves the new session on its owner's.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn inherit(pool: &PgPool, new_key: &str, source: &str) {
    let done = sqlx::query(
        "INSERT INTO session_overrides (session_key, voice) \
         SELECT $1, voice FROM session_overrides WHERE session_key = $2 AND voice IS NOT NULL \
         ON CONFLICT (session_key) DO UPDATE SET voice = EXCLUDED.voice",
    )
    .bind(new_key)
    .bind(source)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%new_key, %source, error = %e, "the session's voice was not inherited");
    }
}

/// `PUT /sessions/{id}/voice`: both fields null clears the override.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn put_override<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
    Json(over): Json<VoiceOverride>,
) -> Result<Json<SessionListItem>, AppError> {
    let over = over.clean().map_err(|e| AppError::new(StatusCode::BAD_REQUEST, e))?;
    if !set(state.pool(), &session_id, &over).await? {
        return Err(AppError::new(StatusCode::NOT_FOUND, "session not found"));
    }
    let item = crate::routes::sessions::get_session(State(state.clone()), Path(session_id)).await?;
    // Other tabs and devices read the list again on it.
    state
        .bus()
        .publish_server(ServerEvent::Status { session_id: item.id.clone(), status: item.status });
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn over(voice: Option<&str>, speed: Option<f64>) -> VoiceOverride {
        VoiceOverride { voice: voice.map(str::to_owned), speed }
    }

    #[tokio::test]
    async fn a_sessions_voice_goes_to_what_continues_it_and_to_nothing_else() {
        let Some(url) = cctui_server_kernel::test_support::db_url("session_voice") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let [session, key, next, child] =
            ["session", "key", "next", "child"].map(|k| format!("{k}-{}", Uuid::new_v4()));
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir, status) \
             VALUES ($1, 'm', '/w', 'active')",
        )
        .bind(&session)
        .execute(&pool)
        .await
        .expect("session");

        assert_eq!(of(&pool, &session).await.expect("read"), None);
        let harper = over(Some("harper"), Some(1.5));
        assert!(set(&pool, &session, &harper).await.expect("set"));
        assert!(!set(&pool, "no-such-session", &harper).await.expect("set"));
        assert_eq!(of(&pool, "no-such-session").await.expect("read"), None);

        inherit(&pool, &key, &session).await;
        crate::session_overrides::claim(&pool, &next, Some(&key)).await;
        assert_eq!(of(&pool, &next).await.expect("read"), Some(harper), "across the new id");
        crate::session_overrides::inherit(&pool, &child, &session).await;
        assert_eq!(of(&pool, &child).await.expect("read"), None, "a child speaks as itself");

        assert!(set(&pool, &session, &over(None, None)).await.expect("clear"));
        assert_eq!(of(&pool, &session).await.expect("read"), None);
        sqlx::query("DELETE FROM session_overrides WHERE session_key = ANY($1)")
            .bind(vec![session.clone(), key, next, child])
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(session).execute(&pool).await.ok();
    }
}
