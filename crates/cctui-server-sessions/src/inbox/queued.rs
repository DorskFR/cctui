use axum::Json;
use axum::http::StatusCode;
use cctui_proto::api::ApiError;
use chrono::{Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::Source;
use super::claim::BatchEvent;
use super::deliver::Outcome;
use super::store::{self, NewEvent};
use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::routes::spawn::{QueueTarget, SpawnFailure};

pub const EXPIRY_HOURS: i64 = 24;
pub const EXPIRED: &str = "the machine's daemon did not come back within 24 hours";
const CANCELLED: &str = "cancelled by the user";
const EVENT_BODY: &str = "launch the queued spawn once the machine's daemon is back";

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner, session_id = %session_id))]
pub async fn enqueue(
    pool: &PgPool,
    owner: Uuid,
    actor: Uuid,
    session_id: &str,
) -> sqlx::Result<store::Inserted> {
    let lane_id = store::session_lane(pool, owner, session_id).await?;
    let payload = serde_json::json!({ "kind": "queued_spawn" });
    store::insert_event(
        pool,
        &NewEvent {
            lane_id,
            user_id: actor,
            source: Source::Human,
            source_id: Some(session_id),
            body: EVENT_BODY,
            payload: Some(&payload),
            not_before: None,
            expires_at: Some(Utc::now() + Duration::hours(EXPIRY_HOURS)),
        },
    )
    .await
}

pub const OWNER_GONE: &str = "the owner of this work is disabled or no longer exists";

/// Acts with the scopes `user` holds now, not those of the key that queued the
/// work; `None` once `user` is revoked or disabled.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn acting_as(pool: &PgPool, user: Uuid) -> sqlx::Result<Option<AuthContext>> {
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM users \
         WHERE id = $1 AND revoked_at IS NULL AND disabled_at IS NULL)",
    )
    .bind(user)
    .fetch_one(pool)
    .await?;
    if !live {
        return Ok(None);
    }
    let scopes = crate::store::acls::user_ceiling(pool, user).await?;
    Ok(Some(AuthContext {
        user_id: user,
        key_id: Uuid::nil(),
        machine_id: None,
        scopes,
        expires_at: None,
    }))
}

/// Key of the `SpawnResponse` a queued start went out under.
const SENT: &str = "sent";

const NOT_CONFIRMED: &str = "the machine never confirmed this start; it may have started there";

/// How a start that went out before stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// The daemon answered for it: it has the start, or its refusal is a failed session already.
    Arrived,
    /// The daemon can be sent it again.
    Repeat,
}

/// Keeps what a start that nobody confirmed went out under. The launch deadline
/// leaves it alone from here on: the queue has its own.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn note_sent(
    pool: &PgPool,
    session_id: &str,
    sent: &cctui_proto::api::SpawnResponse,
) -> sqlx::Result<()> {
    let sent_as = serde_json::to_value(sent).map_err(|e| sqlx::Error::Encode(e.into()))?;
    sqlx::query(
        "UPDATE sessions SET metadata = metadata || jsonb_build_object($2::text, $3::jsonb) \
         WHERE id = $1 AND status = 'queued'",
    )
    .bind(session_id)
    .bind(SENT)
    .bind(sent_as)
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE machine_launches SET state = 'prepared' \
         WHERE command_id = $1 AND state = 'delivered'",
    )
    .bind(sent.command_id)
    .execute(pool)
    .await
    .map(|_| ())
}

#[derive(sqlx::FromRow)]
struct Sent {
    sent_as: sqlx::types::Json<cctui_proto::api::SpawnResponse>,
    state: Option<String>,
    machine: Uuid,
    owner: Uuid,
    /// The machine has been back long enough to have said something.
    silent: bool,
}

/// What the queued `session_id` went out under, if it did, and what to do with it now. A failure
/// with `queue` set waits on.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn sent_before<S: SessionsContext>(
    state: &S,
    session_id: &str,
) -> Result<Option<(cctui_proto::api::SpawnResponse, Standing)>, SpawnFailure> {
    let row: Option<Sent> = sqlx::query_as(
        "SELECT s.metadata->$2::text AS sent_as, ml.state, m.id AS machine, \
                m.user_id AS owner, \
                GREATEST(ml.updated_at, \
                         (SELECT max(e.occurred_at) FROM events e \
                          WHERE e.machine_id = m.id AND e.kind = $3)) \
                  < now() - $4::bigint * interval '1 second' AS silent \
         FROM sessions s JOIN machines m ON m.id = s.machine_uuid \
         JOIN machine_launches ml \
           ON ml.command_id = (s.metadata->$2::text->>'command_id')::uuid \
         WHERE s.id = $1",
    )
    .bind(session_id)
    .bind(SENT)
    .bind(cctui_server_kernel::events::kind::MACHINE_DAEMON_CONNECTED)
    .bind(super::preset::REGISTER_WAIT_SECS)
    .fetch_optional(state.pool())
    .await
    .map_err(AppError::from)?;
    let Some(row) = row else { return Ok(None) };
    let sent = row.sent_as.0;
    if !matches!(row.state.as_deref(), Some("prepared" | "delivered")) {
        return Ok(Some((sent, Standing::Arrived)));
    }
    let answers = state
        .bus()
        .daemon_answers(row.machine, None, cctui_server_kernel::bus::PATIENT_ANSWER_TIMEOUT)
        .await;
    let why =
        |text: &str| (StatusCode::SERVICE_UNAVAILABLE, Json(ApiError { error: text.to_owned() }));
    match answers {
        Ok(line) if line.knows_repeats || !line.conn.is_nil() => Ok(Some((sent, Standing::Repeat))),
        // An older daemon would start a second session: it is only given time to answer.
        Ok(_) if row.silent => Err(why(NOT_CONFIRMED).into()),
        _ => Err(SpawnFailure {
            response: why("waits for the machine to confirm the start"),
            queue: Some(QueueTarget { machine_uuid: row.machine, owner: row.owner }),
            sent: None,
        }),
    }
}

/// Launch as whoever queued the spawn.
pub async fn launch<S: SessionsContext>(
    state: &S,
    session_id: &str,
    events: &[BatchEvent],
) -> Outcome {
    let Some(actor) = events.first().map(|e| e.user_id) else { return Outcome::Skip };
    let ctx = match acting_as(state.pool(), actor).await {
        Ok(Some(ctx)) => ctx,
        Ok(None) => return Outcome::Dead(OWNER_GONE.to_owned()),
        Err(e) => return Outcome::Retry(e.to_string()),
    };
    match crate::routes::spawn::launch_queued(state, &ctx, session_id).await {
        Ok(launched) => Outcome::Delivered {
            session_id: launched
                .session_id
                .map_or_else(|| launched.command_id.to_string(), |id| id.to_string()),
            delivered_as: "spawn",
        },
        Err(failure) if failure.queue.is_some() => Outcome::Wait(failure.message().to_owned()),
        Err(failure) => Outcome::Dead(failure.message().to_owned()),
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn fail(pool: &PgPool, session_id: &str, reason: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE sessions SET status = 'failed', ended_at = now(), end_reason = 'spawn_failed', \
             end_detail = $2 \
         WHERE id = $1 AND status = 'queued'",
    )
    .bind(session_id)
    .bind(reason)
    .execute(pool)
    .await
    .map(|_| ())
}

#[tracing::instrument(target = "otel", skip_all)]
async fn cancel_lanes(pool: &PgPool, session_ids: &[String], reason: &str) -> sqlx::Result<u64> {
    sqlx::query(
        "UPDATE inbox_events SET status = 'cancelled', last_error = $2 \
         WHERE status = 'pending' \
           AND lane_id IN (SELECT id FROM inbox_lanes WHERE session_id = ANY($1))",
    )
    .bind(session_ids)
    .bind(reason)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn expire(pool: &PgPool) -> sqlx::Result<Vec<String>> {
    let expired: Vec<String> = sqlx::query_scalar(
        "UPDATE sessions SET status = 'failed', ended_at = now(), end_reason = 'spawn_failed', \
             end_detail = $1 \
         WHERE status = 'queued' AND registered_at < now() - $2::bigint * interval '1 hour' \
         RETURNING id",
    )
    .bind(EXPIRED)
    .bind(EXPIRY_HOURS)
    .fetch_all(pool)
    .await?;
    if !expired.is_empty() {
        cancel_lanes(pool, &expired, EXPIRED).await?;
    }
    Ok(expired)
}

/// Cancel a queued spawn's pending events; a no-op for any other session.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn cancel(pool: &PgPool, session_id: &str) -> sqlx::Result<u64> {
    let queued: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND status = 'queued')",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await?;
    if !queued {
        return Ok(0);
    }
    cancel_lanes(pool, &[session_id.to_owned()], CANCELLED).await
}
