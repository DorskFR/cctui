//! A Claude Code session whose context is full answers every turn with
//! [`NOTICE`] and never recovers. It is continued in a follow-up made from the
//! transcript, pinned or not, with what arrived since.

use cctui_proto::api::followup::{FollowupReason, FollowupRequest};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auto_followup::{acting_ctx, start};
use crate::context::SessionsContext;
use crate::followup::nests_under_parent;
use crate::live_sessions::live_sessions_predicate;

/// What Claude Code writes as the whole reply, flagged `prompt_too_long` in
/// its own transcript.
pub const NOTICE: &str = "Prompt is too long";
/// Time for a `/compact` by hand before the sweep steps in.
const GRACE_SECS: i64 = 20;
const LOOKBACK_SECS: i64 = 24 * 3600;
const BATCH: i64 = 20;
const TRIES: i64 = 3;

/// `$1` one session or NULL for all, `$2` grace, `$3` look-back, `$4` tries,
/// `$5` batch. The last reply of a full session is the notice, and nothing
/// compacted it since.
pub const FULL_SQL: &str = concat!(
    "SELECT s.id, s.user_id, last.id AS notice_id, \
            (SELECT count(*) FROM session_followup_ops o WHERE o.source_session_id = s.id) AS ops \
     FROM sessions s \
     JOIN LATERAL ( \
        SELECT e.id, e.event_type, e.payload->>'text' AS text, \
               e.created_at \
        FROM stream_events e \
        WHERE e.session_id = s.id AND (e.event_type IN ('tool_use', 'compact_summary') \
              OR (e.event_type = 'message' AND e.payload->>'role' = 'assistant')) \
        ORDER BY e.id DESC LIMIT 1) last ON true \
     WHERE ",
    live_sessions_predicate!("s"),
    " AND ($1::text IS NULL OR s.id = $1) \
      AND s.adapter_id = 'claude-code' AND s.status IN ('new', 'active', 'inactive') \
      AND s.ended_at IS NULL AND s.last_heartbeat > now() - interval '10 minutes' \
      AND NOT (s.parent_id IS NOT NULL AND ",
    nests_under_parent!("s"),
    ") \
      AND last.event_type = 'message' AND btrim(last.text) = 'Prompt is too long' \
      AND last.created_at < now() - make_interval(secs => $2) \
      AND last.created_at > now() - make_interval(secs => $3) \
      AND NOT EXISTS (SELECT 1 FROM session_followup_ops o WHERE o.source_session_id = s.id \
                      AND o.state IN ('pending', 'queued', 'registered')) \
      AND (SELECT count(*) FROM session_followup_ops o WHERE o.source_session_id = s.id \
           AND o.state = 'failed' AND o.created_at > now() - interval '1 hour') < $4 \
     ORDER BY last.id LIMIT $5"
);

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Full {
    pub id: String,
    pub user_id: Option<Uuid>,
    pub notice_id: i64,
    /// Follow-ups tried so far; part of the key, so two servers start one.
    pub ops: i64,
}

async fn find(pool: &PgPool, id: Option<&str>, grace: i64, tries: i64) -> sqlx::Result<Vec<Full>> {
    #[allow(clippy::cast_precision_loss)]
    sqlx::query_as(FULL_SQL)
        .bind(id)
        .bind(grace as f64)
        .bind(LOOKBACK_SECS as f64)
        .bind(tries)
        .bind(BATCH)
        .fetch_all(pool)
        .await
}

/// What a full session never answered; `None` when it isn't full. A message
/// to a full session would be lost, so it goes to a follow-up with these.
pub async fn missed(pool: &PgPool, session_id: &str) -> Option<Vec<String>> {
    let found = async {
        if find(pool, Some(session_id), 0, i64::MAX).await?.is_empty() {
            return Ok(None);
        }
        unanswered(pool, session_id).await.map(Some)
    };
    found.await.unwrap_or_else(|e: sqlx::Error| {
        tracing::warn!(%session_id, error = %e, "full session check failed");
        None
    })
}

/// What was said to the session since its last real reply, each once. The
/// harness's own notices of finished background jobs are left out.
pub async fn unanswered(pool: &PgPool, session_id: &str) -> sqlx::Result<Vec<String>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT e.payload->>'text' FROM stream_events e \
         WHERE e.session_id = $1 AND e.event_type = 'message' AND e.payload->>'role' = 'user' \
           AND COALESCE(btrim(e.payload->>'text'), '') <> '' \
           AND e.payload->>'text' NOT LIKE '<task-notification>%' \
           AND e.id > COALESCE((SELECT max(p.id) FROM stream_events p \
                WHERE p.session_id = $1 AND (p.event_type = 'tool_use' \
                  OR (p.event_type = 'message' AND p.payload->>'role' = 'assistant' \
                      AND btrim(p.payload->>'text') <> $2))), 0) \
         ORDER BY e.id",
    )
    .bind(session_id)
    .bind(NOTICE)
    .fetch_all(pool)
    .await?;
    let mut out: Vec<String> = Vec::with_capacity(rows.len());
    for text in rows {
        if !out.contains(&text) {
            out.push(text);
        }
    }
    Ok(out)
}

#[must_use]
pub fn instruction(missed: &[String], new: Option<&str>) -> String {
    let mut parts: Vec<&str> = missed.iter().map(String::as_str).collect();
    if let Some(new) = new.filter(|n| !missed.iter().any(|m| m == n)) {
        parts.push(new);
    }
    parts.join("\n\n")
}

pub async fn sweep<S: SessionsContext>(state: &S) {
    let full = match find(state.pool(), None, GRACE_SECS, TRIES).await {
        Ok(full) => full,
        Err(e) => {
            tracing::warn!(error = %e, "looking for full sessions failed");
            return;
        }
    };
    for session in full {
        if let Err(e) = follow_up(state, &session).await {
            tracing::warn!(session_id = %session.id, error = ?e, "a full session got no follow-up");
        }
    }
}

async fn follow_up<S: SessionsContext>(
    state: &S,
    session: &Full,
) -> Result<(), crate::error::AppError> {
    let Some(ctx) = acting_ctx(state, None, session.user_id).await? else { return Ok(()) };
    let req = FollowupRequest {
        instruction: instruction(&unanswered(state.pool(), &session.id).await?, None),
        reason: FollowupReason::Auto,
        archive_source: true,
        idempotency_key: format!("full:{}:{}", session.notice_id, session.ops),
    };
    if start(state, &ctx, &session.id, &req).await?.is_some() {
        tracing::info!(session_id = %session.id, "context full, follow-up started");
    }
    Ok(())
}
