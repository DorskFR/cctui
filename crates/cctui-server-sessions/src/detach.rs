//! Detached sessions: started by another session, but the user's own.
//!
//! `parent_id` stays as the origin; `metadata.relation` says that the session
//! does not nest under it. Its spawn limits and its place in the quota stay.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::DetachChildRequest;
use cctui_server_kernel::store::sessions::DETACHED;
use sqlx::PgPool;

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::events::{Actor, Event, kind};

/// Remember that the session spawned under `spawn_key` starts detached. The
/// harness may choose its own session id, so this waits for the registration.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn remember_intent(pool: &PgPool, spawn_key: &str) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO session_detach_intents (spawn_key) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(spawn_key)
        .execute(pool)
        .await
        .map(|_| ())
}

/// The session that just registered takes the relation its spawn asked for.
pub async fn claim_intent(pool: &PgPool, session_id: &str, spawn_key: Option<&str>) {
    let claimed = sqlx::query(
        "WITH intent AS (DELETE FROM session_detach_intents \
                          WHERE spawn_key IN ($1, $2) OR created_at < now() - interval '6 hours' \
                          RETURNING spawn_key) \
         UPDATE sessions SET metadata = COALESCE(metadata, '{}'::jsonb) \
                || jsonb_build_object('relation', $3::text) \
          WHERE id = $1 AND EXISTS (SELECT 1 FROM intent WHERE spawn_key IN ($1, $2))",
    )
    .bind(session_id)
    .bind(spawn_key.unwrap_or(session_id))
    .bind(DETACHED)
    .execute(pool)
    .await;
    if let Err(e) = claimed {
        tracing::warn!(%session_id, error = %e, "could not detach the session at its start");
    }
}

#[derive(Debug, sqlx::FromRow)]
struct Candidate {
    parent_id: Option<String>,
    relation: Option<String>,
    archived: bool,
    in_process: bool,
    short_lived: bool,
}

/// `agent_role`: a Codex thread its parent started itself.
const CANDIDATE_SQL: &str = "SELECT s.parent_id, s.metadata->>'relation' AS relation, \
        s.status = 'archived' AS archived, \
        COALESCE((s.metadata->>'subagent')::boolean, false) \
          OR COALESCE(s.metadata, '{}'::jsonb) ? 'agent_role' AS in_process, \
        COALESCE(m.kind, '') IN ('dispatch', 'ephemeral') AS short_lived \
   FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid WHERE s.id = $1";

fn refusal(c: &Candidate) -> Option<&'static str> {
    if c.archived {
        return Some("the session is archived");
    }
    if c.relation.as_deref() == Some(DETACHED) {
        return Some("the session is already detached");
    }
    if c.parent_id.is_none() || matches!(c.relation.as_deref(), Some("fork" | "followup")) {
        return Some("the session is not a child of another one");
    }
    if c.in_process {
        return Some("the subagent runs inside its parent's process and has no session of its own");
    }
    c.short_lived.then_some(
        "the session runs on a dispatched machine and would end with it; it cannot be detached",
    )
}

/// Turns the child `id` into a session of the user's own. Its turn goes on; a
/// call that waits for it is answered, and nothing is delivered later.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn detach<S: SessionsContext>(state: &S, id: &str, actor: Actor) -> Result<(), AppError> {
    let candidate: Option<Candidate> =
        sqlx::query_as(CANDIDATE_SQL).bind(id).fetch_optional(state.pool()).await?;
    let candidate = candidate.ok_or_else(|| AppError::not_found("session not found"))?;
    if let Some(why) = refusal(&candidate) {
        return Err(AppError::conflict(why));
    }
    sqlx::query(
        "UPDATE sessions SET metadata = COALESCE(metadata, '{}'::jsonb) \
                || jsonb_build_object('relation', $2::text) WHERE id = $1",
    )
    .bind(id)
    .bind(DETACHED)
    .execute(state.pool())
    .await?;
    {
        let mut registry = state.registry().write().await;
        if let Some(handle) = registry.get_mut(id)
            && let Some(metadata) = handle.session.metadata.as_object_mut()
        {
            metadata.insert("relation".to_owned(), DETACHED.into());
        }
    }
    crate::handover::tell_owner(state, id, None).await;
    crate::events::record(
        state,
        Event::new(kind::SESSION_DETACHED, actor)
            .session(id)
            .detail(serde_json::json!({ "parent_session_id": candidate.parent_id })),
    );
    tracing::info!(session_id = %id, parent = ?candidate.parent_id, "session detached");
    Ok(())
}

/// `POST /sessions/{id}/detach`.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn detach_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, AppError> {
    detach(&state, &session_id, Actor::User(ctx.user_id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/daemon/sessions/{id}/detach-child`: `{id}` lets go of a direct
/// child of its own.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn detach_child<S: SessionsContext>(
    State(state): State<S>,
    headers: axum::http::HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<DetachChildRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let caller = crate::routes::spawn_child::machine_user(&state, &headers).await?;
    let parent = state.load_parent(&session_id, caller).await?;
    let child = req.session_id.trim();
    let own: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND parent_id = $2 AND user_id = $3)",
    )
    .bind(child)
    .bind(&parent.session_id)
    .bind(caller)
    .fetch_one(state.pool())
    .await?;
    if !own {
        return Err(AppError::not_found("no such child of this session"));
    }
    cctui_server_kernel::isolation::refuse_apart_sessions(
        state.pool(),
        &parent.session_id,
        &[child.to_owned()],
    )
    .await?;
    detach(&state, child, Actor::Agent(parent.session_id)).await?;
    Ok(Json(serde_json::json!({ "detached": child })))
}
