//! Which preset started a session, and what set the preset off.
//!
//! A run is written under its launch key and taken by the session that
//! registers for it. Children take over their parent's row in the database.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

/// The key of a run in a listed session's `metadata`.
pub const METADATA_KEY: &str = "preset_run";

/// Record that the batch `batch_id` starts a session for a preset.
/// Best-effort: a failure costs the session its mark, never its launch.
pub async fn remember(pool: &PgPool, batch_id: Uuid, preset_id: Option<Uuid>, name: &str) {
    let done = sqlx::query(
        "INSERT INTO session_runs (spawn_key, preset_id, preset_name, trigger) \
         SELECT e.batch_id::text, $2, $3, \
                CASE WHEN e.source = 'outcome' THEN 'chain' \
                     WHEN e.source <> 'schedule' THEN 'inbox' \
                     WHEN e.payload ->> 'manual' = 'true' THEN 'run_now' \
                     ELSE 'cron' END \
           FROM inbox_events e WHERE e.batch_id = $1 ORDER BY e.seq LIMIT 1 \
         ON CONFLICT (spawn_key) DO NOTHING",
    )
    .bind(batch_id)
    .bind(preset_id)
    .bind(name)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%batch_id, error = %e, "could not record the preset's run");
    }
}

/// Give the session that registered the run its launch was recorded for. A
/// Claude session registers under the id it was launched with and names no other
/// key, so its run is found through the launch.
pub async fn claim(pool: &PgPool, session_id: &str, spawn_key: Option<&str>) {
    let done = sqlx::query(
        "WITH keys AS (SELECT $1 AS key UNION SELECT $2 \
                       UNION SELECT command_id::text FROM machine_launches WHERE session_id = $1), \
              gone AS (DELETE FROM session_runs \
                        WHERE session_id IS NULL AND created_at < now() - interval '1 day' \
                          AND spawn_key NOT IN (SELECT key FROM keys)) \
         UPDATE session_runs SET session_id = $1 \
          WHERE spawn_key = (SELECT r.spawn_key FROM session_runs r \
                              WHERE r.spawn_key IN (SELECT key FROM keys) \
                                AND r.session_id IS NULL LIMIT 1) \
            AND NOT EXISTS (SELECT 1 FROM session_runs r WHERE r.session_id = $1)",
    )
    .bind(session_id)
    .bind(spawn_key.unwrap_or(session_id))
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "could not mark the preset's session");
    }
}

const BACKFILL_BATCH: i64 = 500;

/// Find the past runs whose first prompt opens with the inbox marker.
///
/// One pod reads one batch at a time, newest sessions first, until the cursor
/// of the migration is used up.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn backfill(pool: &PgPool) {
    if let Err(e) = backfill_batch(pool, BACKFILL_BATCH).await {
        tracing::warn!(error = %e, "past preset runs not read, trying again");
    }
}

/// Whether there is more to read.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn backfill_batch(pool: &PgPool, limit: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let cursor: Option<(DateTime<Utc>, String)> = sqlx::query_as(
        "SELECT before_at, before_id FROM session_runs_backfill LIMIT 1 FOR UPDATE SKIP LOCKED",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some((before_at, before_id)) = cursor else { return Ok(false) };
    let batch: Vec<(String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, registered_at FROM sessions WHERE (registered_at, id) < ($1, $2) \
          ORDER BY registered_at DESC, id DESC LIMIT $3",
    )
    .bind(before_at)
    .bind(before_id)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    let Some((last_id, last_at)) = batch.last().cloned() else {
        sqlx::query("DELETE FROM session_runs_backfill").execute(&mut *tx).await?;
        tx.commit().await?;
        return Ok(false);
    };
    let ids: Vec<String> = batch.into_iter().map(|(id, _)| id).collect();
    sqlx::query(MARKED_SQL).bind(&ids).execute(&mut *tx).await?;
    sqlx::query(NESTED_SQL).bind(&ids).execute(&mut *tx).await?;
    sqlx::query("UPDATE session_runs_backfill SET before_at = $1, before_id = $2")
        .bind(last_at)
        .bind(last_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

const MARKED_SQL: &str = "\
    INSERT INTO session_runs (spawn_key, session_id, trigger, created_at) \
    SELECT 'past:' || s.id, s.id, 'inbox', s.registered_at FROM sessions s \
      JOIN LATERAL (SELECT COALESCE(e.payload ->> 'text', e.payload ->> 'content') AS text \
                      FROM stream_events e \
                     WHERE e.session_id = s.id AND e.event_type = 'message' \
                       AND e.payload ->> 'role' = 'user' \
                     ORDER BY e.created_at, e.id LIMIT 1) first ON true \
     WHERE s.id = ANY($1) AND first.text ~ '(^|\\n)\\[cctui inbox: [0-9]+ events?\\]' \
    ON CONFLICT DO NOTHING";

const NESTED_SQL: &str = "\
    INSERT INTO session_runs (spawn_key, session_id, preset_id, preset_name, trigger, created_at) \
    WITH RECURSIVE nested AS ( \
        SELECT s.id, r.preset_id, r.preset_name, r.trigger, s.registered_at, 1 AS depth \
          FROM session_runs r JOIN sessions s ON s.parent_id = r.session_id \
         WHERE r.session_id = ANY($1) AND r.spawn_key = 'past:' || r.session_id \
           AND COALESCE(s.metadata ->> 'relation', '') NOT IN ('followup', 'fork', 'detached') \
        UNION ALL \
        SELECT s.id, n.preset_id, n.preset_name, n.trigger, s.registered_at, n.depth + 1 \
          FROM nested n JOIN sessions s ON s.parent_id = n.id \
         WHERE COALESCE(s.metadata ->> 'relation', '') NOT IN ('followup', 'fork', 'detached') \
           AND n.depth < 20) \
    SELECT 'child:' || id, id, preset_id, preset_name, trigger, registered_at FROM nested \
    ON CONFLICT DO NOTHING";

/// The run each of `session_ids` belongs to, as its `metadata` shows it.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn of_sessions(
    pool: &PgPool,
    session_ids: &[String],
) -> sqlx::Result<HashMap<String, Value>> {
    let rows: Vec<(String, Option<Uuid>, String, String)> = sqlx::query_as(
        "SELECT session_id, preset_id, preset_name, trigger FROM session_runs \
          WHERE session_id = ANY($1)",
    )
    .bind(session_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(session, preset_id, name, trigger)| {
            let run =
                serde_json::json!({ "preset_id": preset_id, "name": name, "trigger": trigger });
            (session, run)
        })
        .collect())
}

/// Whose sessions a search returns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartedBy {
    #[default]
    All,
    /// Started by a person.
    Mine,
    /// Started by a preset, or a child of such a session.
    Scheduled,
}

impl StartedBy {
    /// The condition on session `s`, led by `AND`; empty for all.
    #[must_use]
    pub const fn filter(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Mine => {
                " AND NOT EXISTS (SELECT 1 FROM session_runs sr WHERE sr.session_id = s.id)"
            }
            Self::Scheduled => {
                " AND EXISTS (SELECT 1 FROM session_runs sr WHERE sr.session_id = s.id)"
            }
        }
    }
}
