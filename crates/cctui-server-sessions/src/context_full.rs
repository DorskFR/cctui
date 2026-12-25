//! A Claude Code session whose context is full answers every message with
//! "Prompt is too long" and never recovers.

use sqlx::PgPool;

/// A follow-up that was full before it worked this long would only be followed
/// by another full one.
const WORKED_SECS: f64 = 30.0 * 60.0;

/// `$1` session, `$2` the least time a follow-up worked. The messages after the
/// last real reply; no row unless the last reply is the notice and nothing
/// compacted the session since. The harness's own notices are left out.
const MISSED_SQL: &str = "WITH turns AS ( \
        SELECT e.id, e.created_at, e.event_type = 'message' \
               AND btrim(e.payload->>'text') = 'Prompt is too long' AS notice \
        FROM stream_events e \
        WHERE e.session_id = $1 AND (e.event_type IN ('tool_use', 'compact_summary') \
              OR (e.event_type = 'message' AND e.payload->>'role' = 'assistant'))) \
     SELECT ARRAY(SELECT e.payload->>'text' FROM stream_events e \
            WHERE e.session_id = $1 AND e.event_type = 'message' AND e.payload->>'role' = 'user' \
              AND COALESCE(btrim(e.payload->>'text'), '') <> '' \
              AND e.payload->>'text' NOT LIKE '<task-notification>%' \
              AND e.id > COALESCE((SELECT max(id) FROM turns WHERE NOT notice), 0) \
            ORDER BY e.id) \
     FROM sessions s \
     WHERE s.id = $1 AND s.adapter_id = 'claude-code' \
       AND (SELECT notice FROM turns ORDER BY id DESC LIMIT 1) \
       AND ((COALESCE(s.metadata->>'relation', '') <> 'followup' \
             AND NOT EXISTS (SELECT 1 FROM session_followup_ops o \
                             WHERE o.target_session_id = s.id)) \
            OR EXISTS (SELECT 1 FROM turns WHERE NOT notice \
                       AND created_at >= s.registered_at + make_interval(secs => $2)))";

/// What a full session never answered, each once; `None` when it isn't full.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn missed(pool: &PgPool, session_id: &str) -> Option<Vec<String>> {
    let found: sqlx::Result<Option<Vec<String>>> = sqlx::query_scalar(MISSED_SQL)
        .bind(session_id)
        .bind(WORKED_SECS)
        .fetch_optional(pool)
        .await;
    let texts = found.unwrap_or_else(|e| {
        tracing::warn!(%session_id, error = %e, "full session check failed");
        None
    })?;
    let mut once = Vec::with_capacity(texts.len());
    for text in texts {
        if !once.contains(&text) {
            once.push(text);
        }
    }
    Some(once)
}
