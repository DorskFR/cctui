//! A message to an archived session takes it out of the archive.
//!
//! The daemon ends every job whose session is archived, so a message that only
//! started the session again would see it ended in the middle of its work.

use std::time::Duration;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::context::SessionsContext;
use crate::error::AppError;
use crate::events::{self, Actor, Event, kind};
use crate::undo_window::UNDO_WINDOW;

/// How long ending the worker and removing its job may take.
const TEARDOWN: Duration = Duration::from_secs(30);

pub const JUST_ARCHIVED: &str = "this session was archived a moment ago and its job is being \
                                 removed: send the message again in a minute";
pub const MAY_NOT_REVIVE: &str =
    "this session is archived, and this key may not take it out of the archive";

/// What the archive said of a session a message took out of it.
#[derive(Debug, sqlx::FromRow)]
pub struct Revived {
    back: bool,
    archived_at: Option<DateTime<Utc>>,
    archived_by: Option<String>,
}

/// Takes `session_id` out of the archive right before a message is sent to it.
/// `None` when it was not archived.
///
/// Committed before the message goes out, so no clean-up sees the session
/// archived and running. Refused while its files may be going: nothing is taken
/// back half way.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn take_back<S: SessionsContext>(
    state: &S,
    session_id: &str,
    may_revive: bool,
) -> Result<Option<Revived>, AppError> {
    let was: Option<Revived> = sqlx::query_as(
        "WITH was AS ( \
             SELECT id, archived_at, archived_by FROM sessions \
              WHERE id = $1 AND status = 'archived' FOR UPDATE), \
         back AS ( \
             UPDATE sessions s SET status = 'inactive', archived_by = NULL FROM was \
              WHERE s.id = was.id AND $2 \
                AND COALESCE(was.archived_at, '-infinity') < now() - make_interval(secs => $3) \
             RETURNING s.id) \
         SELECT EXISTS (SELECT 1 FROM back) AS back, archived_at, archived_by FROM was",
    )
    .bind(session_id)
    .bind(may_revive)
    .bind((UNDO_WINDOW + TEARDOWN).as_secs_f64())
    .fetch_optional(state.pool())
    .await?;
    let Some(was) = was else { return Ok(None) };
    if !was.back {
        return Err(AppError::conflict(if may_revive { JUST_ARCHIVED } else { MAY_NOT_REVIVE }));
    }
    crate::routes::sessions::regrant_spawn_capability(state, session_id).await;
    Ok(Some(was))
}

/// The message is `sent`, or reached nobody and the session is archived as before.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn settle<S: SessionsContext>(
    state: &S,
    session_id: &str,
    revived: Option<Revived>,
    by: Uuid,
    sent: bool,
) {
    let Some(was) = revived else { return };
    if sent {
        state.fill_spawner(session_id, by).await;
        tracing::info!(%session_id, "a message took the session out of the archive");
        events::record(
            state,
            Event::new(kind::SESSION_UNARCHIVED, Actor::User(by))
                .session(session_id)
                .detail(serde_json::json!({ "origin": "message" })),
        );
        return;
    }
    let archived = sqlx::query(
        "UPDATE sessions SET status = 'archived', archived_at = $2, archived_by = $3 \
          WHERE id = $1 AND status = 'inactive'",
    )
    .bind(session_id)
    .bind(was.archived_at)
    .bind(was.archived_by)
    .execute(state.pool())
    .await;
    if let Err(err) = archived {
        tracing::warn!(%session_id, %err, "a session nothing was sent to stays out of the archive");
    }
}
