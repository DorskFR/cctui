//! Prompts an agent is blocked on. The table is the shared truth; each pod's
//! [`PermissionStore`] follows it, so a restart or a missed relay loses none.

use cctui_proto::adapter::WORKSPACE_TRUST_TOOL;
use cctui_proto::ws::ServerEvent;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json;

use crate::context::SessionsContext;

/// Longest a prompt is kept with neither an answer nor the end of its session.
const KEEP_DAYS: i32 = 7;

/// `(session, kind, request)` of a prompt event, raised or settled.
fn key(event: &ServerEvent) -> Option<(&str, &'static str, &str)> {
    match event {
        ServerEvent::PermissionRequest { session_id, request_id, .. }
        | ServerEvent::PermissionResolved { session_id, request_id } => {
            Some((session_id, "permission", request_id))
        }
        ServerEvent::AskQuestion { session_id, .. } | ServerEvent::AskResolved { session_id } => {
            Some((session_id, "question", ""))
        }
        ServerEvent::PlanRequest { session_id, .. } | ServerEvent::PlanResolved { session_id } => {
            Some((session_id, "plan", ""))
        }
        _ => None,
    }
}

/// A Claude Code worker shows one permission prompt at a time and numbers them
/// `<worker>#perm<n>`; the count restarts with the daemon.
fn worker_slot(request_id: &str) -> Option<&str> {
    request_id.rsplit_once("#perm").map(|(worker, _)| worker)
}

async fn save(pool: &PgPool, event: &ServerEvent) -> sqlx::Result<()> {
    let Some((session, kind, request)) = key(event) else { return Ok(()) };
    sqlx::query(
        "INSERT INTO open_prompts (session_id, kind, request_id, event) \
         SELECT $1, $2, $3, $4 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = $1) \
         ON CONFLICT (session_id, kind, request_id) \
         DO UPDATE SET event = EXCLUDED.event, raised_at = now()",
    )
    .bind(session)
    .bind(kind)
    .bind(request)
    .bind(Json(event))
    .execute(pool)
    .await
    .map(drop)
}

async fn delete(pool: &PgPool, event: &ServerEvent) -> sqlx::Result<()> {
    let Some((session, kind, request)) = key(event) else { return Ok(()) };
    sqlx::query("DELETE FROM open_prompts WHERE session_id = $1 AND kind = $2 AND request_id = $3")
        .bind(session)
        .bind(kind)
        .bind(request)
        .execute(pool)
        .await
        .map(drop)
}

/// Park a prompt and show it to every client.
pub async fn raise<S: SessionsContext>(state: &S, event: ServerEvent) {
    if let ServerEvent::PermissionRequest { session_id, request_id, .. } = &event
        && let Some(worker) = worker_slot(request_id)
    {
        let replaced: Vec<String> = {
            let store = state.permission_store().read().await;
            store
                .list_pending()
                .into_iter()
                .filter(|p| p.session_id == *session_id && p.request_id != *request_id)
                .filter(|p| worker_slot(&p.request_id) == Some(worker))
                .map(|p| p.request_id)
                .collect()
        };
        for request_id in replaced {
            let session_id = session_id.clone();
            settle(state, ServerEvent::PermissionResolved { session_id, request_id }).await;
        }
    }
    state.permission_store().write().await.apply(&event, Utc::now());
    if let Err(e) = save(state.pool(), &event).await {
        tracing::error!("open prompt not saved: {e}");
    }
    state.bus().publish_server(event);
}

/// Drop a prompt that was answered or went away, and tell every client.
pub async fn settle<S: SessionsContext>(state: &S, event: ServerEvent) {
    state.permission_store().write().await.apply(&event, Utc::now());
    if let Err(e) = delete(state.pool(), &event).await {
        tracing::error!("open prompt not removed: {e}");
    }
    state.bus().publish_server(event);
}

fn resolution(session_id: String, kind: &str, request_id: String) -> ServerEvent {
    match kind {
        "question" => ServerEvent::AskResolved { session_id },
        "plan" => ServerEvent::PlanResolved { session_id },
        _ => ServerEvent::PermissionResolved { session_id, request_id },
    }
}

/// Prompts nobody can answer any more: the session is over, or its worker went
/// on without the daemon seeing the prompt close.
async fn dead(pool: &PgPool) -> sqlx::Result<Vec<(String, String, String)>> {
    sqlx::query_as(
        "SELECT p.session_id, p.kind, p.request_id \
         FROM open_prompts p JOIN sessions s ON s.id = p.session_id \
         WHERE s.status IN ('archived', 'ended', 'failed') \
            OR p.raised_at < now() - make_interval(days => $1) \
            OR (p.request_id LIKE '%#perm%' AND p.event ->> 'tool_name' <> $2 \
                AND s.tempo IS DISTINCT FROM 'blocked' \
                AND p.raised_at < now() - interval '1 minute')",
    )
    .bind(KEEP_DAYS)
    .bind(WORKSPACE_TRUST_TOOL)
    .fetch_all(pool)
    .await
}

/// Every open prompt, oldest first.
pub async fn list(pool: &PgPool) -> sqlx::Result<Vec<(ServerEvent, DateTime<Utc>)>> {
    let rows: Vec<(serde_json::Value, DateTime<Utc>)> =
        sqlx::query_as("SELECT event, raised_at FROM open_prompts ORDER BY raised_at, session_id")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(event, at)| match serde_json::from_value(event) {
            Ok(event) => Some((event, at)),
            Err(e) => {
                tracing::warn!("open prompt not readable: {e}");
                None
            }
        })
        .collect())
}

/// Close dead prompts, then bring this pod's store in line with the table.
pub async fn sweep<S: SessionsContext>(state: &S) {
    match dead(state.pool()).await {
        Ok(rows) => {
            for (session_id, kind, request_id) in rows {
                settle(state, resolution(session_id, &kind, request_id)).await;
            }
        }
        Err(e) => tracing::error!("db error (dead prompts): {e}"),
    }
    let asked = Utc::now();
    match list(state.pool()).await {
        Ok(open) => state.permission_store().write().await.follow(&open, asked),
        Err(e) => tracing::error!("db error (open prompts): {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_requests_share_a_slot() {
        assert_eq!(worker_slot("ab12#perm3"), Some("ab12"));
        assert_eq!(worker_slot("call_7f"), None);
    }
}
