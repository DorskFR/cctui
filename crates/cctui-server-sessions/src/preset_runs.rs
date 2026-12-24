//! Which preset started a session, and what set the preset off.
//!
//! A run is written under its launch key and taken by the session that
//! registers for it. Children take over their parent's row in the database.

use std::collections::HashMap;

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

/// Give the session that registered the run its launch was recorded for.
pub async fn claim(pool: &PgPool, session_id: &str, spawn_key: Option<&str>) {
    let done = sqlx::query(
        "WITH gone AS (DELETE FROM session_runs \
                        WHERE session_id IS NULL AND created_at < now() - interval '1 day' \
                          AND spawn_key NOT IN ($1, $2)) \
         UPDATE session_runs SET session_id = $1 \
          WHERE spawn_key = (SELECT r.spawn_key FROM session_runs r \
                              WHERE r.spawn_key IN ($1, $2) AND r.session_id IS NULL LIMIT 1) \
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

/// The run each of `session_ids` belongs to, as its `metadata` shows it.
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
