//! The room a child session joins as it starts, named by its parent.

use sqlx::PgPool;
use uuid::Uuid;

use crate::context::SessionsContext;

/// Kept under the launch key: the harness may choose its own session id.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn remember(pool: &PgPool, spawn_key: &str, room: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO session_room_intents (spawn_key, room_id) VALUES ($1, $2) \
         ON CONFLICT (spawn_key) DO UPDATE SET room_id = EXCLUDED.room_id",
    )
    .bind(spawn_key)
    .bind(room)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Puts the session that just registered into the room its launch named. Best
/// effort: a child that finds the room gone still does its work.
pub async fn claim<S: SessionsContext>(state: &S, session_id: &str, spawn_key: Option<&str>) {
    let rooms: sqlx::Result<Vec<(String, Uuid)>> = sqlx::query_as(
        "DELETE FROM session_room_intents \
          WHERE spawn_key IN ($1, $2) OR created_at < now() - interval '6 hours' \
         RETURNING spawn_key, room_id",
    )
    .bind(session_id)
    .bind(spawn_key.unwrap_or(session_id))
    .fetch_all(state.pool())
    .await;
    let named = match rooms {
        Ok(rooms) => {
            rooms.into_iter().find(|(key, _)| key == session_id || Some(key.as_str()) == spawn_key)
        }
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "the child's room could not be read");
            return;
        }
    };
    let Some((_, room)) = named else { return };
    match state.join_room_at_start(session_id, room).await {
        Ok(()) => tracing::info!(%session_id, %room, "child joined its parent's room"),
        Err(e) => tracing::warn!(%session_id, %room, error = %e, "child did not join the room"),
    }
}
